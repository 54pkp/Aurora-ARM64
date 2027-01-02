use super::*;
use crate::test_textures::finish_frame;
use client::{ConnectionKind, ControllerFamily};
use egui::{FontDefinitions, FontFamily, Pos2, RawInput, Rect, vec2};

fn pad(id: &str, buttons: u16) -> DetectedController {
    DetectedController {
        id: id.into(),
        name: "Test controller".into(),
        backend: "SDL3",
        family: ControllerFamily::Generic,
        vendor_id: 1,
        product_id: 2,
        connection: ConnectionKind::Wired,
        slot: Some(0),
        battery_percent: None,
        has_rumble: false,
        has_gyro: false,
        live: LiveInput {
            raw_buttons: buttons,
            ..Default::default()
        },
    }
}

fn frame(controllers: Vec<DetectedController>) -> DetectionSnapshot {
    DetectionSnapshot {
        backend: "SDL3",
        controllers,
        note: None,
    }
}

#[test]
fn ignores_opening_press_and_latches_even_brief_raw_buttons_before_layout() {
    let mut view = View::default();
    let now = Instant::now();
    let device = Device::from(&pad("a", 0));
    let mut sample = pad("a", 0x1000);
    sample.live.buttons = 0x2000;
    view.ingest(&device, &frame(vec![sample.clone()]), false, now);
    assert_eq!(view.seen.0, 0);
    sample.live.raw_buttons |= 0x4000;
    sample.live.misc = true;
    sample.live.touchpad = true;
    sample.live.paddles = [true, false, false, true];
    view.ingest(&device, &frame(vec![sample]), false, now);
    view.ingest(&device, &frame(vec![pad("a", 0)]), false, now);
    assert_eq!(view.seen.0, 0x4000 | Buttons::MISC | Buttons::TOUCH | (1 << 18) | (1 << 21));
    assert_eq!(view.live.as_ref().unwrap().raw_buttons, 0);
    view.ingest(&device, &frame(vec![pad("a", 0x1000)]), false, now);
    assert_ne!(view.seen.0 & 0x1000, 0);
    assert_eq!(view.seen.0 & 0x2000, 0);
}

#[test]
fn a_short_back_press_is_a_test_and_holds_do_not_combine_across_pads() {
    let mut view = View::default();
    let now = Instant::now();
    let device = Device::from(&pad("a", 0));
    let mut press = |ms, a, b| {
        view.ingest(
            &device,
            &frame(vec![pad("a", a), pad("b", b)]),
            false,
            now + Duration::from_millis(ms),
        );
        view.exit
    };
    assert!(!press(0, 0, 0));
    assert!(!press(1, 0x2000, 0));
    assert!(!press(300, 0, 0));
    assert!(!press(301, 0x2000, 0));
    assert!(!press(900, 0, 0x2000));
    assert!(!press(1649, 0, 0x2000));
    assert!(press(1650, 0, 0x2000));
    assert_eq!(view.seen.0, 0x2000);
}

#[test]
fn m29yr_unrelated_pad_short_back_does_not_abort_selected_gyro_probe_or_touch() {
    let now = Instant::now();
    for host in [TestOrigin::ExistingRoot, TestOrigin::WizardGyro] {
        let mut selected = pad("m29yr-isolation-selected", 0);
        selected.has_rumble = true;
        selected.has_gyro = true;
        let chosen = Device::from(&selected);
        let mut view = View { host: Some(host), ..View::default() };
        let other = |buttons| pad("m29yr-isolation-other", buttons);
        let observe = |view: &mut View, buttons, elapsed| {
            view.ingest_pads_with_generation(&chosen, &[selected.clone(), other(buttons)],
                false, now + Duration::from_millis(elapsed), |_| None);
        };
        observe(&mut view, 0, 0);
        view.record_probe_attempt(now, Some(ProbeTicket::Recorded));
        let presented = view.clone();
        for (buttons, ms) in [(0x2000, 10), (0, 20)] {
            observe(&mut view, buttons, ms);
            assert!(!view.exit && !view.back_blocks_selected());
            // The observer and the live calibration-frame guard both use
            // back_blocks_selected; no native gyro device or write is used.
            assert!(view.can_consume_probe(&presented));
            assert!(view.probe_ticket == Some(ProbeTicket::Recorded));
            assert_eq!(view.probe_count, 1);
            assert_eq!(view.button_input_revision, presented.button_input_revision);
            assert_eq!(view.wizard_input_revision, presented.wizard_input_revision);
        }
        // Continued publications below the freshness limit preserve only
        // the second pad's hold, until it actually reaches the threshold.
        for ms in [30, 230, 430, 630, 779] {
            observe(&mut view, 0x2000, ms);
            assert!(!view.exit && !view.back_blocks_selected());
        }
        observe(&mut view, 0x2000, 780);
        assert!(view.exit && !view.can_consume_probe(&presented));
        assert!(view.probe_ticket.is_none());
    }
}

#[test]
fn m29yr_disconnected_replug_back_hold_waits_for_release_and_clears_focus_press() {
    let now = Instant::now();
    let selected = pad("m29yr-replug-a", 0);
    let chosen = Device::from(&selected);
    for (scale, replug_selected, unplug_source) in [
        (1.0, true, false), (1.42, false, false), (1.5, false, true),
    ] {
        let ctx = Context::default();
        let mut bp = BigPicture::default();
        bp.open_settings_at(CONTROLLER, 0.0);
        let mut test = example();
        test.pad = chosen.clone();
        let shared = test.shared.clone();
        let source_id = if replug_selected { selected.id.as_str() } else { "m29yr-replug-b" };
        let at = |ms| now + Duration::from_millis(ms);
        {
            let mut view = shared.lock().unwrap();
            *view = View { host: Some(TestOrigin::ExistingRoot), ..View::default() };
            view.ingest_pads(&chosen, std::slice::from_ref(&selected), false, now);
            view.ingest_pads(&chosen, &[], false, at(10));
            view.ingest_pads(&chosen, &[pad(source_id, 0)], false, at(20));
            for ms in [25, 225, 425, 625, 775] {
                view.ingest_pads(&chosen, &[pad(source_id, 0x2000)], false, at(ms));
            }
            assert!(view.disconnected && view.exit && view.held.is_some());
            // Rejected selected-device input is not a full inventory or
            // evidence that the other controller was unplugged.
            view.retire_selected_observation(&chosen, false, at(776));
        }
        bp.settings.input_test = Some(test);
        bp.focus.by_pointer = true;
        bp.scroller("rows").pos = 123.0;
        let theme = Theme::default();
        let draw = |bp: &mut BigPicture, when, pending_press| {
            let mut out = ctx.run_ui(RawInput::default(), |ui| {
                bp.focus.begin(ui, None, pending_press);
                assert!(input_test_at(bp, ui, &theme, scale, &[], false, when));
            });
            finish_frame(&ctx, &mut out);
        };
        draw(&mut bp, at(780), false);
        draw(&mut bp, at(780) + QUIET, false);
        assert!(bp.settings.input_test.is_some());
        {
            let mut view = shared.lock().unwrap();
            if unplug_source {
                view.ingest_pads(&chosen, &[], false, at(950));
            } else {
                // Guide joined while Back remains held: not a Back release.
                view.ingest_pads(&chosen, &[pad(source_id, 0x2400)], false, at(940));
            }
        }
        if !unplug_source {
            draw(&mut bp, at(940), false);
            draw(&mut bp, at(940) + QUIET, false);
            assert!(bp.settings.input_test.is_some());
            shared.lock().unwrap().ingest_pads(&chosen, &[pad(source_id, 0)], false, at(1100));
        }
        let released = at(if unplug_source { 950 } else { 1100 });
        draw(&mut bp, released, false);
        draw(&mut bp, released + QUIET - Duration::from_millis(1), false);
        assert!(bp.settings.input_test.is_some());
        draw(&mut bp, released + QUIET, true);
        assert!(bp.settings.input_test.is_none() && shared.lock().unwrap().retired);
        let refresh = Id::unique(("bp-set-row", CONTROLLER, "ctrl-refresh".to_string()));
        assert_eq!(bp.focus.current, Some(refresh));
        assert!(!bp.focus.by_pointer && !bp.focus.take_press());
        assert_eq!(bp.scroller("rows").pos, 0.0);
    }
}

#[test]
fn m29yr_other_back_release_does_not_depend_on_selected_readback_freshness() {
    let now = Instant::now();
    let selected = pad("m29yr-expiry-a", 0);
    let chosen = Device::from(&selected);
    let backup = |buttons| pad("m29yr-expiry-b", buttons);
    let mut test = example();
    test.leaving = true;
    let release_at = now + Duration::from_millis(900);
    {
        let mut reader = test.shared.lock().unwrap();
        *reader = View { host: Some(TestOrigin::ExistingRoot), ..View::default() };
        reader.ingest_pads(&chosen, &[selected.clone(), backup(0)], false, now);
        for ms in [10, 210, 410, 610, 760] {
            reader.ingest_pads(&chosen, &[selected.clone(), backup(0x2000)],
                false, now + Duration::from_millis(ms));
        }
        assert!(reader.exit);
        reader.ingest_pads(&chosen, &[selected, backup(0)], false, release_at);
        // Leave the selected sample present but older than the native
        // observer's freshness limit. B's release is independently current.
        reader.button_input_observed_at = Some(now);
        assert!(!reader.disconnected && reader.button_input_remaining(release_at).is_none());
    }
    assert!(!test.button_exit_barrier(|| release_at, true).0);
    assert_eq!(test.button_exit_barrier(|| release_at + QUIET, true),
        (true, true, release_at + QUIET));
}

