//! Observe the original wire, preserving every byte and line boundary.
//! Exit successfully only on an actual command + JS onDismount + clean exit.
use crate::{CALL, CANCEL, CLOSED, INPUT_PROBE, INPUT_REOPEN, INPUT_RETIRE, NORMAL, SERVICE, input_phase};
use crate::{H, NAME, PROBE, Result, W};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

pub fn verify() -> Result<PathBuf> {
    let exe = std::env::current_exe().map_err(|_| "executable")?;
    let dir = exe.parent().ok_or("directory")?.join("libexec/decky");
    for path in [
        dir.parent().unwrap().to_owned(),
        dir.clone(),
        dir.join("real"),
    ] {
        if !path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Err("directory mismatch");
        }
    }
    let files: [(&str, &[u8]); 4] = [
        ("start-host", include_bytes!("../start-host")),
        (
            "real/start-host",
            include_bytes!(env!("HOST_CHECK_LAUNCHER")),
        ),
        ("real/bridge.py", include_bytes!(env!("HOST_CHECK_BRIDGE"))),
        ("real/host.js", include_bytes!(env!("HOST_CHECK_JS"))),
    ];
    for (file, bytes) in files {
        let path = dir.join(file);
        if !path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() == bytes.len() as u64)
            || fs::read(path).map_err(|_| "fixture unreadable")? != bytes
        {
            return Err("fixture bytes mismatch");
        }
    }
    Ok(dir.join("real/start-host"))
}

fn packet(reader: &mut impl BufRead, cap: usize) -> Result<Option<(Vec<u8>, Value)>> {
    let mut bytes = Vec::new();
    let n = reader
        .by_ref()
        .take(cap as u64 + 1)
        .read_until(b'\n', &mut bytes)
        .map_err(|_| "pipe read")?;
    if n == 0 {
        return Ok(None);
    }
    if n > cap {
        return Err("wire length");
    }
    if bytes.last() != Some(&b'\n') {
        return Err("truncated line");
    }
    let message = serde_json::from_slice(&bytes).map_err(|_| "wire JSON")?;
    Ok(Some((bytes, message)))
}

fn sink(output: &mut impl Write, data: &[u8]) -> Result<()> {
    output
        .write_all(data)
        .and_then(|_| output.flush())
        .map_err(|_| "pipe write")
}

// Each trace is deliberately limited to the actions that the test promises.
fn expect(case: &str) -> Result<(Vec<Value>, Vec<Value>)> {
    if input_phase(case) {
        // No RPC, services, storage, free-form events, or arbitrary keyboard
        // payloads. These are the *entire* non-frame traces for the fixed ESM.
        let mut requests = vec![
            json!({"type":"mounted","routeCount":0,"alwaysRender":true}),
            json!({"type":"keyboard","id":1,"secret":false,"value":"",
                   "selectionStart":0,"selectionEnd":0,"maxLength":12,
                   "inputType":"text","domAckVersion":1}),
        ];
        let mut commands = vec![json!({"action":"key","data":"accept"})];
        if case == INPUT_REOPEN {
            commands.extend([
                json!({"action":"emit","data":{"name":"inspect_input","args":["pristine"]}}),
                json!({"action":"input","data":{"id":1,"value":"fresh","caret":5,"submit":false}}),
                json!({"action":"input","data":{"id":1,"value":"repeat","caret":6,"submit":false}}),
                json!({"action":"emit","data":{"name":"inspect_input","args":["finished"]}}),
            ]);
            requests.push(json!({"type":"back"}));
        }
        return Ok((requests, commands));
    }
    let mut requests = vec![json!({"type":"call","id":1,"method":"apply_probe","args":["拒绝",7]})];
    let mut commands = Vec::new();
    match case {
        CLOSED => {}
        CANCEL => {
            commands.push(json!({"action":"emit","data":{"name":"expire_probe","args":[]}}));
            commands.push(json!({"action":"key","data":"back"}));
            requests.push(json!({"type":"cancel","id":1}));
        }
        NORMAL => {
            requests.push(json!({"type":"call","id":2,"method":"apply_probe","args":["确认",7]}));
            commands.push(json!({"action":"reply","data":{"id":1,"error":"Not approved"}}));
            commands.push(json!({"action":"reply","data":{"id":2,"result":{"text":"确认回执"}}}));
            commands.push(json!({"action":"emit","data":{"name":"progress","args":["事件",17]}}));
            commands.push(json!({"action":"key","data":"back"}));
        }
        CALL | SERVICE => {
            let kind = if case == CALL { "call" } else { "service" };
            commands
                .push(json!({"action":"emit","data":{"name":"check_duplicate","args":[1,kind]}}));
            requests.push(json!({"type":kind,"id":1,"method":"apply_probe","args":["伪造",99]}));
        }
        _ => return Err("unknown test case"),
    }
    Ok((requests, commands))
}

// Only these helper failures have a public meaning. The production
// renderer redirects stderr to /dev/null, so preserve them in our status.
const BRIDGE_FAILURES: [(i32, &str); 4] = [
    (72, "bridge-no-receipt"),
    (73, "bridge-invalid-receipt"),
    (74, "bridge-webkit-terminated"),
    (75, "bridge-dispose-failed"),
];
const MISSING: &str = "missing lifecycle event";

fn needs_kill(received: Result<()>) -> bool {
    // EOF (also mid-header or mid-PNG) leaves no unread output. Killing
    // here could race the helper's exit and replace its code with a signal.
    !matches!(
        received,
        Ok(()) | Err(MISSING | "truncated line" | "frame truncated")
    )
}

