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
    has_explicit_language: bool,
    list_floor: u64,
    unlock_floor: u64,
}

impl GameRead {
    fn begin(&mut self, ticket: u64, language: &str, watch: bool) {
        let named = !language.trim().is_empty();
        // An unnamed schema is a fallback, not proof of any named locale.
        // Before a named page establishes ownership, a named watch can own it.
        if (named || self.language.trim().is_empty()) && (!watch || !self.has_explicit_language) {
            let changed = self.language != language;
            if changed {
                self.language = language.to_owned();
            }
            // A locale change also fences an A -> B -> A switch with silent
            // watches. A silent watch in the same locale doesn't fence a page.
            if changed || !watch {
                self.list_floor = ticket;
            }
            if !watch && named {
                self.has_explicit_language = true;
            }
        }
        // Keep explicit (including exit) notification fencing independent of
        // the list locale. A watch may deliver only an unlock notification.
        if !watch {
            self.unlock_floor = ticket;
        }
    }
}

impl Reads {
    /// Fence all reads from the retired transport, not the locale chosen by this login.
    pub(super) fn retire(&mut self) {
        self.next += 1;
        for game in self.games.values() {
            let mut state = game.lock().unwrap_or_else(|e| e.into_inner());
            state.list_floor = self.next;
            state.unlock_floor = self.next;
        }
    }

    pub(super) fn language(&self, app: AppId) -> Option<String> {
        self.games.get(&app).map(|game| {
            game.lock().unwrap_or_else(|e| e.into_inner()).language.clone()
        })
    }

