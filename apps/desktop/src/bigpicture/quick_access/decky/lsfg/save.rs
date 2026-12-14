//! Keep the Decky network session and the local profile transaction separate.
//! A save starts only on explicit confirmation. It finishes independently of
//! the drawer's lifetime so a close never interrupts a multi-file update.
use super::{super::loader, VERSION};
use crate::bigpicture::Frame;
use i18n::t;
use serde::Deserialize;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};

const PROGRAM: &str = include_str!("apply_profile.py");

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Saved,
    Changed,
    Unsupported,
    Runtime,
    Busy,
    Unverified,
    Failure,
    Partial,
}

impl Outcome {
    pub(super) fn text(self) -> &'static str {
        match self {
            Self::Saved => t!("Saved. Some changes require restarting the game."),
            Self::Changed => t!("Settings changed elsewhere. Review the latest values before editing."),
            Self::Unsupported => t!("The plugin or profile format changed. Nothing was saved."),
            Self::Runtime => t!("The Vulkan layer registration does not match the active runtime."),
            Self::Busy => t!("Another save is in progress. Try again later."),
            Self::Unverified => t!("Could not verify the loaded plugin. Nothing was saved."),
            Self::Failure => t!("Could not save. Check the plugin and file permissions."),
            Self::Partial => t!("Could not confirm all files. Check the plugin settings before playing."),
        }
    }
}

fn verified(list: &[loader::Loaded]) -> bool {
    let mut matches = list.iter().filter(|p| p.name == "LSFG-VK + SGSR");
    matches!(matches.next(), Some(p) if !p.disabled && p.version.as_deref() == Some(VERSION)) && matches.next().is_none()
}

pub(super) fn start(f: &Frame<'_>, ctx: egui::Context, request: Vec<u8>) -> Receiver<Outcome> {
    let (tx, rx) = mpsc::channel();
    if f.app.demo || !super::super::dedicated_session() || request.is_empty() || request.len() > 4096 {
        let _ = tx.send(Outcome::Unverified);
        return rx;
    }
    f.app._rt.spawn(async move {
        let result = match loader::list().await {
            Ok(list) if verified(&list) => tokio::task::spawn_blocking(move || run(&request).unwrap_or(Outcome::Partial))
                .await
                .unwrap_or(Outcome::Partial),
            _ => Outcome::Unverified,
        };
        if tx.send(result).is_ok() {
            ctx.request_repaint();
        }
    });
    rx
}

fn run(request: &[u8]) -> Option<Outcome> {
    let dirs = directories::BaseDirs::new()?;
    let mut child = Command::new("/usr/bin/python3")
        .env_clear()
        .env("PATH", "/usr/bin")
        .env("LC_ALL", "C.UTF-8")
        .env("HOME", dirs.home_dir())
        .current_dir("/")
        .args(["-I", "-S", "-B", "-c", PROGRAM])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let sent = child.stdin.take().is_some_and(|mut w| w.write_all(request).is_ok());
    let output = child.wait_with_output().ok()?;
    if !sent || output.stdout.len() > 256 {
        return None;
    }
    Some(decode(output.status.code(), &output.stdout))
}

fn decode(code: Option<i32>, body: &[u8]) -> Outcome {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reply {
        status: String,
        count: Option<u16>,
    }
    let Ok(reply) = serde_json::from_slice::<Reply>(body) else {
        return Outcome::Partial;
    };
    match (code, reply.status.as_str(), reply.count) {
        (Some(0), "saved", Some(0..=1027)) => Outcome::Saved,
        (Some(1), "version" | "legacy", None) => Outcome::Unsupported,
        (Some(1), "runtime", None) => Outcome::Runtime,
        (Some(1), "stale", None) => Outcome::Changed,
        (Some(1), "busy", None) => Outcome::Busy,
        (Some(1), "io" | "owner" | "file" | "invalid" | "missing" | "verify" | "environment", None) => Outcome::Failure,
        _ => Outcome::Partial,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn save_requires_one_exact_live_plugin() {
        let mut p = loader::Loaded {
            name: "LSFG-VK + SGSR".into(),
            version: Some(VERSION.into()),
            disabled: false,
        };
        assert!(!verified(&[]));
        assert!(verified(std::slice::from_ref(&p)));
        p.disabled = true;
        assert!(!verified(std::slice::from_ref(&p)));
        p.disabled = false;
        p.version = None;
        assert!(!verified(&[p]));
    }

    #[test]
    fn unknown_or_truncated_result_never_claims_success() {
        let ok = br#"{"status":"saved","count":3}"#;
        assert_eq!(decode(Some(0), ok), Outcome::Saved);
        assert_eq!(decode(None, ok), Outcome::Partial);
        assert_eq!(decode(Some(1), ok), Outcome::Partial);
        assert_eq!(decode(Some(0), br#"{"status":"saved"}"#), Outcome::Partial);
        assert_eq!(decode(Some(1), br#"{"status":"stale"}"#), Outcome::Changed);
        assert_eq!(decode(Some(1), br#"{"status":"partial"}"#), Outcome::Partial);
    }
}