#[test]
fn m51l_back_release_witness_never_borrows_neutral_from_unknown_duplicate_or_replug() {
    let now = Instant::now();
    for back in [0x1000, 0x2000] {
        let before = pad("m51l-return-source", back);
        let same_caption = pad("m51l-other-source", 0);
        assert_eq!(before.name, same_caption.name);
        let mut source = ButtonExitSource {
            address: Arc::new(ProbeAddress {
                pad: Device::from(&before),
                transport: before.connection,
                generation: Some(7),
            }),
            back,
            release: BackRelease::Pending,
            last_observed_at: now,
        };
        let neutral = pad(&before.id, 0);
        let after = now + Duration::from_millis(10);
        assert!(!source.observe(&[neutral.clone(), same_caption.clone()], after, &|_| None));
        assert!(matches!(source.release, BackRelease::Pending));
        assert_eq!(source.last_observed_at, now);
        // Even an apparently neutral source is not addressable when the
        // same recycled descriptor occurs twice in the inventory.
        assert!(!source.observe(&[neutral.clone(), before.clone()], after, &|_| Some(7)));
        assert!(matches!(source.release, BackRelease::Pending));
        assert_eq!(source.last_observed_at, now);
        let mut chord = before.clone();
        chord.live.raw_buttons |= 0x0400;
        assert!(!source.observe(&[chord, same_caption.clone()], after, &|_| Some(7)));
        assert!(matches!(source.release, BackRelease::Pending));
        assert_eq!(source.last_observed_at, after);
        assert!(source.observe(&[neutral, same_caption], after, &|_| Some(7)));
        assert!(matches!(source.release, BackRelease::Observed(at) if at == after));
        assert!(source.release.is_current(after + details::MAX_SAMPLE_AGE - Duration::from_millis(1)));
        assert!(!source.release.is_current(after + details::MAX_SAMPLE_AGE));
        // A new generation, even same caption, same ID and held Back, is
        // evidence of loss of the old source, not its physical release.
        let replace = after + details::MAX_SAMPLE_AGE;
        assert!(source.observe(std::slice::from_ref(&before), replace, &|_| Some(8)));
        assert!(matches!(source.release, BackRelease::Disconnected));
        assert_eq!(source.last_observed_at, after);
        assert!(!source.observe(std::slice::from_ref(&before), replace, &|_| Some(7)));
        assert!(matches!(source.release, BackRelease::Disconnected));
        assert!(source.release.is_current(replace));
    }
}

#[test]
fn m51l_same_name_other_back_replug_never_reopens_old_selected_test_or_steals_focus() {
    let now = Instant::now();
    let at = |ms| now + Duration::from_millis(ms);
    for (swap, back) in [(false, 0x2000), (true, 0x1000)] {
        for selected_lost in [false, true] {
            let ctx = context();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.0, 761.0));
            let mut bp = BigPicture::default();
            bp.open_settings_at(CONTROLLER, 0.0);
            let chosen = pad("m51l-selected", 0);
            let device = Device::from(&chosen);
            let other = |buttons| pad("m51l-other", buttons);
            assert_eq!(chosen.name, other(0).name);
            let entry = TestRequest::for_pad(&chosen, TestOrigin::ExistingRoot, None).row_id;
            bp.focus.current = Some(entry);
            bp.settings.last_focus = Some(entry);
            let mut test = example();
            test.pad = device.clone();
            let shared = test.shared.clone();
            *shared.lock().unwrap() = View { host: Some(TestOrigin::ExistingRoot),
                transport: Some(chosen.connection), ..View::default() };
            let publish = |pads: &[DetectedController], ms, other_generation| {
                shared.lock().unwrap().ingest_pads_with_generation(
                    &device, pads, swap, at(ms), |id|
                        if id == "m51l-other" { other_generation } else { None });
            };
            publish(&[chosen.clone(), other(0)], 0, Some(7));
            let mut selected_press = chosen.clone();
            selected_press.live.raw_buttons = 0x4000;
            publish(&[selected_press.clone(), other(back)], 10, Some(7));
            for ms in [210, 410, 610, 759] {
                publish(&[selected_press.clone(), other(back)], ms, Some(7));
                let v = shared.lock().unwrap();
                assert!(!v.exit);
                assert_eq!(v.live.as_ref().unwrap().raw_buttons, 0x4000);
                assert_eq!(v.seen.0 & u32::from(back), 0);
            }
            publish(&[chosen.clone(), other(back)], 760, Some(7));
            assert!(shared.lock().unwrap().exit);
            bp.settings.input_test = Some(test);
            let theme = Theme::default();
            let draw = |bp: &mut BigPicture, at, queued_press| {
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    bp.focus.begin(ui, None, queued_press);
                    assert!(input_test_at(bp, ui, &theme, 1.42, &[], swap, at));
                });
                finish_frame(&ctx, &mut out);
                assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(text) if text.galley.job.text == t!("Controller input test"))),
                    "finite viewport must reach the real input-test painter");
            };
            draw(&mut bp, at(761), false);
            if selected_lost {
                publish(&[other(back)], 780, Some(7));
                let v = shared.lock().unwrap();
                assert!(v.disconnected && v.live.is_none() && v.bound.is_none());
                assert_eq!(v.seen.0, 0);
            }
            // Same-name selected row (possibly recycled), neutral other row
            // but absent generation proof: not the accepted Back release.
            publish(&[selected_press.clone(), other(0)], 790, None);
            draw(&mut bp, at(790), false);
            draw(&mut bp, at(790) + QUIET, false);
            assert!(bp.settings.input_test.is_some());
            publish(&[chosen.clone(), other(0), other(back)], 950, Some(7));
            draw(&mut bp, at(950), false);
            draw(&mut bp, at(950) + QUIET, false);
            assert!(bp.settings.input_test.is_some());
            publish(&[chosen.clone(), other(back)], 1110, Some(7));
            draw(&mut bp, at(1110), false);
            assert!(bp.settings.input_test.is_some());
            // Only exact generation change retires the older held source.
            // The replacement remains held and gets no old readout/credit.
            publish(&[chosen.clone(), other(back)], 1120, Some(8));
            assert!(matches!(shared.lock().unwrap().button_exit_source.as_ref().unwrap().release,
                BackRelease::Disconnected));
            draw(&mut bp, at(1120), false);
            draw(&mut bp, at(1120) + QUIET - Duration::from_millis(1), false);
            assert!(bp.settings.input_test.is_some());
            draw(&mut bp, at(1120) + QUIET, true);
            assert!(bp.settings.input_test.is_none());
            let retired = shared.lock().unwrap().clone();
            assert!(retired.retired && retired.live.is_none() && retired.bound.is_none());
            assert_eq!(bp.focus.current, Some(if selected_lost {
                Id::unique(("bp-set-row", CONTROLLER, "ctrl-refresh".to_string()))
            } else { entry }));
            assert!(!bp.focus.take_press());
            publish(&[selected_press.clone(), other(0)], 1300, Some(8));
            assert!(shared.lock().unwrap().retired && shared.lock().unwrap().live.is_none());
        }
    }
}

