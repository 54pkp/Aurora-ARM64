//! Observe the original wire, preserving every byte and line boundary.
//! Exit successfully only on an actual command + JS onDismount + clean exit.
use crate::{CALL, CANCEL, CLOSED, NORMAL, SERVICE};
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
    if n > cap || bytes.last() != Some(&b'\n') {
        return Err("wire length");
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

fn frames(
    stdout: std::process::ChildStdout,
    seen: &AtomicBool,
    requests: Vec<Value>,
) -> Result<()> {
    let mut remaining = requests.into_iter();
    let mut reader = BufReader::new(stdout);
    let mut output = io::stdout().lock();
    let (mut unmounted, mut mounted) = (0, 0);
    while let Some((line, pkt)) = packet(&mut reader, 192 * 1024 * 12 + 1)? {
        if matches!(pkt["type"].as_str(), Some("call" | "service" | "cancel"))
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
            if pkt != json!({"type":"disposed","dismounted":true,"revoked":null}) {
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
        return Err("missing lifecycle event");
    }
    Ok(())
}

pub fn run() -> Result<()> {
    let script = verify()?;
    // Reject arbitrary sources even if the observer is invoked manually.
    let mut parent = BufReader::new(io::stdin());
    let (line, boot) = packet(&mut parent, 8 * 1024 * 1024)?.ok_or("boot missing")?;
    if boot["action"] != "boot"
        || boot["width"] != W
        || boot["height"] != H
        || boot["data"]["source"] != PROBE
        || boot["data"]["name"] != NAME
    {
        return Err("boot mismatch");
    }
    let (requests, mut allowed) = expect(boot["data"]["check_case"].as_str().ok_or("case")?)?;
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
                Some("reply" | "emit" | "key") => {
                    let index = allowed
                        .iter()
                        .position(|v| v == &cmd)
                        .ok_or("unexpected native command")?;
                    allowed.swap_remove(index);
                    sink(&mut input, &bytes)?;
                }
                Some("dispose") if allowed.is_empty() => {
                    marked.store(true, Ordering::SeqCst);
                    sink(&mut input, &bytes)?;
                    return Ok(());
                }
                _ => return Err("unexpected synthetic command"),
            }
        }
        Err("dispose missing")
    });
    let received = frames(output, &seen, requests);
    if received.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|_| "wait failed")?;
    received?;
    if !status.success() {
        return Err("private helper exit");
    }
    commands.join().map_err(|_| "observer lost input")?
}
