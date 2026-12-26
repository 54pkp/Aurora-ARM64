// Ordinary Decky plugin modules enter through import(). Do not rewrite their
// code or give JavaScript the Loader's token, socket, or any host paths.
import * as React from "react";
import * as jsx from "react/jsx-runtime";
import * as ReactDOM from "react-dom";
import {createRoot} from "react-dom/client";
import {components, move, setView, change, focusFirst, pointer, back as closePopup, RouteParamsContext} from "./ui.jsx";
import {captureRouteFocus,prepareRouteFocus,recoverRouteFocus,setQaFocusReporter,reportQaFocus} from "./ui/focus.js";
import {text,updateLocale,visible as viewVisible} from "./ui/runtime.js";
import {finishWebKeyboard,cancelWebKeyboard} from "./keyboard.js";
import * as transportMod from "./transport.js";
import {requests} from "./requests.js";
import {armadaPanelTrace,reportArmadaDeviceResult} from "./armada-panel-trace.js";
import {emulationShortcutFence} from "./emulation-shortcut-fence.js";
import {storeShortcutFence} from "./store-shortcut-fence.js";
import {contextsFor} from "./contexts.js";
import style from "./style.css";
import {installServices} from "./services.js";
let services,transport=null,httpFetch=null,observer,closing=0,themeStyleEl=null;