#[test]
fn m51r_root_return_distinguishes_release_from_same_caption_new_id() {
    let now = Instant::now();
    let at = |ms| now + Duration::from_millis(ms);
    for (swap, back) in [(false, 0x2000), (true, 0x1000)] {
        for new_id in [false, true] {
            let ctx = context();
            let mut bp = BigPicture::default();
            bp.open_settings_at(CONTROLLER, 0.0);
            let selected = pad("m51l-selected-return", 0);
            let entry = TestRequest::for_pad(&selected, TestOrigin::ExistingRoot, None).row_id;
            bp.focus.current = Some(entry);
            bp.settings.last_focus = Some(entry);
            let other = |buttons| pad("m51l-physical-return", buttons);
            let replacement = pad("m51l-same-caption-new-id", back);
            assert_eq!(replacement.name, other(back).name);
            assert_ne!(replacement.id, other(back).id);
            let device = Device::from(&selected);
            let mut test = example();
            test.pad = device.clone();
            let reader = test.shared.clone();
            *reader.lock().unwrap() = View { host: Some(TestOrigin::ExistingRoot),
                transport: Some(selected.connection), ..View::default() };
            let publish = |items: &[DetectedController], ms| {
                reader.lock().unwrap().ingest_pads_with_generation(
                    &device, items, swap, at(ms), |id| match id {
                        "m51l-physical-return" => Some(7),
                        "m51l-same-caption-new-id" => Some(8),
                        _ => None,
                    });
            };
            bp.settings.input_test = Some(test);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.0, 761.0));
            let draw = |bp: &mut BigPicture, when, presses: &[(Press, bool)]| {
                let mut out = ctx.run_ui(RawInput {
                    screen_rect: Some(screen), ..Default::default()
                }, |ui| {
                    assert!(input_test_at(bp, ui, &Theme::default(), 1.42, presses, swap, when));
                });
                finish_frame(&ctx, &mut out);
                assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(text) if text.galley.job.text == t!("Controller input test"))),
                    "finite viewport must reach the real input-test painter");
            };
            publish(&[selected.clone(), other(0)], 0);
            draw(&mut bp, at(0), &[]);
            for ms in [10, 210, 410, 610, 760] {
                publish(&[selected.clone(), other(back)], ms);
            }
            draw(&mut bp, at(760), &[]);
            assert!(bp.settings.input_test.as_ref().unwrap().leaving);
            assert!(matches!(reader.lock().unwrap().button_exit_source.as_ref().unwrap().release,
                BackRelease::Pending));
            // One exact neutral report may release the accepted old source.
            // An absent old ID and held same-caption replacement instead
            // retire that source, without borrowing the replacement's Back.
            let after = if new_id { replacement } else { other(0) };
            publish(&[selected.clone(), after.clone()], 770);
            let witness = reader.lock().unwrap().button_exit_source.as_ref().unwrap().release;
            if new_id {
                assert!(matches!(witness, BackRelease::Disconnected));
            } else {
                assert!(matches!(witness, BackRelease::Observed(ts) if ts == at(770)));
            }
            draw(&mut bp, at(770), &[]);
            // A real launcher queue item arriving at the would-be finish
            // boundary must still be drained by this visit, not its successor.
            draw(&mut bp, at(770) + QUIET, &[(Press::B, false)]);
            assert!(bp.settings.input_test.is_some());
            let clean = at(771) + QUIET;
            draw(&mut bp, clean, &[]);
            draw(&mut bp, clean + QUIET - Duration::from_millis(1), &[]);
            assert!(bp.settings.input_test.is_some());
            draw(&mut bp, clean + QUIET, &[]);
            assert!(bp.settings.input_test.is_none());
            assert_eq!(bp.focus.current, Some(entry));
            assert_eq!(bp.settings.last_focus, Some(entry));
            assert!(!bp.focus.take_press());
            publish(&[selected, after], 1120);
            let retired = reader.lock().unwrap();
            assert!(retired.retired && retired.live.is_none() && retired.bound.is_none());
        }
    }
}

#[test]
fn back_requires_a_release_on_each_attached_controller() {
    let now = Instant::now();
    let device = Device::from(&pad("a", 0));
    for (swap, back) in [(false, 0x2000), (true, 0x1000)] {
        let mut v = View::default();
        v.ingest(&device, &frame(vec![pad("a", 0)]), swap, now);
        for n in 1..=2 {
            v.ingest(&device, &frame(vec![pad("b", back), pad("a", 0)]), swap, now + HOLD * n);
            assert!(!v.exit && v.held.is_none());
        }
        // An unrelated stuck Back must not block the original controller.
        for n in 3..=4 {
            v.ingest(&device, &frame(vec![pad("b", back), pad("a", back)]), swap, now + HOLD * n);
        }
        assert!(v.exit);
    }
}

#[test]
fn guide_release_and_replacement_cannot_start_or_inherit_a_back_hold() {
    let now = Instant::now();
    let device = Device::from(&pad("a", 0));
    for (swap, back) in [(false, 0x2000), (true, 0x1000)] {
        let mut v = View::default();
        for (n, buttons) in [0, back | 0x0400, back, back, 0, back].into_iter().enumerate() {
            v.ingest(&device, &frame(vec![pad("a", 0), pad("b", buttons)]), swap, now + HOLD * n as u32);
            assert!(!v.exit);
        }
        let mut other = pad("b", back);
        other.product_id += 1;
        v.ingest(&device, &frame(vec![other, pad("a", 0)]), swap, now + HOLD * 6);
        assert!(!v.exit && v.held.is_none());
    }
}

#[test]
fn stuck_second_pad_does_not_block_a_fresh_back_on_the_first() {
    let now = Instant::now();
    let device = Device::from(&pad("a", 0));
    let mut v = View::default();
    for (n, buttons) in [0, 0x2000, 0x2000].into_iter().enumerate() {
        v.ingest(&device, &frame(vec![pad("a", buttons), pad("b", 0x2000)]), false, now + HOLD * n as u32);
    }
    assert!(v.exit);
}

#[test]
fn swapped_back_waits_for_a_fresh_press_after_opening() {
    let mut view = View::default();
    let now = Instant::now();
    let device = Device::from(&pad("a", 0));
    view.ingest(&device, &frame(vec![]), true, now);
    for (ms, buttons, exit) in [
        (0, 0x1000, false),
        (1000, 0x1000, false),
        (1001, 0, false),
        (1002, 0x2000, false),
        (2000, 0x2000, false),
        (2010, 0x1400, false),
        (2800, 0x1400, false),
        (2801, 0, false),
        (2810, 0x1000, false),
        (3560, 0x1000, true),
    ] {
        view.ingest(
            &device,
            &frame(vec![pad("a", buttons)]),
            true,
            now + Duration::from_millis(ms),
        );
        assert_eq!(view.exit, exit);
    }
}

#[test]
fn stale_test_row_rejects_same_named_replacement_and_ambiguous_identity() {
    let original = pad("a", 0);
    let target = Device::from(&original);
    let mut replacement = pad("b", 0);
    assert!(!target.available(std::slice::from_ref(&replacement)));
    replacement.id = original.id.clone();
    replacement.product_id += 1;
    assert!(!target.available(std::slice::from_ref(&replacement)));
    assert!(!target.available(&[original.clone(), replacement]));
    let mut moved = original;
    moved.slot = Some(3);
    assert!(target.available(&[pad("b", 0), moved]));
}

#[test]
fn slot_changes_are_safe_but_removal_does_not_rebind_a_recycled_device() {
    let mut view = View::default();
    let now = Instant::now();
    let device = Device::from(&pad("a", 0));
    let empty = frame(vec![]);
    view.ingest(&device, &empty, false, now);
    assert!(!view.disconnected);
    let mut changed = pad("a", 0);
    changed.slot = Some(3);
    view.ingest(&device, &frame(vec![pad("b", 0x1000), changed]), false, now);
    assert_eq!(view.live.as_ref().unwrap().raw_buttons, 0);
    view.ingest(&device, &frame(vec![pad("a", 0x4000)]), false, now);
    assert_ne!(view.seen.0, 0);
    view.ingest(&device, &frame(vec![pad("b", 0)]), false, now);
    assert!(view.disconnected && view.live.is_none() && view.seen.0 == 0);
    view.ingest(&device, &frame(vec![pad("a", 0x1000)]), false, now);
    assert!(view.disconnected && view.live.is_none());
    // The remaining controller can still return to the refresh row
    // after a neutral report on its new connection.
    view.ingest(&device, &frame(vec![pad("b", 0)]), false, now);
    for elapsed in [Duration::ZERO, HOLD] {
        view.ingest(&device, &frame(vec![pad("b", 0x2000)]), false, now + elapsed);
    }
    assert!(view.exit);
}

#[test]
fn an_ambiguous_or_unavailable_device_cannot_report_a_false_test() {
    let now = Instant::now();
    let device = Device::from(&pad("a", 0));
    let mut wrong = pad("a", 0);
    wrong.vendor_id += 1;
    for sample in [frame(vec![]), frame(vec![wrong]), frame(vec![pad("a", 0), pad("a", 0)])] {
        let mut v = View::default();
        v.ingest(&device, &sample, false, now);
        v.ingest(&device, &sample, false, now);
        assert!(v.disconnected && v.live.is_none());
    }
    let mut unreadable = pad("a", 0);
    unreadable.backend = "sysfs";
    assert!(matches!(
        rows(&BigPicture::default(), &frame(vec![unreadable])).as_slice(),
        [Row::Info { .. }]
    ));
}

#[test]
fn visible_samples_are_finite_and_identical_jitter_does_not_wake_the_ui() {
    let mut view = View::default();
    let now = Instant::now();
    let device = Device::from(&pad("a", 0));
    let mut sample = pad("a", 0);
    sample.live.raw_ry = 0.982;
    sample.live.raw_lt = -0.01;
    sample.live.rt = 1.02;
    sample.live.ly = f32::NAN;
    sample.live.accel = [f32::INFINITY, 9.81, 0.43];
    assert!(view.ingest(&device, &frame(vec![sample.clone()]), false, now));
    let input = view.live.as_ref().unwrap();
    assert_eq!((input.raw_ry, input.raw_lt, input.rt, input.ly), (0.98, 0., 1., 0.));
    assert_eq!(input.accel, [0., 9.8, 0.4]);
    sample.live.raw_ry = 0.978;
    assert!(!view.ingest(&device, &frame(vec![sample]), false, now));
}

#[test]
fn closing_drains_all_queued_presses_before_returning() {
    let mut test = example();
    let now = Instant::now();
    assert!(!test.quiet(now, true));
    test.leaving = true;
    assert!(!test.quiet(now, true));
    assert!(!test.quiet(now + QUIET, false));
    assert!(!test.quiet(now + QUIET, true));
    assert!(test.quiet(now + 2 * QUIET, true));
}

fn context() -> Context {
    let ctx = Context::default();
    let mut fonts = FontDefinitions::default();
    let fallback = fonts.families[&FontFamily::Proportional].clone();
    fonts.families.insert(ui::widgets::font_semibold(14.).family, fallback);
    ctx.set_fonts(fonts);
    ctx
}

