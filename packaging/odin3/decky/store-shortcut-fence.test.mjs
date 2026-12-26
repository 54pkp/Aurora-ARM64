import {test} from "node:test";
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {createHash} from "node:crypto";
import {Script} from "node:vm";
import {setImmediate as flush} from "node:timers/promises";
import {createApps} from "./services/apps.js";
import {createBridge} from "./services/bridge.js";
import {storeShortcutFence} from "./store-shortcut-fence.js";
import {installServices} from "./services.js";

const app = "android-local:0123456789abcdef01234567", other = "android:com.example.fixture";
const one = 0x80005678, two = 0x80005679;
const row = (id, plugin = "Armada Store") => ({
  appid: id, name: "Synthetic", exe: "/tmp/fixture", start_dir: "/tmp",
  launch_options: "", icon: "", plugin,
});
function deferred() {
  let resolve, reject;
  const promise = new Promise((yes, no) => {resolve = yes; reject = no});
  return {promise, resolve, reject};
}
function status(shortcuts = {[app]: one, [other]: two}, pending = []) {
  return {shortcuts, pending, installed: {[app]: {installed: true}, [other]: {installed: true}}};
}
function setup(approved = true, now) {
  const fence = storeShortcutFence(approved, now), calls = [];
  const native = deferred(), after = deferred();
  let lists = 0, clearResult = null;
  const bridge = createBridge({request(method,args) {
    calls.push([method,args]);
    if (method === "list_plugin_shortcuts") return ++lists === 1 ? [row(one), row(two)] : after.promise;
    if (method === "remove_shortcut") return native.promise;
    throw Error("unexpected native service");
  }});
  const apps = createApps(bridge, fence);
  apps.update({apps:[{appid:one,display_name:"Fixture",app_type:0x40000000},
    {appid:two,display_name:"Other fixture",app_type:0x40000000}]});
  const call = (method,...args) => fence.call(method,args,() => {
    calls.push([method,args]); return method === "clear_shortcut" ? clearResult : null;
  });
  const observe = (value = status()) => fence.call("get_status",[],()=>Promise.resolve(value));
  const clear = (id = app, keep = false, expected = null) => call("clear_shortcut",id,keep,expected);
  const remove = () => apps.Apps.RemoveShortcut(one);
  const uninstall = (id = app) => call("uninstall_app",id);
  return {fence,calls,native,after,bridge,apps,observe,call,clear,remove,uninstall,
    setResult: value => { clearResult = value; }};
}
const ledger = c => c.calls.filter(([m])=>m==="clear_shortcut"||m==="uninstall_app");

test("Store registers first, waits for exact native ack and owner readback, then clears once", async () => {
  const c=setup(); await c.observe();
  const removal=c.remove(), clearing=c.clear();
  await flush();
  assert.deepEqual(c.calls,[["list_plugin_shortcuts",{}],["remove_shortcut",{appid:one}]]);
  assert.deepEqual(ledger(c),[]);
  c.native.resolve(true); await flush();
  assert.deepEqual(c.calls.at(-1),["list_plugin_shortcuts",{}]);
  assert.deepEqual(ledger(c),[]);
  c.after.resolve([row(two)]);
  assert.equal(await removal,true); assert.equal(await clearing,null);
  assert.deepEqual(ledger(c),[["clear_shortcut",[app,false,null]]]);
  await assert.rejects(c.clear());
  assert.equal(ledger(c).length,1);
});

test("ordinary verified clear permits one subsequent exact Stock uninstall",async()=>{
  const c=setup();await c.observe();
  const removal=c.remove(), clearing=c.clear(); c.native.resolve({ok:true,appid:one});
  c.after.resolve([row(two)]);
  await Promise.all([removal,clearing]); await c.uninstall();
  assert.deepEqual(ledger(c),[["clear_shortcut",[app,false,null]],["uninstall_app",[app]]]);
  assert.throws(()=>c.uninstall());
});

test("replacement keeps original exact expected args and cannot enter uninstall fallback",async()=>{
  const c=setup();await c.observe(status(undefined,[app]));
  const removal=c.remove(), clearing=c.clear(app,true,one);
  c.native.resolve(true);c.after.resolve([row(two)]);
  await Promise.all([removal,clearing]);
  assert.deepEqual(ledger(c),[["clear_shortcut",[app,true,one]]]);
  assert.throws(()=>c.uninstall());
});

