//! Browse-only package comparison for the already authorized native StoreApp.
//! No action, query, cache of quote data, or checkout authority originates here.
use super::{BigPicture, Frame, Place, heading};
use crate::bigpicture::steam_skin_store_extra as skin;
use egui::{Id, Ui, pos2};
use i18n::t;
use model::AppId;
use store::{Details, edition_options::{EditionGroup, EditionPackage}};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Scope {
    app: AppId,
    owner: model::SteamId,
    launch: u64,
    login: u64,
    visit: u64,
    market: String,
    currency: String,
    language: &'static str,
}

impl Scope {
    // The same country function as Store::sync_locale; the currency is
    // confirmed by the successful, same-market AppDetails response. A known
    // wallet denomination must agree; a missing wallet does not guess one
    // from the country. A present but unknown currency is not a match.
    fn current(state: &client::State, details: &Details, app: AppId, demo: bool,
        login: u64, visit: u64, language: &'static str) -> Option<Self>
    {
        if demo || login == 0 || app == 0 || details.app_id != app || state.steam_id == 0
            || state.account == "demo" || state.phase != client::state::Phase::LoggedIn
            || !state.online()
        {
            return None;
        }
        let wallet = state.wallet.map(|w| w.1);
        let market = model::store_country(wallet, state.country.trim())?;
        let currency = details.price.as_ref()?.currency.trim();
        if market.len() != 2 || !market.bytes().all(|c| c.is_ascii_alphabetic())
            || currency.len() != 3 || !currency.bytes().all(|c| c.is_ascii_alphabetic())
            || wallet.is_some_and(|code| !model::currency(code).0.eq_ignore_ascii_case(currency))
        {
            return None;
        }
        Some(Self {
            app, owner: state.steam_id, launch: state.launch_epoch, login, visit,
            market: market.to_ascii_uppercase(), currency: currency.to_ascii_uppercase(), language,
        })
    }

    fn row_id(&self, package: u32) -> Id {
        Id::unique(("bp-store-edition-read", self, package))
    }
}

struct Comparison<'a> {
    scope: Scope,
    groups: &'a [EditionGroup],
}