#[test]
fn handheld_and_docked_layouts_keep_controls_on_screen() {
    let ctx = context();
    let sample = example();
    let view = sample.shared.lock().unwrap().clone();
    for (width, height, scale) in [
        (960., 540., 0.7),
        (1280., 800., 1.2),
        (1920., 1080., 1.35),
        (2560., 1080., 2.0),
    ] {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(width, height));
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                assert!(!display::draw_with_gyro(
                    ui,
                    &Theme::default(),
                    scale,
                    &sample.pad,
                    &view,
                    sample.calibration,
                    false,
                    false,
                    None,
                ).0);
            },
        );
        finish_frame(&ctx, &mut output);
        assert!(output.shapes.len() > 40);
        for shape in &output.shapes {
            let bounds = shape.shape.visual_bounding_rect();
            assert!(
                !bounds.is_positive() || screen.expand(2.).contains_rect(bounds),
                "{bounds:?} outside {screen:?}"
            );
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[test]
fn wake_drops_the_old_test_and_cache_without_stealing_unrelated_focus() {
    let mut bp = BigPicture::default();
    bp.open(Page::Settings, 1.0);
    bp.settings.section = CONTROLLER;
    bp.settings.controller_cache = Some((Instant::now(), frame(vec![pad("old", 0)])));
    bp.settings.input_test = Some(example());
    bp.invalidate_pad_test();
    assert!(bp.settings.input_test.is_none());
    assert!(bp.settings.controller_cache.is_none());
    assert_eq!(bp.focus.current, Some(Id::unique(("bp-set-row", CONTROLLER, "ctrl-refresh".to_string()))));
    let other = Id::unique("other");
    bp.focus.current = Some(other);
    bp.invalidate_pad_test();
    assert_eq!(bp.focus.current, Some(other));
}

#[test]
fn modal_consumes_menu_shortcuts_and_restores_refresh_focus_after_disconnect() {
    let ctx = context();
    let mut bp = BigPicture::default();
    bp.open(Page::Settings, 1.0);
    bp.settings.section = CONTROLLER;
    bp.settings.input_test = Some(example());
    let render = |bp: &mut BigPicture, presses: &[(Press, bool)]| {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280., 720.));
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                assert!(input_test(bp, ui, &Theme::default(), 1., presses, false));
            },
        );
        finish_frame(&ctx, &mut output);
    };
    render(
        &mut bp,
        &[
            (Press::Guide, false),
            (Press::Start, false),
            (Press::QuickAccess, false),
            (Press::A, false),
            (Press::B, false),
        ],
    );
    let test = bp.settings.input_test.as_mut().unwrap();
    assert!(!test.leaving && bp.menu.is_none() && bp.quick_access.is_none());
    test.shared.lock().unwrap().held = Some(("test".into(), Instant::now() - HOLD));
    render(&mut bp, &[]);
    let test = bp.settings.input_test.as_mut().unwrap();
    assert!(!test.leaving, "a stale sample cannot complete a hold");
    *test.shared.lock().unwrap() = View {
        disconnected: true,
        ..Default::default()
    };
    render(&mut bp, &[(Press::B, true)]);
    let test = bp.settings.input_test.as_mut().unwrap();
    assert!(test.leaving);
    test.quiet_since = Some(Instant::now() - QUIET);
    render(&mut bp, &[]);
    assert!(bp.settings.input_test.is_none());
    assert_eq!(
        bp.focus.current,
        Some(Id::unique(("bp-set-row", CONTROLLER, "ctrl-refresh".to_string())))
    );
}

#[test]
fn motion_reason_distinguishes_virtual_xbox360_target_from_hardware_unavailable() {
    let mut xb360 = Device::from(&pad("sdl-1-1", 0));
    xb360.name = "Microsoft X-Box 360 pad".into();
    xb360.vendor = 0x045e;
    xb360.product = 0x028e;
    xb360.has_gyro = false;

    let mixed = vec!["deck-uhid".into(), "keyboard".into(), "mouse".into(), "xb360".into()];
    assert_eq!(
        classify_motion_reason(&xb360, Some(&mixed)),
        MotionReason::VirtualXbox360 {
            target_profile: "deck-uhid, xb360".into(),
        }
    );

    let xb_only = vec!["xb360".into(), "keyboard".into(), "mouse".into()];
    assert_eq!(
        classify_motion_reason(&xb360, Some(&xb_only)),
        MotionReason::VirtualXbox360 {
            target_profile: "xb360".into(),
        }
    );

    // Without an active InputPlumber xb360 target, never mislabel a physical pad as virtual.
    assert_eq!(classify_motion_reason(&xb360, None), MotionReason::HardwareUnavailable);
    let deck_only = vec!["deck-uhid".into(), "keyboard".into(), "mouse".into()];
    assert_eq!(
        classify_motion_reason(&xb360, Some(&deck_only)),
        MotionReason::HardwareUnavailable
    );

    // A non-Xbox controller without gyro reports hardware unavailability even if xb360 is active.
    let mut dualsense = Device::from(&pad("sdl-2-2", 0));
    dualsense.name = "DualSense Wireless Controller".into();
    dualsense.vendor = 0x054c;
    dualsense.product = 0x0ce6;
    dualsense.has_gyro = false;
    assert_eq!(
        classify_motion_reason(&dualsense, Some(&mixed)),
        MotionReason::HardwareUnavailable
    );

    // A gyro-capable controller never maps to VirtualXbox360.
    let mut with_gyro = xb360.clone();
    with_gyro.has_gyro = true;
    assert_eq!(
        classify_motion_reason(&with_gyro, Some(&mixed)),
        MotionReason::HardwareUnavailable
    );
}

#[test]
fn motion_reason_variants_render_within_bounds_at_handheld_and_docked_sizes() {
    let ctx = context();
    for reason in [
        MotionReason::HardwareUnavailable,
        MotionReason::VirtualXbox360 {
            target_profile: "deck-uhid, xb360".into(),
        },
    ] {
        let mut sample = example();
        sample.pad.has_gyro = false;
        sample.shared.lock().unwrap().motion_reason = reason;
        let view = sample.shared.lock().unwrap().clone();
        for (width, height, scale) in [(960., 540., 0.7), (1280., 800., 1.2)] {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(width, height));
            let mut output = ctx.run_ui(
                RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    assert!(!display::draw_with_gyro(
                        ui,
                        &Theme::default(),
                        scale,
                        &sample.pad,
                        &view,
                        sample.calibration,
                        false,
                        false,
                        None,
                    ).0);
                },
            );
            finish_frame(&ctx, &mut output);
            assert!(output.shapes.len() > 40);
            for shape in &output.shapes {
                let bounds = shape.shape.visual_bounding_rect();
                assert!(
                    !bounds.is_positive() || screen.expand(2.).contains_rect(bounds),
                    "{bounds:?} outside {screen:?}"
                );
            }
        }
    }
}

#[test]
fn stale_or_interrupted_disconnect_exit_restores_refresh_focus() {
    let ctx = context();
    let refresh_id = Some(Id::unique(("bp-set-row", CONTROLLER, "ctrl-refresh".to_string())));
    let stale_key = controller_test_row_key(&pad("gone", 0));
    let stale_row = Some(Id::unique(("bp-set-row", CONTROLLER, stale_key.as_str())));

    let render = |bp: &mut BigPicture, presses: &[(Press, bool)]| {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280., 720.));
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                assert!(input_test(bp, ui, &Theme::default(), 1., presses, false));
            },
        );
        finish_frame(&ctx, &mut output);
    };

    // Case 1: Controller vanished at enumeration boundary (stale, never live); exiting restores refresh focus.
    let mut bp = BigPicture::default();
    bp.open(Page::Settings, 1.0);
    bp.settings.section = CONTROLLER;
    bp.focus.current = stale_row;
    let test = example();
    *test.shared.lock().unwrap() = View {
        stale: true,
        ..Default::default()
    };
    bp.settings.input_test = Some(test);
    render(&mut bp, &[(Press::B, true)]);
    bp.settings.input_test.as_mut().unwrap().quiet_since = Some(Instant::now() - QUIET);
    render(&mut bp, &[]);
    assert!(bp.settings.input_test.is_none());
    assert_eq!(bp.focus.current, refresh_id);

    // Case 2: Disconnected test interrupted by opening Guide menu still repairs settings focus and clears cache.
    let mut bp = BigPicture::default();
    bp.open(Page::Settings, 1.0);
    bp.settings.section = CONTROLLER;
    bp.focus.current = stale_row;
    bp.settings.controller_cache = Some((Instant::now(), frame(vec![pad("gone", 0)])));
    let test = example();
    *test.shared.lock().unwrap() = View {
        disconnected: true,
        ..Default::default()
    };
    bp.settings.input_test = Some(test);
    bp.open_menu(1.0);
    render(&mut bp, &[]);
    assert!(bp.settings.input_test.is_none());
    assert!(bp.settings.controller_cache.is_none());
    assert_eq!(bp.focus.current, refresh_id);
    assert_eq!(bp.settings.last_focus, refresh_id);
}


fn calibration_root(ctx: &Context) -> BigPicture {
    use super::super::{ActiveSkin, apply_live_skin_with_path};
    let mut bp = BigPicture::default();
    bp.open_settings_at(CONTROLLER, 0.0);
    apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
    bp.sync_skin_with_ctx(ctx);
    bp.settings.last_row_index = Some(0);
    bp.scroller("rows").pos = 33.0;
    bp.scroller("rows").target = 61.0;
    bp
}

