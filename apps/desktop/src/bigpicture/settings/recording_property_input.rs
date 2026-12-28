//! Input/row projection for Steam GameMode Properties > Game Recording.
//! This shared module has no access to accounts, media, permissions or persistence.

use egui::Id;
use model::AppId;

/// Preferences still use their original account/visit/policy CAS. Language
/// is presentation provenance, not permission: an old painted choice must
/// not send a confirmation after either language changes.
pub(in crate::bigpicture) fn recording_property_presentation_scope(
    scope: Id,
    ui_locale: &str,
    game_language: &str,
) -> Id {
    scope.with((ui_locale, game_language))
}

pub(in crate::bigpicture) fn recording_property_stack(
    label: f32, description: f32, value: f32, label_lane: f32, value_lane: f32,
) -> bool {
    label > label_lane || description > label_lane || value > value_lane
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(in crate::bigpicture) enum RecordingPropertyRow {
    Review, ReviewCancel, Audio, Confirm, AwaitingCancel, Save, Discard, Revoke,
}

impl RecordingPropertyRow {
    const ALL: [Self; 8] = [
        Self::Review, Self::ReviewCancel, Self::Audio, Self::Confirm,
        Self::AwaitingCancel, Self::Save, Self::Discard, Self::Revoke,
    ];

    pub(in crate::bigpicture) fn id(self, app_id: AppId) -> Id {
        let tag = match self {
            Self::Review => "bp-game-recording-review",
            Self::ReviewCancel => "bp-game-recording-review-cancel",
            Self::Audio => "bp-game-recording-audio",
            Self::Confirm => "bp-game-recording-confirm",
            Self::AwaitingCancel => "bp-game-recording-awaiting-cancel",
            Self::Save => "bp-game-recording-save-manual",
            Self::Discard => "bp-game-recording-discard-manual",
            Self::Revoke => "bp-game-recording-revoke",
        };
        Id::unique((tag, app_id))
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(in crate::bigpicture) enum RecordingPropertyRows {
    None,
    Review,
    Confirm { audio_available: bool, audio: bool },
    AwaitingReturn,
    ManualTicket(u64),
    Revoke,
}

impl RecordingPropertyRows {
    fn contains(self, row: RecordingPropertyRow) -> bool {
        use RecordingPropertyRow as Row;
        match self {
            Self::None => false,
            Self::Review => row == Row::Review,
            Self::Confirm { audio_available, .. } =>
                matches!(row, Row::ReviewCancel | Row::Confirm) || audio_available && row == Row::Audio,
            Self::AwaitingReturn => row == Row::AwaitingCancel,
            Self::ManualTicket(_) => matches!(row, Row::Save | Row::Discard),
            Self::Revoke => row == Row::Revoke,
        }
    }

    // A deliberate audio toggle changes what Confirm will grant, so its
    // gesture scope changes, but the still-present Audio row keeps focus.
    pub(in crate::bigpicture) fn focus_scope(self, scope: Id) -> Id {
        scope.with(match self {
            Self::Confirm { audio_available, .. } => Self::Confirm { audio_available, audio: false },
            _ => self,
        })
    }

    pub(in crate::bigpicture) fn should_retire(
        self, focus: Option<Id>, app_id: AppId, previous: Option<Id>, current: Option<Id>,
    ) -> bool {
        RecordingPropertyRow::ALL.into_iter().any(|row| {
            focus == Some(row.id(app_id))
                && (!self.contains(row) || current.is_none() || previous != current)
        })
    }
}

#[derive(Default)]
pub(in crate::bigpicture) struct RecordingPropertyInput {
    pub current: bool,
    pub manual: bool,
    pub active: bool,
    pub awaiting_return: bool,
    pub confirming: Option<(bool, bool)>,
    pub other_review: bool,
    pub manual_ticket: Option<u64>,
    pub can_revoke: bool,
    pub can_review: bool,
}

impl RecordingPropertyInput {
    pub(in crate::bigpicture) fn rows(self) -> RecordingPropertyRows {
        use RecordingPropertyRows as Rows;
        if !self.current {
            Rows::None
        } else if self.awaiting_return {
            // A confirmed return lease is not a new consent prompt.
            Rows::AwaitingReturn
        } else if let Some((audio_available, audio)) = self.confirming {
            Rows::Confirm { audio_available, audio: audio_available && audio }
        } else if let Some(ticket) = self.manual_ticket.filter(|_| self.manual) {
            Rows::ManualTicket(ticket)
        } else if self.can_revoke && (!self.manual || self.active) {
            Rows::Revoke
        } else if self.can_review && !self.active && !self.other_review {
            Rows::Review
        } else {
            Rows::None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{RecordingPropertyInput as Input, RecordingPropertyRow as Row, RecordingPropertyRows as Rows};
    use egui::Id;

    #[test]
    fn w48_recording_choice_does_not_follow_a_different_game_or_language() {
        use super::recording_property_presentation_scope as scope;
        let first_visit = Id::new((1u32, 10u64));
        let next_visit = Id::new((2u32, 11u64));
        let shown = scope(first_visit, "en", "english");
        assert_eq!(shown, scope(first_visit, "en", "english"));
        assert_ne!(shown, scope(next_visit, "en", "english"));
        assert_ne!(shown, scope(first_visit, "fr", "english"));
        assert_ne!(shown, scope(first_visit, "en", "french"));
    }

    #[test]
    fn w48_recording_stacks_when_any_localized_lane_overflows() {
        use super::recording_property_stack as stack;
        assert!(!stack(70.0, 140.0, 86.0, 148.0, 90.0));
        assert!(stack(149.0, 140.0, 86.0, 148.0, 90.0));
        assert!(stack(70.0, 190.0, 86.0, 148.0, 90.0));
        assert!(stack(70.0, 140.0, 91.0, 148.0, 90.0));
    }

    #[test]
    fn w42_properties_recording_return_and_other_review_never_offer_new_review() {
        assert_eq!(Input { current: true, can_review: true, awaiting_return: true,
            ..Input::default() }.rows(), Rows::AwaitingReturn);
        assert_eq!(Input { current: true, can_review: true, other_review: true,
            ..Input::default() }.rows(), Rows::None);
        assert_eq!(Input { current: true, can_review: true, ..Input::default() }.rows(), Rows::Review);
    }

    #[test]
    fn w42_properties_recording_revocation_then_recovery_never_inherits_active_controls() {
        assert_eq!(Input { manual: true, manual_ticket: Some(7), active: true, can_revoke: true,
            can_review: true, ..Input::default() }.rows(), Rows::None);
        assert_eq!(Input { current: true, manual: true, manual_ticket: Some(7),
            ..Input::default() }.rows(), Rows::ManualTicket(7));
        assert_eq!(Input { current: true, manual: true, can_revoke: true,
            ..Input::default() }.rows(), Rows::None);
        assert_eq!(Input { current: true, manual: true, can_revoke: true, active: true,
            ..Input::default() }.rows(), Rows::Revoke);
        assert_eq!(Input { current: true, can_revoke: true, ..Input::default() }.rows(), Rows::Revoke);
    }

    #[test]
    fn w42_properties_recording_audio_toggle_preserves_focus_but_not_gesture() {
        let scope = Id::new("synthetic-recording-visit");
        let off = Rows::Confirm { audio_available: true, audio: false };
        let on = Rows::Confirm { audio_available: true, audio: true };
        assert_ne!(scope.with(off), scope.with(on));
        assert!(!on.should_retire(Some(Row::Audio.id(42)), 42,
            Some(off.focus_scope(scope)), Some(on.focus_scope(scope))));
    }

    #[test]
    fn w42_properties_recording_retire_only_owned_or_rebound_focus() {
        let old = Some(Id::new((1, Rows::Revoke)));
        let new = Some(Id::new((2, Rows::Revoke)));
        let focus = Some(Row::Revoke.id(42));
        assert!(Rows::None.should_retire(focus, 42, old, None));
        assert!(Rows::Revoke.should_retire(focus, 42, old, new));
        assert!(!Rows::Revoke.should_retire(focus, 42, new, new));
        assert!(!Rows::None.should_retire(focus, 43, old, None));
        assert!(Rows::Confirm { audio_available: false, audio: false }
            .should_retire(Some(Row::Audio.id(42)), 42, new, new));
    }
}