impl<'a> Comparison<'a> {
    fn current(state: &client::State, details: &'a Details, app: AppId, demo: bool,
        login: u64, visit: u64, language: &'static str) -> Option<Self>
    {
        let scope = Scope::current(state, details, app, demo, login, visit, language)?;
        Self::from_scoped_reader(scope, |app, market, currency|
            details.edition_options.for_current(app, market, currency))
    }

    fn from_scoped_reader(scope: Scope,
        read: impl FnOnce(AppId, &str, &str) -> Option<&'a [EditionGroup]>) -> Option<Self>
    {
        let groups = read(scope.app, &scope.market, &scope.currency)?;
        Some(Self { scope, groups })
    }

    fn ids(&self) -> Vec<Id> {
        self.groups.iter().flat_map(|group| &group.packages)
            .map(|pkg| self.scope.row_id(pkg.package_id)).collect()
    }
}

// Show only the explicit amount on that package row. Store amounts are
// price_in_cents_with_discount; integer formatting retains each minor unit,
// including currencies whose general UI formatting rounds to whole numbers.
// Include the denomination, not an ambiguous dollar/yen symbol.
fn row_price(package: &EditionPackage, currency: &str) -> Option<String> {
    let price = package.price.as_ref()?;
    if !price.currency.eq_ignore_ascii_case(currency) || !currency.bytes().all(|c| c.is_ascii_alphabetic())
        || currency.len() != 3 || i64::try_from(price.final_in_minor_units).is_err()
    {
        return None;
    }
    let amount = price.final_in_minor_units;
    Some(format!("{}.{:02} {}", amount / 100, amount % 100, currency.to_ascii_uppercase()))
}

fn quote_note() -> &'static str {
    // Localized browse-only copy; no new catalog keys or external bundle.
    match i18n::language() {
        i18n::Lang::English => "For comparison only. Check the price and availability at checkout.",
        i18n::Lang::SimplifiedChinese => "仅供比较，价格与可售状态以结算时为准。",
        i18n::Lang::Russian => "Только для сравнения. Уточните цену и наличие при оформлении.",
        i18n::Lang::French => "À titre de comparaison. Vérifiez le prix et la disponibilité au paiement.",
        i18n::Lang::Spanish => "Solo para comparar. Comprueba el precio y la disponibilidad al pagar.",
    }
}

// Only remember paint IDs, never names or money. A removed row (including
// an App, market, currency, owner or visit change) cannot transfer its
// release or A press to the main purchase control or another package.
fn focus_lost(current: Option<Id>, previous: &[Id], next: &[Id]) -> bool {
    current.is_some_and(|id| previous.contains(&id) && !next.contains(&id))
}

#[derive(Clone)]
struct FocusMemo {
    app: AppId,
    visit: u64,
    ids: Vec<Id>,
    height: f32,
}

fn focus_memo_key() -> Id { Id::unique("bp-store-edition-last-row-ids") }

fn retire_strip_input(bp: &mut BigPicture, fallback: Id) {
    // Comparison growth or retraction relocates the original action strip.
    // Never let a previous pointer press hit the relocated purchase target.
    if bp.focus.current == Some(fallback) {
        let _ = bp.focus.take_press();
    }
    bp.focus.retire_drawer_pointer_for_repaint();
}

fn reconcile_focus(bp: &mut BigPicture, ui: &Ui, previous: Option<&FocusMemo>,
    ids: &[Id], app: AppId, fallback: Id)
{
    if let Some(previous) = previous {
        if previous.app == app && previous.visit == bp.page_focus_epoch && previous.ids.as_slice() != ids {
            retire_strip_input(bp, fallback);
        }
        if focus_lost(bp.focus.current, &previous.ids, ids) {
            let _ = bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
            bp.focus.redirect_direction(fallback);
            bp.preferred = Some(fallback);
            ui.ctx().request_repaint();
        }
    }
}

fn remember_layout(bp: &mut BigPicture, ui: &Ui, previous: Option<&FocusMemo>,
    ids: Vec<Id>, app: AppId, height: f32, fallback: Id)
{
    if previous.is_some_and(|old| old.app == app && old.visit == bp.page_focus_epoch
        && (old.height - height).abs() > 0.5)
    {
        retire_strip_input(bp, fallback);
    }
    ui.ctx().data_mut(|d| d.insert_temp(focus_memo_key(), FocusMemo {
        app, visit: bp.page_focus_epoch, ids, height,
    }));
}

/// Draw the comparison before the unchanged action strip. The caller has
/// already admitted this exact product through Store::big_picture_access.
/// Focus/touch rows are informational; no activation result is acted upon.
pub(super) fn show(bp: &mut BigPicture, ui: &Ui, f: &Frame, y: &mut f32,
    app: AppId, details: Option<&Details>, fallback: Id)
{
    let permitted = !f.app.exiting
        && !bp.is_surface_pin_restricted(crate::bigpicture::system::family_pin::RestrictedSurface::Store);
    let comparison = permitted.then(|| details.and_then(|details| Comparison::current(
        &f.app.state, details, app, f.app.demo, f.app.qam_identity_epochs().0,
        bp.page_focus_epoch, i18n::language().steam_name()))).flatten();
    let s = f.s;
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).max(1.0);
    let ids = if width.is_finite() && width > 1.0 {
        comparison.as_ref().map(Comparison::ids).unwrap_or_default()
    } else { Vec::new() };
    let previous = ui.ctx().data(|d| d.get_temp::<FocusMemo>(focus_memo_key()));
    reconcile_focus(bp, ui, previous.as_ref(), &ids, app, fallback);
    let start = *y;
    // An unavailable AppDetails is still handled by the existing page. An
    // explicitly free app without options has no comparison to advertise.
    if !permitted || (comparison.is_none() && details.is_none_or(|d| d.is_free)) {
        remember_layout(bp, ui, previous.as_ref(), ids, app, 0.0, fallback);
        return;
    }
    let clip = ui.clip_rect().intersect(f.view);
    heading(ui, f, y, &format!("{} · {}", t!("VERSIONS"), t!("Read-only")));
    let p = ui.painter().with_clip_rect(clip);
    if let Some(comparison) = comparison {
        let context = format!("{} · {}", comparison.scope.market, comparison.scope.currency);
        *y += skin::paint_edition_caption(&p, pos2(left, *y), width, s, &context, false) + 5.0 * s;
        *y += skin::paint_edition_caption(&p, pos2(left, *y), width, s, quote_note(), false) + 10.0 * s;
        for group in comparison.groups {
            // A missing group title is not an inferred default edition.
            if let Some(title) = group.title.as_deref().filter(|x| !x.trim().is_empty()) {
                *y += skin::paint_edition_caption(&p, pos2(left, *y), width, s, title, true) + 5.0 * s;
            }
            for package in &group.packages {
                let name = package.name.as_deref().filter(|x| !x.trim().is_empty())
                    .unwrap_or_else(|| t!("Unknown"));
                let quote = row_price(package, &comparison.scope.currency);
                let amount = format!("{}: {}", t!("Price"), quote.as_deref().unwrap_or_else(|| t!("Unknown")));
                if let Some(row) = skin::layout_edition_row(&p, pos2(left, *y), width, s, name, &amount) {
                    let id = comparison.scope.row_id(package.package_id);
                    let hit = bp.focus.item(ui, id, row.rect, clip, Place::Page);
                    if hit.focused {
                        bp.focus.hide_ring();
                    }
                    skin::paint_edition_row(&p, &row, hit.focused, quote.is_some(), s);
                    *y = row.rect.bottom() + 5.0 * s;
                }
            }
            *y += 10.0 * s;
        }
    } else {
        let unavailable = format!("{}: {}", t!("Price"), t!("Unknown"));
        *y += skin::paint_edition_caption(&p, pos2(left, *y), width, s, &unavailable, false) + 8.0 * s;
        *y += skin::paint_edition_caption(&p, pos2(left, *y), width, s, quote_note(), false) + 12.0 * s;
    }
    *y += 12.0 * s;
    remember_layout(bp, ui, previous.as_ref(), ids, app, *y - start, fallback);
}

