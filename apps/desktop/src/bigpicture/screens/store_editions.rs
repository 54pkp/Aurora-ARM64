//! Browse-only package comparison for the already authorized native StoreApp.
//! Explicit visible edition inspection may ask the existing Store for anonymous
//! comparison data. No checkout authority or UI-owned quote cache originates here.
mod card;

use super::{BigPicture, Frame, Place, heading, with_store};
use crate::bigpicture::steam_skin_store_extra as skin;
use egui::{Id, Rect, Ui, pos2};
use i18n::t;
use model::AppId;
use store::{Details, edition_options::{EditionGroup, EditionPackage, PackagePrice}};
use crate::builtin::store::PackageObservation;
use super::library_search_entry::{StoreLibraryProvenance, store_library_provenance};
use std::collections::HashMap;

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

fn browse_market(state: &client::State, app: AppId, demo: bool, login: u64) -> Option<String> {
    if demo || login == 0 || app == 0 || state.steam_id == 0
        || state.account == "demo" || state.phase != client::state::Phase::LoggedIn
    {
        return None;
    }
    let market = model::store_country(state.wallet.map(|w| w.1), state.country.trim())?;
    (market.len() == 2 && market.bytes().all(|c| c.is_ascii_alphabetic()))
        .then(|| market.to_ascii_uppercase())
}

fn reload_domain(app: AppId, owner: model::SteamId, launch: u64, login: u64,
    market: &str, language: &str) -> Id
{
    Id::unique(("bp-store-edition-reload", app, owner, launch, login, market, language))
}

impl Scope {
    // The same country function as Store::sync_locale; the currency is
    // confirmed by the successful, same-market AppDetails response. A known
    // wallet denomination must agree; a missing wallet does not guess one
    // from the country. A present but unknown currency is not a match.
    fn current(state: &client::State, details: &Details, app: AppId, demo: bool,
        login: u64, visit: u64, language: &'static str) -> Option<Self>
    {
        if details.app_id != app || !state.online() {
            return None;
        }
        let wallet = state.wallet.map(|w| w.1);
        let market = browse_market(state, app, demo, login)?;
        let currency = details.price.as_ref()?.currency.trim();
        if currency.len() != 3 || !currency.bytes().all(|c| c.is_ascii_alphabetic())
            || wallet.is_some_and(|code| !model::currency(code).0.eq_ignore_ascii_case(currency))
        {
            return None;
        }
        Some(Self {
            app, owner: state.steam_id, launch: state.launch_epoch, login, visit,
            market, currency: currency.to_ascii_uppercase(), language,
        })
    }

    fn row_id(&self, package: u32) -> Id {
        Id::unique(("bp-store-edition-read", self, package))
    }

    fn reload_domain(&self) -> Id {
        reload_domain(self.app, self.owner, self.launch, self.login, &self.market, self.language)
    }

    fn return_domain(&self) -> Id {
        // The parkable identity never grants access to a quote. Restoring a
        // row also requires the denomination of the newly accepted details.
        self.reload_domain().with(&self.currency)
    }
}

struct Comparison<'a> {
    scope: Scope,
    groups: &'a [EditionGroup],
    evidence: HashMap<u32, PackageObservation>,
}

impl<'a> Comparison<'a> {
    fn current(state: &client::State, details: &'a Details, app: AppId, demo: bool,
        login: u64, visit: u64, language: &'static str) -> Option<Self>
    {
        let scope = Scope::current(state, details, app, demo, login, visit, language)?;
        Self::from_scoped_reader(scope, |app, market, currency|
            details.edition_options.for_current(app, market, currency))
    }

    // Preserve the unavailable/empty state for a non-payable App unless
    // there is a separately named row with a proven positive amount.
    fn has_independent_offer(&self) -> bool {
        self.groups.iter().flat_map(|group| &group.packages).any(|row|
            row.name.as_deref().is_some_and(|name| !name.trim().is_empty())
                && row.price.as_ref().and_then(|price|
                    price.amount_for_currency(&self.scope.currency)).is_some_and(|amount| amount > 0))
    }

    fn from_scoped_reader(scope: Scope,
        read: impl FnOnce(AppId, &str, &str) -> Option<&'a [EditionGroup]>) -> Option<Self>
    {
        let groups = read(scope.app, &scope.market, &scope.currency)?;
        Some(Self { scope, groups, evidence: HashMap::new() })
    }

    #[cfg(test)]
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
    let amount = package.price.as_ref()?.amount_for_currency(currency)?;
    Some(format!("{}.{:02} {}", amount / 100, amount % 100, currency.to_ascii_uppercase()))
}

fn comparison_amount(base: &str, currency: &str, initial: u64, discount: u8) -> String {
    let original = match i18n::language() {
        i18n::Lang::English => "Original price",
        i18n::Lang::SimplifiedChinese => "原价",
        i18n::Lang::Russian => "Исходная цена",
        i18n::Lang::French => "Prix initial",
        i18n::Lang::Spanish => "Precio original",
    };
    let mut value = format!("{base}\n{original}: {}.{:02} {}", initial/100, initial%100, currency);
    if discount > 0 { value.push_str(&format!("  (-{discount}%)")); }
    value
}

#[derive(Clone, Copy)]
enum EditionCopy { Loading, Busy, Retry, TermsUnknown, Members, Partial, MembersUnknown,
    Next, Owned, NotInCatalog, LicenseUnknown }

impl EditionCopy {
    fn text(self, lang: i18n::Lang) -> &'static str {
        use EditionCopy::*;
        let values = match self {
            Loading => ["Reading package details…", "正在读取软件包明细…", "Чтение сведений о комплекте…", "Lecture du détail du lot…", "Consultando los detalles del paquete…"],
            Busy => ["The reader was busy. Select to retry.", "读取暂忙，选择以重试。", "Запрос был занят. Выберите для повтора.", "La lecture était occupée. Sélectionnez pour réessayer.", "El lector estaba ocupado. Selecciona para reintentar."],
            Retry => ["Could not read package details. Select to retry.", "无法读取软件包明细，选择以重试。", "Не удалось прочитать сведения. Выберите для повтора.", "Détail du lot indisponible. Sélectionnez pour réessayer.", "No se pudo consultar el paquete. Selecciona para reintentar."],
            TermsUnknown => ["No independently verified package terms", "没有独立核实的软件包条款", "Условия комплекта не подтверждены", "Aucune condition du lot vérifiée séparément", "No hay condiciones del paquete verificadas por separado"],
            Members => ["Included apps", "包含内容", "В комплекте", "Contenu inclus", "Contenido incluido"],
            Partial => ["Verified portion of included apps", "已核实的部分包含内容", "Подтверждённая часть комплекта", "Partie vérifiée du contenu", "Parte verificada del contenido"],
            MembersUnknown => ["Included apps could not be verified", "无法核实包含内容", "Состав комплекта не подтверждён", "Impossible de vérifier le contenu", "No se pudo verificar el contenido"],
            Next => ["Select to browse included apps", "选择以浏览包含内容", "Выберите для просмотра состава", "Sélectionnez pour parcourir le contenu", "Selecciona para explorar el contenido"],
            Owned => ["In current library", "在当前库中", "В текущей библиотеке", "Dans la bibliothèque actuelle", "En la biblioteca actual"],
            NotInCatalog => ["Not in current library", "不在当前库中", "Нет в текущей библиотеке", "Absent de la bibliothèque actuelle", "No está en la biblioteca actual"],
            LicenseUnknown => ["Library status unknown", "库状态未知", "Статус библиотеки неизвестен", "État de la bibliothèque inconnu", "Estado de biblioteca desconocido"],
        };
        values[match lang {
            i18n::Lang::English => 0,
            i18n::Lang::SimplifiedChinese => 1,
            i18n::Lang::Russian => 2,
            i18n::Lang::French => 3,
            i18n::Lang::Spanish => 4,
        }]
    }
}

fn observation_copy(observation: &PackageObservation) -> Option<EditionCopy> {
    Some(match observation {
        PackageObservation::Loading => EditionCopy::Loading,
        PackageObservation::Busy => EditionCopy::Busy,
        PackageObservation::Retry { .. } => EditionCopy::Retry,
        PackageObservation::Unavailable => EditionCopy::TermsUnknown,
        PackageObservation::Ready(_) => return None,
    })
}

const MEMBERS_PER_PAGE: usize = 3;

#[derive(Clone, Copy, PartialEq, Eq)]
struct MemberCursor { row: Id, offer: Id, page: usize }

fn member_offer(row: Id, price: &PackagePrice) -> Id {
    row.with((price.included_apps(), price.membership_complete()))
}

fn member_page<'a>(rows: &'a [(AppId, String)], page: usize) -> &'a [(AppId, String)] {
    let start = page.saturating_mul(MEMBERS_PER_PAGE).min(rows.len());
    &rows[start..rows.len().min(start.saturating_add(MEMBERS_PER_PAGE))]
}

