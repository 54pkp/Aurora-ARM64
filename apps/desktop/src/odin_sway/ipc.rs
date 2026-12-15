//! Only the private compositor is eligible for launcher restoration. Do not
//! subscribe to titles or inspect process environments. The IPC event socket
//! blocks until a window transition, with a separate request/reply socket.
use super::Result;
use serde_json::Value;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};

const RUN_COMMAND: u32 = 0;
const SUBSCRIBE: u32 = 2;
const GET_OUTPUTS: u32 = 3;
const GET_TREE: u32 = 4;
const WINDOW: u32 = 0x80000003;
const MAGIC: &[u8; 6] = b"i3-ipc";

async fn recv(s: &mut UnixStream) -> Result<(u32, Value)> {
    let mut header = [0; 14];
    s.read_exact(&mut header).await?;
    if &header[..6] != MAGIC {
        return Err("invalid Sway IPC header".into());
    }
    let len = u32::from_ne_bytes(header[6..10].try_into()?) as usize;
    let kind = u32::from_ne_bytes(header[10..14].try_into()?);
    if len > 2 * 1024 * 1024 {
        return Err("unexpected IPC payload size".into());
    }
    let mut body = vec![0; len];
    s.read_exact(&mut body).await?;
    Ok((kind, serde_json::from_slice(&body)?))
}

async fn request(s: &mut UnixStream, kind: u32, body: &str) -> Result<Value> {
    let mut bytes = Vec::with_capacity(14 + body.len());
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&u32::try_from(body.len())?.to_ne_bytes());
    bytes.extend_from_slice(&kind.to_ne_bytes());
    bytes.extend_from_slice(body.as_bytes());
    s.write_all(&bytes).await?;
    let (response, value) = recv(s).await?;
    if response != kind {
        return Err("unexpected IPC response".into());
    }
    Ok(value)
}

pub(super) async fn outputs(s: &mut UnixStream) -> Result<Value> {
    request(s, GET_OUTPUTS, "").await
}

pub(super) async fn window_tree(s: &mut UnixStream) -> Result<Value> {
    request(s, GET_TREE, "").await
}

pub(super) struct Events {
    stream: UnixStream,
    commands: UnixStream,
}

impl Events {
    pub(super) async fn connect(path: &str, pid: u32) -> Result<Self> {
        let mut stream = UnixStream::connect(path).await?;
        let commands = UnixStream::connect(path).await?;
        for fd in [&stream, &commands] {
            if fd.peer_cred()?.pid() != Some(pid as i32) {
                return Err("IPC peer changed".into());
            }
        }
        if request(&mut stream, SUBSCRIBE, r#"["window"]"#).await?["success"] != true {
            return Err("window event subscription failed".into());
        }
        Ok(Self { stream, commands })
    }

    pub(super) async fn follow(mut self, pid: u32) {
        if let Err(e) = self.run(pid).await {
            // An unavailable window manager interface must never kill games.
            eprintln!("aurora-sway: window events stopped: {e}");
        }
        std::future::pending::<()>().await
    }

    async fn run(&mut self, pid: u32) -> Result<()> {
        loop {
            let (kind, v) = recv(&mut self.stream).await?;
            if kind != WINDOW || v["change"] != "close" {
                continue;
            }
            let tree = request(&mut self.commands, GET_TREE, "").await?;
            let Some(id) = restore_target(&tree, pid) else { continue };
            // Only unsigned numbers from the validated view enter this command.
            // A stale container id cannot match an unrelated game.
            let reply = request(
                &mut self.commands,
                RUN_COMMAND,
                &format!("[con_id={id} pid={pid} tiling] fullscreen enable"),
            )
            .await?;
            if reply[0]["success"] != true {
                eprintln!("aurora-sway: launcher no longer eligible");
            }
        }
    }
}

fn restore_target(tree: &Value, pid: u32) -> Option<u64> {
    // A dialog or another game might still be present. Restrict restoration
    // to one focused native launcher on the active workspace.
    if tree["type"] == "workspace" {
        fn windows<'a>(node: &'a Value, found: &mut Vec<&'a Value>) {
            if node["pid"].is_u64() || node["shell"].is_string() {
                found.push(node);
            }
            for list in ["nodes", "floating_nodes"] {
                for child in node[list].as_array().into_iter().flatten() {
                    windows(child, found);
                }
            }
        }
        let mut views = vec![];
        windows(tree, &mut views);
        let [v] = views.as_slice() else {
            return None;
        };
        return (v["pid"] == pid
            && v["app_id"] == "SteamInRust"
            && v["type"] == "con"
            && v["shell"] == "xdg_shell"
            && v["focused"] == true
            && v["fullscreen_mode"] == 0)
            .then(|| v["id"].as_u64())
            .flatten();
    }
    tree["nodes"].as_array()?.iter().find_map(|child| restore_target(child, pid))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn only_restore_a_sole_focused_native_launcher() {
        let view = json!({"pid":42,"id":301,"type":"con","shell":"xdg_shell","app_id":"SteamInRust","focused":true,"fullscreen_mode":0});
        let mut tree = json!({"type":"workspace","nodes":[view]});
        assert_eq!(restore_target(&tree, 42), Some(301));
        assert_eq!(restore_target(&tree, 99), None);
        for (key, val) in [
            ("focused", json!(false)),
            ("app_id", json!("Other")),
            ("fullscreen_mode", json!(1)),
            ("shell", json!("xwayland")),
            ("id", json!("301; exit")),
        ] {
            let mut altered = tree.clone();
            altered["nodes"][0][key] = val;
            assert_eq!(restore_target(&altered, 42), None);
        }
        tree["floating_nodes"] = json!([{"pid":43}]);
        assert_eq!(restore_target(&tree, 42), None);
    }
    #[test]
    fn reject_garbage_and_unbounded_lengths_before_allocation() {
        tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .unwrap()
            .block_on(async {
                for tag in [b"i3-ipc", b"broken"] {
                    let (mut tx, mut rx) = UnixStream::pair().unwrap();
                    tx.write_all(tag).await.unwrap();
                    tx.write_all(&u32::MAX.to_ne_bytes()).await.unwrap();
                    tx.write_all(&0u32.to_ne_bytes()).await.unwrap();
                    assert!(recv(&mut rx).await.is_err());
                }
            })
    }
}
