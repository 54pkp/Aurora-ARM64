//! Navigation shared by the Settings controller guide and calibration wizard.
//! No settings or device writes occur when entering, advancing, or leaving a page.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Step {
    LeftStick,
    RightStick,
    Gyro,
    Haptics,
}
use self::Step::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Panel {
    Tests,
    Guide(GuidePage),
    Calibration(Step),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum GuidePage {
    Input,
    Commands,
    Bindings,
    PerGame,
    Review,
}
use self::GuidePage::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TestOrigin {
    ExistingRoot,
    CalibrationReadOnly,
    WizardObserve,
    WizardGyro,
}

impl TestOrigin {
    pub(super) fn read_only(self) -> bool {
        matches!(self, Self::CalibrationReadOnly | Self::WizardObserve)
    }

    pub(super) fn allows_panel(self, current: Option<Panel>) -> bool {
        match self {
            Self::ExistingRoot => current.is_none(),
            Self::CalibrationReadOnly => current == Some(Panel::Tests),
            Self::WizardObserve => {
                matches!(current, Some(Panel::Calibration(LeftStick | RightStick)))
            }
            Self::WizardGyro => current == Some(Panel::Calibration(Gyro)),
        }
    }
}

/// A repaint is not a new sensor observation. The device reader publishes one
/// pending sample; only the calibration UI consumes it. Slow redraws may skip
/// observations, but cannot count the last one twice.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct MotionCapture {
    active: bool,
    pending: Option<[f32; 3]>,
}

impl MotionCapture {
    pub(super) fn start(&mut self) {
        self.active = true;
        self.pending = None;
    }
    pub(super) fn stop(&mut self) {
        *self = Self::default();
    }
    pub(super) fn publish(&mut self, rate: Option<[f32; 3]>) {
        self.pending = rate.filter(|v| self.active && v.iter().all(|n| n.is_finite()));
    }
    pub(super) fn take(&mut self) -> Option<[f32; 3]> {
        self.pending.take()
    }
}

pub(super) type Text = (&'static str, &'static str);

pub(super) struct GuideCard {
    pub title: Text,
    pub body: Text,
    pub example: Text,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Illustration {
    Controller,
    CommandTypes,
    BindingList,
    MouseClick,
}

impl GuidePage {
    pub(super) fn illustration(self) -> Illustration {
        match self {
            Input | PerGame => Illustration::Controller,
            Commands => Illustration::CommandTypes,
            Bindings => Illustration::BindingList,
            Review => Illustration::MouseClick,
        }
    }

    pub fn number(self) -> usize {
        match self {
            Input => 1,
            Commands => 2,
            Bindings => 3,
            PerGame => 4,
            Review => 5,
        }
    }
    pub fn card(self) -> GuideCard {
        // The captured guide demonstrates input-to-command translation and a per-game binding
        // list. Examples below illustrate those concepts, not the attached controller's bindings.
        match self {
            Input => GuideCard {
                title: (
                    "From controller input to game action",
                    "从手柄输入到游戏动作",
                ),
                body: (
                    "Steam Input translates a physical input into a command that the game understands.",
                    "Steam 输入会将手柄上的物理输入转换为游戏能识别的指令。",
                ),
                example: (
                    "Press a face button → send a game command.",
                    "按下手柄面键 → 发送游戏指令。",
                ),
            },
            Commands => GuideCard {
                title: ("What counts as a command?", "什么是指令？"),
                body: (
                    "A command can be a gamepad button, a keyboard key, or a mouse click.",
                    "指令可以是手柄按键、键盘按键或鼠标点击。",
                ),
                example: (
                    "B button · Enter key · left mouse click",
                    "手柄 B 键 · 键盘回车键 · 鼠标左键",
                ),
            },
            Bindings => GuideCard {
                title: ("Read a binding", "读懂按键映射"),
                body: (
                    "The left side is the control you press. The right side is the command the game receives.",
                    "左边是你按下的手柄部件，右边是游戏收到的指令。",
                ),
                example: ("B → Start    X → Space", "B → 开始键    X → 空格键"),
            },
            PerGame => GuideCard {
                title: ("Each game has its own layout", "每款游戏都有自己的布局"),
                body: (
                    "A layout lists physical controls and their assigned commands. The same button can do something different in another game.",
                    "布局列出各个手柄部件及其指令。同一按键在不同游戏中的作用可以不同。",
                ),
                example: (
                    "X → Space in one layout; X → gamepad X in another.",
                    "一种布局：X → 空格键；另一种布局：X → 手柄 X 键。",
                ),
            },
            Review => GuideCard {
                title: ("Choose a command the game supports", "选择游戏支持的指令"),
                body: (
                    "If a game expects a keyboard or mouse, use commands it recognizes. This guide has not changed your layout.",
                    "即使游戏不支持手柄，也可以映射到游戏支持的键鼠指令。此指南没有改动你的布局。",
                ),
                example: (
                    "Controller button → left mouse click → select in game",
                    "手柄按键 → 鼠标左键 → 在游戏中选择",
                ),
            },
        }
    }
}

impl Step {
    pub fn number(self) -> usize {
        match self {
            LeftStick => 1,
            RightStick => 2,
            Gyro => 3,
            Haptics => 4,
        }
    }
    pub fn title(self) -> Text {
        match self {
            LeftStick => ("Left stick deadzone", "左摇杆死区"),
            RightStick => ("Right stick deadzone", "右摇杆死区"),
            Gyro => ("Gyro calibration", "陀螺仪校准"),
            Haptics => ("Haptic settings", "触感设置"),
        }
    }
}

impl Panel {
    pub const GUIDE: Self = Self::Guide(Input);
    pub const WIZARD: Self = Self::Calibration(LeftStick);

