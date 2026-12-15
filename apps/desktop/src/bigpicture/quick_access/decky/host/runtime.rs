//! The page can request a method on its own plugin, never select a Loader
//! path, an identity or an authorization. Keep its lifetime tied to the tab.
use super::super::{
    bundle,
    inventory::Plugin,
    loader::{
        self,
        standard::{self, Access, Approval, Session},
    },
    renderer, services,
};
use super::{Action, Notice, Review};
use futures_util::{StreamExt, stream::FuturesUnordered};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};
use tokio::{
    sync::mpsc,
    time::{sleep_until, timeout},
};
const REVIEW: Duration = Duration::from_secs(17);
const PENDING: usize = 16;
const MAX_ID: u64 = (1 << 53) - 1;

pub(super) struct Client {
    pub events: mpsc::Sender<Notice>,
    pub ctx: egui::Context,
    pub frames: std::sync::Arc<std::sync::Mutex<Option<egui::ColorImage>>>,
}

impl Client {
    pub(super) fn post(&self, event: Notice) -> Result<(), Fault> {
        self.events.try_send(event).map_err(|_| Fault::Renderer)?;
        self.ctx.request_repaint();
        Ok(())
    }
}

#[derive(Debug, Copy, Clone)]
pub(in super::super) enum Fault {
    Source,
    Renderer,
    Loader(loader::Failure),
}
type R<T> = Result<T, Fault>;

struct Request {
    id: u64,
    method: String,
    args: Vec<Value>,
}
struct Wait {
    until: Instant,
    req: Request,
}
#[derive(Default)]
struct Queue {
    last_id: u64,
    confirmed: u64,
    pending: BTreeMap<u64, Wait>,
}
impl Queue {
    fn id(&mut self, msg: &Value) -> R<u64> {
        let id = msg["id"]
            .as_u64()
            .filter(|id| *id > self.last_id && *id <= MAX_ID)
            .ok_or(Fault::Renderer)?;
        self.last_id = id;
        Ok(id)
    }
    fn ask(&mut self, req: Request, now: Instant) -> Option<Review> {
        if self.pending.len() >= PENDING {
            return None;
        }
        let pretty = reviewable(&req.args)?;
        let until = now + REVIEW;
        let review = Review {
            id: req.id,
            method: req.method.clone(),
            args: pretty,
            until,
        };
        self.pending.insert(req.id, Wait { req, until });
        Some(review)
    }
    fn decide(&mut self, id: u64, allow: bool, now: Instant) -> Option<(Request, Option<Approval>)> {
        let wait = self.pending.remove(&id)?;
        let approval = (allow && now < wait.until).then(|| {
            self.confirmed += 1;
            Approval::Confirmed(self.confirmed)
        });
        Some((wait.req, approval))
    }
}

// A confirmation must show the entire request on the trusted surface. Do not
// clip hidden parameters after a benign-looking prefix, or render bidi markup.
fn reviewable(args: &[Value]) -> Option<String> {
    let text = serde_json::to_string(args).ok()?;
    (text.chars().count() <= 512
        && !text.chars().any(|c| {
            matches!(c,
                '\u{061c}'|'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}'
            )
        }))
    .then_some(text)
}

async fn send(tx: &mpsc::Sender<Value>, msg: Value) -> R<()> {
    timeout(Duration::from_secs(2), tx.send(msg))
        .await
        .map_err(|_| Fault::Renderer)?
        .map_err(|_| Fault::Renderer)
}

async fn reply(tx: &mpsc::Sender<Value>, id: u64, result: Result<Value, &'static str>) -> R<()> {
    let data = match result {
        Ok(v) => json!({"id":id,"result":v}),
        Err(why) => json!({"id":id,"error":why}),
    };
    send(tx, json!({"action":"reply","data":data})).await
}

async fn rpc(session: &Session, req: Request, approval: Approval) -> (u64, Result<Value, loader::Failure>) {
    (req.id, session.call(&req.method, req.args, approval).await)
}