fn activate_real_calibration_row(
    ctx: &Context, bp: &mut BigPicture, row: Row, next: impl FnOnce(&mut BigPicture, Act),
) {
    let Row::Button { key, act, .. } = row else { panic!("expected a real Settings button") };
    let id = Id::unique(("bp-set-row", CONTROLLER, key.as_str()));
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280., 720.));
    use super::super::dropdowns::{W21BodyActivation, W21BodyInput};

    let rect = Rect::from_min_size(egui::pos2(320., 110.), vec2(480., 62.));
    // Real Settings entry invalidates the old focus geometry. Paint the
    // selected row without A first, then send a fresh edge in a later frame.
    bp.focus.current = Some(id);
    for confirm in [false, true] {
        let mut confirmations = 0;
        let mut visible_focus = false;
        let mut output = ctx.run_ui(
            RawInput { screen_rect: Some(screen), focused: true, ..Default::default() },
            |ui| {
                if ui.ctx().will_discard() {
                    return;
                }
                let clip = screen.intersect(ui.clip_rect());
                let body = W21BodyInput {
                    native: bp.is_steam_skin(),
                    active: bp.page() == Page::Settings && bp.settings.section == CONTROLLER
                        && ui.is_enabled() && ui.is_visible()
                        && crate::bigpicture::handoff::focused(ui.ctx()),
                    // The fixed fixture rect is settled; the saved bookmark
                    // scroll/target are kept independently for Back checks.
                    scrolling: false,
                    direction: None,
                    clip,
                    reveal: std::cell::Cell::new(None),
                };
                bp.focus.begin(ui, None, confirm);
                let hit = body.focus_item(&mut bp.focus, ui, id, rect, clip);
                visible_focus |= body.native && body.active && hit.focused
                    && body.visible(rect, None);
                if matches!(body.activate(ui, id, &hit, rect, None), W21BodyActivation::Confirm) {
                    confirmations += 1;
                }
                bp.focus.end(&[id], id);
            },
        );
        finish_frame(ctx, &mut output);
        assert!(visible_focus, "the actual Settings row must be fully visible and focused");
        assert_eq!(confirmations, usize::from(confirm), "only a fresh A may activate the row");
    }

    next(bp, act);
}

#[test]
fn w183_guide_uses_real_settings_buttons_and_restores_entry_focus() {
    use super::super::{ControllerPanel, apply_controller_calibration_transition, controller_panel_rows,
        current_controller_panel, controller_calibration_row_id, navigate_controller_panel, open_controller_panel,
        panel_entry, settings_rows_for_skin};
    let ctx = context();
    let mut bp = calibration_root(&ctx);
    let root = settings_rows_for_skin(&bp, vec![], true);
    let row = root.into_iter().find(|r| matches!(r, Row::Button { key, .. } if key == "ctrl-guide-entry")).unwrap();
    activate_real_calibration_row(&ctx, &mut bp, row, |bp, act| {
        let Act::OpenControllerPanel(panel) = act else { panic!("missing guide action") };
        assert_eq!(panel, ControllerPanel::GUIDE);
        assert!(open_controller_panel(bp, panel));
    });
    for n in 1..=5 {
        apply_controller_calibration_transition(&mut bp);
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id("ctrl-wizard-next")));
        let panel = current_controller_panel(&bp).unwrap();
        let rows = controller_panel_rows(&mut bp, &ctx, panel);
        assert!(matches!(rows.first(), Some(Row::Info { label, .. }) if label.starts_with(&format!("{n}/5"))));
        let next = rows.into_iter().find(|r| matches!(r, Row::Button { act: Act::ControllerPanelNext, .. })).unwrap();
        activate_real_calibration_row(&ctx, &mut bp, next, |bp, _| assert!(navigate_controller_panel(bp, true)));
    }
    assert!(current_controller_panel(&bp).is_none());
    apply_controller_calibration_transition(&mut bp);
    assert_eq!(bp.focus.current, Some(controller_calibration_row_id(panel_entry(ControllerPanel::GUIDE))));
    assert_eq!((bp.scroller("rows").pos, bp.scroller("rows").target), (33., 61.));
}

#[test]
fn w183_wizard_routes_real_axes_gyro_selection_and_haptics_without_writes() {
    use super::super::{ControllerPanel, controller_panel_rows, navigate_controller_panel, open_controller_panel};
    let ctx = context();
    let mut bp = calibration_root(&ctx);
    let mut sensor = pad("imu", 0);
    sensor.has_gyro = true;
    let inventory = frame(vec![sensor.clone()]);
    bp.settings.controller_count = Some(bp.pads);
    bp.settings.controller_cache = Some((Instant::now(), inventory));
    assert!(open_controller_panel(&mut bp, ControllerPanel::WIZARD));
    let mut panel = ControllerPanel::WIZARD;
    for axis in ["ctrl-ldz", "ctrl-rdz"] {
        let rows = controller_panel_rows(&mut bp, &ctx, panel);
        assert!(rows.iter().any(|r| matches!(r, Row::Choice { key, .. } if key == axis)));
        assert!(!rows.iter().any(|r| matches!(r, Row::Choice { key, .. } if (key == "ctrl-ldz" || key == "ctrl-rdz") && key != axis)));
        assert!(rows.iter().any(|r| matches!(r, Row::Button { act: Act::TestController(req), .. } if req.origin == TestOrigin::WizardObserve && req.origin.read_only())));
        assert!(navigate_controller_panel(&mut bp, true));
        panel = panel.next().unwrap();
    }
    // The native identity/IMU selector must reject the same pad after an IMU capability change.
    assert!(wizard_gyro_device(&frame(vec![sensor.clone()]), None).is_ok());
    sensor.has_gyro = false;
    assert!(wizard_gyro_device(&frame(vec![sensor]), None).is_err());
    assert!(navigate_controller_panel(&mut bp, true));
    let rows = controller_panel_rows(&mut bp, &ctx, panel.next().unwrap());
    assert!(rows.iter().any(|r| matches!(r, Row::Toggle { key, .. } if key == "ctrl-rumble")));
    for key in ["ctrl-rumble-intensity", "ctrl-ui-haptics"] {
        assert!(rows.iter().any(|r| matches!(r, Row::Choice { key: actual, .. } if actual == key)));
    }
    // No action that mutates preferences, monitors live devices, or emits pulses is invoked.
    assert!(bp.settings.input_test.is_none());
}

fn calibration_visit(ctx: &Context, bp: &mut BigPicture, snapshot: &DetectionSnapshot) -> Row {
    use super::super::{
        CONTROLLER_CALIBRATION_ENTRY, CONTROLLER_CALIBRATION_BACK,
        apply_controller_calibration_transition, controller_calibration_rows, open_controller_calibration,
        controller_calibration_row_id, settings_rows_for_skin,
    };
    let selected_key = controller_test_row_key(&pad("selected", 0));
    let mut sysfs = pad("sysfs", 0);
    sysfs.backend = "sysfs";
    let sysfs_key = controller_test_row_key(&sysfs);
    let legacy_keys = device_rows(bp, snapshot, TestOrigin::ExistingRoot);
    assert!(legacy_keys.iter().any(|row| matches!(row,
        Row::Button { key, act: Act::TestController(request), .. }
        if key == &selected_key && request.origin == TestOrigin::ExistingRoot)));
    let original_skin = settings_rows_for_skin(bp, legacy_keys, false);
    assert!(!original_skin.iter().any(|row| matches!(row,
        Row::Button { key, .. } if key == CONTROLLER_CALIBRATION_ENTRY)));
    let mut root = settings_rows_for_skin(bp, original_skin, true);
    assert!(root.iter().any(|row| matches!(row, Row::Button { key, .. } if key == &selected_key)));
    let i = root.iter().position(|row| matches!(row, Row::Button { key, .. } if key == CONTROLLER_CALIBRATION_ENTRY)).unwrap();
    activate_real_calibration_row(ctx, bp, root.remove(i), |bp, act| {
        assert!(matches!(act, Act::OpenControllerCalibration));
        assert!(open_controller_calibration(bp));
    });
    apply_controller_calibration_transition(bp);
    assert_eq!(bp.focus.current, Some(controller_calibration_row_id(CONTROLLER_CALIBRATION_BACK)));
    let mut rows = controller_calibration_rows(bp, snapshot);
    assert!(matches!(rows.first(), Some(Row::Button { act: Act::BackControllerCalibration, .. })));
    assert!(rows.iter().any(|row| matches!(row, Row::Button { key, .. } if key == "ctrl-refresh")));
    assert!(!rows.iter().any(|row| matches!(row, Row::Button { key, .. } if key == &sysfs_key)));
    let i = rows.iter().position(|row| matches!(row, Row::Button { key, .. } if key == &selected_key)).unwrap();
    rows.remove(i)
}

fn inert_calibration_reader(request: TestRequest) -> Test {
    assert_eq!(request.pad.id, "selected");
    assert!(matches!(request.origin, TestOrigin::CalibrationReadOnly));
    Test {
        pad: request.pad,
        shared: Arc::new(Mutex::new(View { selected_back_only: true,
            details: Some(details::Tracking::default()), detail_visit: request.detail_visit, ..View::default() })),
        _subscription: None,
        leaving: false,
        quiet_since: None,
        quiet_detail_epoch: None,
        quiet_detail_revision: None,
        calibration: PadCalibration::default(),
        gyro_calibrator: GyroCalibrator::new(false),
        gyro_scope: None,
        read_only: true,
    }
}