for (const ack of [false,{ok:true},{ok:true,appid:two},{ok:true,appid:String(one)},null]) {
  test("malformed native receipt preserves Store ledger: "+JSON.stringify(ack),async()=>{
    const c=setup();await c.observe();
    const removal=c.remove(), clearing=c.clear();
    c.native.resolve(ack);
    await assert.rejects(removal);await assert.rejects(clearing);
    assert.throws(()=>c.uninstall());
    assert.deepEqual(ledger(c),[]);
  });
}
for (const rows of [[row(one),row(two)],[],[row(two,"Another plugin")],[{appid:two}],[row(two),row(two)]]) {
  test("unknown/changed native post-list preserves Store ledger: "+JSON.stringify(rows),async()=>{
    const c=setup();await c.observe();
    const removal=c.remove(), clearing=c.clear();
    c.native.resolve(true);c.after.resolve(rows);
    await assert.rejects(removal);await assert.rejects(clearing);
    assert.throws(()=>c.uninstall());assert.deepEqual(ledger(c),[]);
  });
}
test("status reassignment, hidden view, dispose and bridge revocation invalidate pending receipt",async()=>{
  for(const invalidation of ["reassign","hidden","dispose","restrict"]){
    const c=setup();await c.observe();
    const removal=c.remove(), clearing=c.clear();await flush();
    if(invalidation==="reassign")await c.observe(status({[app]:two,[other]:one}));
    if(invalidation==="hidden"){c.fence.setVisible(false);c.fence.setVisible(true);await c.observe();}
    if(invalidation==="dispose")c.fence.dispose();
    if(invalidation==="restrict")c.bridge.restrict();
    c.native.resolve(true);c.after.resolve([row(two)]);
    await assert.rejects(removal);await assert.rejects(clearing);
    assert.throws(()=>c.uninstall());assert.deepEqual(ledger(c),[]);
  }
});
test("no mapping, wrong clear app, legacy, unapproved, and no expected replacement fail closed",async()=>{
  const unapproved=setup(false);await unapproved.observe();
  assert.throws(()=>unapproved.remove());await assert.rejects(unapproved.clear());
  assert.throws(()=>unapproved.uninstall());assert.deepEqual(ledger(unapproved),[]);
  const c=setup();await c.observe(status({[other]:two}));
  assert.throws(()=>c.remove());
  await assert.rejects(c.clear());assert.throws(()=>c.uninstall());
  await assert.rejects(c.fence.legacy("clear_shortcut",()=>{throw Error("must not dispatch")}));
  const d=setup();await d.observe();
  const removal=d.remove();
  await assert.rejects(d.clear(other));await assert.rejects(d.clear(app,true,one));
  d.native.resolve(true);d.after.resolve([row(two)]);await removal;
  assert.deepEqual(ledger(d),[]);
});
test("in-flight newer status is checked before action and clear; reissued adds invalidate receipt",async()=>{
  const c=setup();await c.observe();
  const newer=deferred(), observation=c.fence.call("get_status",[],()=>newer.promise);
  const removal=c.remove(), clearing=c.clear();
  assert.equal(c.calls.length,0);
  newer.resolve(status({[app]:two,[other]:one}));await observation;
  await assert.rejects(removal);await assert.rejects(clearing);
  assert.deepEqual(c.calls,[]);
  const d=setup();await d.observe();
  const r=d.remove(),q=d.clear();await flush();
  await d.fence.add(()=>Promise.resolve());
  d.native.resolve(true);d.after.resolve([row(two)]);
  await assert.rejects(r);await assert.rejects(q);assert.deepEqual(ledger(d),[]);
});
test("Store backend's failure/unknown acknowledgement never opens uninstall fallback", async()=>{
  const c=setup();await c.observe();c.setResult(false);
  const r=c.remove(),q=c.clear();c.native.resolve(true);c.after.resolve([row(two)]);
  await r;await assert.rejects(q);assert.throws(()=>c.uninstall());
  assert.deepEqual(ledger(c),[["clear_shortcut",[app,false,null]]]);
});

test("stale status, late claims and expired native result fail closed", async()=>{
  let time=0;
  const stale=setup(true,()=>time); await stale.observe(); time=5001;
  assert.throws(()=>stale.remove()); assert.throws(()=>stale.uninstall());
  const late=setup(true,()=>time); await late.observe();
  const r=late.remove(); time+=1001;
  await assert.rejects(late.clear()); late.native.resolve(true);late.after.resolve([row(two)]);
  await r; assert.throws(()=>late.uninstall());assert.deepEqual(ledger(late),[]);
  const expired=setup(true,()=>time);await expired.observe();
  const rr=expired.remove(), qq=expired.clear(); await flush(); time+=120001;
  await expired.observe();expired.native.resolve(true);expired.after.resolve([row(two)]);
  await assert.rejects(rr);await assert.rejects(qq);assert.deepEqual(ledger(expired),[]);
});