async fn next(session: Option<&Session>) -> Result<standard::Event, loader::Failure> {
    match session {
        None => std::future::pending().await,
        Some(s) => s.next_event().await,
    }
}

pub(super) async fn run(
    plugin: Plugin,
    mut info: Value,
    fixture: bool,
    size: [u32; 2],
    mut actions: mpsc::Receiver<Action>,
    client: &Client,
) -> R<()> {
    let copy = plugin.clone();
    let (mut bundle, mut info) = tokio::task::spawn_blocking(move || {
        if !fixture {
            services::extend(&mut info);
        }
        let source = bundle::load(&copy).map_err(|_| Fault::Source)?;
        Ok::<_, Fault>((source, info))
    })
    .await
    .map_err(|_| Fault::Source)??;
    if client.events.is_closed() {
        return Ok(());
    }
    // Probe mode never opens the Loader, even if the virtual machine happens
    // to have a process named PluginLoader or a listening loopback port.
    let session = if fixture {
        None
    } else {
        Some(standard::open(&plugin).await.map_err(Fault::Loader)?)
    };
    info["name"] = json!(plugin.name);
    info["version"] = json!(plugin.version);
    info["visible"] = Value::Bool(true);
    info["readOnly"] = Value::Bool(plugin.name == "Odin3 NPU Power");
    let mut data = info.clone();
    data["source"] = Value::String(std::mem::take(&mut bundle.source));
    let mut boot = json!({"action":"boot","width":size[0],"height":size[1],"data":null});
    boot["data"] = data;
    let (write, reader) = mpsc::channel(32);
    let (output, mut receive) = mpsc::channel(3);
    // The renderer drains stdout through disposal when these channels drop.
    let child = tokio::spawn(renderer::run(boot, reader, output));
    let result = serve(session.as_ref(), &info, client, &mut actions, &write, &mut receive).await;
    drop(write);
    drop(receive);
    if let Some(session) = session {
        session.close().await;
    }
    let _ = timeout(Duration::from_secs(3), child).await;
    result
}