    pub fn next(self) -> Option<Self> {
        use Panel::*;
        Some(match self {
            Guide(Input) => Guide(Commands),
            Guide(Commands) => Guide(Bindings),
            Guide(Bindings) => Guide(PerGame),
            Guide(PerGame) => Guide(Review),
            Calibration(LeftStick) => Calibration(RightStick),
            Calibration(RightStick) => Calibration(Gyro),
            Calibration(Gyro) => Calibration(Haptics),
            Tests | Guide(Review) | Calibration(Haptics) => return None,
        })
    }

    pub fn previous(self) -> Option<Self> {
        use Panel::*;
        Some(match self {
            Guide(Commands) => Guide(Input),
            Guide(Bindings) => Guide(Commands),
            Guide(PerGame) => Guide(Bindings),
            Guide(Review) => Guide(PerGame),
            Calibration(RightStick) => Calibration(LeftStick),
            Calibration(Gyro) => Calibration(RightStick),
            Calibration(Haptics) => Calibration(Gyro),
            Tests | Guide(Input) | Calibration(LeftStick) => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w195_gap3_guide_illustrations_and_copy_follow_the_real_five_page_sequence() {
        use Illustration::*;
        let mut next = Some(Panel::GUIDE);
        for (idx, expected) in [Controller, CommandTypes, BindingList, Controller, MouseClick].into_iter().enumerate() {
            let Some(panel @ Panel::Guide(page)) = next else { panic!("guide ended early") };
            assert_eq!((page.number(), page.illustration()), (idx + 1, expected));
            let card = page.card();
            for (en, zh) in [card.title, card.body, card.example] {
                assert!(!en.trim().is_empty() && !zh.trim().is_empty());
            }
            next = panel.next();
        }
        assert!(next.is_none());
    }

    #[test]
    fn w183_guide_all_five_pages_advance_back_and_finish() {
        let mut p = Panel::GUIDE;
        assert_eq!(p.previous(), None);
        for n in 1..=5 {
            let Panel::Guide(g) = p else { panic!() };
            assert_eq!(g.number(), n);
            let card = g.card();
            for (en, zh) in [card.title, card.body, card.example] {
                assert!(!en.is_empty() && !zh.is_empty() && en != zh);
            }
            if n < 5 {
                let next = p.next().unwrap();
                assert_eq!(next.previous(), Some(p));
                p = next;
            }
        }
        assert_eq!(p.next(), None);
        assert!(Bindings.card().example.0.contains("X → Space"));
    }

    #[test]
    fn w183_stale_test_actions_cannot_cross_panel_or_elevate_read_only_stick_test() {
        use TestOrigin::*;
        for panel in [
            None,
            Some(Panel::Tests),
            Some(Panel::GUIDE),
            Some(Panel::Calibration(LeftStick)),
            Some(Panel::Calibration(RightStick)),
            Some(Panel::Calibration(Gyro)),
            Some(Panel::Calibration(Haptics)),
        ] {
            assert_eq!(ExistingRoot.allows_panel(panel), panel.is_none());
            assert_eq!(
                CalibrationReadOnly.allows_panel(panel),
                panel == Some(Panel::Tests)
            );
            assert_eq!(
                WizardObserve.allows_panel(panel),
                matches!(panel, Some(Panel::Calibration(LeftStick | RightStick)))
            );
            assert_eq!(
                WizardGyro.allows_panel(panel),
                panel == Some(Panel::Calibration(Gyro))
            );
        }
        assert!(CalibrationReadOnly.read_only() && WizardObserve.read_only());
        assert!(!WizardGyro.read_only());
    }

    #[test]
    fn w183_gyro_counts_new_publications_not_idle_frames_or_repaints() {
        let mut cap = MotionCapture::default();
        let v = Some([0.0, 1.25, -0.5]);
        cap.publish(v);
        assert_eq!(cap.take(), None);
        cap.start();
        assert_eq!(cap.take(), None);
        cap.publish(v);
        assert_eq!(cap.take(), v);
        assert_eq!(cap.take(), None);
        cap.publish(v);
        assert_eq!(cap.take(), v); // a second identical stationary observation is valid
        cap.publish(Some([f32::NAN, 0.0, 0.0]));
        assert_eq!(cap.take(), None);
        cap.publish(v);
        cap.stop();
        assert_eq!(cap.take(), None);
    }

    #[test]
    fn w183_wizard_preserves_stick_order_separates_gyro_haptics_and_exits() {
        let mut current = Some(Panel::WIZARD);
        let mut previous = None;
        for (i, step) in [LeftStick, RightStick, Gyro, Haptics]
            .into_iter()
            .enumerate()
        {
            let p = current.unwrap();
            assert_eq!(p, Panel::Calibration(step));
            assert_eq!(p.previous(), previous);
            assert_eq!(step.number(), i + 1);
            assert!(!step.title().1.is_empty());
            previous = Some(p);
            current = p.next();
        }
        assert_eq!(current, None);
        assert_eq!(Panel::Tests.next(), None);
        assert_eq!(Panel::Tests.previous(), None);
    }
}