fn calibration_modal(
    ctx: &Context, bp: &mut BigPicture, presses: &[(Press, bool)], swap: bool, now: Instant,
) {
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280., 720.));
    let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
        assert!(input_test_at(bp, ui, &Theme::default(), 1., presses, swap, now));
    });
    finish_frame(ctx, &mut out);
}

fn feed_calibration(bp: &BigPicture, detected: impl IntoIterator<Item = DetectedController>, swap: bool, at: Instant) {
    let test = bp.settings.input_test.as_ref().unwrap();
    assert!(test._subscription.is_none() && test.read_only);
    test.shared.lock().unwrap().ingest(&test.pad, &frame(detected.into_iter().collect()), swap, at);
}

#[test]
fn m5_calibration_test_routes_real_selected_row_through_hold_release_and_parent_back() {
    use super::super::{
        CONTROLLER_CALIBRATION_ENTRY, apply_controller_calibration_transition,
        consume_active_settings_back, controller_calibration_row_id,
    };
    for swap in [false, true] {
        let ctx = context();
        let mut bp = calibration_root(&ctx);
        let mut sysfs = pad("sysfs", 0);
        sysfs.backend = "sysfs";
        let pads = frame(vec![pad("other", 0), pad("selected", 0), sysfs]);
        let row = calibration_visit(&ctx, &mut bp, &pads);
        activate_real_calibration_row(&ctx, &mut bp, row, |bp, act| {
            let Act::TestController(request) = act else { panic!("device route is not typed") };
            assert!(activate_with(bp, &ctx, request, || pads, inert_calibration_reader));
        });
        assert!(!consume_active_settings_back(&mut bp), "global Back cannot pop an owned test");

        let now = Instant::now();
        let at = |millis| now + Duration::from_millis(millis);
        let (confirm, back) = if swap { (0x2000, 0x1000) } else { (0x1000, 0x2000) };
        feed_calibration(&bp, [pad("selected", confirm), pad("other", 0)], swap, at(0));
        calibration_modal(&ctx, &mut bp, &[(Press::A, false)], swap, at(0));
        {
            let test=bp.settings.input_test.as_ref().unwrap();
            assert_eq!(test.shared.lock().unwrap().seen.0, 0, "opening A must be suppressed");
        }
        let mut axes = pad("selected", 0);
        axes.live.raw_lx = 0.37;
        feed_calibration(&bp, [axes, pad("other", 0)], swap, at(20));
        assert!((bp.settings.input_test.as_ref().unwrap().shared.lock().unwrap().live.as_ref().unwrap()
            .raw_lx - 0.37).abs() < 0.001);
        feed_calibration(&bp, [pad("selected", back), pad("other", 0)], swap, at(21));
        calibration_modal(&ctx, &mut bp, &[(Press::B, false)], swap, at(21));
        assert!(!bp.settings.input_test.as_ref().unwrap().leaving, "short B is test data");
        feed_calibration(&bp, [pad("selected", 0), pad("other", 0)], swap, at(159));
        for millis in [160, 1000] {
            feed_calibration(&bp, [pad("other", back), pad("selected", 0)], swap, at(millis));
            calibration_modal(&ctx, &mut bp, &[], swap, at(millis));
            assert!(!bp.settings.input_test.as_ref().unwrap().leaving, "other identity cannot exit this test");
        }
        for (millis, leaving) in [(1100, false), (1849, false), (1850, true), (2000, true)] {
            feed_calibration(&bp, [pad("other", back), pad("selected", back)], swap, at(millis));
            calibration_modal(&ctx, &mut bp, &[], swap, at(millis));
            let test = bp.settings.input_test.as_ref().unwrap();
            assert_eq!(test.leaving, leaving);
            assert!(test.quiet_since.is_none(), "do not expose parent while selected Back is held");
        }
        feed_calibration(&bp, [pad("selected", 0), pad("other", back)], swap, at(2100));
        calibration_modal(&ctx, &mut bp, &[], swap, at(2100));
        calibration_modal(&ctx, &mut bp, &[], swap, at(2239));
        assert!(bp.settings.input_test.is_some());
        calibration_modal(&ctx, &mut bp, &[], swap, at(2240));
        assert!(bp.settings.input_test.is_none());
        assert!(controller_calibration_active(&bp));
        let selected_key = controller_test_row_key(&pad("selected", 0));
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(&selected_key)));

        bp.back(1.0); // unified input/footer Back consumes only Calibration
        assert_eq!(bp.page(), Page::Settings);
        assert!(!controller_calibration_active(&bp));
        apply_controller_calibration_transition(&mut bp);
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(CONTROLLER_CALIBRATION_ENTRY)));
        assert_eq!(bp.scroller("rows").pos, 33.0);
        assert_eq!(bp.scroller("rows").target, 61.0);
        bp.back(2.0);
        assert_ne!(bp.page(), Page::Settings);
    }
}

#[test]
fn calibration_details_show_only_the_selected_epochs_fresh_inputs() {
    use details::Section;
    let ctx = context();
    let mut bp = calibration_root(&ctx);
    let pads = frame(vec![pad("selected", 0), pad("other", 0)]);
    let row = calibration_visit(&ctx, &mut bp, &pads);
    activate_real_calibration_row(&ctx, &mut bp, row, |bp, act| {
        let Act::TestController(request) = act else { panic!("expected selected request") };
        assert!(activate_with(bp, &ctx, request, || pads, inert_calibration_reader));
    });
    let now = Instant::now();
    let at = |ms| now + Duration::from_millis(ms);
    let section = |bp: &BigPicture| bp.settings.input_test.as_ref().unwrap().shared
        .lock().unwrap().details.as_ref().unwrap().section;
    feed_calibration(&bp, [pad("selected", 0), pad("other", 0)], false, at(0));
    let mut unrelated_motion = pad("other", 0x0200);
    unrelated_motion.has_gyro = true;
    unrelated_motion.live.has_motion = true;
    unrelated_motion.live.raw_gyro = [1.0, 2.0, 3.0];
    feed_calibration(&bp, [pad("selected", 0), unrelated_motion], false, at(1));
    assert_eq!(section(&bp), Section::General);
    {
        let test = bp.settings.input_test.as_ref().unwrap();
        let mut view = test.shared.lock().unwrap();
        let detail = view.details.as_mut().unwrap();
        assert!(!detail.motion_capable());
        assert!(!detail.select(Section::Sensors));
        assert!(detail.sample(at(1)).unwrap().0.raw_gyro.is_none());
    }
    let mut selected = pad("selected", 0x0200);
    selected.live.pad_test.axes = [Some(true), None, Some(true), None, None, None];
    selected.live.raw_lx = -0.37;
    selected.live.raw_rx = 0.78;
    feed_calibration(&bp, [selected, pad("other", 0)], false, at(2));
    assert_eq!(section(&bp), Section::Left);
    calibration_modal(&ctx, &mut bp, &[], false, at(2));
    {
        let test = bp.settings.input_test.as_ref().unwrap();
        let view = test.shared.lock().unwrap();
        let detail = view.details.as_ref().unwrap();
        let (sample, _) = detail.sample(at(2)).expect("a fresh selected sample");
        assert_eq!(sample.left.raw[0], Some(-0.37));
        assert_eq!(sample.right.raw[0], Some(0.78));
        assert!(detail.sample(at(502)).is_none());
    }
    let mut other = pad("other", 0);
    other.live.raw_lx = 1.0;
    feed_calibration(&bp, [other], false, at(510));
    let test = bp.settings.input_test.as_ref().unwrap();
    let view = test.shared.lock().unwrap();
    assert!(view.disconnected);
    assert!(view.details.as_ref().unwrap().sample(at(510)).is_none());
}

#[test]
fn calibration_detail_pointer_commit_checks_device_epoch_revision_and_exit() {
    use details::Section;
    let mut view = View { selected_back_only: true,
        details: Some(details::Tracking::default()), ..View::default() };
    let initial = pad("selected", 0);
    let device = Device::from(&initial);
    let now = Instant::now();
    view.ingest(&device, &frame(vec![initial.clone()]), false, now);
    let bound = view.bound.clone().expect("bound selected device");
    let other_epoch = Arc::new((*bound).clone());
    let rev = view.details.as_ref().unwrap().revision();
    assert!(!view.select_detail_section(&other_epoch, rev, Section::Left, now));
    assert!(view.select_detail_section(&bound, rev, Section::Left, now));
    assert!(!view.select_detail_section(&bound, rev, Section::Right, now));
    // The device has begun holding Back between draw and pointer dispatch.
    view.ingest(&device, &frame(vec![pad("selected", 0x2000)]), false,
        now + Duration::from_millis(1));
    assert!(view.held.is_some());
    let current = view.details.as_ref().unwrap().revision();
    assert!(!view.select_detail_section(&bound, current, Section::Right,
        now + Duration::from_millis(1)));
    view.ingest(&device, &frame(vec![initial]), false, now + Duration::from_millis(2));
    assert!(view.held.is_none());
    assert!(!view.select_detail_section(&bound, current, Section::Right,
        now + Duration::from_millis(2)));
    let released = view.details.as_ref().unwrap().revision();
    assert!(view.select_detail_section(&bound, released, Section::Right,
        now + Duration::from_millis(2)));
    view.exit = true;
    view.ingest(&device, &frame(vec![pad("selected", 0x0200)]), false,
        now + Duration::from_millis(3));
    assert_eq!(view.details.as_ref().unwrap().section, Section::Right,
        "a late shoulder cannot change the leaving route");
    // Even if the identity string is unchanged, retirement invalidates it.
    view.ingest(&device, &frame(vec![]), false, now + Duration::from_millis(4));
    assert!(view.disconnected);
    let rev = view.details.as_ref().unwrap().revision();
    assert!(!view.select_detail_section(&bound, rev, Section::General,
        now + Duration::from_millis(4)));
}

