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
import * as transportMod from "./transport.js";
import {requests} from "./requests.js";
import {contextsFor} from "./contexts.js";
import style from "./style.css";
import {installServices} from "./services.js";
let services,transport=null,httpFetch=null,observer,closing=0,themeStyleEl=null;

const post=message=>window.webkit.messageHandlers.aurora.postMessage(JSON.stringify(message));
const send=message=>{if(alive)post(message)};
const rpc=requests(send), {request,reply}=rpc;
const listeners=new Map(), routes=new Map(), routePatches=new Map(), globalComponents=new Map();
let plugin=null,root=null,url=null,context=null,openRoute=null,alive=true,started=false;
let dirty=false,ready=false,failed=false,released=false,acknowledged=false,unhookStorage=null;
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
const MAX_THEME_CSS_LEN=32768;
const ALLOWED_BACKEND_ROUTES=new Set([
  "loader/get_plugins",
  "utilities/get_user_info",
  "utilities/install_plugin",
  "loader/reload_plugin",
]);
function applyThemeCss(cssText){
  if(typeof cssText!=="string")return;
  const bounded=cssText.slice(0,MAX_THEME_CSS_LEN);
  if(!themeStyleEl){
    themeStyleEl=document.getElementById("aurora-theme");
    if(!themeStyleEl){
      themeStyleEl=document.createElement("style");
      themeStyleEl.id="aurora-theme";
      themeStyleEl.setAttribute("id","aurora-theme");
      document.head.appendChild(themeStyleEl);
    }
  }
  themeStyleEl.textContent=bounded;
  changed();
}
let activeToast=null,toastSeq=0,toastTimer=null;
const toastListeners=new Set();
function notifyToast(){
  for(const cb of [...toastListeners]){
    try{cb()}catch{}
  }
  changed();
}
function clearToast(id){
  if(id!=null && activeToast?.id!==id)return;
  clearTimeout(toastTimer);
  toastTimer=null;
  if(activeToast){
    activeToast=null;
    notifyToast();
  }
}
function clampToastDuration(duration){
  if(typeof duration!=="number"||!Number.isFinite(duration))return 3800;
  return Math.min(15000,Math.max(1000,Math.round(duration)));
}
function hasRenderableNode(value){
  return value!==undefined && value!==null && value!==false && value!=="";
}
function toasts(options={}){
  if(!alive)return;
  const opts=typeof options==="string"?{title:options}:(options && typeof options==="object"?options:{});
  const {title,body,icon,duration,onClick}=opts;
  if(!hasRenderableNode(title)&&!hasRenderableNode(body)&&!hasRenderableNode(icon))return;
  const id=++toastSeq;
  const ms=clampToastDuration(duration);
  const legacyEl=document.getElementById("toast");
  if(legacyEl){legacyEl.hidden=true;legacyEl.textContent=""}
  clearTimeout(toastTimer);
  activeToast={
    id,
    title,
    body,
    icon,
    onClick:typeof onClick==="function"?onClick:null,
  };
  notifyToast();
  toastTimer=setTimeout(()=>clearToast(id),ms);
  return {dismiss:()=>clearToast(id)};
}
function subscribeToast(cb){
  toastListeners.add(cb);
  return ()=>toastListeners.delete(cb);
}
function getActiveToast(){return activeToast}
function ToastHost(){
  const current=React.useSyncExternalStore(subscribeToast,getActiveToast,getActiveToast);
  const btnRef=React.useRef(null);
  React.useEffect(()=>{
    const node=btnRef.current;
    if(!node||!current?.onClick)return;
    const onPad=e=>{
      if(e?.detail?.key==="accept"){
        e.preventDefault?.();
        const cb=current.onClick;
        clearToast(current.id);
        try{Promise.resolve(cb()).catch(err=>fault(err,"warning"))}catch(err){fault(err,"warning")}
      }
    };
    node.addEventListener("aurora-gamepad",onPad);
    return ()=>node.removeEventListener("aurora-gamepad",onPad);
  },[current]);
  if(!current)return null;
  const interactive=typeof current.onClick==="function";
  const activate=()=>{
    const cb=current.onClick;
    clearToast(current.id);
    if(typeof cb==="function"){
      try{Promise.resolve(cb()).catch(err=>fault(err,"warning"))}catch(err){fault(err,"warning")}
    }
  };
  const baseStyle={
    position:"fixed",
    zIndex:2000,
    left:16,
    right:16,
    bottom:20,
    padding:"12px 18px",
    background:"#243d50",
    color:"var(--decky-text, #f3f8fc)",
    boxShadow:"0 4px 20px #0009",
    borderInlineStart:"4px solid var(--dfl-accent, #1a9fff)",
    borderRadius:4,
    display:"flex",
    alignItems:"center",
    gap:12,
    textAlign:"start",
    pointerEvents:interactive?"auto":"none",
    ...(interactive?{width:"calc(100% - 32px)",border:"none",borderInlineStart:"4px solid var(--dfl-accent, #1a9fff)",font:"inherit",cursor:"pointer"}:{}),
  };
  const showTitle=hasRenderableNode(current.title);
  const showBody=hasRenderableNode(current.body);
  const content=<>
    {hasRenderableNode(current.icon)&&<span className="aurora-toast-icon">{current.icon}</span>}
    <span className="aurora-toast-copy">
      {showTitle&&<span className="aurora-toast-title">{current.title}</span>}
      {showTitle&&showBody&&" · "}
      {showBody&&<span className="aurora-toast-body">{current.body}</span>}
    </span>
  </>;
  if(interactive){
    return <button
      ref={btnRef}
      type="button"
      className="aurora-toast aurora-toast-interactive"
      role="status"
      style={baseStyle}
      onClick={activate}
      onKeyDown={e=>{
        if(e.key==="Enter"||e.key===" "){
          e.preventDefault?.();
          activate();
        }
      }}
    >{content}</button>;
  }
  return <div className="aurora-toast" role="status" style={baseStyle}>{content}</div>;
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
  addPatch(path,patch){
    if(!alive||failed||typeof path!=="string"||typeof patch!=="function")return patch;
    if(!routePatches.has(path))routePatches.set(path,new Set());
    routePatches.get(path).add(patch);
    return patch;
  },
  removePatch(path,patch){
    if(!alive||failed||typeof path!=="string")return;
    const group=routePatches.get(path);
    if(!group)return;
    if(patch)group.delete(patch);
    else group.clear();
    if(group.size===0)routePatches.delete(path);
  },
  addGlobalComponent(name,component){
    if(!alive||failed||typeof name!=="string"||!name||!component)return;
    globalComponents.set(name,component);
    if(root && plugin)render();
  },
  removeGlobalComponent(name){
    if(!alive||failed||typeof name!=="string")return;
    if(globalComponents.delete(name) && root && plugin)render();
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
function makeFetchHeaders(raw){
  const pairs=raw && typeof raw==="object"
    ?Object.entries(raw).filter(([k,v])=>typeof k==="string"&&typeof v==="string")
    :[];
  if(typeof Headers==="function"){
    try{return new Headers(pairs)}catch{}
  }
  const map=new Map();
  for(const [k,v] of pairs){
    const key=k.toLowerCase();
    map.set(key,map.has(key)?map.get(key)+", "+v:v);
  }
  return {
    get:k=>map.get(String(k).toLowerCase())??null,
    has:k=>map.has(String(k).toLowerCase()),
    entries:()=>map.entries(),
    keys:()=>map.keys(),
    values:()=>map.values(),
    forEach(cb,thisArg){for(const [k,v] of map)cb.call(thisArg,v,k,this)},
    [Symbol.iterator]:()=>map.entries(),
  };
}
function wrapFetchResponse(res,url){
  const status=Number.isInteger(res?.status)?res.status:Number(res?.status)||0;
  const statusText=typeof res?.statusText==="string"?res.statusText:"";
  const bodyText=typeof res?.body==="string"?res.body:"";
  const rawHeaders=res?.headers;
  const headers=makeFetchHeaders(rawHeaders);
  return Object.freeze({
    ok:status>=200&&status<300,
    status,
    statusText,
    url,
    headers,
    body:bodyText,
    text:()=>Promise.resolve(bodyText),
    json:()=>Promise.resolve().then(()=>JSON.parse(bodyText)),
    clone:()=>wrapFetchResponse({status,statusText,headers:rawHeaders,body:bodyText},url),
  });
}
function fetchNoCors(input,options={}){
  if(!alive||failed||typeof input!=="string")return unavailable();
  let parsed;
  try{parsed=new URL(input)}catch{return Promise.reject(new Error("Invalid URL"))}
  if(!["http:","https:"].includes(parsed.protocol))return Promise.reject(new Error("Unsupported protocol"));
  const method=typeof options?.method==="string"?options.method.toUpperCase():"GET";
  const rawHeaders=options?.headers;
  const headers=rawHeaders && typeof rawHeaders==="object"?Object.fromEntries(
    (typeof rawHeaders.entries==="function"?[...rawHeaders.entries()]:Object.entries(rawHeaders))
      .filter(([k,v])=>typeof k==="string"&&typeof v==="string")
  ):undefined;
  const body=typeof options?.body==="string"?options.body:undefined;
  return request("fetch_no_cors",{url:parsed.href,method,headers,body},"service")
    .then(res=>wrapFetchResponse(res,parsed.href));
}
function serializeFilter(filter){
  if(filter instanceof RegExp||Object.prototype.toString.call(filter)==="[object RegExp]")return filter.source;
  if(typeof filter==="string")return filter;
  return undefined;
}
function openFilePicker(
  selectionType=0,
  startPath="",
  includeFiles=true,
  includeFolders=true,
  filter=undefined,
  validFileExtensions=undefined,
  defaultHidden=false,
  allowAllFiles=true,
  max=undefined
){
  if(!alive||failed)return unavailable();
  return request("open_file_picker",{
    selectionType:typeof selectionType==="number"&&Number.isFinite(selectionType)?selectionType:0,
    startPath:typeof startPath==="string"?startPath:"",
    includeFiles:!!includeFiles,
    includeFolders:!!includeFolders,
    fileRegex:serializeFilter(filter),
    validFileExtensions:Array.isArray(validFileExtensions)?validFileExtensions.filter(x=>typeof x==="string"):undefined,
    defaultHidden:!!defaultHidden,
    allowAllFiles:!!allowAllFiles,
    max:typeof max==="number"&&Number.isFinite(max)&&max>=0?Math.trunc(max):undefined,
  },"service");
}
function openFilePickerV2(
  selectionType=0,
  startPath="",
  includeFiles=true,
  includeFolders=true,
  filter=undefined,
  validFileExtensions=undefined,
  defaultHidden=false,
  allowAllFiles=true,
  max=undefined
){
  return openFilePicker(
    selectionType,
    startPath,
    includeFiles,
    includeFolders,
    filter,
    validFileExtensions,
    defaultHidden,
    allowAllFiles,
    max
  );
}
function getExternalResourceURL(input){
  return typeof input==="string"?input:"";
}
function createLegacyPluginAPI(pluginName){
  const callPluginMethod=(method,args={})=>call(method,args);
  const callServerMethod=(method,args={})=>call(method,args);
  return Object.freeze({
    pluginName,
    callPluginMethod,
    callServerMethod,
    openFilePicker,
    openFilePickerV2,
    fetchNoCors,
    getExternalResourceURL,
    routerHook,
    toaster,
    addEventListener:on,
    removeEventListener:off,
    executeInTab:unavailable,
    injectCssIntoTab:unavailable,
    removeCssFromTab:unavailable,
  });
}
function connect(version,name){
  if(!alive||![1,2].includes(version)||name!==context?.name)throw new Error("Decky module identity mismatch");
  return Object.freeze({_version:version,call,callable:method=>(...args)=>call(method,...args),
    useQuickAccessVisible:window.DFL.useQuickAccessVisible,addEventListener:on,removeEventListener:off,toaster,routerHook,
    openFilePicker,openFilePickerV2,fetchNoCors,getExternalResourceURL,
    executeInTab:unavailable,injectCssIntoTab:unavailable,removeCssFromTab:unavailable});
}
function installStorageSync(initial){
  const storage=window.localStorage;
  if(!storage)return null;
  const proto=Object.getPrototypeOf(storage);
  const origSet=proto.setItem, origRemove=proto.removeItem, origClear=proto.clear;
  if(initial && typeof initial==="object"){
    for(const [k,v] of Object.entries(initial)){
      if(typeof k==="string"&&typeof v==="string"&&k.length<=512&&v.length<=65536){
        try{origSet.call(storage,k,v)}catch{}
      }
    }
  }
  const sync=(op,key,val)=>{
    if(!alive||failed)return;
    send({type:"storage_sync",action:"storage_sync",op,key,val,value:val});
  };
  proto.setItem=function(key,val){
    const k=String(key), v=String(val);
    origSet.call(this,k,v);
    if(this===storage && k.length<=512 && v.length<=65536)sync("set",k,v);
  };
  proto.removeItem=function(key){
    const k=String(key);
    origRemove.call(this,k);
    if(this===storage && k.length<=512)sync("remove",k,null);
  };
  proto.clear=function(){
    origClear.call(this);
    if(this===storage)sync("clear",null,null);
  };
  return ()=>{
    if(proto.setItem!==origSet)proto.setItem=origSet;
    if(proto.removeItem!==origRemove)proto.removeItem=origRemove;
    if(proto.clear!==origClear)proto.clear=origClear;
  };
}
function bind(){
  window.__auroraDirty=changed;
  const localBridge=context.localBridge && typeof context.localBridge.url==="string"?{
    local:Object.freeze({url:context.localBridge.url,readOnly:context.localBridge.readOnly===true}),
    open:(id,url)=>send({type:"bridge_open",id,url}),
    send:(id,data)=>send({type:"bridge_send",id,data}),
    close:id=>send({type:"bridge_close",id}),
  }:null;
  transport=transportMod.installTransport(window,()=>send({type:"warning",code:"socket_unavailable"}),localBridge);
  const installLoopbackFetch=transportMod["installLoopbackFetch"];
  httpFetch=typeof installLoopbackFetch==="function"
    ?installLoopbackFetch(window,{
      request,
      warn:()=>send({type:"warning",code:"loopback_fetch_unavailable"}),
    })
    :null;
  const router={get currentPath(){return openRoute},Navigate:navigate,GoBack:back,CloseSideMenus:closeSoon,
    MainRunningApp:context.game??undefined,OpenQuickAccessMenu:()=>{},CloseQuickAccessMenu:()=>send({type:"close"})};
  const {ui:uiContext,services:serviceContext}=contextsFor(context);
  const DFL=components({router,toasts,changed,context:uiContext});
  const backend=(route,...args)=>{
    if((route==="loader/call_plugin_method"||route==="loader/call_legacy_plugin_method")&&typeof args[0]==="string"&&args[0]){
      if(args[0]===context.name)return call(...args.slice(1));
      return request("call_plugin_method",{
        plugin:args[0],method:args[1],args:args.slice(2),legacy:route==="loader/call_legacy_plugin_method"
      },"service");
    }
    if(typeof route==="string"&&ALLOWED_BACKEND_ROUTES.has(route)){
      return request("decky_backend_call",{route,args},"service");
    }
    return unavailable();
  };
  const legacyRoots=new WeakMap();
  const compatReactDOM={
    ...ReactDOM,createRoot,
    render(element,container,callback){
      if(!container)return null;
      let r=legacyRoots.get(container);
      if(!r){r=createRoot(container);legacyRoots.set(container,r)}
      r.render(element);
      if(typeof callback==="function")queueMicrotask(callback);
      return null;
    },
    unmountComponentAtNode(container){
      const r=legacyRoots.get(container);
      if(!r)return false;
      legacyRoots.delete(container);
      r.unmount();
      return true;
    },
  };
  const plugins=Array.isArray(context.plugins)?Object.freeze([...context.plugins]):Object.freeze([]);
  const deckyState=Object.freeze({
    plugins,
    activePlugin:context.name,
    setActivePlugin:()=>{},
  });
  const SP_JSX_DEV=Object.freeze({...jsx,jsxDEV:jsx.jsx});
  Object.assign(window,{SP_REACT:React,SP_JSX:jsx,SP_JSX_DEV,SP_REACTDOM:compatReactDOM,DFL,
    React,ReactDOM:compatReactDOM,Router:router,DeckyBackend:{call:backend,callable:route=>(...args)=>backend(route,...args)},
    DeckyPluginLoader:{
      routerHook,toaster,plugins,deckyState,
      hasPlugin:name=>plugins.some(p=>p===name||p?.name===name),
      callServerMethod:(method,args={})=>call(method,args),
      callPluginMethod:(method,args={})=>call(method,args),
    },
    createLegacyPluginAPI,
    LocalizationManager:{m_strLanguage:context.language,GetLanguage:()=>context.language},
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
  const globals=[...globalComponents.entries()].map(([name,Comp])=>
    React.createElement(Boundary,{key:"global:"+name},typeof Comp==="function"?React.createElement(Comp):Comp)
  );
  const titleNode=plugin.titleView??plugin.title;
  ReactDOM.flushSync(()=>root.render(<>
    <Boundary key={openRoute==null?"quick":String(openVersion)}>
      <div className="plugin-content">
        {openRoute==null && hasRenderableNode(titleNode) && <div className="plugin-title-view">{titleNode}</div>}
        {view}
        <ToastHost/>
      </div>
    </Boundary>
    {globals}
  </>));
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
  const {source,storage,...config}=data;
  context=Object.freeze(config);
  unhookStorage=installStorageSync(storage);
  bind();
  const css=document.createElement("style");css.textContent=style;document.head.appendChild(css);
  if(typeof config.themeCss==="string")applyThemeCss(config.themeCss);
  root=createRoot(document.getElementById("root"));
  url=URL.createObjectURL(new Blob([source],{type:"text/javascript"}));
  const entry=(await import(url)).default;
  if(!alive)return;
  if(typeof entry!=="function")throw new Error("No Decky default export");
  const instance=await entry(createLegacyPluginAPI(context.name));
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
  clearTimeout(toastTimer);toastTimer=null;activeToast=null;toastListeners.clear();
  observer?.disconnect();
  for(const evt of ["scroll","input","change","focusin","focusout"])document.removeEventListener(evt,changed,true);
  const revoked=cancelWebKeyboard()??null;
  httpFetch?.dispose?.();httpFetch=null;
  transport?.dispose();transport=null;
  themeStyleEl?.parentNode?.removeChild?.(themeStyleEl);themeStyleEl=null;
  cleanup(()=>setView(false));
  cleanup(()=>root?.unmount());
  const dismounted=dismount(plugin);
  cleanup(()=>services?.dispose());
  try{unhookStorage?.()}catch{}
  unhookStorage=null;
  listeners.clear();routes.clear();routePatches.clear();globalComponents.clear();routeHistory.length=0;prepareRouteFocus();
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
    if("themeCss" in data)applyThemeCss(data.themeCss);
    services?.update(data);
  },
  pointer(data){if(alive&&!failed&&ready)pointer(data)},
  bridge(data){
    if(!alive||failed||!data||typeof data!=="object")return;
    if(data.kind==="http_chunk"||data.kind==="http_close"){
      httpFetch?.handleBridge?.(data);
      return;
    }
    transport?.receive(data);
  },
  key(k){if(!alive||failed||!ready)return;if(k==="back")back();else move(k);changed()},
  visible(visible){if(!alive||failed)return;if(!visible)cancelWebKeyboard();setView(visible)},
  input(data){if(alive&&!failed&&ready)finishWebKeyboard(data,change)}
});
window.addEventListener("error",e=>fault(e.error??e.message,"warning"));
window.addEventListener("unhandledrejection",e=>fault(e.reason,"warning"));
send({type:"ready"});