// The bridge prints a per-run token into the host-generated document. Only
// that top-level document can present it; the native side drops any message
// that lacks it. The harness (no token) keeps the plain wire format.
const hostToken=globalThis.__AURORA_HOST_TOKEN;
const post=message=>window.webkit.messageHandlers.aurora.postMessage(JSON.stringify(hostToken?{...message,__aurora_host:hostToken}:message));
let pendingLegacy=false;
const send=message=>{if(alive)post(message)};
const sendRpc=message=>{
  if(!alive)return;
  if(pendingLegacy && message?.type==="call"){
    pendingLegacy=false;
    post({...message,legacy:true});
    return;
  }
  post(message);
};
const rpc=requests(sendRpc), {request,reply}=rpc;
const listeners=new Map(), routes=new Map(), routePatches=new Map(), globalComponents=new Map();
let plugin=null,root=null,url=null,context=null,openRoute=null,alive=true,started=false;
let qaFocusEnabled=false,qaPanelProbe=null,emuShortcuts=null,storeShortcuts=null;
let dirty=false,ready=false,failed=false,released=false,acknowledged=false,unhookStorage=null;
const changed=()=>{
  if(dirty||!alive||!ready)return;
  dirty=true;
  // A virtual display does not continuously acknowledge animation frames.
  // Queue once per mutation batch. GTK coalesces changed pages before painting.
  queueMicrotask(()=>{
    dirty=false;
    if(alive&&ready){
      if(viewVisible)qaPanelProbe?.observeDom(document.getElementById("root")?.querySelector(".plugin-content-body"),node=>window.getComputedStyle(node));
      send({type:"dirty"});
    }
  });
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
const call=(method,...args)=>{
  const fence=storeShortcuts??emuShortcuts;
  return fence?fence.call(method,args,()=>request(method,args)):request(method,args);
};
function callLegacy(method,kwargs={}){
  const args=kwargs && typeof kwargs==="object" && !Array.isArray(kwargs)?kwargs:{};
  const dispatch=()=>{
    pendingLegacy=true;
    try{return request(method,args)}finally{pendingLegacy=false}
  };
  return storeShortcuts?storeShortcuts.legacy(method,dispatch):dispatch();
}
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
const MAX_INJECTED_CSS_COUNT=32;
const ALLOWED_CSS_TABS=new Set(["QuickAccess","SP"]);
const injectedCss=new Map();
let injectedCssSeq=0;
function injectCssIntoTab(tab,css){
  if(!alive||failed||typeof tab!=="string"||!ALLOWED_CSS_TABS.has(tab)||typeof css!=="string")return unavailable();
  if(injectedCss.size>=MAX_INJECTED_CSS_COUNT)return Promise.reject(new Error("Too many injected stylesheets"));
  const id="decky-css-"+(++injectedCssSeq);
  const el=document.createElement("style");
  el.setAttribute("data-decky-css-id",id);
  el.setAttribute("data-decky-css-tab",tab);
  el.textContent=css.slice(0,MAX_THEME_CSS_LEN);
  document.head.appendChild(el);
  injectedCss.set(id,{tab,el});
  changed();
  return Promise.resolve(id);
}
function removeCssFromTab(tab,id){
  if(!alive||failed||typeof tab!=="string"||!ALLOWED_CSS_TABS.has(tab))return unavailable();
  if(typeof id!=="string"||!id)return Promise.resolve(false);
  const entry=injectedCss.get(id);
  if(!entry||entry.tab!==tab)return Promise.resolve(false);
  injectedCss.delete(id);
  entry.el?.parentNode?.removeChild?.(entry.el);
  changed();
  return Promise.resolve(true);
}
const ALLOWED_BACKEND_ROUTES=new Set([
  "loader/get_plugins",
  "utilities/get_user_info",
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
const MAX_TOAST_QUEUE=16;
let activeToast=null,toastSeq=0,toastTimer=null;
const toastQueue=[];
const toastListeners=new Set();
function notifyToast(){
  for(const cb of [...toastListeners]){
    try{cb()}catch{}
  }
  changed();
}
function showNextToast(){
  clearTimeout(toastTimer);
  toastTimer=null;
  if(!alive||!toastQueue.length){
    if(activeToast){
      activeToast=null;
      notifyToast();
    }
    return;
  }
  const next=toastQueue.shift();
  activeToast=next;
  notifyToast();
  toastTimer=setTimeout(()=>clearToast(next.id),next.ms);
}
function clearToast(id){
  if(id!=null && activeToast?.id!==id){
    const idx=toastQueue.findIndex(t=>t.id===id);
    if(idx!==-1)toastQueue.splice(idx,1);
    return;
  }
  clearTimeout(toastTimer);
  toastTimer=null;
  if(toastQueue.length && alive){
    showNextToast();
    return;
  }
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
  const {title,body,icon,logo,duration,onClick,critical,className}=opts;
  if(!hasRenderableNode(title)&&!hasRenderableNode(body)&&!hasRenderableNode(icon)&&!hasRenderableNode(logo))return;
  const id=++toastSeq;
  const ms=clampToastDuration(duration);
  const legacyEl=document.getElementById("toast");
  if(legacyEl){legacyEl.hidden=true;legacyEl.textContent=""}
  const item={
    id,
    title,
    body,
    icon,
    logo,
    ms,
    critical:Boolean(critical),
    className:typeof className==="string"&&className.trim()?className.trim():"",
    onClick:typeof onClick==="function"?onClick:null,
  };
  if(!activeToast){
    activeToast=item;
    notifyToast();
    toastTimer=setTimeout(()=>clearToast(id),ms);
  }else{
    if(toastQueue.length>=MAX_TOAST_QUEUE){
      const dropIdx=toastQueue.findIndex(t=>!t.critical);
      toastQueue.splice(dropIdx!==-1?dropIdx:0,1);
    }
    toastQueue.push(item);
  }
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
  const borderColor=current.critical?"#e05252":"var(--dfl-accent, #1a9fff)";
  const baseStyle={
    position:"fixed",
    zIndex:2000,
    left:16,
    right:16,
    bottom:20,
    padding:"12px 18px",
    background:current.critical?"#4a1f24":"#243d50",
    color:"var(--decky-text, #f3f8fc)",
    boxShadow:"0 4px 20px #0009",
    borderInlineStart:`4px solid ${borderColor}`,
    borderRadius:4,
    display:"flex",
    alignItems:"center",
    gap:12,
    textAlign:"start",
    pointerEvents:interactive?"auto":"none",
    ...(interactive?{width:"calc(100% - 32px)",border:"none",borderInlineStart:`4px solid ${borderColor}`,font:"inherit",cursor:"pointer"}:{}),
  };
  const showTitle=hasRenderableNode(current.title);
  const showBody=hasRenderableNode(current.body);
  const toastClass=[
    "aurora-toast",
    interactive&&"aurora-toast-interactive",
    current.critical&&"aurora-toast-critical",
    current.className,
  ].filter(Boolean).join(" ");
  const role=current.critical?"alert":"status";
  const content=<>
    {hasRenderableNode(current.logo)&&<span className="aurora-toast-logo">{current.logo}</span>}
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
      tabIndex={0}
      className={toastClass}
      role={role}
      data-critical={current.critical?"true":undefined}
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
  return <div className={toastClass} role={role} data-critical={current.critical?"true":undefined} style={baseStyle}>{content}</div>;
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
    if(root && plugin)render();
    return patch;
  },
  removePatch(path,patch){
    if(!alive||failed||typeof path!=="string")return;
    const group=routePatches.get(path);
    if(!group)return;
    let changedAny=false;
    if(patch)changedAny=group.delete(patch);
    else if(group.size){group.clear();changedAny=true}
    if(group.size===0)routePatches.delete(path);
    if(changedAny && root && plugin)render();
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
function splitRoutePath(path){
  const clean=path.length>1 && path.endsWith("/")?path.slice(0,-1):path;
  return clean.split("/");
}
function matchParamPattern(pattern,path){
  if(typeof pattern!=="string"||typeof path!=="string"||!pattern.includes(":"))return null;
  const patSegs=splitRoutePath(pattern);
  const pathSegs=splitRoutePath(path);
  if(pathSegs.length!==patSegs.length)return null;
  const params={};
  let staticCount=0;
  for(let i=0;i<patSegs.length;i++){
    const seg=patSegs[i];
    if(seg.startsWith(":")&&seg.length>1){
      if(!pathSegs[i])return null;
      let val=pathSegs[i];
      try{val=decodeURIComponent(val)}catch{}
      params[seg.slice(1)]=val;
    }else if(seg===pathSegs[i]){
      staticCount++;
    }else{
      return null;
    }
  }
  return {params,staticCount};
}
function matchRouteEntry(path){
  if(typeof path!=="string")return null;
  if(routes.has(path))return {pattern:path,entry:routes.get(path),params:{}};
  let bestParam=null;
  for(const [pattern,entry] of routes){
    const matched=matchParamPattern(pattern,path);
    if(!matched)continue;
    if(!bestParam || matched.staticCount>bestParam.staticCount || (matched.staticCount===bestParam.staticCount && pattern.length>bestParam.pattern.length)){
      bestParam={pattern,entry,params:matched.params,staticCount:matched.staticCount};
    }
  }
  if(bestParam)return {pattern:bestParam.pattern,entry:bestParam.entry,params:bestParam.params};
  const prefix=[...routes.keys()]
    .filter(k=>!k.includes(":")&&(path===k||path.startsWith(k+"/")))
    .sort((a,b)=>b.length-a.length)[0];
  if(prefix)return {pattern:prefix,entry:routes.get(prefix),params:{}};
  return null;
}
function matchRoute(path){
  return matchRouteEntry(path)?.pattern;
}
function matchesPatchPath(pattern,effectivePath){
  if(pattern==="*"||pattern===effectivePath)return true;
  if(pattern.includes(":"))return matchParamPattern(pattern,effectivePath)!==null;
  return pattern.length>1 && effectivePath.startsWith(pattern+"/");
}
function applyRoutePatches(activePath,view){
  if(!routePatches.size)return view;
  const effectivePath=activePath??"/";
  let props={path:effectivePath,children:view};
  for(const [pattern,group] of routePatches){
    if(!matchesPatchPath(pattern,effectivePath))continue;
    for(const patchFn of [...group]){
      try{
        const next=patchFn(props);
        if(React.isValidElement(next))props={...props,children:next};
        else if(next && typeof next==="object" && "children" in next)props=next;
      }catch(e){fault(e,"warning")}
    }
  }
  return props.children;
}
function closeSoon(){
  const tag=++closing;
  queueMicrotask(()=>{if(alive && tag===closing)send({type:"close"})});
}
function showRoute(path,focus){
  cancelWebKeyboard();
  prepareRouteFocus(focus);
  if(openRoute!==path)qaPanelProbe?.invalidate();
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
const BASE64_TABLE="ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
function decodeBase64ToBytes(raw){
  const clean=String(raw).replace(/[\s=]+/g,"");
  const out=new Uint8Array(Math.floor((clean.length*3)/4));
  let pos=0,buf=0,bits=0;
  for(let i=0;i<clean.length;i++){
    const idx=BASE64_TABLE.indexOf(clean[i]);
    if(idx===-1)continue;
    buf=(buf<<6)|idx;
    bits+=6;
    if(bits>=8){
      bits-=8;
      out[pos++]=(buf>>bits)&0xff;
    }
  }
  return out.subarray(0,pos);
}
function encodeUtf8Bytes(text){
  if(typeof TextEncoder==="function")return new TextEncoder().encode(text);
  const bin=unescape(encodeURIComponent(text));
  const out=new Uint8Array(bin.length);
  for(let i=0;i<bin.length;i++)out[i]=bin.charCodeAt(i)&0xff;
  return out;
}
function decodeUtf8Bytes(bytes){
  if(typeof TextDecoder==="function")return new TextDecoder().decode(bytes);
  let bin="";
  for(let i=0;i<bytes.length;i++)bin+=String.fromCharCode(bytes[i]);
  try{return decodeURIComponent(escape(bin))}catch{return bin}
}
function wrapFetchResponse(res,url){
  const status=Number.isInteger(res?.status)?res.status:Number(res?.status)||0;
  const statusText=typeof res?.statusText==="string"?res.statusText:"";
  const rawBody=typeof res?.body==="string"?res.body:"";
  const isBase64=res?.bodyBase64===true;
  const rawHeaders=res?.headers;
  const headers=makeFetchHeaders(rawHeaders);
  const toBytes=()=>isBase64?decodeBase64ToBytes(rawBody):encodeUtf8Bytes(rawBody);
  const toText=()=>isBase64?decodeUtf8Bytes(toBytes()):rawBody;
  return Object.freeze({
    ok:status>=200&&status<300,
    status,
    statusText,
    url,
    headers,
    body:rawBody,
    bodyBase64:isBase64,
    text:()=>Promise.resolve().then(toText),
    json:()=>Promise.resolve().then(()=>JSON.parse(toText())),
    arrayBuffer:()=>Promise.resolve().then(()=>{
      const b=toBytes();
      return b.buffer.slice(b.byteOffset,b.byteOffset+b.byteLength);
    }),
    blob:()=>Promise.resolve().then(()=>{
      const b=toBytes();
      const type=headers.get("content-type")??"";
      return new Blob([b],type?{type}:undefined);
    }),
    clone:()=>wrapFetchResponse({status,statusText,headers:rawHeaders,body:rawBody,bodyBase64:isBase64},url),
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
  if(selectionType&&typeof selectionType==="object"){
    const o=selectionType;
    selectionType=o.selectionType??(o.bSelectFolder?1:0);
    startPath=o.startPath??o.strInitialFile??"";
    includeFiles=o.includeFiles??(selectionType!==1);
    includeFolders=o.includeFolders??true;
    filter=o.filter??o.fileRegex;
    validFileExtensions=o.validFileExtensions;
    defaultHidden=o.defaultHidden??false;
    allowAllFiles=o.allowAllFiles??true;
    max=o.max??o.maxDepth;
  }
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
  const callPluginMethod=(method,args={})=>callLegacy(method,args);
  const callServerMethod=(method,args={})=>callLegacy(method,args);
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
    injectCssIntoTab,
    removeCssFromTab,
  });
}
function connect(version,name){
  if(!alive||![1,2].includes(version))throw new Error("Decky module identity mismatch");
  if(name===context?.name){
    return Object.freeze({_version:version,call,callable:method=>(...args)=>call(method,...args),
      useQuickAccessVisible:window.DFL.useQuickAccessVisible,addEventListener:on,removeEventListener:off,toaster,routerHook,
      openFilePicker,openFilePickerV2,fetchNoCors,getExternalResourceURL,
      executeInTab:unavailable,injectCssIntoTab,removeCssFromTab});
  }
  // Steam-parity default mode (strictConsent === false) lets plugins such as
  // LSFG-VK connect to installed peer plugins (e.g. Armada Control) via the
  // host's call_plugin_method bridge. Strict / unbridged / legacy contexts
  // keep rejecting foreign identities fail-closed.
  if(context?.strictConsent!==false||typeof name!=="string"||!name||name.length>128||/[\u0000-\u001f\u007f]/.test(name))
    throw new Error("Decky module identity mismatch");
  const knownPlugins=Array.isArray(context?.plugins)&&context.plugins.length>0?context.plugins:null;
  if(knownPlugins&&!knownPlugins.some(entry=>(typeof entry==="string"?entry:entry?.name)===name))
    throw new Error("Decky module identity mismatch");
  const callPeer=(method,...args)=>{
    if(typeof method!=="string"||!method||method.length>128||/[\u0000-\u001f\u007f]/.test(method))
      return Promise.reject(new Error("Invalid Decky method"));
    return request("call_plugin_method",{plugin:name,method,args,legacy:false},"service");
  };
  return Object.freeze({
    _version:version,
    call:callPeer,
    callable:method=>(...args)=>callPeer(method,...args),
  });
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
  const hasLocalUrl=typeof context.localBridge?.url==="string";
  const allowLoopbackProxy=context.localBridge?.allowLoopbackProxy===true;
  const localBridge=(hasLocalUrl||allowLoopbackProxy)?{
    local:Object.freeze({
      url:hasLocalUrl?context.localBridge.url:null,
      readOnly:context.localBridge.readOnly===true,
      allowLoopbackProxy,
    }),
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
      const isLegacy=route==="loader/call_legacy_plugin_method";
      if(args[0]===context.name)return isLegacy?callLegacy(args[1],args[2]):call(...args.slice(1));
      return request("call_plugin_method",{
        plugin:args[0],method:args[1],args:args.slice(2),legacy:isLegacy
      },"service");
    }
    if(route==="utilities/install_plugin"&&context?.strictConsent===false&&args.length===5){
      const [downloadUrl,artifact,version,hash,installType]=args;
      if(typeof downloadUrl==="string"&&typeof artifact==="string"&&typeof version==="string"
        &&(hash==null||typeof hash==="string")&&Number.isInteger(installType)){
        return request("begin_plugin_install",{
          downloadUrl,artifact,version,hash:typeof hash==="string"?hash:"",installType
        },"service");
      }
      return unavailable();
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
  // Preserve the untouched JSX runtime unless the native host opted in.
  const pluginJsx=qaPanelProbe?qaPanelProbe.wrap(jsx):jsx;
  const SP_JSX_DEV=Object.freeze({...pluginJsx,jsxDEV:pluginJsx.jsx});
  Object.assign(window,{SP_REACT:React,SP_JSX:pluginJsx,SP_JSX_DEV,SP_REACTDOM:compatReactDOM,DFL,
    React,ReactDOM:compatReactDOM,Router:router,DeckyBackend:{call:backend,callable:route=>(...args)=>backend(route,...args)},
    DeckyPluginLoader:{
      routerHook,toaster,plugins,deckyState,
      hasPlugin:name=>plugins.some(p=>p===name||p?.name===name),
      callServerMethod:(method,args={})=>callLegacy(method,args),
      callPluginMethod:(method,args={})=>callLegacy(method,args),
    },
    createLegacyPluginAPI,
    LocalizationManager:{m_strLanguage:context.language,GetLanguage:()=>context.language},
    __DECKY_SECRET_INTERNALS_DO_NOT_USE_OR_YOU_WILL_BE_FIRED_deckyLoaderAPIInit:{connect}});
  services=installServices({context:serviceContext,router,send,on,off,toasts,changed,emuShortcuts:storeShortcuts??emuShortcuts,
    request:(method,args)=>request(method,args,"service")});
}
class Boundary extends React.Component{
  state={error:false};
  static getDerivedStateFromError(){return {error:true}}
  componentDidCatch(e){fault(e)}
  render(){return this.state.error?<div role="alert">{text("Unable to display the plugin")}</div>:this.props.children}
}
const PLAIN_TITLE_TAGS=new Set(["div","span","p","h1","h2","h3","h4","h5","h6","header","label","strong","b"]);
const PLAIN_TITLE_ROLES=new Set(["","heading","presentation","none"]);
function normalizeTitleText(value){
  return typeof value==="string"?value.trim().replace(/\s+/g," ").toLowerCase():"";
}
function isPlainTextChildren(node){
  if(node==null||typeof node==="boolean")return true;
  if(typeof node==="string"||typeof node==="number"||typeof node==="bigint")return true;
  return Array.isArray(node)&&node.every(isPlainTextChildren);
}
function extractPlainTitleText(node,depth=0){
  if(depth>6)return null;
  if(node==null||typeof node==="boolean")return "";
  if(typeof node==="string")return node;
  if(typeof node==="number"||typeof node==="bigint")return String(node);
  if(Array.isArray(node)){
    let out="",elCount=0,hasText=false;
    for(const item of node){
      if(React.isValidElement(item)){
        elCount++;
        if(elCount>1||hasText)return null;
      }else if(typeof item==="string"||typeof item==="number"||typeof item==="bigint"){
        if(String(item).trim()){
          if(elCount>0)return null;
          hasText=true;
        }
      }
      const part=extractPlainTitleText(item,depth+1);
      if(part===null)return null;
      out+=part;
    }
    return out;
  }
  if(!React.isValidElement(node))return null;
  if(node.type===React.Fragment)return extractPlainTitleText(node.props?.children,depth+1);
  if(typeof node.type!=="string"||!PLAIN_TITLE_TAGS.has(node.type.toLowerCase()))return null;
  const props=node.props;
  if(node.ref!=null)return null;
  if(props&&typeof props==="object"){
    if(props.ref!=null||props.dangerouslySetInnerHTML!=null)return null;
    if(props.contentEditable!=null&&props.contentEditable!==false&&props.contentEditable!=="false")return null;
    if(props.tabIndex!=null&&props.tabIndex!==""&&Number(props.tabIndex)>=0)return null;
    if(typeof props.role==="string"&&!PLAIN_TITLE_ROLES.has(props.role.trim().toLowerCase()))return null;
    for(const key of Object.keys(props)){
      if(key==="children"||props[key]==null)continue;
      if(key.length>2&&key.startsWith("on")&&key[2]>="A"&&key[2]<="Z")return null;
      if(depth>0)return null;
    }
  }
  const inner=extractPlainTitleText(props?.children,depth+1);
  if(inner===null||!inner.trim())return null;
  return inner;
}
function isBareStaticTitleWrapper(node){
  if(!React.isValidElement(node)||node.type!=="div"||node.ref!=null)return false;
  const props=node.props??{};
  if(props.ref!=null)return false;
  const keys=Object.keys(props).filter(k=>k!=="children"&&props[k]!==undefined);
  return keys.length===1
    &&keys[0]==="className"
    &&typeof props.className==="string"
    &&props.className.trim()==="dfl-header"
    &&isPlainTextChildren(props.children);
}
function shouldRenderPluginTitleView(titleNode,pluginObj,hostContext){
  if(!hasRenderableNode(titleNode))return false;
  const plain=extractPlainTitleText(titleNode);
  if(plain===null)return true;
  const normalized=normalizeTitleText(plain);
  if(!normalized)return false;
  const candidates=[hostContext?.name,pluginObj?.name];
  if(pluginObj?.titleView!=null&&titleNode===pluginObj.titleView){
    const fallback=extractPlainTitleText(pluginObj.title);
    if(fallback!==null)candidates.push(fallback);
  }
  if(candidates.some(c=>{const n=normalizeTitleText(c);return n!==""&&n===normalized}))return false;
  return !isBareStaticTitleWrapper(titleNode);
}
function render(){
  const version=++renderVersion;
  const matched=matchRouteEntry(openRoute);
  const sub=matched?.entry;
  const routeParams=Object.freeze(matched?.params??{});
  openVersion=sub?.version;
  const baseView=sub?React.createElement(sub.component,sub.props??{}):plugin.content;
  const view=applyRoutePatches(openRoute,baseView);
  const globals=[...globalComponents.entries()].map(([name,Comp])=>
    React.createElement(Boundary,{key:"global:"+name},typeof Comp==="function"?React.createElement(Comp):Comp)
  );
  const titleNode=plugin.titleView??plugin.title;
  const showTitleView=openRoute==null&&shouldRenderPluginTitleView(titleNode,plugin,context);
  ReactDOM.flushSync(()=>root.render(<>
    <RouteParamsContext.Provider value={routeParams}>
      <Boundary key={openRoute==null?"quick":String(openVersion)}>
        <div className="plugin-content">
          <div className="plugin-content-body">
            {showTitleView && <div className="plugin-title-view">{titleNode}</div>}
            {view}
          </div>
          <ToastHost/>
        </div>
      </Boundary>
    </RouteParamsContext.Provider>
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
  const {source,storage,qaArmadaDeviceTrace,qaArmadaPanelUiTrace,armadaPanelSupportGuard,armadaEmulationShortcutGuard,armadaStoreShortcutGuard,...config}=data;
  context=Object.freeze(config);
  if(config.name==="Armada Store"){
    // Name selects a restrictive adapter only. It can never grant the guard.
    storeShortcuts=storeShortcutFence(!!hostToken&&armadaStoreShortcutGuard===true&&armadaEmulationShortcutGuard!==true);
    storeShortcuts.setVisible(config.visible!==false);
  }
  if(!storeShortcuts&&hostToken && armadaEmulationShortcutGuard===true){
    emuShortcuts=emulationShortcutFence();
    emuShortcuts.setVisible(config.visible!==false);
  }
  if(hostToken && armadaPanelSupportGuard===true){
    rpc.requireTypedArmadaPanelSupport();
    rpc.setPanelVisible(config.visible!==false);
  }
  if(hostToken && qaArmadaDeviceTrace===true){
    if(qaArmadaPanelUiTrace===true&&armadaPanelSupportGuard===true)qaPanelProbe=armadaPanelTrace((id,kind)=>{
      send({type:"warning",code:"qa_armada_panel_ui",id,class:kind});
    });
    rpc.setDeviceConfigObserver((id,kind)=>reportArmadaDeviceResult(send,qaPanelProbe,id,kind),
      (id,exact,tracked)=>qaPanelProbe?.begin(id,exact,tracked));
  }
  qaFocusEnabled=config.qaFocusExport===true;
  if (qaFocusEnabled) setQaFocusReporter(({activeText,activeTab})=>{
    if (alive && !failed) send({type:"warning",code:"qa_focus",activeText,activeTab});
  });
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
  if (qaFocusEnabled) reportQaFocus();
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
  if (qaFocusEnabled) {qaFocusEnabled=false;setQaFocusReporter(null);}
  qaPanelProbe?.dispose();qaPanelProbe=null;
  emuShortcuts?.dispose();
  storeShortcuts?.dispose();
  clearTimeout(toastTimer);toastTimer=null;activeToast=null;toastQueue.length=0;toastListeners.clear();
  for(const entry of injectedCss.values())entry.el?.parentNode?.removeChild?.(entry.el);
  injectedCss.clear();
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
  visible(visible){
    if(!alive||failed)return;
    rpc.setPanelVisible(visible);
    emuShortcuts?.setVisible(visible);
    storeShortcuts?.setVisible(visible);
    if(!visible){cancelWebKeyboard();qaPanelProbe?.invalidate()}
    setView(visible)
  },
  input(data){if(alive&&!failed&&ready)finishWebKeyboard(data,change)}
});
window.addEventListener("error",e=>fault(e.error??e.message,"warning"));
window.addEventListener("unhandledrejection",e=>fault(e.reason,"warning"));
send({type:"ready"});
