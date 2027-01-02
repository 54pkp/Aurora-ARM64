//! Known language aliases share one canonical Steam facet identity across
//! deduplication, focus IDs, staged actions, and grid matching. Script
//! variants, regional variants, and unknown values stay distinct.
use super::{Choice, FilterValues, Id, LibraryAction, LibraryModel, unique_language_choices};
use i18n::Lang;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

// The cue is a key, not a new language name or a change to selection identity.
// Keep product keys legible; show arbitrary legacy characters as visible escapes.
fn key_cue(key: &str) -> String {
    let mut cue = String::with_capacity(key.len());
    for c in key.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
            cue.push(c);
        } else {
            write!(&mut cue, "\\u{{{:x}}}", u32::from(c)).expect("String write");
        }
    }
    cue
}

pub(super) fn distinguish_labels(all_label: &str, options: &mut [(String, String, Choice)], prefer_leading: bool) {
    let all_order = all_label.to_lowercase();
    let mut counts = HashMap::from([(all_order.clone(), 1usize)]);
    for (order, _, _) in options.iter() {
        *counts.entry(order.clone()).or_default() += 1;
    }
    let mut assigned = HashSet::new();
    let mut leading_slots = HashMap::<&str, usize>::new();
    for (order, key, row) in options {
        // Preserve the sentinel caption, all ordinary names, and original sort.
        if counts[order.as_str()] <= 1 {
            continue;
        }

        let cue = key_cue(key);
        // The lead (checkbox) band alone can be visible and actionable for a
        // wrapped row. Do not leave a long label's only distinction below it.
        // In particular the clear row can be visibly identical to a real
        // option at the viewport edge, even if both captions are short.
        // Mark that option in its first band; keep the clear caption unchanged.
        if prefer_leading || *order == all_order || row.label.chars().chain(cue.chars()).nth(32).is_some() {
            let slot = leading_slots.entry(order.as_str()).or_default();
            loop {
                // Choices are already sorted by original caption and canonical
                // key, so these local display numbers do not follow feed order.
                *slot += 1;
                let candidate = format!("[{slot}] {}", row.label);
                let folded = candidate.to_lowercase();
                if !counts.contains_key(&folded) && assigned.insert(folded) {
                    row.label = candidate;
                    break;
                }
            }
        } else {
            loop {
                write!(&mut row.label, " [{cue}]").expect("String write");
                let folded = row.label.to_lowercase();
                // Arbitrary metadata can already contain a generated caption.
                if !counts.contains_key(&folded) && assigned.insert(folded) {
                    break;
                }
            }
        }
    }
}

pub(super) fn choices(m: &LibraryModel, selection: &FilterValues, ui_language: Lang) -> Vec<Choice> {
    let mut languages = m.gap16_languages.clone();
    let selected = selection.language.as_deref();
    super::super::retain_selected_facet(&mut languages, selected);
    choices_from_inventory(languages, selected, ui_language)
}

