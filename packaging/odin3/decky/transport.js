// A browser normally reports a failed connection asynchronously. A secure
// WebKit page instead throws on ws: at construction time. Preserve the normal
// connection-failed lifecycle so local-only modules can still show their UI.
// Do not call the system WebSocket or relay untrusted destinations to Rust.
const installed = new WeakMap();
export function installTransport(global, warn) {
  const states = {CONNECTING: 0, OPEN: 1, CLOSING: 2, CLOSED: 3};
  let notified=false;
  class IsolatedSocket extends EventTarget {
    #status=0;
    #address;
    #timer;
    constructor(url) {
      super();
      const parsed=new URL(url);
      if (!["ws:", "wss:"].includes(parsed.protocol) || parsed.hash || parsed.username || parsed.password)
        throw new DOMException("Invalid socket address", "SyntaxError");
      this.#address=parsed.href;
      if (installed.get(global)!==IsolatedSocket) {
        this.#status=3;
        return;
      }
      if (!notified) {
        notified=true;
        warn();
      }
      // One completion per failed connection. Plugin-initiated retry loops
      // cannot produce a busy-loop, even when a plugin retries immediately.
      this.#timer=global.setTimeout(()=>this.#end(true), 600);
    }
    get readyState(){return this.#status}
    get url(){return this.#address}
    binaryType="blob";
    get protocol(){return ""}
    get extensions(){return ""}
    get bufferedAmount(){return 0}
    #emit(e){
      if (installed.get(global)!==IsolatedSocket) return;
      this.dispatchEvent(e);
      if (installed.get(global)!==IsolatedSocket) return;
      this["on"+e.type]?.call(this,e);
    }
    #end(failed){
      if (this.#status===3 || (failed && this.#status!==0)) return;
      this.#status=3;
      try {
        if (failed) this.#emit(new Event("error"));
      } finally {
        this.#emit(new CloseEvent("close",{code:1006,wasClean:false}));
      }
    }
    close(){
      if(this.#status>=2)return;
      this.#status=2;
      global.clearTimeout?.(this.#timer);
      global.setTimeout(()=>this.#end(false),0);
    }
    send(){
      if(this.#status===0)throw new DOMException("Not connected","InvalidStateError");
    }
  }
  Object.assign(IsolatedSocket,states);
  Object.assign(IsolatedSocket.prototype,states);
  global.WebSocket=IsolatedSocket;
  installed.set(global,IsolatedSocket);
}
