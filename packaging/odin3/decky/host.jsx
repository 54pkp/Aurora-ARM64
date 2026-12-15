// Ordinary Decky plugin modules enter through import(). Do not rewrite their
// code or give JavaScript the Loader's token, socket, or any host paths.
import * as React from "react";
import * as jsx from "react/jsx-runtime";
import * as ReactDOM from "react-dom";
import {createRoot} from "react-dom/client";
import {components, move, setView, change, focusFirst, pointer, back as closePopup} from "./ui.jsx";
import {captureRouteFocus,prepareRouteFocus,recoverRouteFocus} from "./ui/focus.js";
import {text,updateLocale,visible as viewVisible} from "./ui/runtime.js";
import {finishWebKeyboard,cancelWebKeyboard} from "./keyboard.js";
import {installTransport} from "./transport.js";
import {requests} from "./requests.js";
import {contextsFor} from "./contexts.js";
import style from "./style.css";
import {installServices} from "./services.js";
let services,transport=null,observer,closing=0;

const post=message=>window.webkit.messageHandlers.aurora.postMessage(JSON.stringify(message));
const send=message=>{if(alive)post(message)};
const rpc=requests(send), {request,reply}=rpc;
const listeners=new Map(), routes=new Map();
let plugin=null,root=null,url=null,context=null,openRoute=null,alive=true,started=false;
let dirty=false,ready=false,failed=false,released=false,acknowledged=false;
const changed=()=>{
  if(dirty||!alive||!ready)return;
  dirty=true;
  // A virtual display does not continuously acknowledge animation frames.
  // Queue once per mutation batch. GTK coalesces changed pages before painting.
  queueMicrotask(()=>{dirty=false; if(alive&&ready)send({type:"dirty"})});
};
function fault(error,kind="error"){
  if(!alive||failed)return;
  if(kind==="error"){
    // React can catch an initial render error and still return from flushSync.
    // A failed instance is terminal. Only a fresh WebView may try again.
    failed=true;alive=false;ready=false;
    rpc.dispose();
    listeners.clear();
    // React may still be committing the failed tree. Revoke immediately,
    // but never unmount a root from inside its own error boundary.
    queueMicrotask(release);
  }
  let message="Decky module error";
  try{message=String(error?.message??error??"").slice(0,200)}catch{}
  if(!acknowledged)post({type:kind,message});
}
const call=(method,...args)=>request(method,args);
const on=(name,cb)=>{
  if(!alive||failed)return cb;
  if(!listeners.has(name))listeners.set(name,new Map());
  const group=listeners.get(name);
  if(!group.has(cb))group.set(cb,{});
  return cb;
};
const off=(name,cb)=>{
  const group=listeners.get(name);
  const removed=group?.delete(cb);
  if(group?.size===0)listeners.delete(name);
  return removed;
};
function emit({name,args}){
  const group=listeners.get(name);
  if(!alive||failed||!group)return;
  // New registrations wait for the next event. A listener may remove and
  // re-add itself or another listener while this dispatch is in progress.
  for(const [cb,registration] of [...group]){
    if(!alive||failed||listeners.get(name)!==group)break;
    if(group.get(cb)!==registration)continue;
    try{Promise.resolve(cb(...args)).catch(e=>fault(e,"warning"))}
    catch(e){fault(e,"warning")}
  }
}
function toasts({title,body}={}){
  if(!alive)return;
  const label=[title,body].filter(v=>typeof v==="string"&&v).join(" · ");
  if(!label)return;
  const el=document.getElementById("toast");
  el.textContent=label.slice(0,300);el.hidden=false;
  clearTimeout(toasts.timer);
  toasts.timer=setTimeout(()=>{el.hidden=true;el.textContent=""},3800);
  return {dismiss:()=>{el.hidden=true}};
}
// History describes visits, never mounted components or plugin data. A
// removed registration cannot be revived by a new owner or a shorter prefix.
const routeHistory=[];
let routeVersion=0,openVersion,renderVersion=0;
const routerHook={
  addRoute(path,component,props){
    if(!alive||failed||typeof path!=="string")return;
    const previous=routes.get(path);
    routes.set(path,{component,props,version:++routeVersion});
    retireRoute(previous);
  },
  removeRoute(path){
    if(!alive||failed)return;
    const previous=routes.get(path);
    if(routes.delete(path))retireRoute(previous);
  },
};
// A more specific route can be registered after this page mounted. Only
// retiring the registration actually on screen should pop its visit.
function retireRoute(previous){
  if(!previous||previous.version!==openVersion)return;
  services?.cancelPendingClose?.();
  closing++;
  returnToParent();
}
function matchRoute(path){
  return typeof path==="string" && [...routes.keys()].filter(k=>path===k||path.startsWith(k+"/")).sort((a,b)=>b.length-a.length)[0];
}
function closeSoon(){
  const tag=++closing;
  queueMicrotask(()=>{if(alive && tag===closing)send({type:"close"})});
}
function showRoute(path,focus){
  cancelWebKeyboard();
  prepareRouteFocus(focus);
  openRoute=path;
  openVersion=routes.get(matchRoute(path))?.version;
  // A module may navigate in its factory before it supplies panel content.
  if(root && plugin)render();
}
function navigate(path){
  if(!alive)return;
  closing++;
  const destination=routes.get(matchRoute(path));
  if(path!=null && !destination){
    toasts({title:text("This page needs additional Steam UI features")});
    return;
  }
  if(path==null)routeHistory.length=0;
  else if(path===openRoute && destination.version===openVersion)return;
  else if(openRoute!=null && openRoute!==path){
    routeHistory.push({path:openRoute,version:openVersion,focus:captureRouteFocus()});
    if(routeHistory.length>32)routeHistory.shift();
  }
  showRoute(path??null);
}
function returnToParent(){
  while(routeHistory.length){
    const {path,version,focus}=routeHistory.pop();
    if(routes.get(matchRoute(path))?.version===version){
      showRoute(path,focus);
      return;
    }
  }
  showRoute(null);
}
function unavailable(){return Promise.reject(new Error("This host operation is not available"))}
const toaster={toast:toasts};
function connect(version,name){
  if(!alive||![1,2].includes(version)||name!==context?.name)throw new Error("Decky module identity mismatch");
  return Object.freeze({_version:version,call,callable:method=>(...args)=>call(method,...args),
    useQuickAccessVisible:window.DFL.useQuickAccessVisible,addEventListener:on,removeEventListener:off,toaster,routerHook,openFilePicker:unavailable,
    executeInTab:unavailable,injectCssIntoTab:unavailable,removeCssFromTab:unavailable,
    fetchNoCors:unavailable,openFilePickerV2:unavailable});
}
function bind(){
  window.__auroraDirty=changed;
  const localBridge=context.localBridge && typeof context.localBridge.url==="string"?{
    local:Object.freeze({url:context.localBridge.url,readOnly:context.localBridge.readOnly===true}),
    open:(id,url)=>send({type:"bridge_open",id,url}),
    send:(id,data)=>send({type:"bridge_send",id,data}),
    close:id=>send({type:"bridge_close",id}),
  }:null;
  transport=installTransport(window,()=>send({type:"warning",code:"socket_unavailable"}),localBridge);
  const router={get currentPath(){return openRoute},Navigate:navigate,GoBack:back,CloseSideMenus:closeSoon,
    MainRunningApp:context.game??undefined,OpenQuickAccessMenu:()=>{},CloseQuickAccessMenu:()=>send({type:"close"})};
  const {ui:uiContext,services:serviceContext}=contextsFor(context);
  const DFL=components({router,toasts,changed,context:uiContext});
  const backend=(route,...args)=>{
    if(route==="loader/call_plugin_method"&&args[0]===context.name)return call(...args.slice(1));
    return unavailable();
  };
  Object.assign(window,{SP_REACT:React,SP_JSX:jsx,SP_REACTDOM:{...ReactDOM,createRoot},DFL,
    React,ReactDOM,Router:router,DeckyBackend:{call:backend,callable:route=>(...args)=>backend(route,...args)},
    DeckyPluginLoader:{routerHook,toaster},LocalizationManager:{m_strLanguage:context.language,GetLanguage:()=>context.language},
    __DECKY_SECRET_INTERNALS_DO_NOT_USE_OR_YOU_WILL_BE_FIRED_deckyLoaderAPIInit:{connect}});
  services=installServices({context:serviceContext,router,send,on,off,toasts,changed,
    request:(method,args)=>request(method,args,"service")});
}
class Boundary extends React.Component{
  state={error:false};
  static getDerivedStateFromError(){return {error:true}}
  componentDidCatch(e){fault(e)}
  render(){return this.state.error?<div role="alert">{text("Unable to display the plugin")}</div>:this.props.children}
}
function render(){
  const version=++renderVersion;
  const sub=routes.get(matchRoute(openRoute));
  openVersion=sub?.version;
  const view=sub?React.createElement(sub.component,sub.props??{}):plugin.content;
  ReactDOM.flushSync(()=>root.render(<Boundary key={openRoute==null?"quick":openVersion+":"+openRoute}>
    <div className="plugin-content">{view}</div>
  </Boundary>));
  queueMicrotask(()=>{if(alive && version===renderVersion){focusFirst();changed()}});
}
function back(){
  // An inactive popup stack also returns false. A delayed B must not
  // navigate the underlying route or request that the whole menu close.
  if(!alive||!viewVisible)return;
  // A local B handler or topmost popup owns this press first. Cancel any
  // deferred menu close so the same press cannot also exit the host.
  services?.cancelPendingClose?.();
  closing++;
  if(closePopup())return;
  if(openRoute!=null){returnToParent();return}
  send({type:"back"});
}
async function boot(data){
  if(started||!alive)return;
  started=true;
  const {source,...config}=data;
  context=Object.freeze(config);
  bind();
  const css=document.createElement("style");css.textContent=style;document.head.appendChild(css);
  root=createRoot(document.getElementById("root"));
  url=URL.createObjectURL(new Blob([source],{type:"text/javascript"}));
  const entry=(await import(url)).default;
  if(!alive)return;
  if(typeof entry!=="function")throw new Error("No Decky default export");
  const instance=await entry();
  if(!alive){dismount(instance);return}
  plugin=instance;
  if(!plugin || !("content" in plugin))throw new Error("No Decky panel");
  render();
  if(!alive||failed)return;
  ready=true;
  observer=new MutationObserver(records=>{recoverRouteFocus(records);changed()});
  observer.observe(document.body,{childList:true,subtree:true,attributes:true,characterData:true});
  for(const evt of ["scroll","input","change","focusin","focusout"])document.addEventListener(evt,changed,true);
  send({type:"mounted",routeCount:routes.size,alwaysRender:!!plugin.alwaysRender});
  changed();
}
// Teardown never waits on a plugin promise. Observe rejected cleanup as
// well as synchronous exceptions, even if the factory resolved after exit.
function cleanup(fn){
  try{Promise.resolve(fn()).catch(()=>{})}catch{}
}
function dismount(instance){
  // An acknowledgement only covers a synchronous lifecycle callback.
  // Never await a third-party promise, forward a return value or send text.
  try{
    if(typeof instance?.onDismount!=="function")return false;
    const result=instance.onDismount();
    if(typeof result?.then!=="function")return true;
    Promise.resolve(result).catch(()=>{});
  }catch{}
  return false;
}
// A terminal fault may already have unmounted the page before dispose.
let releasedReceipt;
function release(){
  if(released)return releasedReceipt;
  released=true;
  clearTimeout(toasts.timer);
  observer?.disconnect();
  for(const evt of ["scroll","input","change","focusin","focusout"])document.removeEventListener(evt,changed,true);
  const revoked=cancelWebKeyboard()??null;
  transport?.dispose();transport=null;
  cleanup(()=>setView(false));
  cleanup(()=>root?.unmount());
  const dismounted=dismount(plugin);
  cleanup(()=>services?.dispose());
  listeners.clear();routes.clear();routeHistory.length=0;prepareRouteFocus();
  if(url)URL.revokeObjectURL(url);
  observer=plugin=root=services=url=openRoute=null;
  releasedReceipt={dismounted,revoked};
  return releasedReceipt;
}
function dispose(){
  if(acknowledged)return;
  acknowledged=true;
  alive=false;ready=false;
  rpc.dispose();
  const receipt=release()??{dismounted:false,revoked:null};
  post({type:"disposed",...receipt});
}
window.AuroraDecky=Object.freeze({
  boot:data=>boot(data).catch(e=>fault(e)),
  reply,emit,dispose,
  update(data){
    if(!alive||failed||!context||!data||typeof data!=="object")return;
    // A partial snapshot may refresh the same view, never retarget an old
    // factory or its cached Decky callables to another owner or package.
    if(["accountScope","name","version"].some(key=>key in data && data[key]!==context[key])){
      fault(new Error("Decky session changed"));
      return;
    }
    updateLocale(data);
    services?.update(data);
  },
  pointer(data){if(alive&&!failed&&ready)pointer(data)},
  bridge(data){if(alive&&!failed&&data&&typeof data==="object")transport?.receive(data)},
  key(k){if(!alive||failed||!ready)return;if(k==="back")back();else move(k);changed()},
  visible(visible){if(!alive||failed)return;if(!visible)cancelWebKeyboard();setView(visible)},
  input(data){if(alive&&!failed&&ready)finishWebKeyboard(data,change)}
});
window.addEventListener("error",e=>fault(e.error??e.message,"warning"));
window.addEventListener("unhandledrejection",e=>fault(e.reason,"warning"));
send({type:"ready"});
