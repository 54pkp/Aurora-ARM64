use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use egui::{Align, Align2, CornerRadius, Margin, Stroke, vec2};
use i18n::t;
use model::{Achievement, AppId};
use ui::{Theme, icons, widgets as w};

const POLL_INTERVAL: Duration = Duration::from_secs(15);
const TOAST_DURATION: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct Notifications {
    session: Option<(AppId, u64)>,
    next_poll: Option<Instant>,
    seen: HashSet<u32>,
    queue: VecDeque<Achievement>,
    expires: Option<Instant>,
    quiet: bool,
}

fn toast_max_width(viewport_width: f32) -> f32 {
    if viewport_width.is_finite() && viewport_width > 0.0 {
        (viewport_width - 40.0).clamp(180.0, 310.0)
    } else {
        310.0
    }
}

fn clean_toast_title(raw: &str) -> String {
    raw.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

impl Notifications {
    pub(super) fn start(&mut self, app_id: AppId) {
        *self = Self { quiet: self.quiet, ..Self::default() };
        if app_id == 0 {
            return;
        }
        let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        self.session = Some((app_id, since));
    }

    pub(super) fn set_quiet(&mut self, quiet: bool) {
        if self.quiet == quiet {
            return;
        }
        self.quiet = quiet;
        self.queue.clear();
        self.expires = None;
        if !quiet && let Some((_, since)) = &mut self.session {
            // CheckAchievementUnlocks compares inclusive, whole-second timestamps.
            // Skip the muted interval, including the ambiguous transition second.
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
            *since = (*since).max(now.saturating_add(1));
        }
    }

    pub(super) fn poll(&mut self, client: &client::Client, ctx: &egui::Context) {
        let Some((app_id, since)) = self.session else { return };
        let now = Instant::now();
        if self.next_poll.is_none_or(|next| now >= next) {
            self.next_poll = Some(now + POLL_INTERVAL);
            client.send(client::Command::CheckAchievementUnlocks {
                app_id,
                since,
                seen: self.seen.iter().copied().collect(),
                language: i18n::language().steam_name().into(),
            });
        }
        if let Some(next) = self.next_poll {
            ctx.request_repaint_after_for(next.saturating_duration_since(now), egui::ViewportId::ROOT);
        }
    }

    pub(super) fn enqueue(&mut self, app_id: AppId, since: u64, achievements: &[(u32, Achievement)]) {
        if !self.quiet && self.session == Some((app_id, since)) {
            self.queue.extend(achievements.iter().filter_map(|(id, a)| self.seen.insert(*id).then(|| a.clone())));
        }
    }

    pub(super) fn enqueue_stored(&mut self, app_id: AppId, achievements: &[Achievement]) {
        if !self.quiet && self.session.is_some_and(|(id, _)| id == app_id) {
            self.queue.extend(achievements.iter().cloned());
        }
    }

    pub(super) fn update(&mut self, visible: bool, ctx: &egui::Context) {
        let now = Instant::now();
        if self.expires.is_some_and(|until| now >= until) {
            self.queue.pop_front();
            self.expires = None;
        }
        if visible && !self.queue.is_empty() && self.expires.is_none() {
            self.expires = Some(now + TOAST_DURATION);
        }
        if let Some(until) = self.expires {
            ctx.request_repaint_after_for(until.saturating_duration_since(now), egui::ViewportId::ROOT);
        }
    }

    pub(super) fn visible(&self) -> bool {
        self.expires.is_some() && !self.queue.is_empty()
    }

    pub(super) fn show(&self, ctx: &egui::Context, theme: &Theme) {
        let Some(achievement) = self.queue.front().filter(|_| self.visible()) else { return };
        let max_w = toast_max_width(ctx.content_rect().width());
        let text_w = (max_w - 76.0).max(100.0);
        egui::Area::new(egui::Id::unique("overlay-achievement-notification"))
            .anchor(Align2::RIGHT_BOTTOM, vec2(-20.0, -22.0))
            .interactable(false)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(theme.raised)
                    .stroke(Stroke::new(1.0, theme.accent))
                    .corner_radius(theme.corner_small())
                    .inner_margin(Margin::symmetric(12, 9))
                    .show(ui, |ui| {
                        ui.set_max_width(max_w);
                        ui.horizontal(|ui| {
                            let (icon, _) = ui.allocate_exact_size(vec2(42.0, 42.0), egui::Sense::hover());
                            if !w::paint_cover(ui, icon, &achievement.icon, CornerRadius::same(4)) {
                                ui.painter().text(icon.center(), Align2::CENTER_CENTER, icons::TROPHY, w::font(24.0), theme.accent);
                            }
                            ui.with_layout(egui::Layout::top_down(Align::Min), |ui| {
                                ui.set_max_width(text_w);
                                ui.add(egui::Label::new(w::text(t!("Achievement unlocked"), 12.0, theme.accent)).truncate());
                                let title = clean_toast_title(&achievement.name);
                                if !title.is_empty() {
                                    ui.add(egui::Label::new(w::text_semibold(title, 15.0, theme.text)).truncate());
                                }
                            });
                        });
                    });
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_discards_current_pending_and_late_unlocks() {
        let mut n = Notifications::default();
        n.start(7);
        n.session = Some((7, 1));
        n.enqueue(7, 1, &[(1, Achievement::default())]);
        n.enqueue_stored(7, &[Achievement::default()]);
        n.expires = Some(Instant::now() + TOAST_DURATION);
        assert!(n.visible() && n.queue.len() == 2);
        n.set_quiet(true);
        n.enqueue(7, 1, &[(2, Achievement::default())]);
        n.enqueue_stored(7, &[Achievement::default()]);
        assert!(n.queue.is_empty() && !n.visible() && n.expires.is_none());
        n.set_quiet(false);
        let (_, since) = n.session.unwrap();
        assert!(since > 1);
        n.enqueue(7, 1, &[(2, Achievement::default())]);
        assert!(n.queue.is_empty());
        n.enqueue(7, since, &[(3, Achievement::default())]);
        assert_eq!(n.queue.len(), 1);
        n.set_quiet(true);
        n.start(8);
        n.enqueue_stored(8, &[Achievement::default()]);
        assert!(n.queue.is_empty());
    }

    #[test]
    fn only_queues_each_unlock_once_for_the_current_session() {
        let mut notices = Notifications::default();
        notices.start(440);
        let (_, since) = notices.session.unwrap();
        let unlock = [(42, Achievement::default())];
        notices.enqueue(730, since, &unlock);
        notices.enqueue(440, since - 1, &unlock);
        assert!(notices.queue.is_empty());
        notices.enqueue(440, since, &unlock);
        notices.enqueue(440, since, &unlock);
        assert_eq!(notices.queue.len(), 1);
        assert!(!notices.visible());
        let ctx = egui::Context::default();
        notices.update(true, &ctx);
        assert!(notices.visible());
        notices.expires = Some(Instant::now());
        notices.update(true, &ctx);
        assert!(!notices.visible());
    }

    #[test]
    fn a_zero_app_clears_the_overlay_without_a_polling_session() {
        let mut notices = Notifications::default();
        notices.start(12);
        notices.enqueue_stored(12, &[Achievement::default()]);
        assert_eq!(notices.queue.len(), 1);
        notices.start(0);
        notices.enqueue_stored(12, &[Achievement::default()]);
        assert!(notices.session.is_none() && notices.next_poll.is_none() && notices.queue.is_empty());
    }

    #[test]
    fn toast_width_and_title_stay_bounded_for_small_screens_and_long_labels() {
        assert_eq!(toast_max_width(240.0), 200.0);
        assert_eq!(toast_max_width(180.0), 180.0);
        assert_eq!(toast_max_width(1280.0), 310.0);
        assert_eq!(toast_max_width(0.0), 310.0);
        assert_eq!(toast_max_width(f32::NAN), 310.0);
        assert_eq!(clean_toast_title("  Very\n\tLong  Title "), "Very Long Title");
        assert!(clean_toast_title(" \n\t ").is_empty());
    }
}
