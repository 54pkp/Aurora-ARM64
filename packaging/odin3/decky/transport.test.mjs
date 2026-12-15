import {test} from "node:test";
import assert from "node:assert/strict";
import {installTransport} from "./transport.js";

if(!globalThis.CloseEvent){
  globalThis.CloseEvent=class extends Event {
    constructor(kind,opts){super(kind);Object.assign(this,opts);}
  };
}
function env(){
  const tasks=[],warnings=[];
  const scope={setTimeout:(fn,ms)=>tasks.push([ms,fn]), WebSocket:class{constructor(){throw Error("no network")}}};
  installTransport(scope,()=>warnings.push(true));
  return {scope,warnings,run:()=>tasks.sort(([a],[b])=>a-b).forEach(([,fn])=>fn())};
}
test("unavailable sockets fail asynchronously without using the network",()=>{
  const {scope,warnings,run}=env();
  const socket=new scope.WebSocket("ws://localhost:12345");
  const events=[];
  socket.onopen=()=>assert.fail("must not claim success");
  socket.addEventListener("error",e=>events.push(e.type));
  socket.onclose=e=>events.push(e.code);
  assert.equal(socket.readyState,socket.CONNECTING);
  assert.throws(()=>socket.send("data"),{name:"InvalidStateError"});
  assert.deepEqual(events,[]);
  run();
  assert.deepEqual(events,["error",1006]);
  assert.equal(socket.readyState,scope.WebSocket.CLOSED);
  assert.equal(warnings.length,1);
});
test("closing during startup releases listeners once and produces no successful connection",()=>{
  const {scope,warnings,run}=env();
  const socket=new scope.WebSocket("wss://example.invalid/");
  new scope.WebSocket("ws://localhost/");
  let closed=0;
  socket.onclose=()=>closed++;
  socket.onerror=()=>assert.fail("explicit close");
  socket.close();socket.close();
  run();
  assert.equal(closed,1);
  assert.equal(warnings.length,1);
  assert.throws(()=>new scope.WebSocket("file:///x"),{name:"SyntaxError"});
});
