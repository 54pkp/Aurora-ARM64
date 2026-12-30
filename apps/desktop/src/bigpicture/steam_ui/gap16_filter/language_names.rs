//! Known language aliases share one canonical Steam facet identity across
//! deduplication, focus IDs, staged actions, and grid matching. Script
//! variants, regional variants, and unknown values stay distinct.
use super::{Choice, FilterValues, Id, LibraryAction, LibraryModel, unique_language_choices};
use i18n::Lang;
use std::collections::HashMap;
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

fn distinguish_labels(all_label: &str, options: &mut [(String, String, Choice)]) {
    let mut counts = HashMap::from([(all_label.to_lowercase(), 1usize)]);
    for (order, _, _) in options.iter() {
        *counts.entry(order.clone()).or_default() += 1;
    }
    for (order, key, row) in options {
        // Preserve the sentinel caption, all ordinary names, and original sort.
        if counts[order.as_str()] > 1 {
            let cue = key_cue(key);
            loop {
                write!(&mut row.label, " [{cue}]").expect("String write");
                // An arbitrary existing caption may already contain our suffix.
                if !counts.contains_key(&row.label.to_lowercase()) {
                    break;
                }
            }
        }
    }
}

pub(super) fn choices(m: &LibraryModel, selection: &FilterValues, ui_language: Lang) -> Vec<Choice> {
    let mut rows=vec![Choice {
        id: Id::unique("gap16-all-languages"),
        label: i18n::tr_for_language(ui_language,"All languages").into(),
        checked: selection.language.as_deref().is_none_or(|v| v.trim().is_empty()),
        action: Some(LibraryAction::SetFacetLanguage(None)),
    }];
    let mut languages=m.gap16_languages.clone();
    super::super::retain_selected_facet(&mut languages,selection.language.as_deref());
    let mut options: Vec<_> = unique_language_choices(&languages).map(|raw| {
        let key = i18n::library_language_key(raw).into_owned();
        let chosen = selection.language.as_deref()
            .is_some_and(|active| i18n::library_languages_match(active, &key));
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
    distinguish_labels(&rows[0].label, &mut options);
    rows.extend(options.into_iter().map(|(_, _, row)| row));
    rows
}