fn choices_from_inventory(
    mut languages: Vec<String>,
    selected: Option<&str>,
    ui_language: Lang,
) -> Vec<Choice> {
    // Case-only duplicates already share a facet key. Choose their original
    // spelling deterministically before deduplication so a reordered catalogue
    // cannot change either the displayed label or the selected row's payload.
    // Prefer the ordinary lower-case spelling when the feed supplies it; do
    // not rewrite a raw value or collapse genuinely distinct regional keys.
    let capitals = |s: &str| s.bytes().filter(u8::is_ascii_uppercase).count();
    languages.sort_unstable_by(|a, b| {
        let (a, b) = (a.trim(), b.trim());
        (capitals(a), a).cmp(&(capitals(b), b))
    });
    let mut rows = vec![Choice {
        id: Id::unique("gap16-all-languages"),
        label: i18n::tr_for_language(ui_language, "All languages").into(),
        checked: selected.is_none_or(|v| v.trim().is_empty()),
        action: Some(LibraryAction::SetFacetLanguage(None)),
    }];
    let mut options: Vec<_> = unique_language_choices(&languages).map(|raw| {
        let key = i18n::library_language_key(raw).into_owned();
        let chosen = selected.is_some_and(|active| i18n::library_languages_match(active, &key));
        let label = i18n::library_language_name(ui_language, raw).into_owned();
        let order = label.to_lowercase();
        let value = i18n::canonical_library_language(raw)
            .map(str::to_owned)
            .unwrap_or_else(|| raw.to_owned());
        let row = Choice {
            id: Id::unique(("gap16-language", key.as_str())),
            label,
            checked: chosen,
            action: Some(LibraryAction::SetFacetLanguage((!chosen).then_some(value))),
        };
        (order, key, row)
    }).collect();
    // Keep the translated base caption order and its canonical-key tie break,
    // even when an extra cue is needed to tell two keys apart.
    options.sort_unstable_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    distinguish_labels(&rows[0].label, &mut options, false);
    rows.extend(options.into_iter().map(|(_, _, row)| row));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{
        actionable, checkbox_center_y, checkbox_height, wrapped_row_text, FacetCheckboxLayout,
    };
    use egui::{vec2, Color32, Pos2, Rect, Shape};

    #[test]
    fn w53_long_collision_has_distinct_ink_in_the_actionable_band() {
        let stem = "Regional catalog presentation with a long translated caption ".repeat(10);
        let underscore = format!("{stem}dialect_name");
        let space = format!("{stem}dialect name");
        let bare = i18n::library_language_name(Lang::English, &space).into_owned();
        // A pre-existing unknown may look exactly like a generated caption.
        let reserved = format!("[1] {bare}");
        let mut inventory = vec![underscore.clone(), space.clone(), reserved.clone()];
        inventory.extend(
            ["zh-cn", "schinese", "zh-hant", "tchinese", "pt-br", "brazilian", "pt-pt",
                "portuguese", "foo_bar", "foo bar", "  "].map(str::to_owned),
        );
        let id = |raw: &str| Id::unique(("gap16-language", i18n::library_language_key(raw).as_ref()));
        let ids = [id(&space), id(&underscore)];
        let locale = Lang::English;
        let rows = choices_from_inventory(inventory.clone(), Some("zh-Hant"), locale);
        let lookup = |needle| rows.iter().find(|r| r.id == needle).unwrap();

        // Check the actual painted leading line, not just that full strings
        // differ somewhere below the visible, actionable portion of the row.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport = Rect::from_min_size(Pos2::ZERO, vec2(220.0, 160.0));
        for (frame, (needle, marker)) in ids.into_iter().zip(["[2]", "[3]"]).enumerate() {
            let choice = lookup(needle);
            let scale = 1.5;
            let mut geometry = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(viewport),
                time: Some(frame as f64 + 1.0),
                ..Default::default()
            }, |ui| {
                let p = ui.painter().with_clip_rect(viewport);
                let height = checkbox_height(&p, viewport, 29.0 * scale, scale, choice);
                let layout = FacetCheckboxLayout::new(viewport, viewport.top(), height, scale);
                wrapped_row_text(&p.with_clip_rect(layout.label), layout.label, &choice.label,
                    14.0 * scale, Color32::WHITE);
                geometry = Some((height, actionable(layout.row, viewport),
                    checkbox_center_y(layout.row, scale)));
            });
            textures.finish(&mut out);
            let (height, hit, focus_y) = geometry.unwrap();
            assert!(height > viewport.height() && hit && focus_y < viewport.bottom());
            let (painted, clip) = out.shapes.iter().find_map(|s| match &s.shape {
                Shape::Text(t) if t.galley.job.text == choice.label => Some((t, s.clip_rect)),
                _ => None,
            }).expect("real wrapped language caption");
            let line = &painted.galley.rows[0];
            let leading: String = line.glyphs.iter().map(|g| g.chr).collect();
            assert!(leading.starts_with(marker), "first actionable line hides cue: {leading:?}");
            assert!(clip.contains(painted.pos + line.pos.to_vec2()));
        }

        assert_eq!(lookup(id(&reserved)).label, reserved);
        assert!(!lookup(id(&space)).checked);
        assert!(!lookup(id(&underscore)).checked);
        assert_eq!(lookup(id(&space)).action, Some(LibraryAction::SetFacetLanguage(Some(space.clone()))));
        assert_eq!(lookup(id(&underscore)).action,
            Some(LibraryAction::SetFacetLanguage(Some(underscore.clone()))));
        let unique = |rs: &[Choice]| rs.iter().map(|row| row.label.to_lowercase())
            .collect::<std::collections::HashSet<_>>().len();
        assert_eq!(unique(&rows), rows.len());
        assert_eq!(rows[0].id, Id::unique("gap16-all-languages"));
        assert!(!rows[0].checked);
        assert!(lookup(id("tchinese")).checked && !lookup(id("schinese")).checked);
        assert_eq!(lookup(id("zh-tw")).action, Some(LibraryAction::SetFacetLanguage(None)));
        assert_eq!(lookup(id("foo_bar")).label, "Foo bar [foo_bar]");
        assert_ne!(lookup(id("pt-br")).label, lookup(id("pt-pt")).label);

        inventory.reverse();
        let refreshed = choices_from_inventory(inventory.clone(), Some("zh-Hant"), locale);
        for (old, new) in rows.iter().zip(&refreshed) {
            assert_eq!((old.id, &old.label, old.checked, &old.action),
                (new.id, &new.label, new.checked, &new.action));
        }
        assert_eq!(rows.len(), refreshed.len());
        let chinese = choices_from_inventory(inventory.clone(), Some("zh-Hant"), Lang::SimplifiedChinese);
        assert_eq!(chinese.len(), rows.len());
        assert_eq!(unique(&chinese), chinese.len());
        for (key, label) in [("schinese", "简体中文"), ("tchinese", "繁体中文"),
            ("portuguese", "葡萄牙语（葡萄牙）"), ("brazilian", "葡萄牙语（巴西）")] {
            assert_eq!(chinese.iter().find(|r| r.id == id(key)).unwrap().label, label);
        }
    }

    #[test]
    fn w53_language_clear_caption_collision_is_distinct_at_the_painted_lead() {
        let inventory = [
            "all_languages",
            "[1] All languages",
            "zh-CN",
            "schinese",
            "zh-Hant",
            "zh-HK",
            "de",
            "de-AT",
            "de-CH",
            "Schweizer Hochdeutsch – Region Zürich",
        ]
        .map(str::to_owned);
        let selected = "zh-Hant";
        let rows = choices_from_inventory(inventory.to_vec(), Some(selected), Lang::English);
        let find = |key| {
            rows.iter()
                .find(|row| row.id == Id::unique(("gap16-language", key)))
                .unwrap()
        };
        let sentinel = &rows[0];
        let retained = find("all_languages");
        assert_eq!(sentinel.label, "All languages");
        assert_eq!(find("[1] all languages").label, "[1] All languages");
        assert_eq!(sentinel.action, Some(LibraryAction::SetFacetLanguage(None)));
        assert_eq!(
            retained.action,
            Some(LibraryAction::SetFacetLanguage(Some(
                "all_languages".into()
            )))
        );
        assert!(find("tchinese").checked && !find("schinese").checked && !find("zh-hk").checked);
        assert_ne!(find("de-at").action, find("de-ch").action);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        for (frame, (width, scale)) in [(220.0, 1.5), (260.0, 1.5)].into_iter().enumerate() {
            let viewport = Rect::from_min_size(Pos2::ZERO, vec2(width, 120.0));
            let clip = Rect::from_min_size(Pos2::ZERO, vec2(width, 44.0));
            let mut leads = Vec::new();
            for (i, choice) in [sentinel, retained].into_iter().enumerate() {
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(viewport),
                        time: Some((frame * 2 + i + 1) as f64),
                        ..Default::default()
                    },
                    |ui| {
                        let p = ui.painter().with_clip_rect(clip);
                        let h = checkbox_height(&p, viewport, 29.0 * scale, scale, choice);
                        let layout = FacetCheckboxLayout::new(viewport, viewport.top(), h, scale);
                        assert!(actionable(layout.row, clip));
                        wrapped_row_text(
                            &p.with_clip_rect(layout.label.intersect(clip)),
                            layout.label,
                            &choice.label,
                            14.0 * scale,
                            Color32::WHITE,
                        );
                    },
                );
                textures.finish(&mut out);
                let (painted, clip) = out
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        Shape::Text(t) if t.galley.job.text == choice.label => {
                            Some((t, shape.clip_rect))
                        }
                        _ => None,
                    })
                    .expect("real language text shape");
                let first = &painted.galley.rows[0];
                assert!(clip.contains(painted.pos + first.pos.to_vec2()));
                leads.push(
                    first
                        .glyphs
                        .iter()
                        .map(|glyph| glyph.chr)
                        .collect::<String>(),
                );
            }
            assert_ne!(
                leads[0].trim_end(),
                leads[1].trim_end(),
                "clear and real facet share the actionable lead at {width}pt: {leads:?}"
            );
        }
        assert!(retained.label.starts_with("[2] "));
        let reversed = inventory.into_iter().rev().collect::<Vec<_>>();
        let refreshed = choices_from_inventory(reversed, Some(selected), Lang::English);
        assert!(
            rows.iter()
                .map(|r| (r.id, &r.label, r.checked, &r.action))
                .eq(refreshed
                    .iter()
                    .map(|r| (r.id, &r.label, r.checked, &r.action)))
        );
    }

    #[test]
    fn w53_case_duplicate_language_rows_keep_the_same_caption_and_action_after_refresh() {
        let mut inventory = [
            "  ZH-cn ", "schinese", "zh-TW", "tchinese", "zh-HK", "de-AT",
            "DE-at", "de-at", "Fr-CA", "fr-ca", "FR-ca", "pt-PT", "pt-BR",
            "  ", "", "___",
        ]
        .map(str::to_owned)
        .to_vec();
        let reversed = inventory.iter().rev().cloned().collect::<Vec<_>>();
        let id = |key| Id::unique(("gap16-language", key));
        for locale in Lang::ALL {
            let rows = choices_from_inventory(inventory.clone(), None, locale);
            let reordered = choices_from_inventory(reversed.clone(), None, locale);
            assert_eq!(rows.len(), 8 + 1); // 8 identities, plus Clear.
            let before = rows
                .iter()
                .map(|r| (r.id, &r.label, r.checked, &r.action))
                .collect::<Vec<_>>();
            let after = reordered
                .iter()
                .map(|r| (r.id, &r.label, r.checked, &r.action))
                .collect::<Vec<_>>();
            assert_eq!(before, after, "feed order changed a row in {locale:?}");
            assert!(rows[0].checked);
            assert!(!rows.iter().any(|row| row.label.trim().is_empty()));
            let at = rows.iter().find(|row| row.id == id("de-at")).unwrap();
            assert_eq!(at.label, "De-at");
            assert_eq!(at.action, Some(LibraryAction::SetFacetLanguage(Some("de-at".into()))));
        }
        inventory.reverse();
        let zh = choices_from_inventory(inventory, Some("  DE-AT "), Lang::SimplifiedChinese);
        assert!(!zh[0].checked);
        let active = zh.iter().find(|row| row.id == id("de-at")).unwrap();
        assert!(active.checked);
        assert_eq!(active.action, Some(LibraryAction::SetFacetLanguage(None)));
        assert_eq!(zh.iter().find(|row| row.id == id("schinese")).unwrap().label, "简体中文");
        assert_eq!(zh.iter().find(|row| row.id == id("tchinese")).unwrap().label, "繁体中文");
        assert_eq!(zh.iter().find(|row| row.id == id("___")).unwrap().label, "未知语言");
        assert!(!zh.iter().find(|row| row.id == id("zh-hk")).unwrap().checked);
    }

    #[test]
    fn m56i_missing_facet_restores_alias_without_substring_or_caption_selection() {
        let id = |raw: &str| Id::unique(("gap16-language", i18n::library_language_key(raw).as_ref()));
        let full = ["zh-Hans", "schinese", "zh-Hant", "tchinese", "english", "en",
            "japanese", "ja", "arabic", "ar", "日本語", "日本語版", "zh-Hant-extra"]
            .map(str::to_owned).to_vec();
        for locale in Lang::ALL {
            for (saved, canonical, other) in [
                ("zh-Hant", "tchinese", "schinese"), ("zh-Hans", "schinese", "tchinese"),
                ("en", "english", "japanese"), ("ja", "japanese", "日本語"),
                ("ar", "arabic", "japanese"), ("日本語", "日本語", "日本語版"),
                ("日本語版", "日本語版", "日本語"), ("zh-Hant-extra", "zh-hant-extra", "tchinese"),
            ] {
                let rows = choices_from_inventory(full.clone(), Some(saved), locale);
                assert_eq!(rows.iter().filter(|r| r.checked).map(|r| r.id).collect::<Vec<_>>(), [id(canonical)]);
                let mut missing = full.iter().filter(|v| !i18n::library_languages_match(v, canonical))
                    .cloned().collect::<Vec<_>>();
                missing.reverse();
                // This is the same selected-facet retention used by choices()
                // before constructing the visible option list.
                super::super::super::retain_selected_facet(&mut missing, Some(saved));
                let retained = choices_from_inventory(missing, Some(saved), locale);
                assert_eq!(retained.iter().filter(|r| r.checked).map(|r| r.id).collect::<Vec<_>>(), [id(canonical)]);
                let selected = retained.iter().find(|r| r.id == id(canonical)).unwrap();
                assert_eq!(selected.action, Some(LibraryAction::SetFacetLanguage(None)));
                let peer = retained.iter().find(|r| r.id == id(other)).unwrap();
                assert!(!peer.checked);
                assert_ne!(peer.action, selected.action);
                assert_ne!(peer.label, selected.label);
                let restored = choices_from_inventory(full.iter().rev().cloned().collect(), Some(saved), locale);
                assert!(rows.iter().map(|r| (r.id, &r.label, r.checked, &r.action))
                    .eq(restored.iter().map(|r| (r.id, &r.label, r.checked, &r.action))));
            }
        }
    }
}
