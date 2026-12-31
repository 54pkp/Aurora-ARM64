//! The existing sync worker can continue only on the original live copy.
use super::{Connection, Sink};
use crate::{Event, WorkshopMutationTicket, workshop::{self, SyncBlock, SyncCopy, SyncTicket, SyncTrigger}};
use model::{AppId, SteamId};
use std::{path::PathBuf, sync::{Arc, Weak}, time::Instant};

pub(super) struct Worker {
    pub(super) connection: Connection,
    pub(super) owner: SteamId,
    pub(super) epoch: u64,
    pub(super) cell: u32,
    pub(super) steam_root: Option<PathBuf>,
    pub(super) options: workshop::SyncOptions,
    pub(super) source: Weak<super::login_events::LoginEvents>,
    pub(super) item_attempt: Option<workshop::ItemAttempt>,
}

impl Worker {
    async fn copy(&self, app: AppId) -> Result<SyncCopy, SyncBlock> {
        let root = self.steam_root.clone().filter(|p| p.is_absolute()).ok_or(SyncBlock::ScanUnknown)?;
        if self.source.strong_count() == 0 { return Err(SyncBlock::Unconfirmed); }
        match tokio::time::timeout(workshop::SYNC_PROBE_TIMEOUT, tokio::task::spawn_blocking(move || {
            SyncCopy::scan(&root, app)
        })).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) | Err(_) => Err(SyncBlock::ScanUnknown),
        }
    }

    pub(super) async fn automatic_ticket(&self, app: AppId, parent: Option<WorkshopMutationTicket>)
        -> Option<SyncTicket>
    {
        // Observe before Subscribe; never adopt a different copy after it.
        let start = Instant::now();
        let copy = self.copy(app).await;
        match parent {
            Some(parent) => SyncTicket::subscription(self.owner, self.epoch, app, parent, copy, start),
            None => SyncTicket::issue(self.owner, self.epoch, app, SyncTrigger::LegacyItem, copy, start),
        }
    }

    pub(super) async fn legacy_manual(self, app: AppId, output: Sink) {
        let start = Instant::now();
        let copy = self.copy(app).await;
        let Some(ticket) = SyncTicket::issue(self.owner, self.epoch, app,
            SyncTrigger::LegacyManual, copy, start) else {
            output(Event::WorkshopSync { app_id: app, result: Err(SyncBlock::Unconfirmed.message().into()) });
            return;
        };
        self.run(ticket, None, output).await;
    }

    pub(super) fn item_live(&self) -> bool { self.item_attempt.as_ref().is_none_or(|a| a.live()) }

    fn emit(&self, emit: impl FnOnce()) {
        match &self.item_attempt { Some(attempt) => attempt.emit(emit), None => emit() }
    }

    pub(super) async fn run(self, ticket: SyncTicket, item: Option<u64>, output: Sink) {
        let _writer = match &self.item_attempt { Some(attempt) => Some(attempt.writer().await), None => None };
        if !self.item_live() { return; }
        if matches!(ticket.trigger(), SyncTrigger::Subscription(_)) {
            self.emit(|| output(Event::WorkshopSyncStarted { ticket: ticket.clone() }));
        }
        let result = self.result(&ticket, item).await;
        self.emit(|| {
            if ticket.trigger().is_native() {
                output(Event::WorkshopSyncScoped { ticket, result });
            } else {
                output(Event::WorkshopSync { app_id: ticket.app_id(),
                    result: result.map_err(|block| block.message().into()) });
            }
        });
    }

    async fn result(&self, ticket: &SyncTicket, item: Option<u64>) -> workshop::SyncResult {
        if !ticket.matches_session(self.owner, self.epoch) || self.source.strong_count() == 0
            || !ticket.trigger().accepts(item) || ticket.expired(Instant::now()) {
            return Err(SyncBlock::Unconfirmed);
        }
        let original = ticket.copy()?.clone();
        let current = self.copy(ticket.app_id()).await?;
        if current != original { return Err(SyncBlock::Stale); }
        let source = self.source.clone();
        let app = ticket.app_id();
        let display_ticket = ticket.clone();
        let ticket = ticket.clone();
        let root = self.steam_root.clone().ok_or(SyncBlock::ScanUnknown)?;
        let same_copy = original.clone();
        let gate = workshop::SyncGate::new(Arc::new(move || {
            if source.strong_count() == 0 || ticket.expired(Instant::now()) {
                return Err(SyncBlock::Unconfirmed);
            }
            ticket.copy()?.recheck()
        })).with_scan(Arc::new(move || {
            if SyncCopy::scan(&root, app)? != same_copy { return Err(SyncBlock::Stale); }
            Ok(())
        })).with_item(self.item_attempt.as_ref()).with_readback(display_ticket, current);
        workshop::sync_guarded(&self.connection, self.owner, app, original.library(),
            self.cell, item.into_iter().collect(), self.options.clone(), &gate).await
    }
}
