//! Read ordering within one login. LoginEvents still owns the account boundary.
use crate::{Event, Sink};
use model::AppId;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub(super) struct Reads {
    next: u64,
    games: HashMap<AppId, Arc<Mutex<GameRead>>>,
}

#[derive(Default)]
struct GameRead {
    language: String,
    has_explicit_read: bool,
    list_floor: u64,
    unlock_floor: u64,
}

impl Reads {
    pub(super) fn language(&self, app: AppId) -> Option<String> {
        self.games.get(&app).map(|game| {
            game.lock().unwrap_or_else(|e| e.into_inner()).language.clone()
        })
    }

    pub(super) fn begin(&mut self, app: AppId, language: &str, watch: bool, output: &Sink) -> Sink {
        self.next += 1;
        let ticket = self.next;
        let game = self.games.entry(app).or_default().clone();
        {
            let mut state = game.lock().unwrap_or_else(|e| e.into_inner());
            if !watch || !state.has_explicit_read {
                state.language = language.to_owned();
            }
            // An explicit refresh (including on exit) fences older reads.
            // A poll can be silent or finish with just a notification first.
            if !watch {
                state.has_explicit_read = true;
                state.list_floor = ticket;
                state.unlock_floor = ticket;
            }
        }
        let output = output.clone();
        Arc::new(move |event| {
            // Serialize the decision with enqueue. No lock is held across a network call.
            let mut state = game.lock().unwrap_or_else(|e| e.into_inner());
            let floor = match &event {
                Event::Achievements { app_id, language, .. } if *app_id == app => {
                    if watch && state.has_explicit_read && language.as_str() != state.language.as_str() {
                        return;
                    }
                    &mut state.list_floor
                }
                Event::AchievementUnlocks { app_id, .. } if *app_id == app && watch => {
                    &mut state.unlock_floor
                }
                _ => return,
            };
            if ticket >= *floor {
                *floor = ticket;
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
    fn watch_notifications_do_not_replace_the_active_page_locale_or_list() {
        let (tx, rx) = std::sync::mpsc::channel();
        let output: Sink = Arc::new(move |event| tx.send(event).unwrap());
        let mut reads = Reads::default();
        let old_watch = reads.begin(7, "english", true, &output);
        assert_eq!(reads.language(7).as_deref(), Some("english"));
        let page = reads.begin(7, "german", false, &output);
        let watch = reads.begin(7, "english", true, &output);
        let list = |language: &str| Event::Achievements {
            app_id: 7, language: language.into(), result: Ok(Vec::new()),
        };
        let unlocks = || Event::AchievementUnlocks {
            app_id: 7, since: 42, achievements: Vec::new(),
        };

        old_watch(unlocks());
        assert!(rx.try_recv().is_err());
        watch(unlocks());
        watch(list("english"));
        page(list("german"));
        assert!(matches!(rx.try_recv(), Ok(Event::AchievementUnlocks { since: 42, .. })));
        assert!(matches!(rx.try_recv(), Ok(Event::Achievements { language, .. }) if language == "german"));
        assert!(rx.try_recv().is_err());
        assert_eq!(reads.language(7).as_deref(), Some("german"));

        // A newer full snapshot in the current locale still wins.
        let page = reads.begin(7, "german", false, &output);
        let watch = reads.begin(7, "german", true, &output);
        watch(list("german"));
        page(list("german"));
        assert!(matches!(rx.try_recv(), Ok(Event::Achievements { language, .. }) if language == "german"));
        assert!(rx.try_recv().is_err());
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