fn inert_detail_exit(selected: &DetectedController) -> Test {
    let mut test = example();
    test.pad = Device::from(selected);
    test.read_only = true;
    test.leaving = true;
    test.shared = Arc::new(Mutex::new(View { selected_back_only: true,
        details: Some(details::Tracking::default()), ..View::default() }));
    test
}

#[test]
fn calibration_exit_compares_latest_back_and_requires_nonexpired_physical_release() {
    let selected = pad("selected", 0);
    let mut test = inert_detail_exit(&selected);
    let start = Instant::now();
    let feed = |test: &Test, pad: DetectedController, at: Instant| {
        test.shared.lock().unwrap().ingest(&test.pad, &frame(vec![pad]), false, at);
    };
    feed(&test, selected.clone(), start);
    let drawn = test.shared.lock().unwrap().clone();
    assert!(!test.calibration_exit_barrier(|| start, true, false).0);
    // This publication arrives after drawing began, at the old quiet deadline.
    feed(&test, pad("selected", 0x2000), start + QUIET);
    assert_eq!(drawn.live.as_ref().unwrap().raw_buttons, 0);
    assert!(!test.calibration_exit_barrier(|| start + QUIET, true, false).0);
    assert!(test.quiet_since.is_none());

    let held = start + QUIET + HOLD;
    feed(&test, pad("selected", 0x2000), held);
    assert!(test.shared.lock().unwrap().exit);
    let released = held + Duration::from_millis(1);
    feed(&test, selected.clone(), released);
    let stale = released + details::MAX_SAMPLE_AGE;
    assert!(!test.calibration_exit_barrier(|| stale, true, false).0);
    assert!(test.quiet_since.is_none(), "expired neutral is not a physical release proof");
    let fresh = stale + Duration::from_millis(1);
    feed(&test, selected.clone(), fresh);
    assert!(!test.calibration_exit_barrier(|| fresh, true, false).0);
    assert_eq!(test.calibration_exit_barrier(|| fresh + QUIET, true, false).0, true);
    let mut late = test.shared.lock().unwrap();
    assert!(late.retired && late.details.is_none() && late.live.is_none());
    assert!(!late.ingest(&test.pad, &frame(vec![selected]), false, fresh + QUIET));
    assert!(late.live.is_none());
}

#[test]
fn calibration_quiet_requires_continuous_revision_without_axial_drift_trapping_exit() {
    for swap in [false, true] {
        let back = if swap { 0x1000 } else { 0x2000 };
        for interrupted in [0, 1, 2] {
            let selected = pad("selected", 0);
            let mut test = inert_detail_exit(&selected);
            let start = Instant::now();
            let feed = |test: &Test, pad: DetectedController, at: Instant| {
                test.shared.lock().unwrap().ingest(&test.pad, &frame(vec![pad]), swap, at);
            };
            feed(&test, selected.clone(), start);
            assert!(!test.calibration_exit_barrier(|| start, true, swap).0);
            let revision = test.shared.lock().unwrap().details.as_ref().unwrap().revision();

            let check_at = match interrupted {
                0 => {
                    // A short selected Back pulse began and ended between frames.
                    feed(&test, pad("selected", back), start + Duration::from_millis(1));
                    feed(&test, selected.clone(), start + Duration::from_millis(2));
                    start + QUIET
                }
                1 => {
                    // Identical neutral resumed after publication expiry while
                    // UI had no opportunity to sample the intermediate gap.
                    let resumed = start + details::MAX_SAMPLE_AGE;
                    feed(&test, selected.clone(), resumed);
                    resumed
                }
                _ => {
                    // A drifting stick changes values, not quiet continuity.
                    let mut moving = selected.clone();
                    moving.live.raw_lx = 0.8;
                    feed(&test, moving, start + QUIET / 2);
                    start + QUIET
                }
            };
            let next_revision = test.shared.lock().unwrap().details.as_ref().unwrap().revision();
            if interrupted < 2 {
                assert_ne!(revision, next_revision);
                assert!(!test.calibration_exit_barrier(|| check_at, true, swap).0);
                assert_eq!(test.quiet_since, Some(check_at));
                assert!(!test.calibration_exit_barrier(
                    || check_at + QUIET - Duration::from_millis(1), true, swap).0);
                assert!(test.calibration_exit_barrier(|| check_at + QUIET, true, swap).0);
            } else {
                assert_eq!(revision, next_revision);
                assert!(test.calibration_exit_barrier(|| check_at, true, swap).0);
            }
        }
    }
}

#[test]
fn calibration_exit_rebind_cannot_inherit_old_quiet_window_and_drop_seals_reader() {
    let owned = |id: &str| {
        let mut p = pad(id, 0);
        p.vendor_id = 0x28de;
        p.product_id = 0x1205;
        p.has_gyro = true;
        p
    };
    let first = owned("old#ip=odin-0");
    let mut test = inert_detail_exit(&first);
    let now = Instant::now();
    test.shared.lock().unwrap().ingest(&test.pad, &frame(vec![first]), false, now);
    assert!(!test.calibration_exit_barrier(|| now, true, false).0);
    let old = test.shared.lock().unwrap().bound.clone().unwrap();
    let second = owned("new#ip=odin-0");
    let rebound = now + QUIET / 2;
    test.shared.lock().unwrap().ingest(&test.pad, &frame(vec![second.clone()]), false, rebound);
    let fresh_bound = test.shared.lock().unwrap().bound.clone().unwrap();
    assert!(!Arc::ptr_eq(&old, &fresh_bound));
    assert!(!test.calibration_exit_barrier(|| rebound, true, false).0);
    assert!(!test.calibration_exit_barrier(|| now + QUIET, true, false).0,
        "new device generation must not consume the old quiet interval");

    // Non-Back teardown (route change, focus loss) also seals escaped Arc.
    let escaped = test.shared.clone();
    let initial = test.pad.clone();
    drop(test);
    let mut late = escaped.lock().unwrap();
    assert!(late.retired && late.details.is_none());
    assert!(!late.ingest(&initial, &frame(vec![second]), false, rebound + QUIET));
    assert!(late.live.is_none() && late.bound.is_none());
}

#[test]
fn calibration_frame_reads_publication_time_after_snapshot_acquisition() {
    let ctx = context();
    let mut bp = calibration_root(&ctx);
    let pads = frame(vec![pad("selected", 0)]);
    let row = calibration_visit(&ctx, &mut bp, &pads);
    activate_real_calibration_row(&ctx, &mut bp, row, |bp, act| {
        let Act::TestController(request) = act else { panic!("expected selected request") };
        assert!(activate_with(bp, &ctx, request, || pads, inert_calibration_reader));
    });
    let frame_started = Instant::now();
    let published = frame_started + Duration::from_millis(20);
    feed_calibration(&bp, [pad("selected", 0)], false, frame_started);
    let mut sample = pad("selected", 0x0200);
    // Numeric storage alone is not evidence that this sample observed the axis.
    sample.live.pad_test.axes[0] = Some(true);
    sample.live.raw_lx = 0.37;
    feed_calibration(&bp, [sample], false, published);
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
    let paint = |bp: &mut BigPicture, frame_at: Instant, observed_at: Instant| {
        let mut active = false;
        let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            active = input_test_at_with_clock(bp, ui, &Theme::default(), 1.0, &[],
                false, frame_at, || observed_at);
        });
        finish_frame(&ctx, &mut out);
        assert!(active);
        out
    };
    let has = |out: &egui::FullOutput, needle: &str| out.shapes.iter().any(|shape|
        matches!(&shape.shape, egui::Shape::Text(text) if text.galley.job.text.contains(needle)));
    let tick = Duration::from_millis(1);
    let future = paint(&mut bp, frame_started, published - tick);
    assert!(has(&future, t!("Input unavailable")) && !has(&future, "X +0.37"),
        "the reader clock still precedes publication");
    let out = paint(&mut bp, frame_started, published);
    assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text)
        if text.galley.job.text.contains("X +0.37"))),
        "a valid publication after frame start must be shown, not mistaken for a future sample");
    assert!(has(&paint(&mut bp, published, published), "X +0.37"),
        "repainting at the publication instant must preserve the selected reading");
    let expires = published + details::MAX_SAMPLE_AGE;
    assert!(has(&paint(&mut bp, expires - tick, expires - tick), "X +0.37"));
    let expired = paint(&mut bp, expires - tick, expires);
    assert!(has(&expired, t!("Input unavailable")) && !has(&expired, "X +0.37"),
        "frame start was still fresh but acquisition reached the expiry boundary");

    // Reacquire the same pad after the quiet gap. A plausible stored number
    // must not restore the prior reading without evidence on this publication.
    feed_calibration(&bp, [pad("selected", 0)], false, expires + tick);
    for (n, evidence) in [None, Some(false), Some(true)].into_iter().enumerate() {
        let at = expires + tick * (2 + n as u32);
        let mut next = pad("selected", 0x0200);
        next.live.raw_lx = 0.37;
        next.live.pad_test.axes[0] = evidence;
        feed_calibration(&bp, [next], false, at);
        let repainted = paint(&mut bp, at, at);
        assert_eq!(has(&repainted, &format!("X {}", t!("Unavailable"))), evidence != Some(true));
        assert_eq!(has(&repainted, "X +0.37"), evidence == Some(true),
            "readout must follow this publication's axis evidence: {evidence:?}");
    }
}