    pub(super) fn begin(&mut self, app: AppId, language: &str, watch: bool, output: &Sink) -> Sink {
        self.next += 1;
        let ticket = self.next;
        let game = self.games.entry(app).or_default().clone();
        game.lock().unwrap_or_else(|e| e.into_inner()).begin(ticket, language, watch);
        let requested_language = language.to_owned();
        let output = output.clone();
        Arc::new(move |event| {
            // Serialize the decision with enqueue. No lock is held across a network call.
            let mut state = game.lock().unwrap_or_else(|e| e.into_inner());
            let floor = match &event {
                Event::Achievements { app_id, language, .. } if *app_id == app => {
                    if language != &requested_language || language != &state.language {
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
        let reply = |app_id, language: &str| Event::Achievements {
            app_id, language: language.into(), result: Ok(Vec::new()),
        };
        old(reply(7, "schinese"));
        refresh(reply(8, "schinese"));
        other(reply(8, "french"));
        refresh(reply(7, "schinese"));
        old(reply(7, "schinese"));
        assert!(matches!(rx.try_recv(), Ok(Event::Achievements { app_id: 8, language, .. }) if language == "french"));
        assert!(matches!(rx.try_recv(), Ok(Event::Achievements { app_id: 7, language, .. }) if language == "schinese"));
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
    fn w53_reconnect_retires_in_flight_achievement_reads_and_preserves_exit_locale() {
        let (tx, rx) = std::sync::mpsc::channel();
        let output: Sink = Arc::new(move |event| tx.send(event).unwrap());
        let mut reads = Reads::default();
        let mut stale = vec![];
        for (id, lang) in [(7, "schinese"), (8, "german")] {
            stale.push((id, lang, reads.begin(id, lang, false, &output), reads.begin(id, lang, true, &output)));
        }
        reads.retire();
        for (id, lang, page, watch) in stale {
            for old in [page, watch] {
                for result in [Err("old transport".into()), Ok(vec![])] {
                    old(Event::Achievements { app_id: id, language: lang.into(), result });
                }
                old(Event::AchievementUnlocks { app_id: id, since: 10, achievements: vec![] });
            }
            assert!(rx.try_recv().is_err());
            let exit_locale = reads.language(id).unwrap();
            assert_eq!(exit_locale, lang);
            reads.begin(id, &exit_locale, false, &output)(Event::Achievements {
                app_id: id, language: lang.into(), result: Ok(vec![]),
            });
            assert!(matches!(rx.try_recv(), Ok(Event::Achievements { app_id, result: Ok(rows), .. }) if app_id == id && rows.is_empty()));
            assert!(rx.try_recv().is_err());
        }
    }

    fn localized_fixture(language: &str) -> Event {
        Event::Achievements {
            app_id: 7,
            language: language.into(),
            result: Ok(vec![model::Achievement {
                name: format!("{language} fixture"),
                unlocked: true,
                ..Default::default()
            }]),
        }
    }

    #[test]
    fn switching_watch_locale_fences_old_lists_even_when_a_locale_returns() {
        let (tx, rx) = std::sync::mpsc::channel();
        let output: Sink = Arc::new(move |event| tx.send(event).unwrap());
        let mut reads = Reads::default();

        let first_a = reads.begin(7, "english", true, &output);
        let second_a = reads.begin(7, "english", true, &output);
        let b = reads.begin(7, "schinese", true, &output);
        first_a(localized_fixture("english"));
        assert!(rx.try_recv().is_err());
        assert_eq!(reads.language(7).as_deref(), Some("schinese"));

        let newest_a = reads.begin(7, "english", true, &output);
        let _silent = reads.begin(7, "english", true, &output);
        second_a(localized_fixture("english"));
        b(localized_fixture("schinese"));
        assert!(rx.try_recv().is_err());
        newest_a(localized_fixture("english"));
        assert!(matches!(rx.try_recv(), Ok(Event::Achievements { language, .. }) if language == "english"));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn unnamed_reads_neither_replace_a_named_list_nor_cancel_its_pending_refresh() {
        let (tx, rx) = std::sync::mpsc::channel();
        let output: Sink = Arc::new(move |event| tx.send(event).unwrap());
        let mut state = crate::State::default();
        let mut reads = Reads::default();
        let cached = reads.begin(7, "german", true, &output);
        cached(localized_fixture("german"));
        state.apply(&rx.try_recv().unwrap());

        let named = reads.begin(7, "german", false, &output);
        let unnamed = reads.begin(7, "", false, &output);
        let watch = reads.begin(7, " ", true, &output);
        for (sink, language) in [(unnamed, ""), (watch, " ")] {
            sink(Event::Achievements { app_id: 7, language: language.into(), result: Ok(Vec::new()) });
        }
        assert!(rx.try_recv().is_err());
        assert_eq!(reads.language(7).as_deref(), Some("german"));
        assert_eq!(state.achievements.get(&7), Some(&(1, 1)));
        named(localized_fixture("german"));
        state.apply(&rx.try_recv().unwrap());
        assert_eq!(state.achievements.get(&7), Some(&(1, 1)));
        assert!(!state.achievement_refresh_failed.contains(&7));
    }

    #[test]
    fn first_unnamed_page_can_publish_its_real_empty_list_without_pinning_the_locale() {
        let (tx, rx) = std::sync::mpsc::channel();
        let output: Sink = Arc::new(move |event| tx.send(event).unwrap());
        let mut reads = Reads::default();
        let unnamed = reads.begin(7, "", false, &output);
        let older_watch = reads.begin(7, "", true, &output);
        unnamed(Event::Achievements { app_id: 7, language: String::new(), result: Ok(Vec::new()) });
        assert!(matches!(rx.try_recv(), Ok(Event::Achievements { language, result: Ok(rows), .. }) if language.is_empty() && rows.is_empty()));
        assert_eq!(reads.language(7).as_deref(), Some(""));

        let named = reads.begin(7, "french", true, &output);
        older_watch(localized_fixture(""));
        assert!(rx.try_recv().is_err());
        named(localized_fixture("french"));
        assert!(matches!(rx.try_recv(), Ok(Event::Achievements { language, .. }) if language == "french"));
        assert_eq!(reads.language(7).as_deref(), Some("french"));
    }

    #[test]
    fn failed_language_switch_keeps_stats_until_the_current_visit_replies() {
        let (tx, rx) = std::sync::mpsc::channel();
        let output: Sink = Arc::new(move |event| tx.send(event).unwrap());
        let mut state = crate::State::default();
        let mut reads = Reads::default();
        reads.begin(7, "english", false, &output)(localized_fixture("english"));
        state.apply(&rx.try_recv().unwrap());
        let late = reads.begin(7, "english", false, &output);
        let failed = reads.begin(7, "french", false, &output);
        failed(Event::Achievements { app_id: 7, language: "french".into(), result: Err("timeout".into()) });
        state.apply(&rx.try_recv().unwrap());
        assert!(state.achievement_refresh_failed.contains(&7));
        assert_eq!(state.achievements.get(&7), Some(&(1, 1)));

        let reopened = reads.begin(7, "french", false, &output);
        late(localized_fixture("english"));
        reopened(localized_fixture("english"));
        assert!(rx.try_recv().is_err());
        reopened(localized_fixture("french"));
        state.apply(&rx.try_recv().unwrap());
        assert!(!state.achievement_refresh_failed.contains(&7));
        assert_eq!(state.achievements.get(&7), Some(&(1, 1)));
        assert!(matches!(state.achievement_list.get(&7), Some(Ok(rows)) if rows[0].name == "french fixture"));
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
