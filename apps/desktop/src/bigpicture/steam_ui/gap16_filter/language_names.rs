//! Known language aliases share one canonical Steam facet identity across
//! deduplication, focus IDs, staged actions, and grid matching. Script
//! variants, regional variants, and unknown values stay distinct.
use super::{Choice, FilterValues, Id, LibraryAction, LibraryModel, unique_language_choices};
use i18n::Lang;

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
    // Sort the captions the user sees, not the unrelated metadata keys.
    // Keep distinct canonical keys (including unknown values whose captions
    // coincide) separate and deterministically ordered.
    options.sort_unstable_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    rows.extend(options.into_iter().map(|(_, _, row)| row));
    rows
}