#[test]
fn m5_calibration_test_rejects_recycled_row_and_returns_disconnected_test_to_refresh() {
    use super::super::controller_calibration_row_id;
    let ctx = context();
    let initial = || frame(vec![pad("selected", 0)]);
    let mut replacement = pad("selected", 0);
    replacement.product_id += 1;

    let mut stale = calibration_root(&ctx);
    let row = calibration_visit(&ctx, &mut stale, &initial());
    activate_real_calibration_row(&ctx, &mut stale, row, |bp, act| {
        let Act::TestController(request) = act else { panic!("expected selected request") };
        assert!(activate_with(bp, &ctx, request, || frame(vec![replacement.clone()]),
            |_| panic!("recycled identity must not start a reader")));
    });
    assert!(stale.settings.input_test.is_none());
    assert_eq!(stale.focus.current, Some(controller_calibration_row_id("ctrl-refresh")));

    let mut bp = calibration_root(&ctx);
    let row = calibration_visit(&ctx, &mut bp, &initial());
    activate_real_calibration_row(&ctx, &mut bp, row, |bp, act| {
        let Act::TestController(request) = act else { panic!("expected selected request") };
        assert!(activate_with(bp, &ctx, request, initial, inert_calibration_reader));
    });
    let now = Instant::now();
    feed_calibration(&bp, [pad("selected", 0)], false, now);
    let lost = now + Duration::from_millis(25);
    feed_calibration(&bp, [replacement], false, lost);
    calibration_modal(&ctx, &mut bp, &[], false, lost);
    assert!(bp.settings.input_test.as_ref().unwrap().leaving);
    calibration_modal(&ctx, &mut bp, &[], false, lost + QUIET);
    assert!(bp.settings.input_test.is_none());
    assert!(controller_calibration_active(&bp));
    assert_eq!(bp.focus.current, Some(controller_calibration_row_id("ctrl-refresh")));
    assert_eq!(bp.scroller("rows").target, 0.0);
}

#[test]
fn details_read_only_retains_visit_and_back_restores_original_input_row() {
    use super::super::{consume_active_settings_back, controller::detail_test_fixture,
        controller_calibration_row_id};
    let ctx = context();
    let mut bp = calibration_root(&ctx);
    let pads = frame(vec![pad("other", 0), pad("selected", 0)]);
    let (request, visit) = detail_test_fixture(&mut bp, &ctx, &pads, &pads.controllers[1], None);
    let key = controller_test_row_key(&pads.controllers[1]);
    let focus = controller_calibration_row_id(&key);
    assert_eq!(request.row_id, focus);
    assert_eq!(request.pad.id, "selected", "UI focus IDs are not reader IDs");
    let mut same_reader_other_transport = pads.controllers[1].clone();
    same_reader_other_transport.connection = ConnectionKind::Wireless;
    assert_ne!(focus, controller_calibration_row_id(&controller_test_row_key(&same_reader_other_transport)));
    assert!(current_controller_panel(&bp).is_none(), "direct Details is not Tests");
    assert!(activate_with(&mut bp, &ctx, request, || pads, inert_calibration_reader));
    assert!(!consume_active_settings_back(&mut bp));
    let now = Instant::now();
    feed_calibration(&bp, [pad("selected", 0)], false, now);
    calibration_modal(&ctx, &mut bp, &[], false, now);
    assert!(bp.settings.input_test.is_some());
    let press = now + Duration::from_millis(1);
    feed_calibration(&bp, [pad("selected", 0x2000)], false, press);
    calibration_modal(&ctx, &mut bp, &[(Press::B, false)], false, press);
    assert!(!bp.settings.input_test.as_ref().unwrap().leaving);
    let held = press + HOLD;
    feed_calibration(&bp, [pad("selected", 0x2000)], false, held);
    calibration_modal(&ctx, &mut bp, &[], false, held);
    assert!(bp.settings.input_test.as_ref().unwrap().leaving);
    let released = held + Duration::from_millis(1);
    feed_calibration(&bp, [pad("selected", 0)], false, released);
    calibration_modal(&ctx, &mut bp, &[], false, released);
    calibration_modal(&ctx, &mut bp, &[], false, released + QUIET);
    assert!(bp.settings.input_test.is_none());
    assert!(visit.matches_host(&bp, &ctx));
    assert_eq!(bp.focus.current, Some(focus));
}

#[test]
fn details_rejects_recycled_slot_generation_and_previous_visit() {
    use super::super::{controller::detail_test_fixture, controller_calibration_row_id};
    let ctx = context();
    let mut bp = calibration_root(&ctx);
    let roster = || frame(vec![pad("selected", 0)]);
    let pads = roster();
    let (stale, visit) = detail_test_fixture(&mut bp, &ctx, &pads, &pads.controllers[0], Some(7));
    assert!(visit.resolve(&pads.controllers, |_| Some(7)).is_some());
    assert!(visit.resolve(&pads.controllers, |_| Some(8)).is_none());
    assert!(visit.resolve(&frame(vec![pad("other", 0)]).controllers, |_| Some(7)).is_none());
    bp.settings.controller_hub = None;
    let (current, current_visit) =
        detail_test_fixture(&mut bp, &ctx, &pads, &pads.controllers[0], None);
    assert!(!activate_with(&mut bp, &ctx, stale, roster, |_| panic!("old visit")));
    assert!(activate_with(&mut bp, &ctx, current, roster, inert_calibration_reader));
    let now = Instant::now();
    feed_calibration(&bp, [pad("selected", 0)], false, now);
    feed_calibration(&bp, [pad("other", 0)], false, now + Duration::from_millis(1));
    let lost = now + Duration::from_millis(2);
    // Even an apparently identical return publication cannot rearm this visit.
    feed_calibration(&bp, [pad("selected", 0)], false, lost);
    calibration_modal(&ctx, &mut bp, &[], false, lost);
    calibration_modal(&ctx, &mut bp, &[], false, lost + QUIET);
    assert!(bp.settings.input_test.is_none());
    assert!(!current_visit.matches_host(&bp, &ctx));
    assert_eq!(bp.focus.current, Some(controller_calibration_row_id("ctrl-w13-device-back")));
}


#[test]
fn m54i_read_only_tab_selection_retires_held_exit_and_replaced_device() {
    let now=Instant::now();
    let chosen=Arc::new(Device::from(&pad("m54i-controller",0)));
    let replacement=Arc::new((*chosen).clone());
    assert!(!Arc::ptr_eq(&chosen,&replacement)); // same caption/id, distinct selected visit
    let mut tracker=details::Tracking::default();
    let neutral=LiveInput {pad_test:client::pads::PadTestObservation{axes:[Some(true);6],..Default::default()},..Default::default()};
    tracker.ingest(&neutral,None,now,false);
    let old_revision=tracker.revision();
    let mut view=View {bound:Some(chosen.clone()),details:Some(tracker.clone()),generation:Some(7),
        live:Some(neutral),..Default::default()};
    view.held=Some(("m54i-controller".into(),now));
    assert!(!view.select_detail_section(&chosen,old_revision,details::Section::Right,now));
    view.held=None;view.exit=true;
    view.details.as_mut().unwrap().ingest(&LiveInput::default(),Some(0),now+HOLD,false);
    let exiting_revision=view.details.as_ref().unwrap().revision();
    assert!(!view.select_detail_section(&chosen,exiting_revision,details::Section::Right,now+HOLD));
    view.disconnected=true;view.bound=None;
    assert!(!view.select_detail_section(&chosen,old_revision,details::Section::Right,now+HOLD));
    // A fresh selected device does not borrow the earlier pointer/section proof.
    let again=now+HOLD;
    let mut next=details::Tracking::default();
    next.ingest(&LiveInput::default(),None,again,false);
    let revision=next.revision();
    let mut view=View {bound:Some(replacement.clone()),details:Some(next),generation:Some(8),
        ..Default::default()};
    assert!(!view.select_detail_section(&chosen,old_revision,details::Section::Right,again));
    assert!(view.select_detail_section(&replacement,revision,details::Section::Right,again));
    assert_eq!(view.details.as_ref().unwrap().section,details::Section::Right);
    assert!(!view.select_detail_section(&replacement,revision,details::Section::Left,again));
    let current=view.details.as_ref().unwrap().revision();
    view.retired=true;
    assert!(!view.select_detail_section(&replacement,current,details::Section::Left,again));
}
