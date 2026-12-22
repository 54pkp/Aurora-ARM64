//! Read ordering within one login. LoginEvents still owns the account boundary.
use crate::{Event, Sink};
use model::AppId;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub(super) struct Reads {
    next: u64,
    games: HashMap<AppId, (String, Arc<Mutex<u64>>)>,
}

impl Reads {
    pub(super) fn language(&self, app: AppId) -> Option<String> {
        self.games.get(&app).map(|(language, _)| language.clone())
    }

    pub(super) fn begin(&mut self, app: AppId, language: &str, watch: bool, output: &Sink) -> Sink {
        self.next += 1;
        let ticket = self.next;
        let (last, floor) = self.games.entry(app).or_default();
        *last = language.to_owned();
        // A poll without new unlocks produces no list. Don't cancel an open page for it.
        if !watch {
            *floor.lock().unwrap_or_else(|e| e.into_inner()) = ticket;
        }
        let floor = floor.clone();
        let output = output.clone();
        Arc::new(move |event| {
            match &event {
                Event::Achievements { app_id, .. } | Event::AchievementUnlocks { app_id, .. } if *app_id == app => {}
                _ => return,
            }
            // Serialize the decision with enqueue. No lock is held across a network call.
            let mut latest = floor.lock().unwrap_or_else(|e| e.into_inner());
            if ticket >= *latest {
                *latest = ticket;
                output(event);
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_supersedes_only_its_game_and_silent_polls_do_not_cancel_the_page() {
        let (tx, rx) = std::sync::mpsc::channel();
        let sink: Sink = Arc::new(move |event| tx.send(event).unwrap());
        let mut reads = Reads::default();
        let old = reads.begin(7, "schinese", false, &sink);
        let other = reads.begin(8, "french", false, &sink);
        let _poll = reads.begin(8, "french", true, &sink);
        let refresh = reads.begin(7, "schinese", false, &sink);
        let reply = |app_id| Event::Achievements { app_id, language: "english".into(), result: Ok(Vec::new()) };
        old(reply(7));
        refresh(reply(8));
        other(reply(8));
        refresh(reply(7));
        old(reply(7));
        assert!(matches!(rx.try_recv(), Ok(Event::Achievements { app_id: 8, .. })));
        assert!(matches!(rx.try_recv(), Ok(Event::Achievements { app_id: 7, .. })));
        assert!(rx.try_recv().is_err());
        assert_eq!(reads.language(7).as_deref(), Some("schinese"));
        assert!(reads.language(9).is_none());
    }

    #[test]
    fn failed_refresh_and_late_results_preserve_cached_rows_and_totals() {
        let (tx, rx) = std::sync::mpsc::channel();
        let output: Sink = Arc::new(move |event| tx.send(event).unwrap());
        let mut state = crate::State::default();
        let mut reads = Reads::default();
        let old = reads.begin(7, "english", false, &output);
        old(Event::Achievements { app_id: 7, language: "english".into(), result: Ok(vec![
            model::Achievement { name: "Cached fixture".into(), unlocked: true, ..Default::default() }
        ]) });
        state.apply(&rx.try_recv().unwrap());
        let refresh = reads.begin(7, "english", false, &output);
        refresh(Event::Achievements { app_id: 7, language: "english".into(), result: Err("timeout".into()) });
        state.apply(&rx.try_recv().unwrap());
        old(Event::Achievements { app_id: 7, language: "english".into(), result: Ok(vec![]) });
        assert!(rx.try_recv().is_err());
        state.apply(&Event::AchievementProgress(vec![(7, 0, 0), (8, 2, 3)]));
        assert!(state.achievement_refresh_failed.contains(&7));
        assert!(matches!(state.achievement_list.get(&7), Some(Ok(rows)) if rows.len() == 1 && rows[0].name == "Cached fixture"));
        assert_eq!(state.achievements.get(&7), Some(&(1, 1)));
        assert_eq!(state.achievements.get(&8), Some(&(2, 3)));
    }

    #[test]
    fn cached_achievements_survive_offline_refresh_error_and_zero_list_is_safe() {
        let mut state = crate::State::default();
        let rows = vec![
            model::Achievement {
                name: "First".into(),
                description: "Done".into(),
                unlocked: true,
                hidden: false,
                ..Default::default()
            },
            model::Achievement {
                name: "Secret".into(),
                description: "Spoiler".into(),
                unlocked: false,
                hidden: true,
                ..Default::default()
            },
        ];
        state.apply(&Event::Achievements {
            app_id: 570,
            language: "english".into(),
            result: Ok(rows.clone()),
        });
        assert_eq!(state.achievements.get(&570), Some(&(1, 2)));
        assert!(!state.achievement_refresh_failed.contains(&570));

        // Offline/network refresh failure keeps the cached achievement list readable.
        state.apply(&Event::Achievements {
            app_id: 570,
            language: "english".into(),
            result: Err("offline".into()),
        });
        assert!(state.achievement_refresh_failed.contains(&570));
        assert_eq!(state.achievements.get(&570), Some(&(1, 2)));
        assert!(matches!(state.achievement_list.get(&570), Some(Ok(list)) if list.len() == 2));

        // Zero-achievement game records (0, 0) cleanly without errors.
        state.apply(&Event::Achievements {
            app_id: 730,
            language: "english".into(),
            result: Ok(Vec::new()),
        });
        assert_eq!(state.achievements.get(&730), Some(&(0, 0)));
        assert!(matches!(state.achievement_list.get(&730), Some(Ok(list)) if list.is_empty()));
    }
}