fn member_line(name: &str, provenance: StoreLibraryProvenance, lang: i18n::Lang) -> String {
    let copy = match provenance {
        StoreLibraryProvenance::CurrentLicense => EditionCopy::Owned,
        StoreLibraryProvenance::NotInCurrentCatalog => EditionCopy::NotInCatalog,
        _ => EditionCopy::LicenseUnknown,
    };
    format!("{name} · {}", copy.text(lang))
}

fn advance_members(previous: Option<MemberCursor>, row: Id, offer: Id, len: usize) -> Option<MemberCursor> {
    let count = len.div_ceil(MEMBERS_PER_PAGE);
    let page = previous.filter(|x| x.row == row && x.offer == offer).map_or(0, |x| x.page + 1);
    (page < count).then_some(MemberCursor { row, offer, page })
}

fn inspect_note() -> &'static str {
    match i18n::language() {
        i18n::Lang::English => "Select an edition to inspect its package price details.",
        i18n::Lang::SimplifiedChinese => "\u{9009}\u{62e9}\u{7248}\u{672c}\u{67e5}\u{770b}\u{8f6f}\u{4ef6}\u{5305}\u{4ef7}\u{683c}\u{660e}\u{7ec6}\u{3002}",
        i18n::Lang::Russian => "\u{0412}\u{044b}\u{0431}\u{0435}\u{0440}\u{0438}\u{0442}\u{0435} \u{0438}\u{0437}\u{0434}\u{0430}\u{043d}\u{0438}\u{0435}, \u{0447}\u{0442}\u{043e}\u{0431}\u{044b} \u{0443}\u{0432}\u{0438}\u{0434}\u{0435}\u{0442}\u{044c} \u{0446}\u{0435}\u{043d}\u{0443} \u{043f}\u{0430}\u{043a}\u{0435}\u{0442}\u{0430}.",
        i18n::Lang::French => "S\u{00e9}lectionnez une \u{00e9}dition pour consulter le d\u{00e9}tail du prix.",
        i18n::Lang::Spanish => "Selecciona una edici\u{00f3}n para consultar los detalles del precio.",
    }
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
    // Only the eligibility bit, never money, names or package terms.
    known: Vec<bool>,
    rects: Vec<Rect>,
    clip: Rect,
    height: f32,
    retired_contact: bool,
    interrupted: bool,
}

// A single visit-scoped row may disclose its full provider name. It never
// becomes a new focus target, page, selection, or purchase authority.
fn name_disclosure(shown: Option<Id>, focus: Option<Id>, toggled: Option<Id>) -> Option<Id> {
    let focus = focus?;
    if toggled == Some(focus) {
        (shown != Some(focus)).then_some(focus)
    } else {
        shown.filter(|old| *old == focus)
    }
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

// Follow the old comparison order, not a new catalogue index. Surviving
// row IDs already bind app, account, visit, market, currency and language.
fn previous_browse_row(removed: Id, previous: &[Id], next: &[Id]) -> Option<Id> {
    let index = previous.iter().position(|id| *id == removed)?;
    previous[..index].iter().rev().chain(previous[index + 1..].iter())
        .find(|id| next.contains(id)).copied()
}

fn reconcile_focus(bp: &mut BigPicture, ui: &Ui, previous: Option<&FocusMemo>,
    ids: &[Id], app: AppId, fallback: Id)
{
    if let Some(previous) = previous {
        if previous.app == app && previous.visit == bp.page_focus_epoch && previous.ids.as_slice() != ids {
            retire_strip_input(bp, fallback);
        }
        if let Some(removed) = bp.focus.current.filter(|&id| focus_lost(Some(id), &previous.ids, ids)) {
            let same_visit = previous.app == app && previous.visit == bp.page_focus_epoch;
            let browse = same_visit.then(|| previous_browse_row(removed, &previous.ids, ids)).flatten();
            // Never let removal, return or repricing forward the old input
            // edge to another package or to the purchase strip.
            reveal_browse_focus(bp, ui, browse.unwrap_or(fallback));
        }
    }
}

// A price or name can reflow two rows in opposite directions without
// changing either the package sequence or the total comparison height.
// Apply the new projection *before* registering any hits, not after paint.
// A contact which already spans a reflow stays retired through its release;
// an independent next down can use the freshly registered rectangles.
pub(super) fn pointer_fence(retired: bool, changed: bool, down: bool, pressed: bool, released: bool) -> (bool, bool) {
    let old = retired && (!pressed || released);
    let blocked = changed || old;
    (blocked, (changed && down) || (old && (!released || down)))
}

fn projection_changed(old: &FocusMemo, ids: &[Id], known: &[bool], rects: &[Rect], clip: Rect) -> bool {
    old.ids != ids || old.known != known || old.rects != rects || (!rects.is_empty() && old.clip != clip)
}

fn focused_quote_changed(old: &FocusMemo, ids: &[Id], known: &[bool], focus: Option<Id>) -> bool {
    let Some(focus) = focus else { return false; };
    let prior = old.ids.iter().position(|id| *id == focus).and_then(|i| old.known.get(i));
    let current = ids.iter().position(|id| *id == focus).and_then(|i| known.get(i));
    matches!((prior, current), (Some(prior), Some(current)) if prior != current)
}

fn remember_layout(bp: &mut BigPicture, ui: &Ui, previous: Option<&FocusMemo>,
    ids: Vec<Id>, known: Vec<bool>, rects: Vec<Rect>, clip: Rect, app: AppId, height: f32, fallback: Id)
{
    if previous.is_some_and(|old| focused_quote_changed(old, &ids, &known, bp.focus.current)) {
        // A was pressed against the old availability, even when the row has
        // not moved. A fresh input edge is required before requesting terms.
        let _ = bp.focus.take_press();
    }
    reconcile_focus(bp, ui, previous, &ids, app, fallback);
    // Even identical empty projections may belong to another AppID or visit.
    // Fence the old edge before the new page's action strip is registered.
    let route_changed = previous.is_some_and(|old|
        old.app != app || old.visit != bp.page_focus_epoch);
    let strip_moved = previous.is_some_and(|old| (old.height - height).abs() > 0.5);
    let interrupted = previous.is_some_and(|old| old.interrupted);
    if interrupted {
        // No live strip or version row owned the edge during the outage.
        // This also covers a different action strip ID after the refresh.
        let _ = bp.focus.take_press();
    }
    if route_changed || strip_moved || interrupted {
        retire_strip_input(bp, fallback);
    }
    let changed = route_changed || strip_moved || interrupted
        || previous.is_some_and(|old| projection_changed(old, &ids, &known, &rects, clip));
    let (blocked, retired_contact) = ui.input(|i| pointer_fence(
        previous.is_some_and(|o| o.retired_contact), changed, i.pointer.primary_down(),
        i.pointer.primary_pressed(), i.pointer.primary_released()));
    if blocked {
        bp.focus.retire_drawer_pointer_for_repaint();
    }
    ui.ctx().data_mut(|d| d.insert_temp(focus_memo_key(), FocusMemo {
        app, visit: bp.page_focus_epoch, ids, known, rects, clip, height, retired_contact, interrupted: false,
    }));
}

/// Focus restoration is paint-only: a returned or newly discovered row
/// can never spend an A or a touch that belonged to the departing surface.
pub(super) fn reveal_browse_focus(bp:&mut BigPicture,ui:&Ui,id:Id) {
    let _=bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    bp.focus.set_first_page_entry(false);
    bp.focus.redirect_direction(id);
    bp.preferred=Some(id);
    ui.ctx().request_repaint();
}

pub(super) fn fresh_browse_input(bp:&BigPicture,ui:&Ui)->bool {
    bp.focus.last_dir.is_some()
        || bp.focus.current.is_some_and(|id|bp.focus.controller_press_on(id))
        || ui.input(|i|i.pointer.primary_down()||i.pointer.primary_pressed()
            ||i.pointer.primary_released()||i.smooth_scroll_delta!=egui::Vec2::ZERO)
}

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct EditionReturn {
    reload_domain: Id,
    domain: Id,
    package: u32,
    row: Id,
    visit: u64,
    waiting: bool,
}

impl EditionReturn {
    fn focused(scope: &Scope, package: u32, row: Id) -> Self {
        Self { reload_domain: scope.reload_domain(), domain: scope.return_domain(),
            package, row, visit: scope.visit, waiting: false }
    }

    fn park(self, domain: Id, visit: u64, current: Option<Id>, deliberate: bool) -> Option<Self> {
        // Only maintain intent from a row that was actually focused in this
        // visit. A subsequent intentional move or visit gives up the anchor.
        (self.reload_domain == domain && self.visit == visit && !deliberate
            && (self.waiting || current == Some(self.row)))
            .then_some(Self { waiting: true, ..self })
    }
}

fn edition_return_key() -> Id { focus_memo_key().with("logical-edition-return") }

fn save_edition_return(ui: &Ui, next: Option<EditionReturn>) {
    let key = edition_return_key();
    ui.ctx().data_mut(|d| {
        if let Some(next) = next {
            d.insert_temp(key, next);
        } else {
            d.remove::<EditionReturn>(key);
        }
    });
}

fn resolve_edition_return(anchor:EditionReturn,domain:Id,visit:u64,current:Option<Id>,
    deliberate:bool,rows:&[(u32,Id)])->(Option<EditionReturn>,Option<Id>)
{
    if anchor.domain!=domain {return(None,None);}
    let exact = !anchor.waiting && current == Some(anchor.row);
    let pending=anchor.waiting&&anchor.visit==visit&&!deliberate;
    if !exact&&!pending {return(None,None);}
    if let Some((_,row))=rows.iter().find(|(package,_)|*package==anchor.package){
        let restore=(anchor.waiting||current!=Some(*row)).then_some(*row);
        return(Some(EditionReturn{row:*row,visit,waiting:false,..anchor}),restore);
    }
    (Some(EditionReturn{visit,waiting:true,..anchor}),None)
}

fn recover_edition(bp:&mut BigPicture,ui:&Ui,scope:Option<&Scope>,choices:&[(u32,Id)])
    ->Option<EditionReturn>
{
    let key=edition_return_key();
    let previous=ui.ctx().data(|d|d.get_temp::<EditionReturn>(key));
    let (next,focus)=match(previous,scope){
        (Some(anchor),Some(scope))=>resolve_edition_return(anchor,scope.return_domain(),bp.page_focus_epoch,
            bp.focus.current,fresh_browse_input(bp,ui),choices),
        _=>(None,None),
    };
    save_edition_return(ui, next);
    if let Some(focus)=focus{reveal_browse_focus(bp,ui,focus);}
    next
}

type EditionRow<'a> = (Id, u32, card::Layout, &'a str, bool);

