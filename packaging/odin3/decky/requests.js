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

export function requests(send,clock=globalThis){
  const pending=new Map();
  const prior=streams.get(send);
  prior?.dispose();
  const stream={seq:prior?.seq??0,dispose};
  streams.set(send,stream);
  let live=true, requireArmadaPanelBit=false, deviceConfigObserver=null, observedDeviceCalls=0;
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
    if(!live || pending.size>=LIMIT || stream.seq>=Number.MAX_SAFE_INTEGER ||
      typeof method!=="string" || !/^[a-zA-Z][a-zA-Z0-9_]{0,95}$/.test(method) ||
      (type!=="call" && type!=="service")){
      return Promise.reject(new Error("Decky method unavailable"));
    }
    const id=++stream.seq;
    const deviceConfigCall=type==="call" && method==="get_device_config";
    const checkPanelBit=requireArmadaPanelBit && deviceConfigCall && noLoaderArgs(args);
    const observe=!!deviceConfigObserver && deviceConfigCall && observedDeviceCalls<16;
    if(observe)observedDeviceCalls++;
    return new Promise((resolve,reject)=>{
      const timer=clock.setTimeout(()=>{
        if(!pending.delete(id))return;
        if(type==="call"){
          // An in-flight backend operation may already have taken effect.
          // Cancellation removes queued work. It must never replay the call.
          try{send({type:"cancel",id})}catch{/* The bridge may be gone. */}
          reject(new Error("Decky request timed out. Check the result before retrying."));
        }else reject(new Error("Service request timed out"));
        if(observe)observeDevice(id,"timeout");
      },type==="call"?CALL_TIMEOUT:SERVICE_TIMEOUT);
      pending.set(id,{resolve,reject,timer,observe,checkPanelBit});
      try{send({type,id,method,args})}catch(e){
        clock.clearTimeout(timer);pending.delete(id);reject(e);
      }
    });
  }
  function reply(data){
    if(!live || !data || !Object.hasOwn(data,"id"))return;
    const {id,result,error}=data;
    const target=pending.get(id);
    if(!target)return;
    clock.clearTimeout(target.timer);pending.delete(id);
    const hasError=Object.hasOwn(data,"error");
    if(hasError===Object.hasOwn(data,"result") || (hasError && (typeof error!=="string" || !error))){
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
    requireArmadaPanelBit=false;
    deviceConfigObserver=null;
    // The native session owns cancellation. Never post into a replacement.
    for(const entry of pending.values()){
      clock.clearTimeout(entry.timer);
      entry.reject(new Error("Decky session closed. Check the result before retrying."));
    }
    pending.clear();
  }
  return {request,reply,dispose,requireTypedArmadaPanelSupport(){
    if(live)requireArmadaPanelBit=true;
  },setDeviceConfigObserver(observer){
    if(live)deviceConfigObserver=typeof observer==="function"?observer:null;
  }};
}