test("real installServices revokes pending Store receipt on account switch and readOnly", async()=>{
  for(const change of [{accountScope:"new"},{readOnly:true}]){
    const fence=storeShortcutFence(true), native=deferred(), calls=[];
    const router={Navigate(){},CloseSideMenus(){}};
    globalThis.window={Router:router};
    globalThis.document={documentElement:{lang:"en"}};
    const services=installServices({
      context:{accountScope:"original",language:"en",apps:[{appid:one,display_name:"Fixture",app_type:0x40000000}]},
      router,send(){},toasts(){},emuShortcuts:fence,
      request(method,args){calls.push([method,args]);if(method==="list_plugin_shortcuts")return [row(one),row(two)];
        if(method==="remove_shortcut")return native.promise;throw Error("unexpected");}
    });
    try{
      await fence.call("get_status",[],()=>Promise.resolve(status()));
      const removal=window.SteamClient.Apps.RemoveShortcut(one);
      let cleared=false;
      const clearing=fence.call("clear_shortcut",[app,false,null],()=>{cleared=true;return null});
      await flush(); services.update(change); native.resolve(true);
      await assert.rejects(removal);await assert.rejects(clearing);assert.equal(cleared,false);
      assert.throws(()=>fence.call("uninstall_app",[app],()=>{throw Error("unexpected")}));
    } finally {
      services.dispose();delete globalThis.window;delete globalThis.document;
    }
  }
});

test("real host boot selects only a restrictive adapter for an unverified Store; native guard required",()=>{
  const src=readFileSync(new URL("./host.jsx",import.meta.url),"utf8");
  const from=src.indexOf('  if(config.name==="Armada Store"){'),to=src.indexOf('  if(hostToken && armadaPanelSupportGuard===true){',from);
  assert.ok(from>=0&&to>from);
  const boot=new Script("(config,hostToken,armadaStoreShortcutGuard,armadaEmulationShortcutGuard,storeShortcutFence,emulationShortcutFence)=>{let storeShortcuts=null,emuShortcuts=null;"+src.slice(from,to)+";return {storeShortcuts,emuShortcuts}}").runInNewContext();
  for(const [name,token,guard,emu,expected] of [
    ["Armada Store","doc",true,false,true],["Armada Store","doc","true",false,false],
    ["Armada Store",null,true,false,false],["Armada Store","doc",undefined,true,false],
    ["Armada Store","doc",true,true,false],["Other","doc",true,false,null],
  ]){
    const calls=[];
    boot({name},token,guard,emu,v=>{calls.push(v);return {setVisible(){}}},()=>({setVisible(){}}));
    assert.deepEqual(calls,expected===null?[]:[expected]);
  }
  assert.match(src,/emuShortcuts:storeShortcuts\?\?emuShortcuts/);
  assert.match(src,/storeShortcuts\?\.dispose\(\)/);
  assert.match(src,/storeShortcuts\?\.setVisible\(visible\)/);
});

test("actual pinned Stock 0.2.0 call sites run against real service/fence, no external side effects",
  {skip:!process.env.AURORA_STORE_ARCHIVE},async()=>{
  const raw=readFileSync(process.env.AURORA_STORE_ARCHIVE);
  assert.equal(createHash("sha256").update(raw).digest("hex"),"ef45c892a5d4c9338f5c38689389467f28e69c4be1dfc2264027abbe4e2d63b0");
  const src=raw.toString("utf8");
  function slice(start,end){
    const from=src.indexOf(start),to=src.indexOf(end,from);assert.ok(from>=0&&to>from);return src.slice(from,to);
  }
  const snippets=[
    slice("const clearShortcutRecord = ","const clearReload = "),
    slice("function removeFromSteam(appid) {","// Non-Steam shortcuts launch"),
    slice("const dropOldShortcut = async","// The backend keeps the pending list"),
    slice("const removeFromSteamFlow = async","const openMenu = (app)"),
  ].join("\n");
  const make=new Script("(env)=>{const {call,apps,createdShortcuts,removalInFlight,uninstallApp,t}=env;"+snippets+"\nreturn {dropOldShortcut,removeFromSteamFlow,uninstallFlow}}").runInNewContext();
  for(const scenario of ["replace","ordinary","uninstall-success","uninstall-fail"]){
    const c=setup();await c.observe(status(undefined,scenario==="replace"?[app]:[]));
    const stock=make({call:(...args)=>c.call(...args),apps:()=>c.apps.Apps,createdShortcuts:new Map(),
      removalInFlight:new Set(),uninstallApp:id=>c.uninstall(id),t:k=>k});
    const work=scenario==="replace"?stock.dropOldShortcut(app,one):scenario==="ordinary"
      ?stock.removeFromSteamFlow({id:app},one):stock.uninstallFlow({id:app},one);
    assert.deepEqual(ledger(c),[]);
    c.native.resolve(scenario!=="uninstall-fail");c.after.resolve([row(two)]);
    if(scenario==="uninstall-fail"){await assert.rejects(work);assert.deepEqual(ledger(c),[]);}
    else {
      await work;
      assert.deepEqual(ledger(c)[0],["clear_shortcut",[app,scenario==="replace",scenario==="replace"?one:null]]);
      assert.equal(ledger(c).length,scenario==="uninstall-success"?2:1);
    }
  }
});
