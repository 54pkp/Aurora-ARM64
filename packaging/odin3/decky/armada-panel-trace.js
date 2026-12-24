// QA-only observation of the archived Armada Control 0.1.0 display gate.
// Never call a plugin component/child/callback, write props, infer a missing
// support flag, change any returned element, or log a label/source/payload.
const rowLabels=new Set(["刷新率","display.label"]);
const own=(obj,key)=>obj!=null?Object.getOwnPropertyDescriptor(obj,key)?.value:undefined;
const named=(type,name)=>typeof type==="function"&&own(type,"name")===name;
const bit=value=>value===true?"true":value===false?"false":"other";

// Keep the local QA attempt lifecycle independent of a failing warning
// post. If the native receipt cannot be reported, never arm positive UI
// hints for that reply; retire it as a diagnostic failure instead.
export function reportArmadaDeviceResult(send,probe,id,kind){
  try{send({type:"warning",code:"qa_armada_device_result",id,class:kind})}
  catch{probe?.settle(id,"error");return}
  probe?.settle(id,kind);
}

export function armadaPanelTrace(emit){
  let attempt=null,retired=false;
  const pending=new Set();
  const note=kind=>{
    if(!attempt?.settled||attempt.seen.has(kind))return;
    attempt.seen.add(kind);
    try{emit(attempt.id,kind)}catch{/* diagnostic failure must not affect render */}
  };
  function begin(id,exact,tracked){
    if(retired)return;
    const clean=tracked&&exact&&pending.size===0;
    attempt=tracked?{id,clean,settled:false,seen:new Set()}:null;
    if(tracked)pending.add(id);
  }
  function settle(id,kind){
    if(retired)return;
    pending.delete(id);
    if(attempt?.id!==id)return;
    if(!attempt.clean||pending.size!==0||kind!=="true"){attempt=null;return}
    attempt.settled=true;
  }
  function element(el){
    if(!attempt?.settled)return;
    try{
      const type=own(el,"type"),props=own(el,"props");
      if(named(type,"ConfigSection")){
        // This is the exact archived device section, not another ConfigSection.
        // Inspect the static function shape; never evaluate it or inspect state.
        const children=own(props,"children");
        if(typeof children!=="function")return;
        const body=Function.prototype.toString.call(children);
        if(body.length>65536||!body.includes("device.panelCalibrationSupported")||
          !body.includes("SP_JSX.jsx(PanelCalibration")||
          !body.includes("supported: device.panelCalibrationSupported"))return;
        const loaded=bit(own(props,"loaded"));
        const regressed=loaded!=="true"&&attempt.seen.has("loaded-true");
        note("loaded-"+loaded);
        // A previous positive row must not prove a later layout after a gate
        // closes. Require a new correlated getter rather than reusing JSX.
        if(regressed)invalidate();
      }else if(named(type,"PanelCalibration")&&attempt.seen.has("loaded-true")){
        const supported=bit(own(props,"supported"));
        const regressed=supported!=="true"&&attempt.seen.has("panel-true");
        note("panel-"+supported);
        if(regressed)invalidate();
      }else if(named(type,"ButtonRow")&&attempt.seen.has("panel-true")&&
        own(props,"layout")==="below"&&own(props,"bottomSeparator")==="none"&&
        rowLabels.has(own(props,"label"))&&typeof own(props,"onClick")==="function"){
        // Positive construction evidence, not a committed DOM element.
        note("row-built");
      }
    }catch{/* unknown component shape => unobserved */}
  }
  function wrap(runtime){
    const observe=fn=>function(...args){
      const el=Reflect.apply(fn,this,args);
      element(el);
      return el;
    };
    return Object.freeze({...runtime,jsx:observe(runtime.jsx),jsxs:observe(runtime.jsxs)});
  }
  function observeDom(container,styleFor){
    if(!attempt?.settled||!attempt.seen.has("row-built")||
      attempt.seen.has("row-layout-present")||!container)return;
    try{
      // Only the reviewed label, in a real host Field with a control, is
      // eligible. Scan bounded labels; don't return any DOM text or IDs.
      const labels=container.querySelectorAll(".dfl-label");
      if(labels.length>512)return;
      let found=0;
      for(const label of labels){
        const text=label.textContent;
        if(typeof text!=="string"||text.length>64||!rowLabels.has(text.trim()))continue;
        const field=label.closest(".dfl-field");
        if(!field||!container.contains(field)||field.getAttribute("data-separator")!=="none"||
          !field.querySelector(".dfl-control")?.querySelector("button")||
          !label.getClientRects().length||!field.getClientRects().length)continue;
        let hidden=false;
        for(let node=label;node;node=node.parentElement){
          const style=styleFor(node);
          if(node.hidden||node.getAttribute?.("aria-hidden")==="true"||
            style?.display==="none"||style?.visibility==="hidden"||style?.visibility==="collapse"){
            hidden=true;break;
          }
          if(node===container)break;
        }
        if(!hidden)found++;
      }
      if(found===1)note("row-layout-present");
    }catch{/* No trustworthy layout observation. */}
  }
  // A changed/hidden view may still have in-flight requests. Keep their
  // pending IDs to refuse overlapping attempts; never reuse old evidence.
  function invalidate(){attempt=null}
  function dispose(){retired=true;pending.clear();invalidate()}
  return {begin,settle,wrap,observeDom,invalidate,dispose};
}
