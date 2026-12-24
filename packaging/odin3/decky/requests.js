// The native queue can have up to 16 reviews. It expires the last one by
// 92 seconds, leaving room for a 10 second Loader call and a response.
// Service reads never use this queue. The host still owns all permissions.
const LIMIT=64, CALL_TIMEOUT=110_000, SERVICE_TIMEOUT=30_000;

// A sender owns one native reply stream. Retire its previous queue and
// preserve increasing IDs if the stream is reused within this page.
const streams=new WeakMap();

// Armada 0.1.0 checks the flag with JS truthiness. Keep real booleans
// intact, omit only a malformed own field, and never unwrap or infer support.
function typedArmadaPanelSupport(result){
  if(!result || typeof result!=="object" || Array.isArray(result) ||
    !Object.hasOwn(result,"panelCalibrationSupported") ||
    typeof result.panelCalibrationSupported==="boolean")return result;
  const copy={...result};
  delete copy.panelCalibrationSupported;
  return copy;
}
function noLoaderArgs(args){
  return Array.isArray(args)?args.length===0:
    !!args && typeof args==="object" && Object.keys(args).length===0;
}

// Only the audited native Armada document enables this guard. Its stock
// Cancel treats an unavailable live readback as a change to both modes.
const PANEL_ATTRS=["frame_len_60","frame_len_120"];
const panelInteger = value => Number.isSafeInteger(value) && value >= 0 && value <= 0xFFFFFFFF;
function armadaLivePanel(result){
  if(!result || !Object.hasOwn(result,"supported") || result.supported!==true ||
    !Object.hasOwn(result,"live") || !result.live || typeof result.live!=="object" || Array.isArray(result.live))return null;
  const {live}=result;
  if(!PANEL_ATTRS.every(attr=>Object.hasOwn(live,attr) && panelInteger(live[attr])))return null;
  return new Map(PANEL_ATTRS.map(attr=>[attr,live[attr]]));
}

