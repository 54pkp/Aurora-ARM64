// The native queue can have up to 16 reviews. It expires the last one by
// 92 seconds, leaving room for a 10 second Loader call and a response.
// Service reads never use this queue. The host still owns all permissions.
const LIMIT=64, CALL_TIMEOUT=110_000, SERVICE_TIMEOUT=30_000;

export function requests(send,clock=globalThis){
  const pending=new Map();
  let seq=0,live=true;
  function request(method,args,type="call"){
    if(!live || pending.size>=LIMIT || seq>=Number.MAX_SAFE_INTEGER ||
      typeof method!=="string" || !/^[a-zA-Z][a-zA-Z0-9_]{0,95}$/.test(method) ||
      (type!=="call" && type!=="service")){
      return Promise.reject(new Error("Decky method unavailable"));
    }
    const id=++seq;
    return new Promise((resolve,reject)=>{
      const timer=clock.setTimeout(()=>{
        if(!pending.delete(id))return;
        if(type==="call"){
          // An in-flight backend operation may already have taken effect.
          // Cancellation removes queued work. It must never replay the call.
          try{send({type:"cancel",id})}catch{/* The bridge may be gone. */}
          reject(new Error("Decky request timed out. Check the result before retrying."));
        }else reject(new Error("Service request timed out"));
      },type==="call"?CALL_TIMEOUT:SERVICE_TIMEOUT);
      pending.set(id,{resolve,reject,timer});
      try{send({type,id,method,args})}catch(e){
        clock.clearTimeout(timer);pending.delete(id);reject(e);
      }
    });
  }
  function reply({id,result,error}){
    const target=pending.get(id);
    if(!target)return;
    clock.clearTimeout(target.timer);pending.delete(id);
    if(error)target.reject(new Error(error));else target.resolve(result);
  }
  function dispose(){
    live=false;
    for(const entry of pending.values())clock.clearTimeout(entry.timer);
    pending.clear();
  }
  return {request,reply,dispose};
}