#[cfg(test)]
mod tests {
    use super::*;
    use store::{Price, edition_options::EditionPrice};

    fn state() -> client::State {
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&client::Event::Link(client::Link::Online));
        state.country = "US".into();
        state.wallet = Some((100, 1));
        state
    }

    fn details(app: AppId, currency: &str) -> Details {
        Details { app_id: app, price: Some(Price { currency: currency.into(), final_: Some(9999),
            ..Default::default() }), price_text: Some("App price".into()), package_id: Some(1),
            ..Default::default() }
    }

    fn package(id: u32, name: Option<&str>, price: Option<(u64, &str)>) -> EditionPackage {
        EditionPackage { package_id: id, name: name.map(str::to_owned),
            price: price.map(|(amount, currency)| EditionPrice { final_in_minor_units: amount,
                currency: currency.into() }) }
    }

    #[test]
    fn w52_editions_native_row_prices_are_independent_and_unknown_stays_unknown() {
        let groups = [
            EditionGroup { key: Some("one".into()), title: Some("One".into()), packages: vec![
                package(1, Some("Standard"), Some((1200, "USD"))),
                package(2, Some("Deluxe"), Some((2501, "USD"))),
                package(3, Some("Missing $9.99"), None),
            ] },
            EditionGroup { key: None, title: None, packages: vec![
                package(4, None, Some((0, "USD"))),
                package(5, Some("Wrong denomination"), Some((800, "EUR"))),
            ] },
        ];
        let state = state();
        let d = details(42, "USD");
        let scope = Scope::current(&state, &d, 42, false, 9, 1, "english").unwrap();
        let comparison = Comparison::from_scoped_reader(scope, |app, market, currency|
            (app == 42 && market == "US" && currency == "USD").then_some(groups.as_slice())).unwrap();
        let rows: Vec<_> = comparison.groups.iter().flat_map(|g| &g.packages)
            .map(|p| row_price(p, &comparison.scope.currency)).collect();
        assert_eq!(rows, [Some("12.00 USD".into()), Some("25.01 USD".into()), None,
            Some("0.00 USD".into()), None]);
        assert_eq!(comparison.ids().len(), 5);
        assert_ne!(comparison.ids()[0], comparison.ids()[1]);
        assert!(groups[1].title.is_none() && groups[1].packages[0].name.is_none());
        assert_eq!(row_price(&package(1, None, Some((10001, "JPY"))), "JPY").as_deref(), Some("100.01 JPY"));
        // Actual app amount/default package without proven groups grants no rows.
        assert!(Comparison::current(&state, &d, 42, false, 9, 1, "english").is_none());
    }

    #[test]
    fn w52_editions_native_focus_retires_removed_row_without_purchase_press() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let old = Id::unique("old edition fixture");
        let fallback = Id::unique("purchase strip fixture");
        let moved = Id::unique("new edition fixture");
        bp.focus.current = Some(old);
        let previous = FocusMemo { app: 42, visit: bp.page_focus_epoch, ids: vec![old], height: 52.0 };
        let out = ctx.run_ui(Default::default(), |ui| {
            bp.focus.begin(ui, None, true);
            reconcile_focus(&mut bp, ui, Some(&previous), &[moved], 42, fallback);
            assert_eq!(bp.focus.current, Some(fallback));
            let rect = egui::Rect::from_min_size(ui.min_rect().min, egui::vec2(200.0, 60.0));
            assert!(!bp.focus.item(ui, fallback, rect, rect, Place::Page).activated);
        });
        out.drop_without_applying_deltas();
    }

    #[test]
    fn w52_editions_native_scope_rejects_wrong_app_market_currency_and_old_focus() {
        let mut state = state();
        let d = details(42, "USD");
        let first = Scope::current(&state, &d, 42, false, 9, 1, "english").unwrap();
        let old = first.row_id(1);
        assert!(Scope::current(&state, &d, 43, false, 9, 1, "english").is_none());
        assert!(Scope::current(&state, &d, 42, true, 9, 1, "english").is_none());
        assert!(Scope::current(&state, &d, 42, false, 0, 1, "english").is_none());
        assert!(Scope::current(&state, &details(42, "EUR"), 42, false, 9, 1, "english").is_none());
        for (login, visit) in [(10, 1), (9, 2)] {
            let scope = Scope::current(&state, &d, 42, false, login, visit, "english").unwrap();
            assert_ne!(scope.row_id(1), old);
            assert!(focus_lost(Some(old), &[old], &[scope.row_id(1)]));
        }
        assert!(!focus_lost(Some(old), &[old], &[first.row_id(2), old]));
        assert!(!focus_lost(Some(first.row_id(3)), &[old], &[]));
        state.wallet = Some((100, 3));
        assert!(Scope::current(&state, &d, 42, false, 9, 1, "english").is_none());
        let eur = Scope::current(&state, &details(42, "EUR"), 42, false, 9, 1, "english").unwrap();
        assert_eq!(eur.market, "DE");
        assert_ne!(eur.row_id(1), old);
        let stale_us_groups = [EditionGroup { key: None, title: None,
            packages: vec![package(1, Some("Old US quote"), Some((100, "USD")))] }];
        assert!(Comparison::from_scoped_reader(eur, |app, market, currency|
            (app == 42 && market == "US" && currency == "USD")
                .then_some(stale_us_groups.as_slice())).is_none());
        state.wallet = None;
        state.country = "CA".into();
        let ca = Scope::current(&state, &details(42, "CAD"), 42, false, 9, 1, "english").unwrap();
        assert_ne!(ca.row_id(1), old);
        state.country.clear();
        assert!(Scope::current(&state, &d, 42, false, 9, 1, "english").is_none());
        state.country = "US".into();
        state.apply(&client::Event::Link(client::Link::Offline));
        assert!(Scope::current(&state, &d, 42, false, 9, 1, "english").is_none());
    }
}