export function requests(send,clock=globalThis){
  const pending=new Map();
  const prior=streams.get(send);
  prior?.dispose();
  const stream={seq:prior?.seq??0,dispose};
  streams.set(send,stream);
  let live=true, guardArmadaPanel=false, deviceConfigObserver=null, deviceConfigStartObserver=null, observedDeviceCalls=0;
  let panelVisible=true, panelReadCount=0, latestPanelRead=null, panelReadback=null;
  function retirePanelReadback(){
    latestPanelRead=null;
    panelReadback=null;
  }
  function finishPanelRead(id,entry,result){
    if(!entry.panelRead)return;
    panelReadCount--;
    if(id===latestPanelRead && entry.canArmPanelRead)panelReadback=armadaLivePanel(result);
  }
  function observeDevice(id,kind,result){
    try{
      if(kind==="result"){
        if(!result||typeof result!=="object"||Array.isArray(result))kind="not-object";
        else if(!Object.hasOwn(result,"panelCalibrationSupported"))kind="missing";
        else{
          const bit=result.panelCalibrationSupported;
          kind=bit===true?"true":bit===false?"false":"wrong-type";
        }
      }
      deviceConfigObserver?.(id,kind);
    }catch{/* Optional diagnostics must not change the request outcome. */}
  }
  function request(method,args,type="call"){
    const panelRead=guardArmadaPanel && type==="call" && method==="get_panel_calibration";
    if(panelRead){
      // Even a read that fails to post must invalidate previous evidence.
      retirePanelReadback();
    }
    if(!live || pending.size>=LIMIT || stream.seq>=Number.MAX_SAFE_INTEGER ||
      typeof method!=="string" || !/^[a-zA-Z][a-zA-Z0-9_]{0,95}$/.test(method) ||
      (type!=="call" && type!=="service")){
      return Promise.reject(new Error("Decky method unavailable"));
    }
    if(guardArmadaPanel && type==="call" && method==="set_panel"){
      const [attr,value]=Array.isArray(args) && args.length===2 ? args : [];
      if(!panelReadback?.has(attr) || !panelInteger(value) || panelReadback.get(attr)===value){
        return Promise.reject(new Error("Panel restore blocked: no usable live readback for this change."));
      }
      // Never replay a sent restore after a failed/uncertain settlement. This
      // precondition only rejects; the host still owns permission and dispatch.
      panelReadback.delete(attr);
    }
    const id=++stream.seq;
    const canArmPanelRead=panelRead && panelVisible && panelReadCount===0 && noLoaderArgs(args);
    if(panelRead){
      panelReadCount++;
      latestPanelRead=id;
    }
    const deviceConfigCall=type==="call" && method==="get_device_config";
    const checkPanelBit=guardArmadaPanel && deviceConfigCall && noLoaderArgs(args);
    const observe=!!deviceConfigObserver && deviceConfigCall && observedDeviceCalls<16;
    if(observe)observedDeviceCalls++;
    if(deviceConfigCall){
      // Include untracked starts to invalidate an old QA attempt at the cap.
      try{deviceConfigStartObserver?.(id,checkPanelBit,observe)}catch{/* QA only */}
    }
    return new Promise((resolve,reject)=>{
      const timer=clock.setTimeout(()=>{
        const entry=pending.get(id);
        if(!entry || !pending.delete(id))return;
        finishPanelRead(id,entry,null);
        if(type==="call"){
          // An in-flight backend operation may already have taken effect.
          // Cancellation removes queued work. It must never replay the call.
          try{send({type:"cancel",id})}catch{/* The bridge may be gone. */}
          reject(new Error("Decky request timed out. Check the result before retrying."));
        }else reject(new Error("Service request timed out"));
        if(observe)observeDevice(id,"timeout");
      },type==="call"?CALL_TIMEOUT:SERVICE_TIMEOUT);
      const entry={resolve,reject,timer,observe,checkPanelBit,panelRead,canArmPanelRead};
      pending.set(id,entry);
      try{send({type,id,method,args})}catch(e){
        clock.clearTimeout(timer);
        const removed=pending.delete(id);
        if(removed)finishPanelRead(id,entry,null);
        reject(e);
        // The local queue's terminal failure must retire its QA observation
        // too. Do not imply the native call was never delivered or replay it.
        // A reentrant settlement may already have removed this exact entry.
        if(removed&&observe)observeDevice(id,"error");
      }
    });
  }
  function reply(data){
    if(!live || !data || !Object.hasOwn(data,"id"))return;
    const {id,result,error}=data;
    const target=pending.get(id);
    if(!target)return;
    clock.clearTimeout(target.timer);pending.delete(id);
    const hasError=Object.hasOwn(data,"error"), hasResult=Object.hasOwn(data,"result");
    finishPanelRead(id,target,!hasError && hasResult ? result : null);
    if(hasError===hasResult || (hasError && (typeof error!=="string" || !error))){
      target.reject(new Error("Invalid Decky reply. Check the result before retrying."));
      if(target.observe)observeDevice(id,"invalid");
    }else if(hasError){
      target.reject(new Error(error));
      if(target.observe)observeDevice(id,"error");
    }else{
      target.resolve(target.checkPanelBit?typedArmadaPanelSupport(result):result);
      // Record the raw received category, not the UI-facing adaptation.
      if(target.observe)observeDevice(id,"result",result);
    }
  }
  function dispose(){
    live=false;
    guardArmadaPanel=false;
    latestPanelRead=null;
    panelReadback=null;
    panelReadCount=0;
    deviceConfigObserver=null;
    deviceConfigStartObserver=null;
    // The native session owns cancellation. Never post into a replacement.
    for(const entry of pending.values()){
      clock.clearTimeout(entry.timer);
      entry.reject(new Error("Decky session closed. Check the result before retrying."));
    }
    pending.clear();
  }
  return {request,reply,dispose,requireTypedArmadaPanelSupport(){
    if(live)guardArmadaPanel=true;
  },setPanelVisible(visible){
    panelVisible=!!visible;
    // Hiding dismisses popups without reusing their restore evidence.
    if(!panelVisible)retirePanelReadback();
  },setDeviceConfigObserver(observer,startObserver){
    if(live){
      deviceConfigObserver=typeof observer==="function"?observer:null;
      deviceConfigStartObserver=typeof startObserver==="function"?startObserver:null;
    }
  }};
}