fn helper_result(code: Option<i32>, received: Result<()>) -> Result<()> {
    match code {
        Some(0) => received,
        Some(code) => Err(BRIDGE_FAILURES
            .into_iter()
            .find_map(|(n, reason)| (n == code).then_some(reason))
            .unwrap_or("private helper exit")),
        None => Err("private helper exit"),
    }
}

pub(super) fn exit_code(result: Result<()>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(reason) => BRIDGE_FAILURES
            .into_iter()
            .find_map(|(n, label)| (label == reason).then_some(n))
            .unwrap_or(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_exit_preserves_bridge_codes_without_accepting_incomplete_frames() {
        for result in [Err(MISSING), Err("truncated line"), Err("frame truncated")] {
            assert!(!needs_kill(result));
            assert!(helper_result(Some(0), result).is_err());
            for code in 72..=75 {
                assert_eq!(exit_code(helper_result(Some(code), result)), code);
            }
        }
        for code in [Some(1), Some(71), Some(76), None] {
            assert_eq!(exit_code(helper_result(code, Ok(()))), 1);
        }
        assert!(needs_kill(Err("unexpected web call")));
        assert!(helper_result(Some(0), Err("message after teardown")).is_err());
    }
}

fn frames(
    stdout: std::process::ChildStdout,
    seen: &AtomicBool,
    requests: Vec<Value>,
    case: &str,
) -> Result<()> {
    let mut remaining = requests.into_iter();
    let mut reader = BufReader::new(stdout);
    let mut output = io::stdout().lock();
    let (mut unmounted, mut mounted) = (0, 0);
    while let Some((line, pkt)) = packet(&mut reader, 192 * 1024 * 12 + 1)? {
        let kind = pkt["type"].as_str();
        if input_phase(case) {
            if !matches!(kind, Some("frame" | "disposed"))
                && remaining.next().as_ref() != Some(&pkt)
            {
                return Err("unexpected input fixture message");
            }
        } else if matches!(kind, Some("call" | "service" | "cancel" | "keyboard"))
            && remaining.next().as_ref() != Some(&pkt)
        {
            return Err("unexpected web call");
        }
        if pkt["type"] == "mounted" {
            mounted += 1;
        }
        if unmounted != 0 {
            return Err("message after teardown");
        }
        if pkt["type"] == "disposed" {
            // bridge.py suppresses other messages once closing starts. The
            // id in this receipt is the actual production cancelWebKeyboard result.
            let revoked = (case == INPUT_RETIRE).then_some(1_u64);
            if pkt != json!({"type":"disposed","dismounted":true,"revoked":revoked}) {
                return Err("incomplete teardown");
            }
            if !seen.load(Ordering::SeqCst) {
                return Err("early dismount");
            }
            unmounted += 1;
        }
        sink(&mut output, &line)?;
        if pkt["type"] == "frame" {
            let n = pkt["bytes"]
                .as_u64()
                .filter(|n| (1..=6 * 1024 * 1024).contains(n))
                .ok_or("frame length")?;
            if io::copy(&mut reader.by_ref().take(n), &mut output).map_err(|_| "frame read")? != n {
                return Err("frame truncated");
            }
            output.flush().map_err(|_| "frame flush")?;
        }
    }
    if unmounted != 1 || mounted != 1 || remaining.next().is_some() {
        return Err(MISSING);
    }
    Ok(())
}

pub fn run() -> Result<()> {
    let script = verify()?;
    // Reject arbitrary sources even if the observer is invoked manually.
    let mut parent = BufReader::new(io::stdin());
    let (line, boot) = packet(&mut parent, 8 * 1024 * 1024)?.ok_or("boot missing")?;
    let case = boot["data"]["check_case"].as_str().ok_or("case")?;
    let ordered_input = input_phase(case);
    if boot["action"] != "boot"
        || boot["width"] != W
        || boot["height"] != H
        || boot["data"]["source"] != (if ordered_input { INPUT_PROBE } else { PROBE })
        || boot["data"]["name"] != NAME
    {
        return Err("boot mismatch");
    }
    let (requests, mut allowed) = expect(case)?;
    let mut child = Command::new("/bin/sh")
        .arg(script)
        .current_dir("/")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "private helper spawn")?;
    let mut input = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    let seen = Arc::new(AtomicBool::new(false));
    let marked = seen.clone();
    let commands = thread::spawn(move || {
        sink(&mut input, &line)?;
        while let Some((bytes, cmd)) = packet(&mut parent, 8 * 1024 * 1024)? {
            match cmd["action"].as_str() {
                Some("reply" | "emit" | "key" | "input") => {
                    let index = allowed
                        .iter()
                        .position(|v| v == &cmd)
                        .ok_or("unexpected native command")?;
                    if ordered_input && index != 0 {
                        return Err("unexpected input command order");
                    }
                    allowed.remove(index);
                    sink(&mut input, &bytes)?;
                }
                Some("dispose") if allowed.is_empty()
                    && (!ordered_input || cmd == json!({"action":"dispose"})) => {
                    marked.store(true, Ordering::SeqCst);
                    sink(&mut input, &bytes)?;
                    return Ok(());
                }
                _ => return Err("unexpected synthetic command"),
            }
        }
        Err("dispose missing")
    });
    let received = frames(output, &seen, requests, case);
    if needs_kill(received) {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|_| "wait failed")?;
    helper_result(status.code(), received)?;
    commands.join().map_err(|_| "observer lost input")?
}
