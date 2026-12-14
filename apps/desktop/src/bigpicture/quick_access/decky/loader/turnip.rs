//! One narrowly typed Armada Control operation. Confirm the same settings
//! through disk and the plugin before and after a single, non-retried write.
use super::{Failure, Loaded, Request, Socket, decode_inventory, exchange};
use client::odin_turnip::{self, Mode, Settings};
use serde_json::Value;
use std::time::Duration;

pub(in super::super) const NAME: &str = "Armada Control";
pub(in super::super) const VERSION: &str = "0.1.0";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum Outcome {
    Saved,
    Changed,
    Unverified,
    Unknown,
}

fn matches_plugin(list: &[Loaded]) -> bool {
    let mut plugins = list.iter().filter(|p| p.name == NAME);
    matches!(plugins.next(),Some(p) if p.version.as_deref()==Some(VERSION)&& !p.disabled) && plugins.next().is_none()
}

fn decode(id: u32, reply: &Value) -> Option<Settings> {
    Settings::from_tweaks(id, reply.get("tweaks")?).ok()
}

async fn patch(ws: &mut Socket, seen: &Settings, mode: Mode) -> Result<Outcome, Failure> {
    if !matches_plugin(&decode_inventory(exchange(ws, Request::Inventory).await?)?) {
        return Ok(Outcome::Unverified);
    }
    let latest = exchange(ws, Request::ReadTurnip).await?;
    if decode(seen.id(), &latest).as_ref() != Some(seen) {
        return Ok(Outcome::Changed);
    }
    let Some(change) = seen.change(mode) else {
        return Ok(Outcome::Unverified);
    };
    let reply = exchange(ws, Request::SetTurnip(&change)).await?;
    let Some(confirmed) = decode(seen.id(), &reply) else {
        return Ok(Outcome::Unknown);
    };
    if change.confirmed(&confirmed) && confirmed.mode() == Some(mode) {
        Ok(Outcome::Saved)
    } else {
        Ok(Outcome::Unknown)
    }
}

pub(in super::super) async fn save(seen: Settings, mode: Mode) -> Outcome {
    if seen.disabled() || seen.change(mode).is_none() {
        return Outcome::Unverified;
    }
    let id = seen.id();
    let Ok((true, Ok(local))) =
        tokio::task::spawn_blocking(move || (super::super::inventory::armada_backend_verified(), odin_turnip::load(id))).await
    else {
        return Outcome::Unverified;
    };
    if local != seen {
        return Outcome::Changed;
    }
    let result = super::session(Duration::from_secs(7), async {
        let mut ws = super::connect().await?;
        let status = patch(&mut ws, &seen, mode).await;
        let _ = ws.close(None).await;
        status
    })
    .await;
    match result {
        Ok(Outcome::Saved) => {
            let Ok(Ok(now)) = tokio::task::spawn_blocking(move || odin_turnip::load(id)).await else {
                return Outcome::Unknown;
            };
            if now.mode() == Some(mode) && seen.change(mode).is_some_and(|c| c.confirmed(&now)) {
                Outcome::Saved
            } else {
                Outcome::Unknown
            }
        }
        Ok(outcome) => outcome,
        Err(Failure::Session | Failure::Steam | Failure::NoLoader | Failure::Busy | Failure::Auth | Failure::Unreachable) => {
            Outcome::Unverified
        }
        // The connection may have dropped after the plugin accepted the
        // operation. Never retry, or claim that the old setting is intact.
        Err(_) => Outcome::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use serde_json::json;
    use tokio::net::{TcpListener, TcpStream};
    use tokio_tungstenite::tungstenite::{Message, protocol::Role};

    #[derive(Copy, Clone, PartialEq, Debug)]
    enum Case {
        Success,
        Changed,
        Version,
        Disabled,
        Rejected,
        Lost,
        WrongResult,
    }
    async fn scenario(case: Case) -> Result<Outcome, Failure> {
        // Ephemeral loopback pair only. No real Decky address or token.
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (client, server) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let mut client = Socket::from_raw_socket(client.unwrap(), Role::Client, None).await;
        let mut server = Socket::from_raw_socket(server.unwrap().0, Role::Server, None).await;
        let initial = json!({"global":{"env":{"TU_DEBUG":"perf,gmem","OTHER":"private"}},"games":{}});
        let seen = Settings::from_tweaks(7, &initial).unwrap();
        let peer = async move {
            let mut requests = 0;
            while let Some(Ok(Message::Text(msg))) = server.next().await {
                let body: Value = serde_json::from_str(&msg).unwrap();
                if body["type"] == 3 {
                    continue;
                }
                assert_eq!(body["type"], 0);
                let id = &body["id"];
                requests += 1;
                let result = match requests {
                    1 => {
                        assert_eq!(body["route"], "loader/get_plugins");
                        json!([{"name":NAME,"version":if case==Case::Version{"1.0.0"}else{VERSION},"disabled":case==Case::Disabled}])
                    }
                    2 => {
                        assert_eq!(body["args"], json!([NAME, "patch_tweaks", []]));
                        let mut before = initial.clone();
                        if case == Case::Changed {
                            before["global"]["env"]["TU_DEBUG"] = json!("other")
                        }
                        json!({"tweaks":before})
                    }
                    3 => {
                        assert_eq!(
                            body["args"],
                            json!([NAME,"patch_tweaks",[{"path":["games","7","env","TU_DEBUG"],"value":"perf,sysmem"}]])
                        );
                        if case == Case::Lost {
                            break;
                        }
                        let mut now = initial.clone();
                        if case != Case::WrongResult {
                            now["games"]["7"] = json!({"env":{"TU_DEBUG":"perf,sysmem"}})
                        }
                        json!({"tweaks":now})
                    }
                    _ => panic!("unexpected replay"),
                };
                let kind = if requests == 3 && case == Case::Rejected { -1 } else { 1 };
                let response = json!({"id":id,"type":kind,"result":result});
                server.send(Message::Text(response.to_string().into())).await.unwrap();
            }
            assert_eq!(
                requests,
                match case {
                    Case::Disabled | Case::Version => 1,
                    Case::Changed => 2,
                    _ => 3,
                }
            );
            drop(server);
        };
        let worker = async move {
            let result = patch(&mut client, &seen, Mode::Sysmem).await;
            drop(client);
            result
        };
        let (out, ()) = tokio::join!(worker, peer);
        out
    }

    #[tokio::test]
    async fn mock_loader_checks_preconditions_acknowledgements_and_no_retries() {
        for (case, expected) in [
            (Case::Success, Ok(Outcome::Saved)),
            (Case::Version, Ok(Outcome::Unverified)),
            (Case::Disabled, Ok(Outcome::Unverified)),
            (Case::Changed, Ok(Outcome::Changed)),
            (Case::WrongResult, Ok(Outcome::Unknown)),
            (Case::Rejected, Err(Failure::Rejected)),
            (Case::Lost, Err(Failure::Interrupted)),
        ] {
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(3), scenario(case)).await.unwrap(),
                expected,
                "{case:?}"
            )
        }
    }
}
