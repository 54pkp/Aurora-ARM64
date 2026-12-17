import {test} from "node:test";
import assert from "node:assert/strict";
import {installTransport, installLoopbackFetch} from "./transport.js";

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

test("loopback fetch hard-blocks port 1337, external hosts, non-http schemes, credentials, and privileged ports", async () => {
  const calls = [];
  let warns = 0;
  const scope = {};
  installLoopbackFetch(scope, {
    request: (...args) => { calls.push(args); return Promise.resolve({status: 200, statusText: "OK", headers: {}, body: ""}); },
    warn: () => { warns++; },
  });

  const blockedUrls = [
    "http://127.0.0.1:1337/",
    "http://localhost:1337/rpc",
    "http://[::1]:1337/api",
    "https://127.0.0.1:9090/",
    "https://localhost:9090/configs",
    "http://example.com:9090/",
    "http://192.168.1.10:9090/",
    "http://127.0.0.1/",
    "http://127.0.0.1:80/",
    "http://127.0.0.1:1023/",
    "http://user:pass@127.0.0.1:9090/",
    "http://user@localhost:9090/",
    "file:///etc/passwd",
    "ws://127.0.0.1:9090/",
    "not a url",
    " http://127.0.0.1:9090/",
    "",
  ];

  for (const bad of blockedUrls) {
    await assert.rejects(
      () => scope.fetch(bad),
      {name: "TypeError", message: "Loopback fetch unavailable"},
      bad,
    );
  }
  await assert.rejects(() => scope.fetch(new URL("http://127.0.0.1:1337/test")), {name: "TypeError", message: "Loopback fetch unavailable"});
  await assert.rejects(() => scope.fetch({url: "https://example.invalid:9090/"}), {name: "TypeError", message: "Loopback fetch unavailable"});
  await assert.rejects(() => scope.fetch(null), {name: "TypeError", message: "Loopback fetch unavailable"});

  assert.equal(calls.length, 0, "blocked URLs must never reach the host");
  assert.equal(warns, 1, "warn() must be emitted only once");
});

test("loopback fetch rejects unsupported HTTP methods and bodies on GET/HEAD", async () => {
  const calls = [];
  const scope = {};
  installLoopbackFetch(scope, {
    request: (...args) => { calls.push(args); return Promise.resolve({status: 200, statusText: "OK", headers: {}, body: ""}); },
    warn: () => {},
  });

  await assert.rejects(() => scope.fetch("http://127.0.0.1:9090/x", {method: "TRACE"}), TypeError);
  await assert.rejects(() => scope.fetch("http://127.0.0.1:9090/x", {method: "GET", body: "nope"}), TypeError);
  await assert.rejects(() => scope.fetch("http://127.0.0.1:9090/x", {method: "HEAD", body: "nope"}), TypeError);
  assert.equal(calls.length, 0);
});