async fn serve(
    session: Option<&Session>,
    info: &Value,
    client: &Client,
    actions: &mut mpsc::Receiver<Action>,
    write: &mpsc::Sender<Value>,
    receive: &mut mpsc::Receiver<renderer::Event>,
) -> R<()> {
    let mut calls = FuturesUnordered::new();
    let mut requests = Queue::default();
    let start = Instant::now() + Duration::from_secs(12);
    let mut mounted = false;
    let mut painted = false;
    let mut warnings = 0_u8;
    loop {
        let first = requests.pending.first_key_value().map(|(id, w)| (*id, w.until));
        let deadline = first.map_or(start, |(_, d)| d);
        tokio::select! {
            _=client.events.closed()=>return Ok(()),
            _=sleep_until(start.into()), if !mounted||!painted =>return Err(Fault::Renderer),
            _=sleep_until(deadline.into()), if first.is_some()=>{
                if let Some((id,_))=first{
                    requests.pending.remove(&id);
                    client.post(Notice::Expired(id))?;
                    reply(write,id,Err("Confirmation timed out")).await?;
                }
            }
            action=actions.recv()=>{
                match action{
                    None=>return Ok(()),
                    Some(Action::Page(value))=>send(write,value).await?,
                    Some(Action::Decide(id,allow))=>{
                        if let Some((req,approval))=requests.decide(id,allow,Instant::now()){
                            match (session,approval){
                                (Some(s),Some(a)) if calls.len()<PENDING=>calls.push(rpc(s,req,a)),
                                _=>reply(write,id,Err("Not approved")).await?,
                            }
                        }
                    }
                }
            }
            event=next(session)=>{
                let event=event.map_err(Fault::Loader)?;
                send(write,json!({"action":"emit","data":event})).await?;
            }
            Some((id,answer))=calls.next(), if !calls.is_empty()=>{
                let result=match answer{
                    Ok(v)=>Ok(v),
                    Err(loader::Failure::Timeout)=>Err("Plugin timed out. Check the result before retrying."),
                    Err(_)=>Err("Plugin call failed"),
                };
                reply(write,id,result).await?;
            }
            event=receive.recv()=>{
                let mut msg=match event.ok_or(Fault::Renderer)?{
                    renderer::Event::Frame(frame)=>{
                        *client.frames.lock().map_err(|_|Fault::Renderer)?=Some(frame);
                        painted=true;
                        client.ctx.request_repaint();
                        continue;
                    }
                    renderer::Event::Message(value)=>value,
                };
                match msg["type"].as_str(){
                    Some("mounted") if !mounted=>mounted=true,
                    Some("back"|"close")=>{
                        client.post(Notice::Back)?;
                        return Ok(())
                    }
                    Some("warning")=>{
                        let socket=msg["code"]=="socket_unavailable";
                        let flag=if socket{1}else{2};
                        if warnings & flag==0{
                            warnings|=flag;
                            client.post(Notice::Warning(socket))?;
                        }
                    }
                    Some("keyboard")=>client.post(Notice::Keyboard(msg))?,
                    Some("service")=>{
                        let id=requests.id(&msg)?;
                        let method=msg["method"].as_str().ok_or(Fault::Renderer)?;
                        let result=services::answer(info,method,&msg["args"]).ok_or("Aurora service unavailable");
                        reply(write,id,result).await?;
                    }
                    Some("call")=>{
                        let id=requests.id(&msg)?;
                        let method=msg["method"].as_str().ok_or(Fault::Renderer)?.to_owned();
                        let Value::Array(args)=msg["args"].take() else{return Err(Fault::Renderer)};
                        let Some(s)=session else{
                            reply(write,id,Err("Isolated preview")).await?;
                            continue;
                        };
                        if calls.len()>=PENDING{
                            reply(write,id,Err("Too many outstanding calls")).await?;
                            continue;
                        }
                        let req=Request{id,method,args};
                        match s.access(&req.method,&req.args){
                            Access::Denied=>reply(write,id,Err("Permission denied")).await?,
                            Access::ReadOnly=>calls.push(rpc(s,req,Approval::Automatic)),
                            Access::Confirm=>{
                                if let Some(review)=requests.ask(req,Instant::now()){
                                    client.post(Notice::Ask(review))?;
                                } else {
                                    reply(write,id,Err("Cannot review this request")).await?;
                                }
                            }
                        }
                    }
                    _=>return Err(Fault::Renderer),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(id: u64) -> Request {
        Request {
            id,
            method: "example".into(),
            args: vec![json!(1)],
        }
    }

    #[test]
    fn request_ids_are_unique_across_both_channels() {
        let mut q = Queue::default();
        for id in [json!(-1), json!(0), json!("42"), json!(MAX_ID + 1)] {
            assert!(q.id(&json!({"id":id})).is_err());
        }
        assert_eq!(q.id(&json!({"id":7})).unwrap(), 7);
        for id in [5, 7] {
            assert!(q.id(&json!({"id":id})).is_err());
        }
    }

    #[test]
    fn review_is_bound_to_current_call_and_expires() {
        let mut q = Queue::default();
        let now = Instant::now();
        for id in 1..=4 {
            q.ask(req(id), now).unwrap();
        }
        assert!(q.decide(1, false, now).unwrap().1.is_none());
        assert!(q.decide(1, true, now).is_none());
        assert!(q.decide(2, true, now + REVIEW).unwrap().1.is_none());
        for id in 3..=4 {
            let (request, Some(Approval::Confirmed(seq))) = q.decide(id, true, now).unwrap() else {
                panic!()
            };
            assert_eq!(request.id, id);
            assert_eq!(request.args, vec![json!(1)]);
            assert_eq!(seq, id - 2);
            assert!(q.decide(id, true, now).is_none());
        }
    }

    #[test]
    fn no_confirmation_for_clipped_or_bidi_parameters() {
        assert!(reviewable(&[json!("x".repeat(512))]).is_none());
        assert!(reviewable(&[json!("\u{202e}ok")]).is_none());
        assert_eq!(reviewable(&[json!("画面")]).unwrap(), r#"["画面"]"#);
    }
}
