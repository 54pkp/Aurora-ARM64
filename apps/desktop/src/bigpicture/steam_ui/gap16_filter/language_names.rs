//! Language facet captions are display-only. Raw identity stays with the
//! existing grid matcher, staged action and focus ID.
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
    for raw in unique_language_choices(&languages) {
        let chosen=selection.language.as_deref().is_some_and(|active| active.trim().eq_ignore_ascii_case(raw));
        rows.push(Choice {
            id: Id::unique(("gap16-language",raw.to_ascii_lowercase())),
            label: i18n::library_language_name(ui_language,raw).into_owned(),
            checked: chosen,
            action: Some(LibraryAction::SetFacetLanguage((!chosen).then(||raw.to_owned()))),
        });
    }
    rows
}
