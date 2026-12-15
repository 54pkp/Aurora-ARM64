//! User-visible, account-local downloads awaiting an explicit decision.
//! Worker failures enter here only via Failure.storage. Persisted text is
//! display-only and never authorizes a retry.
use super::{AppId, InstallRequest, odin::Target};
use local::odin_storage::StorageError;
use serde_json::Value;
use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Review,
    Confirm,
    AskRemove,
    Remove,
    Back,
}

#[derive(Clone, Debug)]
pub enum Reason {
    Saved,
    Paused,
    Legacy,
    Storage(String),
    NotReady,
}

#[derive(Clone, Debug)]
pub enum Step {
    Idle,
    Review(Target),
    Removing,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub request: InstallRequest,
    pub reason: Reason,
    pub step: Step,
    pub row_id: u64,
    pub ticket: u64,
    pub commit_failed: bool,
}

fn ticket() -> u64 {
    // Process-wide, never persisted. A stale button cannot act on a new
    // session's download even for the same account and app.
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Debug, Default)]
pub struct Queue {
    pub rows: Vec<Row>,
    pub paused: Option<(AppId, StorageError)>,
    pub unsaved: bool,
    pub unreadable: bool,
    pub damaged: bool,
    dismissed: BTreeSet<AppId>,
    unknown: Vec<Value>,
}

impl Queue {
    pub fn has(&self, id: AppId) -> bool {
        self.rows.iter().any(|row| row.request.app_id == id)
    }

    pub fn skip_auto(&self, id: AppId) -> bool {
        self.has(id) || self.dismissed.contains(&id) || self.unreadable
    }

    pub(crate) fn admit(&mut self, id: AppId, automatic: bool) -> bool {
        if self.has(id) || (automatic && self.skip_auto(id)) {
            return false;
        }
        self.dismissed.remove(&id);
        true
    }

    pub(crate) fn dismiss(&mut self, id: AppId) {
        self.dismissed.insert(id);
    }

    pub(crate) fn hold(&mut self, request: InstallRequest, reason: Reason) {
        let reason = if request.target.is_none() { Reason::Legacy } else { reason };
        let row_id = ticket();
        self.rows.push(Row { request, reason, step: Step::Idle, row_id, ticket: row_id, commit_failed: false });
    }

    pub(crate) fn load(input: std::io::Result<Vec<u8>>) -> Self {
        match input {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Ok(bytes) => Self::decode(&bytes).unwrap_or_else(|| Self { unreadable: true, ..Self::default() }),
            _ => Self { unreadable: true, ..Self::default() },
        }
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let mut state = Self::default();
        for item in serde_json::from_slice::<Vec<Value>>(bytes).ok()? {
            if let Some(id) = item.get("skip_auto").and_then(Value::as_u64).and_then(|id| AppId::try_from(id).ok()) {
                if item.as_object().is_some_and(|obj| obj.len() == 1) {
                    state.dismiss(id);
                    continue;
                }
            }
            let request = serde_json::from_value::<InstallRequest>(item.clone()).or_else(|e| {
                // Old or unreadable identity: keep the request, never guess
                // whether the original was a new install or an update.
                let mut fallback = item.clone();
                fallback.as_object_mut().ok_or(e)?.remove("target");
                serde_json::from_value(fallback)
            });
            let Ok(req) = request else {
                state.damaged = true;
                state.unknown.push(item);
                continue;
            };
            let reason = match item.get("held") {
                None if req.target.as_ref().is_some_and(Target::restorable) => Reason::Saved,
                None => Reason::Storage(StorageError::ConfirmationRequired.to_string()),
                Some(value) if value == "paused" => Reason::Paused,
                Some(value) if value == "waiting" => Reason::NotReady,
                Some(value) => Reason::Storage(value.as_str().map(str::to_owned)
                    .unwrap_or_else(|| StorageError::ConfirmationRequired.to_string())),
            };
            state.hold(req, reason);
        }
        Some(state)
    }

    pub(crate) fn encode(&self, active: Option<&InstallRequest>, paused: bool, queue: &VecDeque<InstallRequest>) -> std::io::Result<Vec<u8>> {
        if self.unreadable {
            return Err(std::io::Error::other("refusing to replace an unreadable queue"));
        }
        let mut list = Vec::new();
        if let Some(req) = active {
            let mut item = serde_json::to_value(req)?;
            if paused {
                item["held"] = "paused".into();
            }
            list.push(item);
        }
        for req in queue {
            list.push(serde_json::to_value(req)?);
        }
        for row in &self.rows {
            let mut item = serde_json::to_value(&row.request)?;
            match &row.reason {
                Reason::Saved if matches!(row.step, Step::Idle) => {}
                Reason::Paused => item["held"] = "paused".into(),
                Reason::Storage(reason) => item["held"] = reason.clone().into(),
                _ => item["held"] = "waiting".into(),
            }
            list.push(item);
        }
        for id in &self.dismissed {
            list.push(serde_json::json!({"skip_auto": id}));
        }
        list.extend_from_slice(&self.unknown);
        Ok(serde_json::to_vec_pretty(&list)?)
    }

    pub(crate) fn restore(&mut self, queue: &mut VecDeque<InstallRequest>, eligible: impl Fn(AppId) -> bool) {
        for mut row in std::mem::take(&mut self.rows) {
            if matches!(row.reason, Reason::Saved) && matches!(row.step, Step::Idle) {
                if eligible(row.request.app_id) && !self.skip_auto(row.request.app_id)
                    && !queue.iter().any(|q| q.app_id == row.request.app_id)
                {
                    queue.push_back(row.request);
                    continue;
                }
                row.reason = Reason::NotReady;
            }
            self.rows.push(row);
        }
    }

    pub(crate) fn reject_commit(&mut self, key: u64) {
        if let Some(row) = self.rows.iter_mut().find(|row| row.ticket == key) {
            row.ticket = ticket();
            row.commit_failed = true;
        }
    }

    // The caller durably commits a changed queue before dispatching the worker.
    pub(crate) fn resolve(&mut self, key: u64, action: Action, ready: bool, queue: &mut VecDeque<InstallRequest>) -> bool {
        let Some(index) = self.rows.iter().position(|r| r.ticket == key) else { return false };
        let row = &mut self.rows[index];
        let id = row.request.app_id;
        match (action, &row.step) {
            (Action::AskRemove, Step::Idle) => row.step = Step::Removing,
            (Action::Back, _) => row.step = Step::Idle,
            (Action::Remove, Step::Removing) => {
                self.rows.remove(index);
                self.dismiss(id);
                return true;
            }
            (Action::Review, Step::Idle) if row.request.target.is_some() => {
                if !ready {
                    row.reason = Reason::NotReady;
                } else {
                    match Target::review(&row.request) {
                        Ok(candidate) => row.step = Step::Review(candidate),
                        Err(e) => row.reason = Reason::Storage(e.to_string()),
                    }
                }
            }
            (Action::Confirm, Step::Review(candidate)) => {
                if !ready || queue.iter().any(|q| q.app_id == id) {
                    row.reason = Reason::NotReady;
                } else if let Err(e) = candidate.check(id) {
                    row.reason = Reason::Storage(e.to_string());
                } else {
                    row.request.target = Some(candidate.clone());
                    queue.push_back(self.rows.remove(index).request);
                    self.dismissed.remove(&id);
                    return true;
                }
                row.step = Step::Idle;
            }
            _ => return false,
        }
        row.commit_failed = false;
        row.ticket = ticket();
        false
    }
}