fn layout_rows<'a>(p: &egui::Painter, comparison: &Comparison<'a>, selected: Option<Id>,
    left: f32, width: f32, s: f32, text_factor: f32, y: &mut f32,
    members: Option<(MemberCursor, &client::State)>) -> (Vec<EditionRow<'a>>, Option<Id>)
{
    let mut rows = Vec::new();
    let mut shown = None;
    let text_scale = s * text_factor;
    let context = format!("{} · {}", comparison.scope.market, comparison.scope.currency);
    *y += skin::paint_edition_caption(p, pos2(left, *y), width, text_scale, &context, false) + 5.0 * s;
    *y += skin::paint_edition_caption(p, pos2(left, *y), width, text_scale, quote_note(), false) + 5.0 * s;
    *y += skin::paint_edition_caption(p, pos2(left, *y), width, text_scale, inspect_note(), false) + 10.0 * s;
    for group in comparison.groups {
        // A missing group title is not an inferred default edition.
        if let Some(title) = group.title.as_deref().filter(|x| !x.trim().is_empty()) {
            *y += skin::paint_edition_caption(p, pos2(left, *y), width, text_scale, title, true) + 5.0 * s;
        }
        for package in &group.packages {
            let name = package.name.as_deref().filter(|x| !x.trim().is_empty())
                .unwrap_or_else(|| t!("Unknown"));
            let quote = row_price(package, &comparison.scope.currency);
            let base = format!("{}: {}", t!("Price"), quote.as_deref().unwrap_or_else(|| t!("Unknown")));
            let lang = i18n::language();
            let id = comparison.scope.row_id(package.package_id);
            let observation = comparison.evidence.get(&package.package_id).filter(|_| quote.is_some());
            let mut amount = base.clone();
            if let Some(PackageObservation::Ready(terms)) = observation {
                amount = comparison_amount(&base, &comparison.scope.currency, terms.initial(), terms.discount_percent());
                let copy = if terms.included_apps().is_empty() { EditionCopy::MembersUnknown } else { EditionCopy::Next };
                amount.push_str(&format!("\n{}", copy.text(lang)));
            } else if let Some(copy) = observation.and_then(observation_copy) {
                amount.push_str(&format!("\n{}", copy.text(lang)));
            }
            if let Some(row) = card::layout(p, pos2(left, *y), width, s, text_factor,
                name, &amount, selected == Some(id)) {
                *y = row.rect.bottom() + 5.0 * s;
                if row.is_disclosed() { shown = Some(id); }
                rows.push((id, package.package_id, row, name, quote.is_some()));
                if let (Some((cursor, state)), Some(PackageObservation::Ready(terms))) = (members, observation)
                    && cursor.row == id && cursor.offer == member_offer(id, terms)
                {
                    let apps = terms.included_apps();
                    let header = if terms.membership_complete() { EditionCopy::Members } else { EditionCopy::Partial };
                    let title = format!("{} · {}/{}", header.text(lang), cursor.page + 1, apps.len().div_ceil(MEMBERS_PER_PAGE));
                    let lines = member_page(apps, cursor.page).iter().map(|(app, name)|
                        member_line(name, store_library_provenance(state, *app, false), lang));
                    *y += card::paint_membership(p, pos2(left, *y), width, s, text_factor, title, lines) + 5.0 * s;
                }
            }
        }
        *y += 10.0 * s;
    }
    (rows, shown)
}

fn owns_input(bp: &BigPicture, ui: &Ui, app: AppId) -> bool {
    bp.page() == super::super::Page::StoreApp(app)
        && bp.active && !bp.in_game() && bp.menu.is_none() && bp.quick_access.is_none()
        && !bp.pin_modal_open() && !bp.is_lock_screen_active()
        && ui.is_enabled() && ui.is_visible()
        && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
        && crate::bigpicture::handoff::focused(ui.ctx())
}

fn edition_permitted(bp: &BigPicture, f: &Frame) -> bool {
    !f.app.exiting
        && !bp.is_surface_pin_restricted(crate::bigpicture::system::family_pin::RestrictedSurface::Store)
}

fn interrupt_layout(bp: &mut BigPicture, ui: &Ui, app: AppId) {
    let key = focus_memo_key();
    let old = ui.ctx().data(|d| d.get_temp::<FocusMemo>(key));
    if let Some(mut old) = old.filter(|old| old.app == app && old.visit == bp.page_focus_epoch) {
        // Fence the first replacement frame, including any remaining main
        // action (e.g. Open in library). Keep a replaced touch retired until
        // release while still allowing an independent tap on the new page.
        let first = !old.interrupted;
        let (blocked, retired) = ui.input(|i| pointer_fence(old.retired_contact, first,
            i.pointer.primary_down(), i.pointer.primary_pressed(), i.pointer.primary_released()));
        if first { let _ = bp.focus.take_press(); }
        if blocked { bp.focus.retire_drawer_pointer_for_repaint(); }
        old.retired_contact = retired;
        // Even identically measured rows belong to a new hit-test projection
        // when the version cards reappear.
        old.interrupted = true;
        ui.ctx().data_mut(|d| d.insert_temp(key, old));
    }
    ui.ctx().data_mut(|d| {
        d.remove::<Id>(key.with("disclosed-name"));
        d.remove::<MemberCursor>(key.with("included-members"));
    });
}

/// The page is temporarily showing offline/loading copy, or now has a
/// definite access/detail failure. Do not display or cache terms here.
pub(super) fn suspend(bp: &mut BigPicture, ui: &Ui, f: &Frame, app: AppId, can_resume: bool) {
    if !owns_input(bp, ui, app) {
        return;
    }
    let state = &f.app.state;
    let login = f.app.qam_identity_epochs().0;
    let domain = if can_resume && edition_permitted(bp, f) {
        browse_market(state, app, f.app.demo, login).map(|market|
            reload_domain(app, state.steam_id, state.launch_epoch, login, &market,
                i18n::language().steam_name()))
    } else {
        None
    };
    let anchor = ui.ctx().data(|d| d.get_temp::<EditionReturn>(edition_return_key()));
    let parked = anchor.zip(domain).and_then(|(anchor, domain)|
        anchor.park(domain, bp.page_focus_epoch, bp.focus.current, fresh_browse_input(bp, ui)));
    save_edition_return(ui, parked);
    interrupt_layout(bp, ui, app);
}

/// Draw the comparison before the unchanged action strip. The caller has
/// already admitted this exact product through Store::big_picture_access.
/// Focus/touch rows are informational; activation discloses a name and may
/// request independent anonymous package terms, never a commerce operation.
pub(super) fn show(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, y: &mut f32,
    app: AppId, details: &Details, app_payable: bool, fallback: Id)
{
    let permitted = edition_permitted(bp, f);
    let mut comparison = permitted.then(|| Comparison::current(
        &f.app.state, details, app, f.app.demo, f.app.qam_identity_epochs().0,
        bp.page_focus_epoch, i18n::language().steam_name())).flatten();
    if permitted && !app_payable && !comparison.as_ref().is_some_and(Comparison::has_independent_offer) {
        suspend(bp, ui, f, app, true);
        return;
    }
    // The verified product scope can still exist while its edition menu
    // is absent. This carries only stable focus identity, never a quote.
    let scope=comparison.as_ref().map(|c|c.scope.clone()).or_else(||permitted.then(||
        Scope::current(&f.app.state,details,app,f.app.demo,
            f.app.qam_identity_epochs().0,bp.page_focus_epoch,i18n::language().steam_name())).flatten());

    let s = card::view_scale(f.s);
    let text_factor = bp.settings.ensure_accessibility_loaded().ui_text_scale_factor();
    let text_scale = s * text_factor;
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).max(1.0);
    let previous = ui.ctx().data(|d| d.get_temp::<FocusMemo>(focus_memo_key()));
    let clip = ui.clip_rect().intersect(f.view);
    let disclosure_key = focus_memo_key().with("disclosed-name");
    let input_owner = owns_input(bp, ui, app);
    if let Some(comparison) = comparison.as_mut() {
        let scope = &comparison.scope;
        comparison.evidence = with_store(f.app, f.actions, |store, cx|
            store.package_price_observations(cx, details, scope.login, scope.visit, None))
            .unwrap_or_default();
    }
    let member_key = focus_memo_key().with("included-members");
    let previous_members = ui.ctx().data(|d| d.get_temp::<MemberCursor>(member_key));
    let mut member_choice = previous_members.filter(|x| Some(x.row) == bp.focus.current)
        .filter(|x| comparison.as_ref().is_some_and(|c| c.evidence.iter().any(|(package, result)|
            c.scope.row_id(*package) == x.row && matches!(result, PackageObservation::Ready(price)
                if member_offer(x.row, price) == x.offer))));
    let stored = ui.ctx().data(|d| d.get_temp::<Id>(disclosure_key));
    let selected = stored.filter(|id| Some(*id) == bp.focus.current);
    let mut shown = None;
    let mut rows = Vec::new();
    let start = *y;
    // An unavailable AppDetails is still handled by the existing page. An
    // explicitly free app without options has no comparison to advertise.
    if !permitted || (comparison.is_none() && details.is_free) {
        if input_owner {
            recover_edition(bp,ui,scope.as_ref(),&[]);
            remember_layout(bp, ui, previous.as_ref(), Vec::new(), Vec::new(), Vec::new(), clip, app, 0.0, fallback);
            ui.ctx().data_mut(|d| {
                if stored.is_some() { d.remove::<Id>(disclosure_key); }
                d.remove::<MemberCursor>(member_key);
            });
        }
        return;
    }
    heading(ui, f, y, &format!("{} · {}", t!("VERSIONS"), t!("Read-only")));
    let p = ui.painter().with_clip_rect(clip);
    if let Some(comparison) = comparison.as_ref() {
        (rows, shown) = layout_rows(&p, comparison, selected, left, width, s, text_factor, y,
            member_choice.map(|cursor| (cursor, &f.app.state)));
    } else {
        let unavailable = format!("{}: {}", t!("Price"), t!("Unknown"));
        *y += skin::paint_edition_caption(&p, pos2(left, *y), width, text_scale, &unavailable, false) + 8.0 * s;
        *y += skin::paint_edition_caption(&p, pos2(left, *y), width, text_scale, quote_note(), false) + 12.0 * s;
    }
    *y += 12.0 * s;
    // Use the identity of the measured rows, not their index or a second
    // catalogue traversal. Focus, return and the painted projection agree.
    let choices: Vec<_> = rows.iter().map(|(id, package, _, _, _)| (*package, *id)).collect();
    let mut anchor=None;
    if input_owner {
        anchor=recover_edition(bp,ui,scope.as_ref(),&choices);
        let ids = rows.iter().map(|(id, _, _, _, _)| *id).collect();
        let rects = rows.iter().map(|(_, _, row, _, _)| row.rect).collect();
        let known = rows.iter().map(|(_, _, _, _, known)| *known).collect();
        remember_layout(bp, ui, previous.as_ref(), ids, known, rects, clip, app, *y - start, fallback);
    }
    let mut toggled = None;
    let mut inspect = None;
    for (id, package, row, name, known) in rows {
        let hit = bp.focus.item(ui, id, row.rect, clip, Place::Page);
        if hit.focused {
            bp.focus.hide_ring();
        }
        if input_owner && known && hit.activated && row.rect.intersect(clip).is_positive() {
            match comparison.as_ref().and_then(|c| c.evidence.get(&package)) {
                Some(PackageObservation::Ready(price)) => {
                    member_choice = advance_members(member_choice, id, member_offer(id, price),
                        price.included_apps().len());
                }
                _ => { inspect.get_or_insert(package); }
            }
        }
        if row.name_elided() {
            // Offscreen controller activation may reveal the row, but must
            // not expand a card that was not actually visible on this pass.
            if input_owner && hit.activated && row.rect.intersect(clip).is_positive() {
                toggled = Some(id);
            }
            if let Some(response) = hit.response { response.on_hover_text(name); }
        }
        // No package selection or checkout. The same measured rectangle
        // supplies the sole focus target and the painted comparison.
        card::paint(&p, &row, hit.focused, known, s);
    }
    if input_owner&&!anchor.is_some_and(|a|a.waiting)
        && let Some(scope)=scope.as_ref()
        && let Some((package,row))=choices.iter().find(|(_,row)|Some(*row)==bp.focus.current) {
        save_edition_return(ui, Some(EditionReturn::focused(scope, *package, *row)));
    }
    if let (Some(package), Some(comparison)) = (inspect, comparison.as_ref()) {
        let scope = &comparison.scope;
        with_store(f.app, f.actions, |store, cx|
            store.package_price_observations(cx, details, scope.login, scope.visit, Some(package)));
    }
    member_choice = member_choice.filter(|x| Some(x.row) == bp.focus.current);
    if input_owner && member_choice != previous_members {
        ui.ctx().data_mut(|d| match member_choice {
            Some(cursor) => { d.insert_temp(member_key, cursor); }
            None => d.remove::<MemberCursor>(member_key),
        });
        ui.ctx().request_repaint();
    }
    let next = name_disclosure(shown, bp.focus.current, toggled);
    if input_owner && next != stored {
        ui.ctx().data_mut(|d| {
            if let Some(id) = next { d.insert_temp(disclosure_key, id); }
            else { d.remove::<Id>(disclosure_key); }
        });
        ui.ctx().request_repaint();
    }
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
    fn m25b_package_terms_paint_without_elision_at_150_percent() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_max(pos2(0.0,0.0),pos2(800.0,1400.0));
        let amount = comparison_amount("Price: 10.00 USD", "USD", 2000, 50);
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter().with_clip_rect(screen);
            let row = card::layout(&p,pos2(20.0,20.0),310.0,1.5,1.5,
                "Very long edition title", &amount, false).unwrap();
            assert!(screen.contains_rect(row.rect));
            card::paint(&p,&row,false,true,1.5);
        });
        textures.finish(&mut output);
        let quote = output.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(t) if t.galley.job.text == amount => Some((shape.clip_rect,t)),
            _ => None,
        }).unwrap();
        assert!(!quote.1.galley.elided && screen.contains_rect(quote.0));
        assert!(quote.1.galley.job.text.contains("20.00 USD") && quote.1.galley.job.text.contains("-50%"));
    }

    #[test]
    fn w53_edition_read_receipts_are_independent_and_disclose_no_checkout_authority() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(480.0, 1100.0));
        let groups = [EditionGroup { key: None, title: None, packages:
            (1..=4).map(|id| package(id, Some("Synthetic edition"), Some((2399, "USD")))).collect() }];
        let login = state();
        let details = details(42, "USD");
        let scope = Scope::current(&login, &details, 42, false, 9, 1, "english").unwrap();
        let mut comparison = Comparison::from_scoped_reader(scope.clone(), |_,_,_| Some(groups.as_slice())).unwrap();
        for evidence in [
            HashMap::from([(1, PackageObservation::Loading), (2, PackageObservation::Busy)]),
            HashMap::from([(1, PackageObservation::Retry { since: std::time::Instant::now() }),
                (2, PackageObservation::Unavailable)]),
            HashMap::new(),
        ] {
            comparison.evidence = evidence;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut y=12.0;
                let (rows, _) = layout_rows(ui.painter(), &comparison, None, 0.0, 480.0, 1.0, 1.5, &mut y, None);
                assert_eq!(rows.len(),4);
                for (_,_,row,_,known) in rows { card::paint(ui.painter(), &row, false, known, 1.0); }
            });
            textures.with_frame(&mut out, |_, output| {
                let amounts: Vec<_> = output.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text.contains("23.99 USD") => Some(text.galley.job.text.as_str()),
                    _ => None,
                }).collect();
                assert_eq!(amounts.len(), 4);
                for (id, amount) in (1..=4).zip(amounts) {
                    let expected = comparison.evidence.get(&id).and_then(observation_copy)
                        .map(|copy| copy.text(i18n::language()));
                    assert_eq!(amount.split_once('\n').map(|(_, value)| value), expected);
                }
            });
        }
        assert_ne!(scope.row_id(1), Scope { login: 10, ..scope.clone() }.row_id(1));
        assert_ne!(scope.row_id(1), Scope { visit: 2, ..scope.clone() }.row_id(1));
        for lang in [i18n::Lang::French, i18n::Lang::SimplifiedChinese] {
            assert_ne!(EditionCopy::Busy.text(lang), EditionCopy::Retry.text(lang));
            assert_ne!(EditionCopy::Retry.text(lang), EditionCopy::TermsUnknown.text(lang));
        }
    }

    #[test]
    fn w53_edition_membership_pages_use_current_catalog_at_narrow_scale() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0,0.0), egui::vec2(700.0, 1000.0));
        let mut state = state();
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 8 });
        let receipt = |apps| client::Event::CurrentCatalogLicense(client::CurrentCatalogLicense {
            owner: 7, epoch: 8, turn: 2, apps,
        });
        state.apply(&receipt(Some(std::sync::Arc::new(std::collections::BTreeSet::from([440])))));
        let rows: Vec<_> = (440..453).map(|id| (id, format!("Synthetic expansion {id}"))).collect();
        let row = Id::new("package");
        let offer = Id::new("evidence");
        for lang in [i18n::Lang::French, i18n::Lang::SimplifiedChinese] {
            let mut cursor = None;
            let mut painted = Vec::new();
            for i in 0..5 {
                cursor = advance_members(cursor, row, offer, rows.len());
                let page = cursor.unwrap().page;
                assert_eq!(page, i);
                let members = member_page(&rows,page);
                let lines: Vec<_> = members.iter().map(|(id,name)|
                    member_line(name, store_library_provenance(&state,*id,false),lang)).collect();
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let p = ui.painter().with_clip_rect(screen);
                    let h = card::paint_membership(&p, pos2(12.0,16.0),310.0,1.5,1.5,
                        EditionCopy::Members.text(lang).into(),lines.iter().cloned());
                    assert!(h > 0.0 && h < screen.height());
                });
                textures.with_frame(&mut out, |_, output| {
                    for line in &lines {
                        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                            if !t.galley.elided && t.galley.job.text == *line && shape.clip_rect.width() <= 310.0)));
                    }
                });
                painted.extend(members.iter().map(|(id,_)| *id));
            }
            assert_eq!(painted,(440..453).collect::<Vec<_>>());
            assert!(advance_members(cursor,row,offer,rows.len()).is_none());
            assert_eq!(advance_members(cursor,row,Id::new("changed offer"),rows.len()).unwrap().page,0);
        }
        assert_eq!(store_library_provenance(&state,440,false), StoreLibraryProvenance::CurrentLicense);
        assert_eq!(store_library_provenance(&state,441,false), StoreLibraryProvenance::NotInCurrentCatalog);
        state.apply(&receipt(None));
        assert_eq!(store_library_provenance(&state,440,false), StoreLibraryProvenance::Unknown);
        assert_eq!(store_library_provenance(&state,441,false), StoreLibraryProvenance::Unknown);
    }

    #[test]
    fn w52_edition_actual_rows_paint_clipped_independent_quotes_and_full_name() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_max(pos2(0.0,0.0),pos2(600.0,900.0));
        let clip = Rect::from_min_max(pos2(20.0,20.0),pos2(330.0,880.0));
        let name = "Deluxe Edition very long provider option caption repeated several times 独立版本名称很长";
        let groups = [EditionGroup { key: None, title: Some("Synthetic Editions".into()),
            packages: vec![
                package(1,Some(name),Some((9223372036854775807,"USD"))),
                package(2,Some("Standard Edition"),Some((1201,"USD"))),
                package(3,Some("Unavailable"),None),
            ] }];
        let state = state();
        let d = details(42,"USD");
        let scope = Scope::current(&state,&d,42,false,9,1,"english").unwrap();
        let id = scope.row_id(1);
        let comparison = Comparison::from_scoped_reader(scope,|_,_,_| Some(groups.as_slice())).unwrap();
        for selected in [None,Some(id)] {
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let p = ui.painter().with_clip_rect(clip);
                let mut y = 24.0;
                let (rows,shown) = layout_rows(&p,&comparison,selected,24.0,300.0,1.0,1.0,&mut y,None);
                assert_eq!(rows.len(),3);
                assert_eq!(rows[0].0,id);
                assert!(rows[0].2.name_elided());
                assert_eq!(shown,selected);
                assert!(rows.windows(2).all(|pair| pair[0].2.rect.bottom() < pair[1].2.rect.top()));
                assert_eq!(rows.iter().map(|r| r.4).collect::<Vec<_>>(),[true,true,false]);
                for (row_id,_,row,_,known) in rows {
                    card::paint(&p,&row,row_id==id,known,1.0);
                }
            });
            textures.finish(&mut output);
            let texts: Vec<_> = output.shapes.iter().filter_map(|shape| {
                if let egui::Shape::Text(t)=&shape.shape { Some((shape.clip_rect,t)) } else { None }
            }).collect();
            let unknown = format!("{}: {}",t!("Price"),t!("Unknown"));
            for value in ["92233720368547758.07 USD","12.01 USD",unknown.as_str()] {
                assert!(texts.iter().any(|(c,t)| clip.contains_rect(*c)
                    && t.galley.job.text.contains(value) && !t.galley.elided),"missing quote {value}");
            }
            assert_eq!(texts.iter().any(|(c,t)| clip.contains_rect(*c)
                && t.galley.job.text == name && !t.galley.elided), selected.is_some());
        }
    }

    #[test]
    fn m24p_edition_card_draw_and_return_follow_package_at_independent_scales() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(1000.0, 2000.0));
        let clip = Rect::from_min_max(pos2(20.0, 28.0), pos2(930.0, 1900.0));
        let caption = "Deluxe bundle with the expansion, soundtrack DLC and very long localized edition name covering all preserved chapters and extras";
        let state = state();
        let details = details(42, "USD");
        let scope = Scope::current(&state, &details, 42, false, 9, 1, "english").unwrap();
        let before = [EditionGroup { key: None, title: Some("Synthetic offers".into()), packages: vec![
            package(1, Some("Standard"), Some((3000, "USD"))),
            package(2, Some(caption), Some((1299, "USD"))),
            package(3, Some("Provider says unavailable"), None),
        ] }];
        let after = [EditionGroup { key: None, title: before[0].title.clone(), packages: vec![
            before[0].packages[2].clone(),
            before[0].packages[0].clone(),
            before[0].packages[1].clone(),
        ] }];
        let wanted = scope.row_id(2);
        let anchor = EditionReturn::focused(&scope, 2, wanted);
        for (view, text_factor, groups) in [(1.0, 1.0, &before), (1.0, 1.5, &after), (1.5, 1.5, &after)] {
            let comparison = Comparison::from_scoped_reader(scope.clone(), |_, _, _|
                Some(groups.as_slice())).unwrap();
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let p = ui.painter().with_clip_rect(clip);
                let mut y = 35.0;
                let (rows, shown) = layout_rows(&p, &comparison, Some(wanted), 24.0, 310.0, view, text_factor, &mut y,None);
                let choices: Vec<_> = rows.iter().map(|r| (r.1, r.0)).collect();
                let (next, moved) = resolve_edition_return(anchor, scope.return_domain(), scope.visit,
                    Some(wanted), false, &choices);
                assert_eq!(next, Some(anchor));
                assert_eq!(moved, None);
                assert_eq!(rows.iter().find(|row| row.1 == 2).unwrap().0, wanted);
                assert_eq!(rows.iter().map(|row| row.1).collect::<Vec<_>>(),
                    groups[0].packages.iter().map(|pkg| pkg.package_id).collect::<Vec<_>>());
                assert_eq!(shown, Some(wanted));
                assert!(rows.windows(2).all(|pair| pair[0].2.rect.bottom() < pair[1].2.rect.top()));
                assert!(!rows.iter().find(|row| row.1 == 3).unwrap().4);
                for (id, _, row, _, known) in rows {
                    card::paint(&p, &row, id == wanted, known, view);
                }
            });
            textures.finish(&mut output);
            let texts: Vec<_> = output.shapes.iter().filter_map(|shape| {
                if let egui::Shape::Text(t) = &shape.shape { Some((shape.clip_rect, t)) } else { None }
            }).collect();
            let (name_clip, name) = texts.iter().find(|(_, t)| t.galley.job.text == caption && !t.galley.elided).unwrap();
            let (price_clip, price) = texts.iter().find(|(_, t)| t.galley.job.text.contains("12.99 USD")).unwrap();
            assert_eq!(name_clip, price_clip);
            assert!(clip.contains_rect(*price_clip) && !price.galley.elided);
            assert!(price.pos.y < name.pos.y, "complete caption must not displace the quote");
            assert_eq!(price.galley.job.sections[0].format.font_id.size, 19.0 * view * text_factor);
        }
    }

    #[test]
    fn w52_edition_empty_projection_app_switch_drains_pending_a_before_new_strip() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let fallback = Id::unique("new app action strip");
        bp.focus.current = Some(fallback);
        let clip = Rect::from_min_max(pos2(0.0,0.0),pos2(600.0,400.0));
        let before = FocusMemo { app: 42, visit: bp.page_focus_epoch, ids: vec![], known: vec![],
            rects: vec![], clip, height: 0.0, retired_contact: false, interrupted: false };
        for (first,activated) in [(true,false),(false,true)] {
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
                bp.focus.begin(ui,None,true);
                let old = if first { before.clone() } else {
                    ui.ctx().data(|d| d.get_temp::<FocusMemo>(focus_memo_key())).unwrap()
                };
                remember_layout(&mut bp,ui,Some(&old),vec![],vec![],vec![],clip,43,0.0,fallback);
                let r = Rect::from_min_max(pos2(40.0,60.0),pos2(320.0,120.0));
                assert_eq!(bp.focus.item(ui,fallback,r,clip,Place::Page).activated,activated);
            });
            textures.finish(&mut output);
        }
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
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let old = Id::unique("old edition fixture");
        let fallback = Id::unique("purchase strip fixture");
        let moved = Id::unique("new edition fixture");
        bp.focus.current = Some(old);
        let previous = FocusMemo { app: 42, visit: bp.page_focus_epoch, ids: vec![old], known: vec![true], rects: vec![],
            clip: Rect::NOTHING, height: 52.0, retired_contact: false, interrupted: false };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            bp.focus.begin(ui, None, true);
            reconcile_focus(&mut bp, ui, Some(&previous), &[moved], 42, fallback);
            assert_eq!(bp.focus.current, Some(fallback));
            let rect = egui::Rect::from_min_size(ui.min_rect().min, egui::vec2(200.0, 60.0));
            assert!(!bp.focus.item(ui, fallback, rect, rect, Place::Page).activated);
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_edition_equal_height_reflow_drains_old_release_but_not_next_press() {
        let ids = [Id::unique("standard"), Id::unique("deluxe")];
        let row = |top, bottom| Rect::from_min_max(pos2(12.0, top), pos2(402.0, bottom));
        let clip = row(80.0, 450.0);
        let before = FocusMemo { app: 42, visit: 7, ids: ids.to_vec(), known: vec![true, true],
            rects: vec![row(96.0, 192.0), row(200.0, 264.0)], clip,
            height: 176.0, retired_contact: false, interrupted: false };
        let after = [row(96.0, 160.0), row(168.0, 264.0)];
        assert!(!projection_changed(&before, &ids, &[true, true], &before.rects, clip));
        assert!(projection_changed(&before, &ids, &[true, true], &after, clip));
        assert!(projection_changed(&before, &ids, &[true, true], &before.rects, row(96.0, 450.0)));
        assert!(projection_changed(&before, &[ids[1], ids[0]], &[true, true], &before.rects, clip));
        assert_eq!(pointer_fence(false, true, true, false, false), (true, true));
        assert_eq!(pointer_fence(true, false, true, false, false), (true, true));
        assert_eq!(pointer_fence(true, false, false, false, true), (true, false));
        assert_eq!(pointer_fence(false, false, true, true, false), (false, false));
        // A missing up is not an inferred release; a new clean down may supersede it.
        assert_eq!(pointer_fence(true, false, false, false, false), (true, true));
        assert_eq!(pointer_fence(true, false, true, true, false), (false, false));
        assert_eq!(pointer_fence(true, false, true, true, true), (true, true));
    }

    #[test]
    fn w52_edition_full_name_disclosure_never_transfers_to_a_different_focus() {
        let a = Id::unique("standard");
        let b = Id::unique("deluxe");
        assert_eq!(name_disclosure(None, Some(a), Some(a)), Some(a));
        assert_eq!(name_disclosure(Some(a), Some(a), None), Some(a));
        assert_eq!(name_disclosure(Some(a), Some(a), Some(a)), None);
        assert_eq!(name_disclosure(Some(a), Some(b), None), None);
        assert_eq!(name_disclosure(None, Some(b), Some(a)), None);
        assert_eq!(name_disclosure(Some(a), None, Some(a)), None);
    }

    #[test]
    fn w52_edition_live_focus_reflow_retires_touch_up_then_accepts_fresh_touch_and_a() {
        use egui::{Event, Modifiers, PointerButton, TouchPhase};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let ids = [Id::unique("edition A"), Id::unique("edition B")];
        let fallback = Id::unique("commerce strip fixture");
        bp.focus.current = Some(ids[0]);
        let row = |top, bottom| Rect::from_min_max(pos2(24.0,top),pos2(360.0,bottom));
        let before = [row(30.0,130.0), row(134.0,220.0)];
        let after = [row(30.0,90.0), row(94.0,220.0)];
        let clip = Rect::from_min_max(pos2(0.0,0.0),pos2(500.0,320.0));
        let point = pos2(110.0,111.0); // belongs to A before reflow, B afterwards
        let edge = |pressed| Event::PointerButton { pos: point, button: PointerButton::Primary,
            pressed, modifiers: Modifiers::NONE };
        let touch = |id,phase| Event::Touch { device_id: egui::TouchDeviceId(42),
            id: egui::TouchId(id), phase, pos: point, force: None };
        let mut shown = None;
        let mut frame = |rects: &[Rect;2], events, press, expected: Option<Id>| {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), events,
                ..Default::default() }, |ui| {
                bp.focus.begin(ui,None,press);
                let previous = ui.ctx().data(|d| d.get_temp::<FocusMemo>(focus_memo_key()));
                remember_layout(&mut bp,ui,previous.as_ref(),ids.to_vec(),vec![true, true],rects.to_vec(),
                    clip,42,200.0,fallback);
                let mut fired = None;
                for (id,rect) in ids.iter().zip(rects) {
                    if bp.focus.item(ui,*id,*rect,clip,Place::Page).activated {
                        assert!(fired.replace(*id).is_none());
                    }
                }
                assert!(!bp.focus.item(ui,fallback,row(224.0,282.0),clip,Place::Page).activated);
                assert_eq!(fired,expected);
                shown = name_disclosure(shown,bp.focus.current,fired);
            });
            textures.finish(&mut out);
            shown
        };
        frame(&before,vec![],false,None);
        frame(&before,vec![],false,None);
        frame(&before,vec![touch(1,TouchPhase::Start),Event::PointerMoved(point),edge(true)],false,None);
        frame(&after,vec![],false,None);
        assert_eq!(frame(&after,vec![touch(1,TouchPhase::End),edge(false)],false,None),None);
        frame(&after,vec![touch(2,TouchPhase::Start),Event::PointerMoved(point),edge(true)],false,None);
        assert_eq!(frame(&after,vec![touch(2,TouchPhase::End),edge(false)],false,Some(ids[1])),Some(ids[1]));
        assert_eq!(frame(&after,vec![],true,Some(ids[1])),None);
    }

    #[test]
    fn m28z_delisted_edition_returns_to_prior_surviving_browse_row_and_retires_a() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let scope = Scope::current(&state(), &details(42, "USD"), 42, false, 9,
            bp.page_focus_epoch, "english").unwrap();
        let [a, b, delisted, c] = [1, 2, 3, 4].map(|package| scope.row_id(package));
        let newcomer = scope.row_id(5);
        let buy = Id::unique("main purchase fixture (never used)");
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(600.0, 450.0));
        let row = |n: usize| Rect::from_min_size(pos2(20.0, 20.0 + n as f32 * 64.0), egui::vec2(260.0, 56.0));
        let previous = FocusMemo { app: 42, visit: bp.page_focus_epoch,
            ids: vec![a, b, delisted, c], known: vec![true; 4], rects: (0..4).map(row).collect(),
            clip, height: 256.0, retired_contact: false, interrupted: false };
        let now = vec![newcomer, c, a, b]; // same height, different ordering, no old SKU
        bp.focus.current = Some(delisted);
        for first in [true, false] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, true);
                let old = if first { previous.clone() } else {
                    ui.ctx().data(|d| d.get_temp::<FocusMemo>(focus_memo_key())).unwrap()
                };
                remember_layout(&mut bp, ui, Some(&old), now.clone(), vec![true; 4],
                    (0..4).map(row).collect(), clip, 42, 256.0, buy);
                assert_eq!(bp.focus.current, Some(b));
                for (n, &id) in now.iter().enumerate() {
                    assert_eq!(bp.focus.item(ui, id, row(n), clip, Place::Page).activated,
                        !first && id == b);
                }
                assert!(!bp.focus.item(ui, buy, row(4), clip, Place::Page).activated);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
        assert_eq!(previous_browse_row(delisted, &[delisted, c], &[newcomer, c]), Some(c));
        assert_eq!(previous_browse_row(delisted, &[a, delisted], &[newcomer]), None);
    }

    #[test]
    fn m28z_equal_geometry_quote_readiness_retires_a_and_old_touch_up() {
        use egui::{Event, Modifiers, PointerButton, TouchPhase};
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let sku = Id::unique("same bundle, different availability");
        let buy = Id::unique("main purchase fixture (never used)");
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(500.0, 300.0));
        let row = Rect::from_min_max(pos2(20.0, 20.0), pos2(320.0, 82.0));
        let point = row.center();
        let button = |pressed| Event::PointerButton { pos: point, button: PointerButton::Primary,
            pressed, modifiers: Modifiers::NONE };
        let touch = |id, phase| Event::Touch { device_id: egui::TouchDeviceId(42),
            id: egui::TouchId(id), phase, pos: point, force: None };
        bp.focus.current = Some(sku);
        let mut frame = |known, events, a, activate| {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), events,
                ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, a);
                let old = ui.ctx().data(|d| d.get_temp::<FocusMemo>(focus_memo_key()));
                remember_layout(&mut bp, ui, old.as_ref(), vec![sku], vec![known],
                    vec![row], clip, 42, 64.0, buy);
                assert_eq!(bp.focus.item(ui, sku, row, clip, Place::Page).activated, activate);
                assert!(!bp.focus.item(ui, buy, row.translate(egui::vec2(0.0, 80.0)),
                    clip, Place::Page).activated);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        };
        frame(false, vec![], false, false);
        frame(false, vec![], false, false);
        frame(false, vec![touch(1, TouchPhase::Start), Event::PointerMoved(point), button(true)], false, false);
        frame(true, vec![], true, false);
        frame(true, vec![touch(1, TouchPhase::End), button(false)], false, false);
        frame(true, vec![touch(2, TouchPhase::Start), Event::PointerMoved(point), button(true)], false, false);
        frame(true, vec![touch(2, TouchPhase::End), button(false)], false, true);
    }


    #[test]
    fn w52_edition_return_waits_for_same_package_and_scope() {
        let state=state();
        let details=details(42,"USD");
        let old=Scope::current(&state,&details,42,false,9,1,"english").unwrap();
        let fresh=Scope::current(&state,&details,42,false,9,2,"english").unwrap();
        assert_eq!(old.return_domain(),fresh.return_domain());
        let anchor=EditionReturn::focused(&old,2,old.row_id(2));
        let unrelated=fresh.row_id(1);
        let wanted=fresh.row_id(2);
        assert_ne!(anchor.row,wanted);
        let (wait,focus)=resolve_edition_return(anchor,fresh.return_domain(),2,Some(anchor.row),
            false,&[(1,unrelated)]);
        assert!(focus.is_none());
        let wait=wait.unwrap();
        assert!(wait.waiting);
        // Catalog late/reorder; only package 2 is the real requested row.
        let (readback,focus)=resolve_edition_return(wait,fresh.return_domain(),2,Some(unrelated),false,
            &[(3,fresh.row_id(3)),(2,wanted),(1,unrelated)]);
        assert_eq!(focus,Some(wanted));
        assert_eq!(readback.unwrap().row,wanted);
        assert_eq!(resolve_edition_return(wait,fresh.return_domain(),2,Some(unrelated),true,
            &[(2,wanted)]),(None,None));
        let language=Scope::current(&state,&details,42,false,9,2,"schinese").unwrap();
        assert_eq!(resolve_edition_return(wait,language.return_domain(),2,Some(unrelated),false,
            &[(2,language.row_id(2))]),(None,None));
        assert_eq!(resolve_edition_return(wait,fresh.return_domain(),3,Some(unrelated),false,
            &[(2,wanted)]),(None,None));
    }

    #[test]
    fn m28k_edition_offline_resume_waits_for_matching_sku_not_first_visible_row() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(510.0, 1200.0));
        let mut bp = BigPicture::default();
        let visit = bp.page_focus_epoch;
        let fallback = Id::unique("offline detail fallback");
        let mut state = state();
        // No default package on the reload: comparison is still browse-only.
        let mut details = details(42, "USD");
        details.package_id = None;
        let scope = Scope::current(&state, &details, 42, false, 9, visit, "english").unwrap();
        let sku = scope.row_id(2);
        let anchor = EditionReturn::focused(&scope, 2, sku);
        bp.focus.current = Some(sku);
        state.apply(&client::Event::Link(client::Link::Offline));
        assert!(Scope::current(&state, &details, 42, false, 9, visit, "english").is_none());
        let market = browse_market(&state, 42, false, 9).unwrap();
        let offline_domain = reload_domain(42, state.steam_id, state.launch_epoch, 9, &market, "english");
        let parked = anchor.park(offline_domain, visit, bp.focus.current, false).unwrap();

        // The offline/initial loading screen no longer registers this SKU.
        // Real navigation, login or visit changes discard the waiting intent.
        bp.focus.current = Some(fallback);
        assert_eq!(parked.park(offline_domain, visit, bp.focus.current, false), Some(parked));
        assert_eq!(parked.park(offline_domain, visit, bp.focus.current, true), None);
        assert_eq!(parked.park(offline_domain, visit + 1, bp.focus.current, false), None);
        let other_login = reload_domain(42, state.steam_id, state.launch_epoch, 10, &market, "english");
        assert_eq!(parked.park(other_login, visit, bp.focus.current, false), None);
        state.apply(&client::Event::Link(client::Link::Online));
        let sku_free = package(3, Some("Free version"), Some((0, "USD")));
        let sku_paid = package(2, Some("Scoped edition"), Some((2499, "USD")));
        let sku_unknown = package(1, Some("Availability not confirmed"), Some((1500, "EUR")));
        let mut series = [EditionGroup { key: None, title: None,
            packages: vec![sku_free.clone(), sku_unknown.clone()] }];
        let mut first = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, false);
            save_edition_return(ui, Some(parked));
            let waiting = recover_edition(&mut bp, ui, Some(&scope),
                &[(sku_free.package_id, scope.row_id(3)), (sku_unknown.package_id, scope.row_id(1))]);
            assert_eq!(waiting, Some(parked));
            assert_eq!(bp.focus.current, Some(fallback));
        });
        crate::test_textures::finish_frame(&ctx, &mut first);
        // Reconnect plus SKU reorder. No amount is inferred from the main
        // package, an unknown quote, the zero quote or the former position.
        series[0].packages = vec![sku_unknown, sku_paid, sku_free];
        let comparison = Comparison::from_scoped_reader(scope.clone(), |_, _, _| Some(&series[..])).unwrap();
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, false);
            let p = ui.painter().with_clip_rect(clip);
            let mut y = 22.0;
            let (rows, _) = layout_rows(&p, &comparison, None, 20.0, 440.0, 1.0, 1.5, &mut y,None);
            let choices: Vec<_> = rows.iter().map(|(id, package, _, _, _)| (*package, *id)).collect();
            assert_eq!(choices, [(1, scope.row_id(1)), (2, sku), (3, scope.row_id(3))]);
            assert_eq!(recover_edition(&mut bp, ui, Some(&scope), &choices), Some(anchor));
            assert_eq!(bp.focus.current, Some(sku));
            for (id, _, row, _, known) in rows {
                let hit = bp.focus.item(ui, id, row.rect, clip, Place::Page);
                assert!(!hit.activated);
                assert_eq!(hit.focused, id == sku);
                card::paint(&p, &row, hit.focused, known, 1.0);
            }
        });
        let lines: Vec<_> = output.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some(t.galley.job.text.as_str()),
            _ => None,
        }).collect();
        assert!(lines.iter().any(|text| text.contains("24.99 USD")));
        assert!(lines.iter().any(|text| text.contains("0.00 USD")));
        assert!(!lines.iter().any(|text| text.contains("15.00 EUR") || text.contains("99.99 USD")));
        crate::test_textures::finish_frame(&ctx, &mut output);

        // No row restoration on B/new visit or against a changed currency
        // even if the package number still exists.
        assert_eq!(resolve_edition_return(parked, scope.return_domain(), visit + 1, Some(sku),
            false, &[(2, sku)]), (None, None));
        let mut repriced = scope.clone();
        repriced.currency = "EUR".into();
        assert_eq!(resolve_edition_return(parked, repriced.return_domain(), visit, Some(fallback),
            false, &[(2, repriced.row_id(2))]), (None, None));
    }

    #[test]
    fn m28k_edition_interrupt_retires_touch_and_a_even_when_layout_returns_unchanged() {
        use egui::{Event, Modifiers, PointerButton, TouchPhase};
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let sku = Id::unique("edition before outage");
        let fallback = Id::unique("open to library");
        bp.focus.current = Some(fallback);
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(520.0, 440.0));
        let edition = Rect::from_min_max(pos2(24.0, 40.0), pos2(380.0, 130.0));
        let action = Rect::from_min_max(pos2(24.0, 150.0), pos2(380.0, 200.0));
        let point = action.center();
        let edge = |pressed| Event::PointerButton { pos: point, button: PointerButton::Primary,
            pressed, modifiers: Modifiers::NONE };
        let touch = |id, phase| Event::Touch { device_id: egui::TouchDeviceId(97),
            id: egui::TouchId(id), phase, pos: point, force: None };
        let mut frame = |offline, events, press, expect| {
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), events,
                ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, press);
                if offline {
                    interrupt_layout(&mut bp, ui, 42);
                } else {
                    let old = ui.ctx().data(|d| d.get_temp::<FocusMemo>(focus_memo_key()));
                    remember_layout(&mut bp, ui, old.as_ref(), vec![sku], vec![true], vec![edition], clip, 42,
                        120.0, fallback);
                    assert!(!bp.focus.item(ui, sku, edition, clip, Place::Page).activated);
                }
                assert_eq!(bp.focus.item(ui, fallback, action, clip, Place::Page).activated, expect);
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
        };
        frame(false, vec![], false, false);
        frame(false, vec![], false, false);
        frame(false, vec![touch(1, TouchPhase::Start), Event::PointerMoved(point), edge(true)], false, false);
        frame(true, vec![], true, false);
        frame(false, vec![touch(1, TouchPhase::End), edge(false)], true, false);
        frame(false, vec![touch(2, TouchPhase::Start), Event::PointerMoved(point), edge(true)], false, false);
        frame(false, vec![touch(2, TouchPhase::End), edge(false)], false, true);
        frame(false, vec![], true, true);
    }

    #[test]
    fn w52_edition_full_name_does_not_replace_shelf_back_destination() {
        use crate::bigpicture::Page;
        use crate::builtin::store::NativeShelf;
        let mut bp = BigPicture { active: true, ..Default::default() };
        let shelf = Page::StoreShelf(NativeShelf::Specials,7);
        let opener = Id::unique("authorized shelf item 42");
        bp.open(shelf.clone(),1.0);
        bp.focus.current = Some(opener);
        bp.open(Page::StoreApp(42),2.0);
        let edition = Id::unique(("synthetic readonly edition",bp.page_focus_epoch));
        bp.focus.current = Some(edition);
        let shown = name_disclosure(None,bp.focus.current,Some(edition));
        assert_eq!(shown,Some(edition));
        assert_eq!(bp.page(),Page::StoreApp(42));
        assert!(bp.store_handoff.is_none());
        bp.back(3.0);
        assert_eq!(bp.page(),shelf);
        assert_eq!(bp.focus.current,Some(opener));
        assert!(name_disclosure(shown,bp.focus.current,None).is_none());
        assert!(bp.store_handoff.is_none());
    }

    #[test]
    fn w53_editions_show_independent_rows_without_main_app_amount() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(640.0, 1100.0));
        let state = state();
        for (app_amount, language, name) in [
            (Some(0), "schinese", "独立扩展"),
            (None, "russian", "Дополнение"),
        ] {
            let mut d = details(42, "USD");
            d.price.as_mut().unwrap().final_ = app_amount;
            d.price_text = None;
            let scope = Scope::current(&state, &d, 42, false, 9, 1, language).unwrap();
            let groups = [EditionGroup { key: None, title: None, packages: vec![
                package(3, Some(name), Some((2499, "USD"))),
                package(4, Some("wrong denomination"), Some((1999, "EUR"))),
                package(5, Some("undeclared"), None),
            ] }];
            let reader = |app, market: &str, ccy: &str| {
                (app == 42 && market == "US" && ccy == "USD").then_some(groups.as_slice())
            };
            let comparison = Comparison::from_scoped_reader(scope.clone(), reader).unwrap();
            assert!(comparison.has_independent_offer());
            let unknown_only = [EditionGroup { packages: groups[0].packages[1..].to_vec(),
                ..groups[0].clone() }];
            assert!(!Comparison::from_scoped_reader(scope.clone(), |_, _, _| Some(unknown_only.as_slice()))
                .unwrap().has_independent_offer());
            assert!(Scope::current(&state, &d, 43, false, 9, 1, language).is_none());
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut y = 22.0;
                let (rows, _) = layout_rows(ui.painter(), &comparison, None, 20.0, 540.0, 1.0, 1.5, &mut y, None);
                assert_eq!(rows.iter().map(|row| row.4).collect::<Vec<_>>(), [true, false, false]);
                for (_, _, row, _, known) in rows { card::paint(ui.painter(), &row, false, known, 1.0); }
            });
            textures.with_frame(&mut out, |_, output| {
                let labels: Vec<_> = output.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if !text.galley.elided => Some(text.galley.job.text.as_str()),
                    _ => None,
                }).collect();
                assert!(labels.iter().any(|text| text.contains("24.99 USD")));
                assert!(labels.contains(&name));
                assert!(!labels.iter().any(|text| text.contains("19.99") || text.contains("0.00 USD")));
            });
        }
    }

    #[test]
    fn w52_editions_native_scope_rejects_wrong_app_market_currency_and_old_focus() {
        let mut state = state();
        let d = details(42, "USD");
        let first = Scope::current(&state, &d, 42, false, 9, 1, "english").unwrap();
        let old = first.row_id(1);
        assert!(Scope::current(&state, &d, 43, false, 9, 1, "english").is_none());
        let switched_language = Scope::current(&state,&d,42,false,9,1,"schinese").unwrap();
        assert_ne!(switched_language.row_id(1),old);
        assert!(focus_lost(Some(old),&[old],&[switched_language.row_id(1)]));
        assert!(name_disclosure(Some(old),Some(switched_language.row_id(1)),None).is_none());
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
