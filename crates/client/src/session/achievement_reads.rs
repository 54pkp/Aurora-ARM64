//! Read ordering within one login. LoginEvents still owns the account boundary.
use crate::{Event, Sink};
use model::{AppId, SteamId};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

type FriendKey = (SteamId, AppId);
// Entries describe outstanding workers only; completion and transport
// retirement remove them. Cache eviction must not cancel another friend's read.
type FriendTurns = HashMap<FriendKey, u64>;

#[derive(Default)]
pub(super) struct Reads {
    next: u64,
    games: HashMap<AppId, Arc<Mutex<GameRead>>>,
    friends: Arc<Mutex<FriendTurns>>,
}

#[derive(Default)]
struct GameRead {
    language: String,
    has_explicit_language: bool,
    unlock_language: Option<String>,
    list_floor: u64,
    unlock_floor: u64,
}

impl GameRead {
    fn begin(&mut self, ticket: u64, language: &str, watch: bool) {
        let named = !language.trim().is_empty();
        let mut locale_changed = false;
        // An unnamed schema is a fallback, not proof of any named locale.
        // Before a named page establishes ownership, a named watch can own it.
        if (named || self.language.trim().is_empty()) && (!watch || !self.has_explicit_language) {
            let changed = self.language != language;
            locale_changed = changed;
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
        // Page and unlock locales are independent: an already-issued poll in
        // the same locale survives a list refresh, but changing or losing
        // locale authority must not grant an older-language notification.
        if watch {
            if locale_changed || self.unlock_language.as_deref() != Some(language) {
                self.unlock_floor = ticket;
                self.unlock_language = Some(language.to_owned());
            }
        } else if locale_changed || self.language != language
            || self.unlock_language.as_deref().is_some_and(|old| old != language) {
            self.unlock_floor = ticket;
            self.unlock_language = None;
        }
    }
}

impl Reads {
    /// Fence all reads from the retired transport, not the locale chosen by this login.
    pub(super) fn retire_transport(&mut self) {
        self.next += 1;
        self.friends.lock().unwrap_or_else(|e| e.into_inner()).clear();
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

    // Retire exactly the game whose real session has ended, even if its
    // final list cannot be refreshed online. No other game's ticket is affected.
    pub(super) fn retire(&mut self, app: AppId) {
        let Some(game) = self.games.get(&app) else { return; };
        self.next += 1;
        let mut state = game.lock().unwrap_or_else(|e| e.into_inner());
        state.list_floor = self.next;
        state.unlock_floor = self.next;
        state.unlock_language = None;
    }

    /// A comparison owns only its exact friend, game and language. Never
    /// infer authority from the cached tuple, or from the reply's locale alone
    /// (the same locale may be selected twice while its old RPC is pending).
    pub(super) fn begin_friend(
        &mut self, friend: SteamId, app: AppId, language: &str, output: &Sink,
    ) -> Sink {
        self.next += 1;
        let ticket = self.next;
        let key = (friend, app);
        let turns = self.friends.clone();
        turns.lock().unwrap_or_else(|e| e.into_inner()).insert(key, ticket);
        let requested_language = language.to_owned();
        let output = output.clone();
        Arc::new(move |event| {
            let Event::Hub(crate::hub::Response::Achievements { steam_id, app_id, language, .. }) = &event else {
                return;
            };
            if (*steam_id, *app_id) != key || *language != requested_language {
                return;
            }
            let mut pending = turns.lock().unwrap_or_else(|e| e.into_inner());
            if pending.get(&key) == Some(&ticket) {
                pending.remove(&key);
                output(event);
            }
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
                Event::Achievements { app_id, language, result } if *app_id == app => {
                    // A watch may certify individual unlocks without a complete
                    // list. Its incomplete result is not an explicit page failure
                    // and must not supersede an in-flight page read or retry.
                    if (watch && result.is_err())
                        || language != &requested_language
                        || language != &state.language
                    {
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
        let exit_watch = reads.begin(7, "schinese", true, &sink);
        reads.retire(7);
        let refresh = reads.begin(7, "schinese", false, &sink);
        exit_watch(Event::AchievementUnlocks { app_id: 7, since: 1, achievements: vec![] });
        assert!(rx.try_recv().is_err());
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
    fn w53_same_locale_page_refresh_keeps_unlock_watch() {
        let (tx, rx) = std::sync::mpsc::channel();
        let sink: Sink = Arc::new(move |event| tx.send(event).unwrap());
        let mut reads = Reads::default();
        // App 7 started at t=1, unlocked at 9, watch issued at 10;
        // explicit same-locale list issued at 12, watch returns at 13.
        let prior = reads.begin(7, "english", false, &sink);
        let watch = reads.begin(7, "english", true, &sink);
        let other_watch = reads.begin(8, "english", true, &sink);
        let page = reads.begin(7, "english", false, &sink);
        let unlock = |app_id| Event::AchievementUnlocks {
            app_id, since: 1, achievements: vec![(17, model::Achievement {
                name: "fixture unlock".into(), unlocked: true, unlock_time: 9,
                ..Default::default()
            })],
        };

        // Neither a list producer nor the wrong app can publish this unlock.
        page(unlock(7));
        watch(unlock(8));
        watch(localized_fixture("english"));
        prior(localized_fixture("english"));
        assert!(rx.try_recv().is_err());
        watch(unlock(7));
        page(localized_fixture("english"));
        assert!(matches!(rx.try_recv(), Ok(Event::AchievementUnlocks { app_id: 7, since: 1, achievements })
            if achievements.len() == 1 && achievements[0].0 == 17 && achievements[0].1.unlock_time == 9));
        assert!(matches!(rx.try_recv(), Ok(Event::Achievements { app_id: 7, language, .. }) if language == "english"));
        assert!(rx.try_recv().is_err());

        // A locale switch still retires the earlier watch, even on a return
        // to its old language; real exit also retires notification authority.
        let old = reads.begin(7, "english", true, &sink);
        reads.begin(7, "schinese", false, &sink)(localized_fixture("schinese"));
        assert!(matches!(rx.try_recv(), Ok(Event::Achievements { language, .. }) if language == "schinese"));
        reads.begin(7, "english", false, &sink)(localized_fixture("english"));
        assert!(matches!(rx.try_recv(), Ok(Event::Achievements { language, .. }) if language == "english"));
        old(unlock(7));
        let mismatched_watch = reads.begin(7, "french", true, &sink);
        reads.begin(7, "english", false, &sink)(localized_fixture("english"));
        assert!(matches!(rx.try_recv(), Ok(Event::Achievements { language, .. }) if language == "english"));
        mismatched_watch(unlock(7));
        let exiting = reads.begin(7, "english", true, &sink);
        reads.retire(7);
        exiting(unlock(7));
        other_watch(unlock(8));
        assert!(matches!(rx.try_recv(), Ok(Event::AchievementUnlocks { app_id: 8, .. })));
        assert!(rx.try_recv().is_err());

        let fresh = reads.begin(7, "english", true, &sink);
        let mut next = unlock(7);
        if let Event::AchievementUnlocks { since, achievements, .. } = &mut next {
            *since = 20;
            achievements[0].1.unlock_time = 21;
        }
        fresh(next);
        assert!(matches!(rx.try_recv(), Ok(Event::AchievementUnlocks { app_id: 7, since: 20, .. })));
        assert!(rx.try_recv().is_err());
        // Notification age/dedupe remain the overlay's original responsibility.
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
        reads.retire_transport();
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

    fn comparison_result(friend: SteamId, app: AppId, language: &str, token: Result<&str, &str>) -> Event {
        Event::Hub(crate::hub::Response::Achievements {
            steam_id: friend,
            app_id: app,
            language: language.to_owned(),
            result: token.map(|name| vec![model::Achievement {
                name: name.to_owned(), unlocked: true, ..Default::default()
            }]).map_err(str::to_owned),
        })
    }

    #[test]
    fn w53_friend_comparison_locale_aba_and_duplicates_cannot_replace_the_newest_read() {
        let (tx, rx) = std::sync::mpsc::channel();
        let output: Sink = Arc::new(move |event| tx.send(event).unwrap());
        let mut reads = Reads::default();
        let mut state = crate::State::default();
        let old_a = reads.begin_friend(17, 7, "english", &output);
        let b = reads.begin_friend(17, 7, "schinese", &output);
        let other_friend = reads.begin_friend(18, 7, "schinese", &output);
        let other_game = reads.begin_friend(17, 8, "english", &output);
        let mine = reads.begin(7, "schinese", false, &output);
        let new_a = reads.begin_friend(17, 7, "english", &output);

        new_a(comparison_result(18, 7, "english", Ok("wrong friend")));
        new_a(comparison_result(17, 8, "english", Ok("wrong app")));
        new_a(comparison_result(17, 7, "schinese", Ok("wrong response locale")));
        new_a(localized_fixture("english"));
        assert!(rx.try_recv().is_err(), "mismatched receipts must not consume the current read");

        new_a(comparison_result(17, 7, "english", Ok("current")));
        old_a(comparison_result(17, 7, "english", Ok("retired same language")));
        b(comparison_result(17, 7, "schinese", Err("retired language failure")));
        new_a(comparison_result(17, 7, "english", Err("duplicate terminal")));
        other_friend(comparison_result(18, 7, "schinese", Ok("other friend")));
        other_game(comparison_result(17, 8, "english", Ok("other app")));
        mine(localized_fixture("schinese"));
        for _ in 0..4 {
            state.apply(&rx.try_recv().unwrap());
        }
        assert!(rx.try_recv().is_err());
        let read = |friend, app, lang| state.hub.achievements.get(&(friend, app)).unwrap().read(lang, true);
        assert_eq!(read(17, 7, "english").unwrap().unwrap()[0].name, "current");
        assert!(read(17, 7, "schinese").is_none());
        assert_eq!(read(18, 7, "schinese").unwrap().unwrap()[0].name, "other friend");
        assert_eq!(read(17, 8, "english").unwrap().unwrap()[0].name, "other app");
        assert!(matches!(state.achievement_list.get(&7), Some(Ok(rows)) if rows[0].name == "schinese fixture"));
    }

    #[test]
    fn w53_friend_comparison_disconnect_failure_and_retry_keep_only_verified_offline_rows() {
        let (tx, rx) = std::sync::mpsc::channel();
        let output: Sink = Arc::new(move |event| tx.send(event).unwrap());
        let mut reads = Reads::default();
        let mut state = crate::State::default();
        let first = reads.begin_friend(17, 7, "english", &output);
        first(comparison_result(17, 7, "english", Ok("verified")));
        state.apply(&rx.try_recv().unwrap());
        reads.begin(7, "english", false, &output)(localized_fixture("english"));
        state.apply(&rx.try_recv().unwrap());

        let old_friend = reads.begin_friend(17, 7, "english", &output);
        let old_mine = reads.begin(7, "english", false, &output);
        reads.retire_transport(); // actor loss/offline, before waiting for reconnect
        old_friend(comparison_result(17, 7, "english", Ok("retired transport")));
        old_mine(Event::Achievements { app_id: 7, language: "english".into(), result: Ok(vec![]) });
        assert!(rx.try_recv().is_err());
        assert_eq!(state.achievements.get(&7), Some(&(1, 1)));
        reads.retire_transport(); // actor installs the replacement transport
        let failed = reads.begin_friend(17, 7, "schinese", &output);
        failed(comparison_result(17, 7, "schinese", Err("timed out")));
        state.apply(&rx.try_recv().unwrap());
        let snapshot = state.hub.achievements.get(&(17, 7)).unwrap();
        assert_eq!(snapshot.read("schinese", true).unwrap().unwrap_err(), "timed out");
        assert!(snapshot.read("english", true).is_none());
        assert!(snapshot.read("schinese", false).is_none());
        assert_eq!(snapshot.read("english", false).unwrap().unwrap()[0].name, "verified");

        let retry = reads.begin_friend(17, 7, "schinese", &output);
        old_friend(comparison_result(17, 7, "english", Ok("late old transport")));
        failed(comparison_result(17, 7, "schinese", Err("late old failure")));
        retry(comparison_result(17, 7, "schinese", Ok("fresh retry")));
        state.apply(&rx.try_recv().unwrap());
        assert!(rx.try_recv().is_err());
        let snapshot = state.hub.achievements.get(&(17, 7)).unwrap();
        assert_eq!(snapshot.read("schinese", false).unwrap().unwrap()[0].name, "fresh retry");

        for denial in ["private", "none"] {
            let allowed = reads.begin_friend(17, 7, "schinese", &output);
            allowed(comparison_result(17, 7, "schinese", Ok("new verified")));
            state.apply(&rx.try_recv().unwrap());
            reads.begin_friend(17, 7, "schinese", &output)(
                comparison_result(17, 7, "schinese", Err(denial)),
            );
            state.apply(&rx.try_recv().unwrap());
            let snapshot = state.hub.achievements.get(&(17, 7)).unwrap();
            assert_eq!(snapshot.read("schinese", true).unwrap().unwrap_err(), denial);
            assert!(snapshot.read("schinese", false).is_none(), "confirmed denial must revoke the offline snapshot");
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
    fn incomplete_watch_does_not_cancel_explicit_read_or_discard_its_unlock() {
        let (tx, rx) = std::sync::mpsc::channel();
        let output: Sink = Arc::new(move |event| tx.send(event).unwrap());
        let mut state = crate::State::default();
        let mut reads = Reads::default();
        reads.begin(7, "english", false, &output)(localized_fixture("english"));
        state.apply(&rx.try_recv().unwrap());
        let page = reads.begin(7, "english", false, &output);
        let other = reads.begin(8, "english", false, &output);
        let watch = reads.begin(7, "english", true, &output);

        // A mixed response can certify a new unlock but not a full list
        // (another active row has no unlock bit).
        watch(Event::AchievementUnlocks { app_id: 7, since: 1, achievements: vec![(11,
            model::Achievement { name: "fixture unlock".into(), unlocked: true, unlock_time: 2,
                ..Default::default() })] });
        watch(Event::Achievements { app_id: 7, language: "english".into(),
            result: Err("Achievement unlock status is incomplete.".into()) });
        assert!(matches!(rx.try_recv(), Ok(Event::AchievementUnlocks { app_id: 7, achievements, .. })
            if achievements.len() == 1 && achievements[0].0 == 11));
        assert!(rx.try_recv().is_err(), "silent watch failure must not publish a page error");

        other(Event::Achievements { app_id: 8, language: "english".into(), result: Ok(vec![
            model::Achievement { name: "english fixture".into(), ..Default::default() }
        ]) });
        page(Event::Achievements { app_id: 7, language: "english".into(), result: Ok(vec![
            model::Achievement { name: "english fixture".into(), unlocked: true, ..Default::default() },
            model::Achievement { name: "hidden fixture".into(), hidden: true, ..Default::default() },
        ]) });
        state.apply(&rx.try_recv().unwrap());
        state.apply(&rx.try_recv().unwrap());
        assert_eq!(state.achievements.get(&7), Some(&(1, 2)));
        assert_eq!(state.achievements.get(&8), Some(&(0, 1)));
        assert!(!state.achievement_refresh_failed.contains(&7));
        assert!(matches!(state.achievement_list.get(&7), Some(Ok(rows))
            if rows[1].hidden && !rows[1].unlocked));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn explicit_error_remains_visible_and_retry_survives_later_watch_error() {
        let (tx, rx) = std::sync::mpsc::channel();
        let output: Sink = Arc::new(move |event| tx.send(event).unwrap());
        let mut state = crate::State::default();
        let mut reads = Reads::default();
        let error = |message: &str| Event::Achievements {
            app_id: 7, language: "english".into(), result: Err(message.into()),
        };
        reads.begin(7, "english", false, &output)(localized_fixture("english"));
        state.apply(&rx.try_recv().unwrap());

        let retired = reads.begin(7, "english", false, &output);
        reads.retire_transport();
        reads.begin(7, "english", false, &output)(error("timeout"));
        state.apply(&rx.try_recv().unwrap());
        assert!(state.achievement_refresh_failed.contains(&7));
        assert_eq!(state.achievements.get(&7), Some(&(1, 1)));

        let retry = reads.begin(7, "english", false, &output);
        reads.begin(7, "english", true, &output)(error("incomplete status"));
        retired(error("retired transport"));
        retry(localized_fixture("english"));
        let received = rx.try_recv().unwrap();
        assert!(matches!(received, Event::Achievements { result: Ok(_), .. }));
        state.apply(&received);
        assert!(!state.achievement_refresh_failed.contains(&7));
        assert!(rx.try_recv().is_err());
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

    #[test]
    fn w53_same_game_reopen_fences_older_receipts_before_retry_returns() {
        let (tx, rx) = std::sync::mpsc::channel();
        let output: Sink = Arc::new(move |event| tx.send(event).unwrap());
        let login = super::super::login_events::LoginEvents::new(&output);
        let mut state = crate::State::default();
        let mut reads = Reads::default();
        let reply = |app_id, language: &str, result| Event::Achievements {
            app_id, language: language.into(), result,
        };
        let named = |name: &str| Ok(vec![model::Achievement {
            name: name.into(), unlocked: true, ..Default::default()
        }]);

        reads.begin(7, "english", false, &login.events)(localized_fixture("english"));
        state.apply(&rx.try_recv().unwrap());
        let older = reads.begin(7, "english", false, &login.events);
        let other = reads.begin(8, "english", false, &login.events);
        let reopened = reads.begin(7, "english", false, &login.events);
        // A can be visited twice with exactly the same app and language.
        // The previous A must not publish even while the second A is pending.
        older(reply(7, "english", named("obsolete")));
        reopened(reply(8, "english", named("wrong game")));
        reopened(reply(7, "french", named("wrong locale")));
        assert!(rx.try_recv().is_err(), "older visit or mismatched reply was enqueued");

        other(reply(8, "english", named("other game")));
        reopened(reply(7, "english", Err("retry needed".into())));
        state.apply(&rx.try_recv().unwrap());
        state.apply(&rx.try_recv().unwrap());
        assert!(state.achievement_refresh_failed.contains(&7));
        assert!(!state.achievement_refresh_failed.contains(&8));
        assert_eq!(state.achievements.get(&7), Some(&(1, 1)));
        assert!(matches!(state.achievement_list.get(&7), Some(Ok(rows)) if rows[0].name == "english fixture"));

        let delayed_retry = reads.begin(7, "english", false, &login.events);
        let current_retry = reads.begin(7, "english", false, &login.events);
        current_retry(reply(7, "english", Ok(vec![])));
        delayed_retry(reply(7, "english", Err("obsolete retry".into())));
        state.apply(&rx.try_recv().unwrap());
        assert!(rx.try_recv().is_err(), "superseded retry published after the empty result");
        assert!(!state.achievement_refresh_failed.contains(&7));
        assert_eq!(state.achievements.get(&7), Some(&(0, 0)));
        assert!(matches!(state.achievement_list.get(&7), Some(Ok(rows)) if rows.is_empty()));
        reads.begin(7, "english", false, &login.events)(reply(7, "english", named("restored")));
        state.apply(&rx.try_recv().unwrap());
        assert!(matches!(state.achievement_list.get(&7), Some(Ok(rows)) if rows[0].name == "restored"));
        assert!(matches!(state.achievement_list.get(&8), Some(Ok(rows)) if rows[0].name == "other game"));
    }

    #[test]
    fn w53_login_replacement_blocks_same_game_and_unrequested_old_game_replies() {
        let (tx, rx) = std::sync::mpsc::channel();
        let output: Sink = Arc::new(move |event| tx.send(event).unwrap());
        let reply = |app_id, result| Event::Achievements {
            app_id, language: "english".into(), result,
        };
        let old_login = super::super::login_events::LoginEvents::new(&output);
        let mut old_reads = Reads::default();
        let late_same = old_reads.begin(7, "english", false, &old_login.events);
        let late_other = old_reads.begin(8, "english", false, &old_login.events);
        drop(old_login);

        // A fresh account has new ordering state and can reuse both identifiers.
        let new_login = super::super::login_events::LoginEvents::new(&output);
        let mut new_reads = Reads::default();
        let same = new_reads.begin(7, "english", false, &new_login.events);
        late_same(reply(7, Err("previous account".into())));
        assert!(rx.try_recv().is_err(), "retired account delivered into pending same game");
        same(localized_fixture("english"));
        late_other(reply(8, Ok(vec![])));
        let mut new_state = crate::State::default();
        new_state.apply(&rx.try_recv().unwrap());
        assert!(rx.try_recv().is_err(), "retired account delivered an unrequested game");
        assert!(!new_state.achievement_list.contains_key(&8));
        assert!(!new_state.achievement_refresh_failed.contains(&7));
        assert_eq!(new_state.achievements.get(&7), Some(&(1, 1)));
        new_reads.begin(8, "english", false, &new_login.events)(reply(8, Ok(vec![])));
        new_state.apply(&rx.try_recv().unwrap());
        assert!(matches!(new_state.achievement_list.get(&8), Some(Ok(rows)) if rows.is_empty()));
    }

    #[test]
    fn m53l_interleaved_friend_switch_and_self_locale_retry_preserve_exact_unlock_times() {
        let (tx, rx) = std::sync::mpsc::channel();
        let output: Sink = Arc::new(move |event| tx.send(event).unwrap());
        let login = super::super::login_events::LoginEvents::new(&output);
        let mut reads = Reads::default();
        let mut state = crate::State::default();
        let row = |unlock_time| model::Achievement {
            name: "same synthetic achievement".into(),
            unlocked: true, unlock_time, ..Default::default()
        };
        let mine = |language: &str, result| Event::Achievements {
            app_id: 7, language: language.into(), result,
        };
        let friend = |steam_id, app_id, language: &str, result| Event::Hub(
            crate::hub::Response::Achievements {
                steam_id, app_id, language: language.into(), result,
            });
        let drain = |state: &mut crate::State, count| {
            for _ in 0..count { state.apply(&rx.try_recv().expect("exact admitted receipt")); }
            assert!(rx.try_recv().is_err(), "an extra stale receipt escaped its ticket");
        };
        let friend_time = |state: &crate::State, steam_id, app, language: &str, online| {
            state.hub.achievements.get(&(steam_id, app))
                .and_then(|entry| entry.read(language, online))
                .map(|answer| answer.map(|rows| rows[0].unlock_time).map_err(str::to_owned))
        };
        let self_time = |state: &crate::State| {
            state.achievement_list.get(&7).unwrap().as_ref().unwrap()[0].unlock_time
        };

        // Same display/name, three independent owners and two game keys.
        reads.begin(7, "english", false, &login.events)(mine("english", Ok(vec![row(11)])));
        reads.begin_friend(17, 7, "english", &login.events)(friend(17, 7, "english", Ok(vec![row(101)])));
        reads.begin_friend(18, 7, "english", &login.events)(friend(18, 7, "english", Ok(vec![row(201)])));
        drain(&mut state, 3);
        let stale_mine = reads.begin(7, "english", false, &login.events);
        let late_a = reads.begin_friend(17, 7, "english", &login.events);
        let other_app = reads.begin_friend(18, 8, "english", &login.events);

        // While A is pending, view B and switch both comparison and own list.
        let new_mine = reads.begin(7, "french", false, &login.events);
        let first_b = reads.begin_friend(18, 7, "french", &login.events);
        first_b(friend(17, 7, "french", Ok(vec![row(999)])));
        first_b(friend(18, 8, "french", Ok(vec![row(998)])));
        first_b(friend(18, 7, "english", Ok(vec![row(997)])));
        new_mine(mine("english", Ok(vec![row(996)])));
        stale_mine(mine("english", Ok(vec![row(995)])));
        assert!(rx.try_recv().is_err(), "wrong identity, game or locale may not consume a pending read");

        // A's late old-language success remains attributable only to A.
        // B's new language failure and own page failure must keep verified rows.
        late_a(friend(17, 7, "english", Ok(vec![row(102)])));
        first_b(friend(18, 7, "french", Err("timeout".into())));
        new_mine(mine("french", Err("offline timeout".into())));
        other_app(friend(18, 8, "english", Ok(vec![row(801)])));
        drain(&mut state, 4);
        assert_eq!(friend_time(&state, 17, 7, "english", false), Some(Ok(102)));
        assert_eq!(friend_time(&state, 18, 7, "english", false), Some(Ok(201)));
        assert_eq!(friend_time(&state, 18, 7, "english", true), None);
        assert_eq!(friend_time(&state, 18, 7, "french", true), Some(Err("timeout".into())));
        assert_eq!(friend_time(&state, 18, 7, "french", false), None);
        assert_eq!(friend_time(&state, 18, 8, "english", true), Some(Ok(801)));
        assert_eq!(self_time(&state), 11);
        assert_eq!(state.achievements.get(&7), Some(&(1, 1)));
        assert!(state.achievement_refresh_failed.contains(&7));
        assert_eq!(reads.language(7).as_deref(), Some("french"));

        // Both retries are live on the same game/language; a later A refresh,
        // silent watch failure and prior B failure cannot poison either.
        let retry_self = reads.begin(7, "french", false, &login.events);
        let retry_b = reads.begin_friend(18, 7, "french", &login.events);
        let fresh_a = reads.begin_friend(17, 7, "french", &login.events);
        let still_late_a = reads.begin_friend(17, 7, "english", &login.events);
        fresh_a(friend(17, 7, "french", Ok(vec![row(994)])));
        late_a(friend(17, 7, "english", Err("obsolete duplicate".into())));
        first_b(friend(18, 7, "french", Err("obsolete timeout".into())));
        new_mine(mine("french", Err("obsolete self timeout".into())));
        reads.begin(7, "french", true, &login.events)(mine("french", Err("incomplete watch".into())));
        assert!(rx.try_recv().is_err());
        retry_b(friend(18, 7, "french", Ok(vec![row(202)])));
        retry_self(mine("french", Ok(vec![row(12)])));
        still_late_a(friend(17, 7, "english", Ok(vec![row(103)])));
        drain(&mut state, 3);
        assert_eq!(self_time(&state), 12);
        assert!(!state.achievement_refresh_failed.contains(&7));
        assert_eq!(friend_time(&state, 18, 7, "french", true), Some(Ok(202)));
        assert_eq!(friend_time(&state, 18, 7, "french", false), Some(Ok(202)));
        assert_eq!(friend_time(&state, 17, 7, "french", true), None);
        assert_eq!(friend_time(&state, 17, 7, "english", false), Some(Ok(103)));
        assert_eq!(friend_time(&state, 18, 8, "english", false), Some(Ok(801)));

        // A confirmed privacy denial is separate from a transient failure.
        // It must clear exactly B's own tuple, never A/self/other game's rows.
        let denial = reads.begin_friend(18, 7, "french", &login.events);
        denial(friend(18, 7, "french", Err("private".into())));
        retry_b(friend(18, 7, "french", Ok(vec![row(993)])));
        drain(&mut state, 1);
        assert_eq!(friend_time(&state, 18, 7, "french", true), Some(Err("private".into())));
        assert_eq!(friend_time(&state, 18, 7, "french", false), None);
        assert_eq!(friend_time(&state, 17, 7, "english", false), Some(Ok(103)));
        assert_eq!(friend_time(&state, 18, 8, "english", false), Some(Ok(801)));
        assert_eq!(self_time(&state), 12);
    }
}
