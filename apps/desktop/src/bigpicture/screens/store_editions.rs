//! Browse-only package comparison for the already authorized native StoreApp.
//! Explicit visible edition inspection may ask the existing Store for anonymous
//! comparison data. No checkout authority or UI-owned quote cache originates here.
mod card;

use super::{BigPicture, Frame, Place, heading, with_store};
use crate::bigpicture::steam_skin_store_extra as skin;
use egui::{Id, Rect, Ui, pos2};
use i18n::t;
use model::AppId;
use store::{
    Details,
    edition_options::{EditionGroup, EditionOptions, EditionPackage, EditionPriceAbsence, PackagePrice},
};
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
    options: Option<&'a EditionOptions>,
    is_free: bool,
    evidence: HashMap<u32, PackageObservation>,
}

impl<'a> Comparison<'a> {
    fn current(state: &client::State, details: &'a Details, app: AppId, demo: bool,
        login: u64, visit: u64, language: &'static str) -> Option<Self>
    {
        let scope = Scope::current(state, details, app, demo, login, visit, language)?;
        let mut comparison = Self::from_scoped_reader(scope, |app, market, currency|
            details.edition_options.for_current(app, market, currency))?;
        comparison.options = Some(&details.edition_options);
        comparison.is_free = details.is_free;
        Some(comparison)
    }

    // Preserve the unavailable/empty state for a non-payable App unless
    // there is a separately named row with a proven positive amount.
    fn has_independent_offer(&self) -> bool {
        self.groups.iter().flat_map(|group| &group.packages).any(|row|
            row.name.as_deref().is_some_and(|name| !name.trim().is_empty())
                && row.price.as_ref().and_then(|price|
                    price.amount_for_currency(&self.scope.currency)).is_some_and(|amount| amount > 0))
    }

    fn has_inspectable_row(&self) -> bool {
        self.groups.iter().flat_map(|group| &group.packages).any(|row|
            row.price.as_ref().and_then(|price|
                price.amount_for_currency(&self.scope.currency)).is_some())
    }

    fn price_absence(&self, package_id: u32) -> Option<EditionPriceAbsence> {
        self.options?.price_absence(
            self.scope.app,
            &self.scope.market,
            &self.scope.currency,
            package_id,
        )
    }

    fn from_scoped_reader(scope: Scope,
        read: impl FnOnce(AppId, &str, &str) -> Option<&'a [EditionGroup]>) -> Option<Self>
    {
        let groups = read(scope.app, &scope.market, &scope.currency)?;
        Some(Self {
            scope,
            groups,
            options: None,
            is_free: false,
            evidence: HashMap::new(),
        })
    }

    #[cfg(test)]
    fn ids(&self) -> Vec<Id> {
        self.groups.iter().flat_map(|group| &group.packages)
            .map(|pkg| self.scope.row_id(pkg.package_id)).collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RowPriceState {
    Quoted(u64),
    Missing,
    CurrencyMismatch,
}

fn row_price_state(
    package: &EditionPackage,
    currency: &str,
    absence: Option<EditionPriceAbsence>,
) -> RowPriceState {
    if let Some(amount) = package.price.as_ref().and_then(|price| price.amount_for_currency(currency)) {
        return RowPriceState::Quoted(amount);
    }
    if let Some(price) = package.price.as_ref() {
        let code = price.currency.trim();
        if !code.is_empty() && !code.eq_ignore_ascii_case(currency) {
            return RowPriceState::CurrencyMismatch;
        }
        return RowPriceState::Missing;
    }
    match absence {
        Some(EditionPriceAbsence::CurrencyMismatch) => RowPriceState::CurrencyMismatch,
        _ => RowPriceState::Missing,
    }
}

fn format_minor_units(amount: u64, currency: &str) -> String {
    format!("{}.{:02} {}", amount / 100, amount % 100, currency.to_ascii_uppercase())
}

// Show only the explicit amount on that package row. Store amounts are
// price_in_cents_with_discount; integer formatting retains each minor unit,
// including currencies whose general UI formatting rounds to whole numbers.
// Include the denomination, not an ambiguous dollar/yen symbol.
#[cfg(test)]
fn row_price(package: &EditionPackage, currency: &str) -> Option<String> {
    let amount = package.price.as_ref()?.amount_for_currency(currency)?;
    Some(format_minor_units(amount, currency))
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum EditionCopy {
    Loading,
    Busy,
    Retry,
    TermsUnknown,
    Members,
    Partial,
    MembersUnknown,
    Next,
    Owned,
    NotInCatalog,
    LicenseUnknown,
    PriceMissing,
    CurrencyUnavailable,
    FreeReadOnly,
    InspectUnavailable,
}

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
            PriceMissing => ["Price not provided", "未提供价格", "Цена не указана", "Prix non renseigné", "Precio no indicado"],
            CurrencyUnavailable => ["Not available in current region or currency", "当前地区或币种不可查", "Недоступно для текущего региона или валюты", "Indisponible dans la région ou la devise actuelle", "No disponible en la región o moneda actual"],
            FreeReadOnly => ["Free (read-only)", "免费（只读）", "Бесплатно (только чтение)", "Gratuit (lecture seule)", "Gratis (solo lectura)"],
            InspectUnavailable => ["Package details unavailable without a regional price", "无当前地区报价，无法查看软件包明细", "Сведения о комплекте недоступны без региональной цены", "Détail du lot indisponible sans prix régional", "Detalles del paquete no disponibles sin precio regional"],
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

// Borrow only the display fields from the already-verified Store observation.
// This projection does not participate in admission, deadlines, or requests.
#[derive(Clone, Copy)]
struct DisplayTerms<'a> {
    initial: u64,
    discount: u8,
    apps: &'a [(AppId, String)],
    complete: bool,
}

impl<'a> From<&'a PackagePrice> for DisplayTerms<'a> {
    fn from(price: &'a PackagePrice) -> Self {
        Self { initial: price.initial(), discount: price.discount_percent(),
            apps: price.included_apps(), complete: price.membership_complete() }
    }
}

#[derive(Clone, Copy)]
enum DisplayReceipt<'a> {
    Ready(DisplayTerms<'a>),
    Status(EditionCopy),
}

fn display_receipt(observation: &PackageObservation) -> Option<DisplayReceipt<'_>> {
    match observation {
        PackageObservation::Ready(price) => Some(DisplayReceipt::Ready(price.into())),
        _ => observation_copy(observation).map(DisplayReceipt::Status),
    }
}

const MEMBERS_PER_PAGE: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MemberCursor { row: Id, offer: Id, page: usize }

#[derive(Clone, Copy)]
struct MemberPresentation {
    cursor: MemberCursor,
    viewport: egui::ViewportId,
    frame: u64,
}

impl MemberPresentation {
    fn accepted(self, cursor: MemberCursor, viewport: egui::ViewportId, frame: u64) -> bool {
        self.cursor == cursor && self.viewport == viewport
            && self.frame.checked_add(1) == Some(frame)
    }
}

fn member_presentation_key() -> Id { focus_memo_key().with("presented-members") }

// Same ROOT content coordinates and Scroller as StoreApp's page follow.
// Only the member body is revealed; the whole card remains the hit target.
fn reveal_member_body(bp: &mut BigPicture, ui: &Ui, target: Rect, aperture: Rect) {
    let key = format!("{}/page", bp.page_state_key());
    let scroll = bp.scroll.entry(key).or_default();
    let top = target.top() - aperture.top() + scroll.pos;
    scroll.reveal(top, top + target.height(), aperture.height(), 8.0);
    ui.ctx().request_repaint();
}

/// What a fresh confirm on this painted row can attempt, not a receipt or a grant.
/// The row ID already binds package, product, account, locale and visit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PresentedAction {
    Read,
    Members { offer: Id, next: Option<MemberCursor> },
    NoTermsAction,
    Unavailable,
}

impl PresentedAction {
    fn quoted(self) -> bool {
        self != Self::Unavailable
    }
}

// This opaque paint witness is not the focus ID or an offer cache. A
// same-sized quote replacement invalidates the old edge, but not its row.
fn quote_witness(
    row: Id, group: (Option<&str>, Option<&str>), name: &str,
    price: RowPriceState, free: bool, receipt: Option<DisplayReceipt<'_>>,
) -> Id {
    // A Loading/Busy/Retry receipt can change the visible read instruction
    // even when it still maps to PresentedAction::Read. Fence that old edge
    // without storing provider contents or changing existing read admission.
    let (terms, status) = match receipt {
        Some(DisplayReceipt::Ready(terms)) => (Some((terms.initial, terms.discount)), None),
        Some(DisplayReceipt::Status(copy)) => (None, Some(copy)),
        None => (None, None),
    };
    // A package can move into another provider group without relocating its
    // card. Keep focus identity, but retire the edge from the old grouping.
    row.with((group, name, price, free && price == RowPriceState::Quoted(0), terms, status))
}

fn member_offer(row: Id, terms: DisplayTerms<'_>) -> Id {
    row.with((terms.apps, terms.complete))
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

fn build_membership(
    cursor: MemberCursor,
    row_id: Id,
    apps: &[(AppId, String)],
    complete: bool,
    state: &client::State,
    lang: i18n::Lang,
) -> Option<card::MembershipContent> {
    if cursor.row != row_id || apps.is_empty() {
        return None;
    }
    let pages = apps.len().div_ceil(MEMBERS_PER_PAGE);
    if cursor.page >= pages {
        return None;
    }
    let header = if complete { EditionCopy::Members } else { EditionCopy::Partial };
    let title = format!("{} · {}/{}", header.text(lang), cursor.page + 1, pages);
    let lines = member_page(apps, cursor.page)
        .iter()
        .map(|(app, name)| member_line(name, store_library_provenance(state, *app, false), lang))
        .collect();
    Some(card::MembershipContent { title, lines })
}

// While flipping pages of an active Ready member list on a long-titled row,
// keep the full name steadily expanded across all pages instead of toggling
// it off and on with every A press.
fn disclosure_toggle_for_activation(
    id: Id,
    shown: Option<Id>,
    member_choice: Option<MemberCursor>,
    has_member_pages: bool,
) -> Option<Id> {
    let wants_disclosure = if has_member_pages {
        member_choice.is_some_and(|cursor| cursor.row == id)
    } else {
        shown != Some(id)
    };
    (wants_disclosure != (shown == Some(id))).then_some(id)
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
    // Only displayed input meaning and opaque offer IDs, never quote contents.
    actions: Vec<PresentedAction>,
    quotes: Vec<Id>,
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

fn projection_changed(old: &FocusMemo, ids: &[Id], actions: &[PresentedAction], quotes: &[Id],
    rects: &[Rect], clip: Rect) -> bool
{
    old.ids != ids || old.rects != rects || (!rects.is_empty() && old.clip != clip)
        || rects.iter().enumerate().any(|(i, r)| r.intersect(clip).is_positive()
            && (old.actions.get(i) != actions.get(i) || old.quotes.get(i) != quotes.get(i)))
}

fn visible_action_at(actions: &[PresentedAction], rects: &[Rect], clip: Rect, index: usize)
    -> Option<PresentedAction>
{
    rects.get(index).filter(|r| r.intersect(clip).is_positive())?;
    actions.get(index).copied()
}

fn focused_action_changed(old: &FocusMemo, ids: &[Id], actions: &[PresentedAction], quotes: &[Id],
    rects: &[Rect], clip: Rect, focus: Option<Id>) -> bool
{
    let Some(focus) = focus else { return false; };
    let Some(prior) = old.ids.iter().position(|id| *id == focus) else { return false; };
    let Some(current) = ids.iter().position(|id| *id == focus) else { return false; };
    let before = visible_action_at(&old.actions, &old.rects, old.clip, prior);
    let after = visible_action_at(actions, rects, clip, current);
    after.is_some() && (before != after || old.quotes.get(prior) != quotes.get(current))
}

// A refresh can move the focused edition out of the aperture without changing
// its order (for example, new terms wrap on an earlier card). Follow its
// logical ID, but do not treat a uniform scroll as a geometry change.
fn changed_focus_left_clip(
    old: &FocusMemo,
    ids: &[Id],
    rects: &[Rect],
    clip: Rect,
    focus: Option<Id>,
) -> Option<Id> {
    let focus = focus?;
    let prior = old.ids.iter().position(|id| *id == focus)?;
    let next = ids.iter().position(|id| *id == focus)?;
    let previous = old.rects.get(prior)?;
    let current = rects.get(next)?;
    if !previous.intersect(old.clip).is_positive() || current.intersect(clip).is_positive() {
        return None;
    }
    if old.ids == ids {
        let previous_top = previous.top() - old.rects.first()?.top();
        let current_top = current.top() - rects.first()?.top();
        let previous_bottom = previous.bottom() - old.rects.first()?.top();
        let current_bottom = current.bottom() - rects.first()?.top();
        // Ignore subpixel noise after translating out the common scroll offset.
        if (previous_top - current_top).abs() <= 0.5
            && (previous_bottom - current_bottom).abs() <= 0.5
        {
            return None;
        }
    }
    Some(focus)
}

fn remember_layout(bp: &mut BigPicture, ui: &Ui, previous: Option<&FocusMemo>,
    ids: Vec<Id>, actions: Vec<PresentedAction>, quotes: Vec<Id>, rects: Vec<Rect>, clip: Rect, app: AppId,
    height: f32, fallback: Id)
{
    if previous.is_some_and(|old|
        focused_action_changed(old, &ids, &actions, &quotes, &rects, clip, bp.focus.current))
    {
        // Discard the old A/Enter before any hit is registered. A neighboring
        // row with the same quote and action keeps its edge.
        // The row remains focused; this is not a return or a scroll command.
        let _ = bp.focus.take_press();
    }
    reconcile_focus(bp, ui, previous, &ids, app, fallback);
    if !bp.focus.moved && !bp.focus.by_pointer && bp.focus.last_dir.is_none()
        && ui.input(|i| i.smooth_scroll_delta == egui::Vec2::ZERO)
        && let Some(old) = previous.filter(|old| old.app == app && old.visit == bp.page_focus_epoch)
        && let Some(row) = changed_focus_left_clip(old, &ids, &rects, clip, bp.focus.current)
    {
        reveal_browse_focus(bp, ui, row);
    }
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
        || previous.is_some_and(|old| projection_changed(old, &ids, &actions, &quotes, &rects, clip));
    let (blocked, retired_contact) = ui.input(|i| pointer_fence(
        previous.is_some_and(|o| o.retired_contact), changed, i.pointer.primary_down(),
        i.pointer.primary_pressed(), i.pointer.primary_released()));
    if blocked {
        bp.focus.retire_drawer_pointer_for_repaint();
    }
    ui.ctx().data_mut(|d| d.insert_temp(focus_memo_key(), FocusMemo {
        app, visit: bp.page_focus_epoch, ids, actions, quotes, rects, clip, height, retired_contact, interrupted: false,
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


// An already retired contact cannot voluntarily abandon the exact edition
// that was parked during a temporary reload. New downs, directions, scrolls
// and controller confirmations remain deliberate, including on fallback rows.
fn edition_return_input(bp: &BigPicture, ui: &Ui, app: AppId, interrupting: bool) -> bool {
    if bp.focus.last_dir.is_some()
        || bp.focus.current.is_some_and(|id| bp.focus.controller_press_on(id))
    {
        return true;
    }
    let previous = ui.ctx().data(|d| d.get_temp::<FocusMemo>(focus_memo_key()));
    let retires_old_contact = previous.is_some_and(|memo| memo.app == app
        && memo.visit == bp.page_focus_epoch
        && (memo.retired_contact || (interrupting && !memo.interrupted)));
    ui.input(|i| i.smooth_scroll_delta != egui::Vec2::ZERO
        || i.pointer.primary_pressed()
        || (!retires_old_contact && (i.pointer.primary_down() || i.pointer.primary_released())))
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
            bp.focus.current,edition_return_input(bp,ui,scope.app,false),choices),
        _=>(None,None),
    };
    save_edition_return(ui, next);
    if let Some(focus)=focus{reveal_browse_focus(bp,ui,focus);}
    next
}

type EditionRow<'a> = (Id, u32, card::Layout, &'a str, PresentedAction, Id);

#[cfg(test)]
fn layout_rows<'a>(p: &egui::Painter, comparison: &Comparison<'a>, selected: Option<Id>,
    unavailable_notice: Option<Id>, left: f32, width: f32, s: f32, text_factor: f32, y: &mut f32,
    members: Option<(MemberCursor, &client::State)>) -> (Vec<EditionRow<'a>>, Option<Id>)
{
    layout_rows_with_evidence(p, comparison, selected, unavailable_notice, left, width, s, text_factor, y,
        members, |package| comparison.evidence.get(&package).and_then(display_receipt))
}

fn layout_rows_with_evidence<'a, 'r>(p: &egui::Painter, comparison: &Comparison<'a>, selected: Option<Id>,
    unavailable_notice: Option<Id>, left: f32, width: f32, s: f32, text_factor: f32, y: &mut f32,
    members: Option<(MemberCursor, &client::State)>,
    evidence: impl Fn(u32) -> Option<DisplayReceipt<'r>>) -> (Vec<EditionRow<'a>>, Option<Id>)
{
    let mut rows = Vec::new();
    let mut shown = None;
    let text_scale = s * text_factor;
    let context = format!("{} · {}", comparison.scope.market, comparison.scope.currency);
    *y += skin::paint_edition_caption(p, pos2(left, *y), width, text_scale, &context, false) + 5.0 * s;
    *y += skin::paint_edition_caption(p, pos2(left, *y), width, text_scale, quote_note(), false) + 5.0 * s;
    if comparison.has_inspectable_row() {
        *y += skin::paint_edition_caption(p, pos2(left, *y), width, text_scale, inspect_note(), false) + 10.0 * s;
    } else {
        *y += 5.0 * s;
    }
    for group in comparison.groups {
        // A missing group title is not an inferred default edition.
        let group_title = group.title.as_deref().filter(|x| !x.trim().is_empty());
        if let Some(title) = group_title {
            *y += skin::paint_edition_caption(p, pos2(left, *y), width, text_scale, title, true) + 5.0 * s;
        }
        for package in &group.packages {
            let name = package.name.as_deref().filter(|x| !x.trim().is_empty())
                .unwrap_or_else(|| t!("Unknown"));
            let state_kind = row_price_state(
                package,
                &comparison.scope.currency,
                comparison.price_absence(package.package_id),
            );
            let quote = match state_kind {
                RowPriceState::Quoted(value) => {
                    Some((value, format_minor_units(value, &comparison.scope.currency)))
                }
                RowPriceState::Missing | RowPriceState::CurrencyMismatch => None,
            };
            let known = quote.is_some();
            let base = format!(
                "{}: {}",
                t!("Price"),
                quote.as_ref().map_or_else(|| t!("Unknown"), |(_, formatted)| formatted.as_str())
            );
            let lang = i18n::language();
            let id = comparison.scope.row_id(package.package_id);
            let observation = known.then(|| evidence(package.package_id)).flatten();
            let mut amount = base.clone();
            if let Some((minor_units, _)) = quote {
                if let Some(DisplayReceipt::Ready(terms)) = observation {
                    amount = comparison_amount(&base, &comparison.scope.currency, terms.initial, terms.discount);
                    if comparison.is_free && minor_units == 0 {
                        amount.push_str(&format!("\n{}", EditionCopy::FreeReadOnly.text(lang)));
                    }
                    let copy = if terms.apps.is_empty() {
                        EditionCopy::MembersUnknown
                    } else {
                        EditionCopy::Next
                    };
                    amount.push_str(&format!("\n{}", copy.text(lang)));
                } else {
                    if comparison.is_free && minor_units == 0 {
                        amount.push_str(&format!("\n{}", EditionCopy::FreeReadOnly.text(lang)));
                    }
                    if let Some(DisplayReceipt::Status(copy)) = observation {
                        amount.push_str(&format!("\n{}", copy.text(lang)));
                    }
                }
            } else {
                let hint = match state_kind {
                    RowPriceState::CurrencyMismatch => EditionCopy::CurrencyUnavailable,
                    RowPriceState::Missing | RowPriceState::Quoted(_) => EditionCopy::PriceMissing,
                };
                amount.push_str(&format!("\n{}", hint.text(lang)));
                if unavailable_notice == Some(id) {
                    amount.push_str(&format!("\n{}", EditionCopy::InspectUnavailable.text(lang)));
                }
            }
            let membership = match (members, observation) {
                (Some((cursor, state)), Some(DisplayReceipt::Ready(terms)))
                    if cursor.row == id && cursor.offer == member_offer(id, terms) =>
                {
                    build_membership(cursor, id, terms.apps, terms.complete, state, lang)
                }
                _ => None,
            };
            if let Some(row) = card::layout(p, pos2(left, *y), width, s, text_factor,
                name, &amount, selected == Some(id), membership.as_ref()) {
                *y = row.rect.bottom() + 5.0 * s;
                if row.is_disclosed() { shown = Some(id); }
                let action = match observation {
                    Some(DisplayReceipt::Ready(terms)) if !terms.apps.is_empty() => {
                        let offer = member_offer(id, terms);
                        let shown_cursor = members.map(|(cursor, _)| cursor).filter(|_| membership.is_some());
                        PresentedAction::Members {
                            offer,
                            next: advance_members(shown_cursor, id, offer, terms.apps.len()),
                        }
                    }
                    Some(DisplayReceipt::Ready(_) | DisplayReceipt::Status(EditionCopy::TermsUnknown)) =>
                        PresentedAction::NoTermsAction,
                    _ if known => PresentedAction::Read,
                    _ => PresentedAction::Unavailable,
                };
                let witness = quote_witness(
                    id, (group.key.as_deref(), group_title), name, state_kind,
                    comparison.is_free, observation,
                );
                // A same-size ownership refresh on the visible page must not
                // spend an old edge to page past text the user has not read.
                // Do not include other pages: their changes cannot retarget this row.
                let witness = membership.as_ref().map_or(witness, |page|
                    witness.with((&page.title, &page.lines)));
                rows.push((id, package.package_id, row, name, action, witness));
            }
        }
        *y += 10.0 * s;
    }
    (rows, shown)
}

fn unavailable_reason(
    state: &client::State,
    details: &Details,
    comparison: Option<&Comparison<'_>>,
) -> EditionCopy {
    let wallet = state.wallet.map(|w| w.1);
    if let (Some(code), Some(price)) = (wallet, details.price.as_ref()) {
        let currency = price.currency.trim();
        if currency.len() == 3 && currency.bytes().all(|byte| byte.is_ascii_alphabetic()) {
            let wallet_iso = model::currency(code).0;
            if wallet_iso.is_empty() {
                // A wallet can select a market without having an ISO mapping.
                // Keep quotes blocked, but don't report a conflict without evidence.
                if price.final_.is_some() {
                    return EditionCopy::TermsUnknown;
                }
            } else if !wallet_iso.eq_ignore_ascii_case(currency) {
                return EditionCopy::CurrencyUnavailable;
            }
        }
    }
    if let Some(comparison) = comparison {
        let mut saw_row = false;
        let mut all_mismatch = true;
        for pkg in comparison.groups.iter().flat_map(|g| &g.packages) {
            saw_row = true;
            if row_price_state(pkg, &comparison.scope.currency, comparison.price_absence(pkg.package_id))
                != RowPriceState::CurrencyMismatch
            {
                all_mismatch = false;
                break;
            }
        }
        if saw_row && all_mismatch {
            return EditionCopy::CurrencyUnavailable;
        }
    }
    EditionCopy::PriceMissing
}

enum SectionPlan<'a> {
    Hidden,
    Suspend { can_resume: bool },
    FreeWithoutComparison { scope: Option<Scope> },
    Rows { comparison: Comparison<'a>, scope: Scope },
    Fallback { scope: Option<Scope>, reason: EditionCopy },
}

fn plan_section<'a>(
    permitted: bool,
    state: &client::State,
    details: &'a Details,
    app: AppId,
    demo: bool,
    login: u64,
    visit: u64,
    language: &'static str,
    app_payable: bool,
) -> SectionPlan<'a> {
    if !permitted {
        return SectionPlan::Hidden;
    }
    if details.app_id != app || !state.online() || browse_market(state, app, demo, login).is_none() {
        return SectionPlan::Suspend {
            can_resume: details.app_id == app && !demo,
        };
    }
    let scope = Scope::current(state, details, app, demo, login, visit, language);
    let comparison = Comparison::current(state, details, app, demo, login, visit, language);
    let reason = unavailable_reason(state, details, comparison.as_ref());
    let comparison = match comparison {
        Some(c) if app_payable || c.has_independent_offer() => Some(c),
        _ => None,
    };
    if let Some(comparison) = comparison {
        let scope = comparison.scope.clone();
        SectionPlan::Rows { comparison, scope }
    } else if details.is_free {
        SectionPlan::FreeWithoutComparison { scope }
    } else {
        SectionPlan::Fallback { scope, reason }
    }
}

fn paint_fallback(
    p: &egui::Painter,
    left: f32,
    width: f32,
    s: f32,
    text_scale: f32,
    reason: EditionCopy,
    lang: i18n::Lang,
    y: &mut f32,
) {
    let unavailable = format!("{}: {}", t!("Price"), t!("Unknown"));
    *y += skin::paint_edition_caption(p, pos2(left, *y), width, text_scale, &unavailable, false) + 5.0 * s;
    *y += skin::paint_edition_caption(p, pos2(left, *y), width, text_scale, reason.text(lang), false) + 8.0 * s;
    *y += skin::paint_edition_caption(p, pos2(left, *y), width, text_scale, quote_note(), false) + 12.0 * s;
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
        d.remove::<MemberPresentation>(member_presentation_key());
        d.remove::<Id>(key.with("unavailable-notice"));
        d.remove::<Id>(key.with("reveal-expanded"));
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
        anchor.park(domain, bp.page_focus_epoch, bp.focus.current, edition_return_input(bp, ui, app, true)));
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
    let plan = plan_section(
        permitted,
        &f.app.state,
        details,
        app,
        f.app.demo,
        f.app.qam_identity_epochs().0,
        bp.page_focus_epoch,
        i18n::language().steam_name(),
        app_payable,
    );
    if let SectionPlan::Suspend { can_resume } = plan {
        suspend(bp, ui, f, app, can_resume);
        return;
    }

    let text_factor = bp.settings.ensure_accessibility_loaded().ui_text_scale_factor();
    let clip = ui.clip_rect().intersect(f.view);
    let (mut comparison, scope, fallback_reason) = match plan {
        SectionPlan::Hidden => {
            hide_comparison(bp, ui, None, clip, app, fallback);
            return;
        }
        SectionPlan::FreeWithoutComparison { scope } => {
            hide_comparison(bp, ui, scope.as_ref(), clip, app, fallback);
            return;
        }
        SectionPlan::Rows { comparison, scope } => (Some(comparison), Some(scope), EditionCopy::PriceMissing),
        SectionPlan::Fallback { scope, reason } => (None, scope, reason),
        SectionPlan::Suspend { .. } => return,
    };

    if let Some(comparison) = comparison.as_mut() {
        let scope = &comparison.scope;
        comparison.evidence = with_store(f.app, f.actions, |store, cx|
            store.package_price_observations(cx, details, scope.login, scope.visit, None))
            .unwrap_or_default();
    }
    let start = *y;
    heading(ui, f, y, &format!("{} · {}", t!("VERSIONS"), t!("Read-only")));
    let paint = ComparisonPaint {
        start, left: f.view.left() + f.pad, width: (f.view.width() - 2.0 * f.pad).max(1.0),
        s: card::view_scale(f.s), text_factor, clip,
    };
    let inspect = show_comparison(bp, ui, y, &f.app.state, app, fallback,
        comparison.as_ref(), scope.as_ref(), fallback_reason, paint, |package|
            comparison.as_ref()?.evidence.get(&package).and_then(display_receipt));
    if let (Some(package), Some(comparison)) = (inspect, comparison.as_ref()) {
        let scope = &comparison.scope;
        with_store(f.app, f.actions, |store, cx|
            store.package_price_observations(cx, details, scope.login, scope.visit, Some(package)));
    }
}

fn hide_comparison(bp: &mut BigPicture, ui: &Ui, scope: Option<&Scope>, clip: Rect,
    app: AppId, fallback: Id)
{
    if !owns_input(bp, ui, app) { return; }
    let key = focus_memo_key();
    let previous = ui.ctx().data(|d| d.get_temp::<FocusMemo>(key));
    recover_edition(bp, ui, scope, &[]);
    remember_layout(bp, ui, previous.as_ref(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), clip, app, 0.0, fallback);
    ui.ctx().data_mut(|d| {
        d.remove::<Id>(key.with("disclosed-name"));
        d.remove::<MemberCursor>(key.with("included-members"));
        d.remove::<MemberPresentation>(member_presentation_key());
        d.remove::<Id>(key.with("unavailable-notice"));
        d.remove::<Id>(key.with("reveal-expanded"));
    });
}

struct ComparisonPaint {
    start: f32,
    left: f32,
    width: f32,
    s: f32,
    text_factor: f32,
    clip: Rect,
}

/// The actual StoreApp row paint and confirm consumer. The only output is a
/// request to inspect an independently quoted package; the Store still checks it.
fn show_comparison<'r>(bp: &mut BigPicture, ui: &Ui, y: &mut f32, state: &client::State,
    app: AppId, fallback: Id, comparison: Option<&Comparison<'_>>, scope: Option<&Scope>,
    fallback_reason: EditionCopy, paint: ComparisonPaint,
    evidence: impl Fn(u32) -> Option<DisplayReceipt<'r>>,
) -> Option<u32> {
    let ComparisonPaint { start, left, width, s, text_factor, clip } = paint;
    let input_owner = owns_input(bp, ui, app);
    let key = focus_memo_key();
    let previous = ui.ctx().data(|d| d.get_temp::<FocusMemo>(key));
    let disclosure_key = key.with("disclosed-name");
    let member_key = key.with("included-members");
    let unavailable_key = key.with("unavailable-notice");
    let reveal_key = key.with("reveal-expanded");
    let stored = ui.ctx().data(|d| d.get_temp::<Id>(disclosure_key));
    let previous_members = ui.ctx().data(|d| d.get_temp::<MemberCursor>(member_key));
    let presentation_key = member_presentation_key();
    let previous_presentation = ui.ctx().data(|d| d.get_temp::<MemberPresentation>(presentation_key));
    let frame = ui.ctx().cumulative_frame_nr();
    let viewport = ui.ctx().viewport_id();
    let mut presented_members = None;
    let previous_unavailable = ui.ctx().data(|d| d.get_temp::<Id>(unavailable_key));
    let previous_reveal = ui.ctx().data(|d| d.get_temp::<Id>(reveal_key));
    let mut member_choice = previous_members.filter(|x| Some(x.row) == bp.focus.current);
    let selected = stored.filter(|id| Some(*id) == bp.focus.current);
    let mut unavailable_notice = previous_unavailable.filter(|id| Some(*id) == bp.focus.current);
    let p = ui.painter().with_clip_rect(clip);
    let (rows, shown) = if let Some(comparison) = comparison {
        layout_rows_with_evidence(&p, comparison, selected, unavailable_notice, left, width, s, text_factor, y,
            member_choice.map(|cursor| (cursor, state)), evidence)
    } else {
        paint_fallback(&p, left, width, s, s * text_factor, fallback_reason, i18n::language(), y);
        (Vec::new(), None)
    };
    member_choice = member_choice.filter(|cursor| rows.iter().any(|(id, _, _, _, action, _)|
        *id == cursor.row && matches!(action, PresentedAction::Members { offer, .. } if *offer == cursor.offer)));
    *y += 12.0 * s;
    // Use the identity of the measured rows, not their index or a second
    // catalogue traversal. Focus, return and the painted projection agree.
    let choices: Vec<_> = rows.iter().map(|(id, package, _, _, _, _)| (*package, *id)).collect();
    let mut anchor = None;
    if input_owner {
        anchor = recover_edition(bp, ui, scope, &choices);
        let ids = rows.iter().map(|(id, _, _, _, _, _)| *id).collect();
        let rects = rows.iter().map(|(_, _, row, _, _, _)| row.rect).collect();
        let actions = rows.iter().map(|(_, _, _, _, action, _)| *action).collect();
        let quotes = rows.iter().map(|(_, _, _, _, _, quote)| *quote).collect();
        remember_layout(bp, ui, previous.as_ref(), ids, actions, quotes, rects, clip, app, *y - start, fallback);
    }
    let mut toggled = None;
    let mut inspect = None;
    let mut keep_unavailable = false;
    for (id, package, row, name, action, _) in rows {
        let known = action.quoted();
        let hit = bp.focus.item(ui, id, row.rect, clip, Place::Page);
        if hit.focused {
            bp.focus.hide_ring();
        }
        let active_cursor = member_choice.filter(|cursor| cursor.row == id && hit.focused);
        let member_aperture = active_cursor.and_then(|_| row.member_aperture(p.clip_rect()));
        let readable = member_aperture.as_ref().is_some_and(|a| a.readable);
        let admitted = active_cursor.is_none_or(|cursor| readable &&
            previous_presentation.is_some_and(|w| w.accepted(cursor, viewport, frame)));

        if input_owner && hit.focused && (previous_reveal == Some(id) || hit.activated && !admitted) {
            if let Some(body) = member_aperture.as_ref() {
                if !body.readable && let Some(target) = body.reveal {
                    reveal_member_body(bp, ui, target, p.clip_rect());
                    // An off-screen A may also request ordinary row reveal.
                    // It must not override the more precise member reveal.
                    if hit.activated && !row.rect.intersect(clip).is_positive() {
                        bp.focus.moved = false;
                    }
                }
            } else if active_cursor.is_none() && previous_reveal == Some(id) && !clip.contains_rect(row.rect) {
                bp.focus.moved = true;
                ui.ctx().request_repaint();
            }
        }
        // The first partially visible card can still open. Only page advance
        // (including closing its last page) waits for a readable member paint.
        if input_owner && hit.activated && admitted && row.rect.intersect(clip).is_positive() {
            // Dispatch the meaning used for this card, never a second lookup
            // in the cache. Only the existing Store gate can start a read.
            match action {
                PresentedAction::Read => { inspect.get_or_insert(package); }
                PresentedAction::Members { next, .. } => { member_choice = next; }
                PresentedAction::NoTermsAction => {}
                PresentedAction::Unavailable => { unavailable_notice = Some(id); }
            }
            if row.name_elided() {
                toggled = disclosure_toggle_for_activation(id, shown, member_choice,
                    matches!(action, PresentedAction::Members { .. }));
            }
        }
        if unavailable_notice == Some(id) && !known && hit.focused {
            keep_unavailable = true;
        }
        if row.name_elided() && let Some(response) = hit.response {
            response.on_hover_text(name);
        }
        // No package selection or checkout. The same measured rectangle
        // supplies the sole focus target and the painted comparison.
        card::paint(&p, &row, hit.focused, known, s);
        if input_owner && readable && let Some(cursor) = active_cursor {
            presented_members = Some(MemberPresentation { cursor, viewport, frame });
        }
    }
    if input_owner && !anchor.is_some_and(|a| a.waiting)
        && let Some(scope) = scope
        && let Some((package, row)) = choices.iter().find(|(_, row)| Some(*row) == bp.focus.current) {
        save_edition_return(ui, Some(EditionReturn::focused(scope, *package, *row)));
    }
    member_choice = member_choice.filter(|x| Some(x.row) == bp.focus.current);
    if input_owner {
        let presented = presented_members.filter(|w| Some(w.cursor) == member_choice);
        ui.ctx().data_mut(|d| match presented {
            Some(witness) => { d.insert_temp(presentation_key, witness); }
            None => d.remove::<MemberPresentation>(presentation_key),
        });
    }
    if input_owner && member_choice != previous_members {
        ui.ctx().data_mut(|d| match member_choice {
            Some(cursor) => { d.insert_temp(member_key, cursor); }
            None => d.remove::<MemberCursor>(member_key),
        });
        ui.ctx().request_repaint();
    }
    if !keep_unavailable {
        unavailable_notice = None;
    }
    if input_owner && unavailable_notice != previous_unavailable {
        ui.ctx().data_mut(|d| match unavailable_notice {
            Some(id) => { d.insert_temp(unavailable_key, id); }
            None => d.remove::<Id>(unavailable_key),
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
    let reveal_target = member_choice
        .filter(|_| member_choice != previous_members)
        .map(|cursor| cursor.row)
        .or_else(|| next.filter(|_| next != stored))
        .or_else(|| unavailable_notice.filter(|_| unavailable_notice != previous_unavailable));
    if input_owner && (reveal_target.is_some() || previous_reveal.is_some()) {
        ui.ctx().data_mut(|d| match reveal_target {
            Some(id) => { d.insert_temp(reveal_key, id); }
            None => d.remove::<Id>(reveal_key),
        });
    }
    inspect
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
    fn m51o_interrupted_edition_keeps_exact_return_through_retired_contact() {
        use egui::{Event, Modifiers, PointerButton, TouchPhase, TouchDeviceId, TouchId};
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0., 0.), egui::vec2(330., 900.));
        let mut textures = crate::test_textures::FrameTextures::default();
        let st = state();
        let d = details(42, "USD");
        use crate::bigpicture::Page;
        use crate::builtin::store::NativeShelf;
        let mut bp = BigPicture { active: true, ..Default::default() };
        let shelf = Page::StoreShelf(NativeShelf::Specials,7);
        let opener = Id::unique("m51o exact shelf opener");
        bp.open(shelf.clone(),0.0);
        bp.focus.current = Some(opener);
        bp.open(Page::StoreApp(42),0.1);
        let visit = bp.page_focus_epoch;
        let scope = Scope::current(&st, &d, 42, false, 9, visit, "english").unwrap();
        let sku = scope.row_id(7);
        let neighbor = scope.row_id(8);
        let fallback = Id::new("M51O fallback");
        let title = "Same long provider offer title with many repeated additional expansion words ".repeat(4);
        let before = [EditionGroup { key: None, title: None, packages: vec![
            package(7, Some(&title), Some((1499, "USD"))),
            package(8, Some(&title), Some((1499, "USD"))),
        ] }];
        let after = [EditionGroup { key: None, title: None, packages: vec![
            package(8, Some(&title), None),
            package(7, Some(&title), Some((1499, "USD"))),
        ] }];
        bp.focus.current = Some(sku);
        let mut tap = pos2(25., 25.);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |u| {
            bp.focus.begin(u, None, false);
            let cmp = Comparison::from_scoped_reader(scope.clone(), |_,_,_| Some(&before[..])).unwrap();
            let mut y = 8.;
            let (rows, _) = layout_rows(u.painter(), &cmp, Some(sku), None,
                12., 306., 1., 1.5, &mut y, None);
            let ids = rows.iter().map(|r| r.0).collect::<Vec<_>>();
            assert_eq!(ids, [sku, neighbor]);
            tap = rows[0].2.rect.center();
            let clip = screen;
            remember_layout(&mut bp,u,None,ids,rows.iter().map(|r|r.4).collect(),
                rows.iter().map(|r|r.5).collect(),rows.iter().map(|r|r.2.rect).collect(),clip,42,y,fallback);
            save_edition_return(u,Some(EditionReturn::focused(&scope,7,sku)));
            for (id,_,row,_,a,_) in rows {
                assert!(!bp.focus.item(u,id,row.rect,screen,Place::Page).activated);
                card::paint(u.painter(),&row,id==sku,a.quoted(),1.);
            }
        });
        textures.finish(&mut out);
        let edge = |down| Event::PointerButton { pos:tap, button:PointerButton::Primary, pressed:down,modifiers:Modifiers::NONE };
        let touch = |phase| Event::Touch{ device_id:TouchDeviceId(51), id:TouchId(7),phase,pos:tap,force:None };
        for (step, events) in [
            (0, vec![touch(TouchPhase::Start), Event::PointerMoved(tap), edge(true)]),
            (1, vec![]),
            (2, vec![touch(TouchPhase::End),edge(false)]),
            (3, vec![]),
        ] {
            let mut out = ctx.run_ui(egui::RawInput{screen_rect:Some(screen),focused:true,events,..Default::default()},|u|{
                bp.focus.begin(u,None,false);
                if step==0 {
                    let old=u.ctx().data(|m|m.get_temp::<FocusMemo>(focus_memo_key())).unwrap();
                    for (id,rect) in old.ids.into_iter().zip(old.rects) {
                        assert!(!bp.focus.item(u,id,rect,screen,Place::Page).activated);
                    }
                    return;
                }
                let a=u.ctx().data(|m|m.get_temp::<EditionReturn>(edition_return_key())).unwrap();
                if step<=2 {
                    let parked=a.park(scope.reload_domain(),visit,bp.focus.current,
                        edition_return_input(&bp,u,42,true));
                    assert!(parked.is_some(),"a retired contact cannot abandon the original edition");
                    save_edition_return(u,parked);
                    interrupt_layout(&mut bp,u,42);
                    bp.focus.current=Some(fallback);
                    return;
                }
                let cmp=Comparison::from_scoped_reader(scope.clone(),|_,_,_|Some(&after[..])).unwrap();
                let mut y=8.;
                let (rows,_)=layout_rows(u.painter(),&cmp,None,None,12.,306.,1.25,1.5,&mut y,None);
                assert_eq!(rows.iter().map(|r|(r.0,r.4)).collect::<Vec<_>>(),
                    [(neighbor,PresentedAction::Unavailable),(sku,PresentedAction::Read)]);
                let choices=rows.iter().map(|r|(r.1,r.0)).collect::<Vec<_>>();
                assert_eq!(recover_edition(&mut bp,u,Some(&scope),&choices).unwrap().package,7);
                assert_eq!(bp.focus.current,Some(sku));
                let old=u.ctx().data(|m|m.get_temp::<FocusMemo>(focus_memo_key()));
                remember_layout(&mut bp,u,old.as_ref(),rows.iter().map(|r|r.0).collect(),
                    rows.iter().map(|r|r.4).collect(),rows.iter().map(|r|r.5).collect(),
                    rows.iter().map(|r|r.2.rect).collect(),screen,42,y,fallback);
                for (id,_,row,_,a,_) in rows {
                    assert!(!bp.focus.item(u,id,row.rect,screen,Place::Page).activated);
                    card::paint(u.painter(),&row,id==sku,a.quoted(),1.25);
                }
            });
            textures.finish(&mut out);
        }
        bp.back(20.);
        assert_eq!(bp.page(),shelf);
        assert_eq!(bp.focus.current,Some(opener));
        assert!(bp.store_handoff.is_none());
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
                "Very long edition title", &amount, false, None).unwrap();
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
                let (rows, _) = layout_rows(ui.painter(), &comparison, None, None, 0.0, 480.0, 1.0, 1.5, &mut y, None);
                assert_eq!(rows.len(),4);
                for (_,_,row,_,action, _) in rows { card::paint(ui.painter(), &row, false, action.quoted(), 1.0); }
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
    fn w53_edition_refresh_changes_action_without_spending_old_confirm() {
        use crate::bigpicture::Page;
        fn painted(shape: &egui::Shape, label: &str) -> bool {
            match shape {
                egui::Shape::Text(text) => text.galley.job.text == label && !text.galley.elided,
                egui::Shape::Vec(shapes) => shapes.iter().any(|shape| painted(shape, label)),
                _ => false,
            }
        }

        for (lang, names, members) in [
            (i18n::Lang::English, ["Field edition", "Adjacent edition"],
                ["Game", "Art pack", "Music pack", "Two new quests"]),
            (i18n::Lang::SimplifiedChinese, ["原野版本", "相邻版本"],
                ["本体游戏", "美术包", "音乐包", "两项新任务"]),
        ] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0, 1.42, 1.50] {
                    for width in [1000.0, 420.0] {
                        let ctx = egui::Context::default();
                        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                        ui::install_fonts(&ctx);
                        let mut textures = crate::test_textures::FrameTextures::default();
                        let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(width, 1260.0));
                        let mut bp = BigPicture { active: true, ..Default::default() };
                        bp.open(Page::StoreApp(42), 0.0);
                        let state = state();
                        let details = details(42, "USD");
                        let scope = Scope::current(&state, &details, 42, false, 9,
                            bp.page_focus_epoch, lang.steam_name()).unwrap();
                        let editions = [EditionGroup { key: None, title: None, packages: vec![
                            package(7, Some(names[0]), Some((2399, "USD"))),
                            package(8, Some(names[1]), Some((2399, "USD"))),
                        ] }];
                        let comparison = Comparison::from_scoped_reader(scope.clone(), |app, market, currency|
                            (app == 42 && market == "US" && currency == "USD").then_some(editions.as_slice())
                        ).unwrap();
                        let ids = [scope.row_id(7), scope.row_id(8)];
                        let fallback = Id::unique("edition replay main action, never invoked");
                        let member_key = focus_memo_key().with("included-members");
                        let member_page1 = format!("{} · 1/2", EditionCopy::Members.text(lang));
                        let member_page2 = format!("{} · 2/2", EditionCopy::Members.text(lang));
                        let apps = members.into_iter().enumerate()
                            .map(|(i, name)| (42 + i as AppId, name.to_owned())).collect::<Vec<_>>();
                        let terms = DisplayTerms { initial: 2399, discount: 0, apps: &apps, complete: true };
                        let offer = member_offer(ids[0], terms);
                        let cursor = |page| MemberCursor { row: ids[0], offer, page };
                        let mut reads = Vec::<(u64, u32)>::new();
                        bp.focus.current = Some(ids[0]);

                        let mut frame = |bp: &mut BigPicture, tick: u64, confirm: bool| {
                            // Synthetic reader at the existing Store boundary: the recorded
                            // first read precedes Loading and verified Ready; expiry is
                            // represented by the same absent observation the live Store emits.
                            let started = |wanted| reads.iter().rev().find(|(_, package)| *package == wanted)
                                .map(|&(at, _)| at);
                            let edition_start = started(7);
                            let neighbor_start = started(8);
                            let mut activation = None;
                            let mut fallback_activated = false;
                            let mut reassigned = false;
                            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                                time: Some(tick as f64 + 1.0), focused: true, ..Default::default() }, |ui| {
                                bp.focus.begin(ui, None, confirm);
                                let mut y = 52.0;
                                let clip = ui.clip_rect().intersect(screen);
                                // This is the exact row painter and input consumer called by
                                // StoreApp show(), including real scope, clipping and focus.
                                activation = show_comparison(bp, ui, &mut y, &state, 42, fallback,
                                    Some(&comparison), Some(&scope), EditionCopy::PriceMissing,
                                    ComparisonPaint { start: 8.0, left: 20.0, width: width - 40.0,
                                        s: scale, text_factor: scale, clip },
                                    |package| {
                                        let start = match package {
                                            7 => edition_start,
                                            8 => neighbor_start,
                                            _ => None,
                                        };
                                        match (package, tick - start?) {
                                            (_, 0..2) => Some(DisplayReceipt::Status(EditionCopy::Loading)),
                                            (7, 2..60) => Some(DisplayReceipt::Ready(terms)),
                                            (8, 2..60) => Some(DisplayReceipt::Status(EditionCopy::TermsUnknown)),
                                            _ => None,
                                        }
                                    });
                                let button = Rect::from_min_size(pos2(20.0, y + 8.0), egui::vec2(260.0, 50.0));
                                fallback_activated = bp.focus.item(ui, fallback, button, clip, Place::Page).activated;
                                reassigned = bp.focus.end(&ids, fallback);
                            });
                            let pages = textures.with_frame(&mut out, |_, output| {
                                [member_page1.as_str(), member_page2.as_str()].map(|label|
                                    output.shapes.iter().any(|clipped| painted(&clipped.shape, label)))
                            });

                            assert!(!fallback_activated && !reassigned && bp.store_handoff.is_none());
                            assert!(tick == 0 || !bp.focus.moved, "an evidence-only refresh cannot redirect/reveal focus");
                            let focus = bp.focus.current.unwrap();
                            let memo = ctx.data(|d| d.get_temp::<FocusMemo>(focus_memo_key())).unwrap();
                            let i = memo.ids.iter().position(|id| *id == focus).unwrap();
                            let shown = visible_action_at(&memo.actions, &memo.rects, memo.clip, i).unwrap();
                            let anchor = ctx.data(|d| d.get_temp::<EditionReturn>(edition_return_key())).unwrap();
                            assert_eq!(anchor.row, focus);
                            assert_eq!(anchor.domain, scope.return_domain());
                            if let Some(package) = activation { reads.push((tick, package)); }
                            let selected = ctx.data(|d| d.get_temp::<MemberCursor>(member_key));
                            (activation, selected, shown, pages, memo.rects[i])
                        };

                        assert_eq!(frame(&mut bp, 0, false).2, PresentedAction::Read);
                        assert_eq!(frame(&mut bp, 1, true).0, Some(7));
                        assert_eq!(frame(&mut bp, 2, false).2, PresentedAction::Read);

                        let stale_ready = frame(&mut bp, 3, true);
                        let open = PresentedAction::Members { offer, next: Some(cursor(0)) };
                        assert_eq!((stale_ready.0, stale_ready.1, stale_ready.2, stale_ready.3),
                            (None, None, open, [false, false]));
                        let settled = frame(&mut bp, 4, false);
                        let fresh_ready = frame(&mut bp, 5, true);
                        assert_eq!(settled.4, fresh_ready.4, "identical projection");
                        assert_eq!((fresh_ready.0, fresh_ready.1, fresh_ready.2),
                            (None, Some(cursor(0)), open));

                        let page0 = frame(&mut bp, 6, false);
                        let step = PresentedAction::Members { offer, next: Some(cursor(1)) };
                        assert_eq!((page0.2, page0.3), (step, [true, false]));
                        assert_eq!(frame(&mut bp, 7, true).1, Some(cursor(1)));
                        assert_eq!(frame(&mut bp, 8, false).3, [false, true]);
                        assert!(frame(&mut bp, 9, true).1.is_none());
                        frame(&mut bp, 10, false);
                        assert_eq!(frame(&mut bp, 11, true).1, Some(cursor(0)));
                        assert_eq!(frame(&mut bp, 12, false).2, step);

                        let stale_expired = frame(&mut bp, 61, true);
                        assert_eq!((stale_expired.0, stale_expired.1, stale_expired.2, stale_expired.3),
                            (None, None, PresentedAction::Read, [false, false]));
                        assert_eq!(bp.focus.current, Some(ids[0]));
                        assert!(frame(&mut bp, 62, false).0.is_none());
                        assert_eq!(frame(&mut bp, 63, true).0, Some(7));
                        assert!(frame(&mut bp, 64, false).0.is_none());

                        // Row 7 becomes Ready again this frame; row 8 is still
                        // a visible Read and must not lose its independent A.
                        bp.focus.current = Some(ids[1]);
                        let neighbor = frame(&mut bp, 65, true);
                        assert_eq!((neighbor.0, neighbor.1, neighbor.2),
                            (Some(8), None, PresentedAction::Read));
                        assert!(frame(&mut bp, 66, false).0.is_none());
                        assert_eq!(frame(&mut bp, 67, false).2, PresentedAction::NoTermsAction);
                        assert!(frame(&mut bp, 68, true).0.is_none());
                        let expired_unknown = frame(&mut bp, 125, true);
                        assert_eq!((expired_unknown.0, expired_unknown.2), (None, PresentedAction::Read));
                        assert_eq!(frame(&mut bp, 126, true).0, Some(8));
                        assert_eq!(bp.focus.current, Some(ids[1]));
                        assert_eq!(reads, [(1, 7), (63, 7), (65, 8), (126, 8)]);
                    }
                }
            });
        }
    }

    #[test]
    fn m43m_edition_equal_size_reprice_retires_old_a_and_touch() {
        use crate::bigpicture::Page;
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

        for (lang, title) in [
            (i18n::Lang::English, "Regional edition"),
            (i18n::Lang::SimplifiedChinese, "\u{5730}\u{533a}\u{7248}\u{672c}"),
        ] {
            crate::builtin::with_language(lang, || {
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                ui::install_fonts(&ctx);
                let mut textures = crate::test_textures::FrameTextures::default();
                let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(840.0, 780.0));
                let mut bp = BigPicture { active: true, ..Default::default() };
                bp.open(Page::StoreApp(42), 0.0);
                let state = state();
                let details = details(42, "USD");
                let scope = Scope::current(&state, &details, 42, false, 9,
                    bp.page_focus_epoch, lang.steam_name()).unwrap();
                let ids = [scope.row_id(7), scope.row_id(8)];
                let fallback = Id::unique("m43m ordinary Store action");
                bp.focus.current = Some(ids[0]);
                let mut tick = 0.0;
                let mut frame = |bp: &mut BigPicture, amount, events: Vec<Event>, confirm| {
                    let groups = [EditionGroup { key: None, title: None, packages: vec![
                        package(7, Some(title), Some((amount, "USD"))),
                        package(8, Some(title), Some((3300, "USD"))),
                    ] }];
                    let comparison = Comparison::from_scoped_reader(scope.clone(), |_, _, _| {
                        Some(groups.as_slice())
                    }).unwrap();
                    tick += 0.1;
                    let mut inspect = None;
                    let mut main_activated = false;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), time: Some(tick), events, focused: true,
                        ..Default::default()
                    }, |ui| {
                        bp.focus.begin(ui, None, confirm);
                        let clip = ui.clip_rect().intersect(screen);
                        let mut y = 36.0;
                        inspect = show_comparison(bp, ui, &mut y, &state, 42, fallback,
                            Some(&comparison), Some(&scope), EditionCopy::PriceMissing,
                            ComparisonPaint {
                                start: 36.0, left: 20.0, width: 510.0, s: 1.0,
                                text_factor: 1.5, clip,
                            }, |_| None);
                        let main = Rect::from_min_size(pos2(20.0, y), egui::vec2(300.0, 56.0));
                        main_activated = bp.focus.item(ui, fallback, main, clip, Place::Page).activated;
                        bp.focus.end(&ids, fallback);
                    });
                    let labels = textures.with_frame(&mut out, |_, output| {
                        output.shapes.iter().filter_map(|entry| match &entry.shape {
                            egui::Shape::Text(shape) if !shape.galley.elided &&
                                shape.galley.rows.iter().any(|row| !row.glyphs.is_empty()) && entry.clip_rect.is_positive() =>
                                Some(shape.galley.job.text.clone()),
                            _ => None,
                        }).collect::<Vec<_>>()
                    });
                    assert!(!main_activated && bp.store_handoff.is_none());
                    assert!(labels.iter().any(|label| label.contains(&format_minor_units(amount, "USD"))));
                    let memo = ctx.data(|d| d.get_temp::<FocusMemo>(focus_memo_key())).unwrap();
                    assert_eq!(memo.ids, ids);
                    assert_eq!(memo.actions, [PresentedAction::Read; 2]);
                    (inspect, memo.rects)
                };
                let (_, initial) = frame(&mut bp, 1100, vec![], false);
                frame(&mut bp, 1100, vec![], false);
                let point = initial[0].center();
                let button = |pressed| Event::PointerButton {
                    pos: point, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
                };
                let contact = |id, phase| Event::Touch {
                    device_id: TouchDeviceId(43), id: TouchId(id), phase, pos: point, force: None,
                };
                let down = |id| vec![contact(id, TouchPhase::Start), Event::PointerMoved(point), button(true)];
                let up = |id| vec![contact(id, TouchPhase::End), button(false)];

                assert_eq!(frame(&mut bp, 1100, down(1), false).0, None);
                let (stale_a, repriced) = frame(&mut bp, 2200, vec![], true);
                assert_eq!(initial, repriced, "price replacement has the same hit geometry");
                assert_eq!(stale_a, None, "old A must not read the new quote");
                assert_eq!(frame(&mut bp, 2200, up(1), false).0, None, "same contact retired");
                assert_eq!(bp.focus.current, Some(ids[0]));
                assert_eq!(frame(&mut bp, 2200, down(2), false).0, None);
                assert_eq!(frame(&mut bp, 2200, up(2), false).0, Some(7), "fresh tap reads same package");

                bp.focus.current = Some(ids[1]);
                assert_eq!(frame(&mut bp, 4400, vec![], true).0, Some(8),
                    "another offer's replacement must not eat the independent A");
            });
        }
    }

    #[test]
    fn m48j_edition_equal_size_regroup_retires_old_a_and_touch() {
        use crate::bigpicture::Page;
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

        for (lang, title) in [
            (i18n::Lang::English, "Regional edition"),
            (i18n::Lang::SimplifiedChinese, "\u{5730}\u{533a}\u{7248}\u{672c}"),
        ] {
            crate::builtin::with_language(lang, || {
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                ui::install_fonts(&ctx);
                let mut textures = crate::test_textures::FrameTextures::default();
                let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(840.0, 780.0));
                let mut bp = BigPicture { active: true, ..Default::default() };
                bp.open(Page::StoreApp(42), 0.0);
                let state = state();
                let details = details(42, "USD");
                let scope = Scope::current(&state, &details, 42, false, 9,
                    bp.page_focus_epoch, lang.steam_name()).unwrap();
                let ids = [scope.row_id(7), scope.row_id(8)];
                let fallback = Id::unique("m48j ordinary Store action");
                bp.focus.current = Some(ids[0]);
                let mut tick = 0.0;
                let mut frame = |bp: &mut BigPicture, group: &str, events: Vec<Event>, confirm| {
                    let groups = [
                        EditionGroup { key: Some(group.into()), title: Some(group.into()), packages: vec![
                            package(7, Some(title), Some((1100, "USD"))),
                        ] },
                        EditionGroup { key: Some("unchanged".into()), title: None, packages: vec![
                            package(8, Some(title), Some((3300, "USD"))),
                        ] },
                    ];
                    let comparison = Comparison::from_scoped_reader(scope.clone(), |_, _, _| {
                        Some(groups.as_slice())
                    }).unwrap();
                    tick += 0.1;
                    let mut inspect = None;
                    let mut main_activated = false;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), time: Some(tick), events, focused: true,
                        ..Default::default()
                    }, |ui| {
                        bp.focus.begin(ui, None, confirm);
                        let clip = ui.clip_rect().intersect(screen);
                        let mut y = 36.0;
                        inspect = show_comparison(bp, ui, &mut y, &state, 42, fallback,
                            Some(&comparison), Some(&scope), EditionCopy::PriceMissing,
                            ComparisonPaint {
                                start: 36.0, left: 20.0, width: 510.0, s: 1.0,
                                text_factor: 1.5, clip,
                            }, |_| None);
                        let main = Rect::from_min_size(pos2(20.0, y), egui::vec2(300.0, 56.0));
                        main_activated = bp.focus.item(ui, fallback, main, clip, Place::Page).activated;
                        bp.focus.end(&ids, fallback);
                    });
                    let labels = textures.with_frame(&mut out, |_, output| {
                        output.shapes.iter().filter_map(|entry| match &entry.shape {
                            egui::Shape::Text(shape) if !shape.galley.elided &&
                                shape.galley.rows.iter().any(|row| !row.glyphs.is_empty()) && entry.clip_rect.is_positive() =>
                                Some(shape.galley.job.text.clone()),
                            _ => None,
                        }).collect::<Vec<_>>()
                    });
                    assert!(!main_activated && bp.store_handoff.is_none());
                    assert!(labels.iter().any(|label| label.contains(&format_minor_units(1100, "USD"))));
                    let memo = ctx.data(|d| d.get_temp::<FocusMemo>(focus_memo_key())).unwrap();
                    assert_eq!(memo.ids, ids);
                    assert_eq!(memo.actions, [PresentedAction::Read; 2]);
                    (inspect, memo.rects)
                };
                let (_, initial) = frame(&mut bp, "A", vec![], false);
                frame(&mut bp, "A", vec![], false);
                let point = initial[0].center();
                let button = |pressed| Event::PointerButton {
                    pos: point, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
                };
                let contact = |id, phase| Event::Touch {
                    device_id: TouchDeviceId(43), id: TouchId(id), phase, pos: point, force: None,
                };
                let down = |id| vec![contact(id, TouchPhase::Start), Event::PointerMoved(point), button(true)];
                let up = |id| vec![contact(id, TouchPhase::End), button(false)];

                assert_eq!(frame(&mut bp, "A", down(1), false).0, None);
                let (stale_a, regrouped) = frame(&mut bp, "B", vec![], true);
                assert_eq!(initial, regrouped, "regrouping has the same hit geometry");
                assert_eq!(stale_a, None, "old A must not read from the replacement group");
                assert_eq!(frame(&mut bp, "B", up(1), false).0, None, "same contact retired");
                assert_eq!(bp.focus.current, Some(ids[0]));
                assert_eq!(frame(&mut bp, "B", down(2), false).0, None);
                assert_eq!(frame(&mut bp, "B", up(2), false).0, Some(7), "fresh tap reads same package");

                bp.focus.current = Some(ids[1]);
                assert_eq!(frame(&mut bp, "C", vec![], true).0, Some(8),
                    "another group's replacement must not eat the independent A");
            });
        }
    }


    #[test]
    fn m48s_edition_refresh_retires_stale_read_status_confirm() {
        use crate::bigpicture::Page;
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                ui::install_fonts(&ctx);
                let mut textures = crate::test_textures::FrameTextures::default();
                let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(1200.0, 1000.0));
                let mut bp = BigPicture { active: true, ..Default::default() };
                bp.open(Page::StoreApp(42), 0.0);
                let state = state();
                let details = details(42, "USD");
                let scope = Scope::current(&state, &details, 42, false, 9,
                    bp.page_focus_epoch, lang.steam_name()).unwrap();
                let ids = [scope.row_id(7), scope.row_id(8)];
                let fallback = Id::unique("m48s ordinary Store action; fixture never invokes it");
                let groups = [EditionGroup { key: None, title: None, packages: vec![
                    package(7, Some("Edition A"), Some((1100, "USD"))),
                    package(8, Some("Edition B"), Some((3300, "USD"))),
                ] }];
                let comparison = Comparison::from_scoped_reader(scope.clone(), |_, _, _|
                    Some(groups.as_slice())).unwrap();
                bp.focus.current = Some(ids[0]);
                let mut tick = 0.0;
                let mut frame = |bp: &mut BigPicture, status: EditionCopy, events: Vec<Event>, confirm| {
                    tick += 0.1;
                    let mut inspect = None;
                    let mut fallback_activated = false;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), time: Some(tick), events, focused: true,
                        ..Default::default()
                    }, |ui| {
                        bp.focus.begin(ui, None, confirm);
                        let clip = ui.clip_rect().intersect(screen);
                        let mut y = 36.0;
                        inspect = show_comparison(bp, ui, &mut y, &state, 42, fallback,
                            Some(&comparison), Some(&scope), EditionCopy::PriceMissing,
                            ComparisonPaint { start: 36.0, left: 20.0, width: 1100.0,
                                s: 1.0, text_factor: 1.0, clip },
                            |package| (package == 7).then_some(DisplayReceipt::Status(status)));
                        let main = Rect::from_min_size(pos2(20.0, y), egui::vec2(300.0, 56.0));
                        fallback_activated = bp.focus.item(ui, fallback, main, clip, Place::Page).activated;
                        bp.focus.end(&ids, fallback);
                    });
                    let labels = textures.with_frame(&mut out, |_, output| {
                        output.shapes.iter().filter_map(|entry| match &entry.shape {
                            egui::Shape::Text(shape) if !shape.galley.elided && entry.clip_rect.is_positive() =>
                                Some(shape.galley.job.text.clone()),
                            _ => None,
                        }).collect::<Vec<_>>()
                    });
                    assert!(!fallback_activated && bp.store_handoff.is_none());
                    let a = labels.iter().find(|label| label.contains("11.00 USD")).unwrap();
                    let b = labels.iter().find(|label| label.contains("33.00 USD")).unwrap();
                    assert!(a.contains(status.text(lang)) && !b.contains(status.text(lang)));
                    for other in [EditionCopy::Loading, EditionCopy::Busy, EditionCopy::Retry] {
                        if other != status { assert!(!a.contains(other.text(lang))); }
                    }
                    let memo = ctx.data(|d| d.get_temp::<FocusMemo>(focus_memo_key())).unwrap();
                    assert_eq!(memo.ids, ids);
                    assert_eq!(memo.actions, [PresentedAction::Read; 2]);
                    (inspect, memo.rects)
                };
                let (_, initial) = frame(&mut bp, EditionCopy::Loading, vec![], false);
                frame(&mut bp, EditionCopy::Loading, vec![], false);
                let point = initial[0].center();
                let button = |pressed, pos| Event::PointerButton {
                    pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
                };
                let contact = |id, phase, pos| Event::Touch {
                    device_id: TouchDeviceId(43), id: TouchId(id), phase, pos, force: None,
                };
                let down = |id, pos| vec![contact(id, TouchPhase::Start, pos),
                    Event::PointerMoved(pos), button(true, pos)];
                let up = |id, pos| vec![contact(id, TouchPhase::End, pos), button(false, pos)];
                assert_eq!(frame(&mut bp, EditionCopy::Loading, down(1, point), false).0, None);
                let (stale, retry_rows) = frame(&mut bp, EditionCopy::Retry, vec![], true);
                assert_eq!(stale, None, "an old A must not act on the newly shown retry instruction");
                assert_eq!(frame(&mut bp, EditionCopy::Retry, up(1, point), false).0, None);
                assert_eq!(bp.focus.current, Some(ids[0]));
                let current = retry_rows[0].center();
                assert_eq!(frame(&mut bp, EditionCopy::Retry, down(2, current), false).0, None);
                assert_eq!(frame(&mut bp, EditionCopy::Retry, up(2, current), false).0, Some(7));
                assert_eq!(frame(&mut bp, EditionCopy::Busy, vec![], true).0, None);
                assert_eq!(frame(&mut bp, EditionCopy::Busy, vec![], true).0, Some(7));
                bp.focus.current = Some(ids[1]);
                assert_eq!(frame(&mut bp, EditionCopy::Loading, vec![], true).0, Some(8),
                    "another package's status refresh cannot eat the same stable neighbor A");
            });
        }
    }

    #[test]
    fn w53_edition_member_advance_waits_for_presented_body_on_unsnapped_scroll() {
        use crate::bigpicture::Page;

        for (lang, name, member) in [
            (
                i18n::Lang::English,
                "A complete collectors' edition with every story, soundtrack, art book and bonus chapter",
                "The long untruncated name of the included expedition and all its story chapters",
            ),
            (
                i18n::Lang::SimplifiedChinese,
                "豪华终极典藏合集版本包含全部剧情扩展包原声音乐数字设定集以及额外章节",
                "本作包含的超长正式章节名称与剧情原声附加内容并可显示全部名称",
            ),
        ] {
            crate::builtin::with_language(lang, || {
                for (scale, text, width, aperture_h) in [
                    (1.0, 1.0, 900.0, 590.0),
                    (1.42, 1.0, 640.0, 500.0),
                    (1.50, 1.50, 340.0, 110.0),
                ] {
                    let ctx = egui::Context::default();
                    ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                    ui::install_fonts(&ctx);
                    let mut textures = crate::test_textures::FrameTextures::default();
                    let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(width, 740.0));
                    let aperture = Rect::from_min_size(pos2(0.0, 60.0), egui::vec2(width, aperture_h));
                    let mut bp = BigPicture { active: true, ..Default::default() };
                    bp.open(Page::StoreApp(42), 0.0);
                    let state = state();
                    let details = details(42, "USD");
                    let scope = Scope::current(&state, &details, 42, false, 9,
                        bp.page_focus_epoch, lang.steam_name()).unwrap();
                    let id = scope.row_id(7);
                    bp.focus.current = Some(id);
                    let editions = [EditionGroup { key: None, title: None, packages: vec![
                        package(7, Some(name), Some((2399, "USD"))),
                    ] }];
                    let comparison = Comparison::from_scoped_reader(scope.clone(), |_, _, _|
                        Some(editions.as_slice())).unwrap();
                    let apps = (0..4).map(|n| (440 + n, format!("{member} {n}"))).collect::<Vec<_>>();
                    let terms = DisplayTerms { initial: 2399, discount: 0, apps: &apps, complete: true };
                    let fallback = Id::unique("edition body scroll fallback");
                    let scroll_key = format!("{}/page", bp.page_state_key());
                    let member_key = focus_memo_key().with("included-members");
                    let mut time = 0.0;
                    let mut frame = |bp: &mut BigPicture, confirm: bool, step: bool, manual: Option<f32>| {
                        time += 1.0 / 120.0;
                        let painted_pos = bp.scroll.get(&scroll_key).map_or(0.0, |sc| sc.pos);
                        let mut inspect = None;
                        let mut clip = Rect::NOTHING;
                        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(time),
                            focused: true, ..Default::default() }, |ui| {
                            bp.focus.begin(ui, None, confirm);
                            let start = aperture.top() + 700.0 - painted_pos;
                            let mut y = start;
                            clip = ui.clip_rect().intersect(aperture);
                            inspect = show_comparison(bp, ui, &mut y, &state, 42, fallback,
                                Some(&comparison), Some(&scope), EditionCopy::PriceMissing,
                                ComparisonPaint { start, left: 20.0, width: width - 40.0, s: scale, text_factor: text, clip },
                                |_| Some(DisplayReceipt::Ready(terms)));
                            let _ = bp.focus.end(&[id], fallback);
                            let sc = bp.scroll.entry(scroll_key.clone()).or_default();
                            if let Some(target) = manual { sc.target = target; }
                            if step {
                                sc.clamp(2600.0, aperture_h);
                                sc.step_root(ui, painted_pos);
                            }
                        });
                        // Use actual text shapes and their paint clips, not row/header intersections.
                        let saw_member = textures.with_frame(&mut out, |_, output| {
                            output.shapes.iter().any(|shape| match &shape.shape {
                                egui::Shape::Text(t) if t.galley.job.text.contains(member) && !t.galley.elided =>
                                    t.galley.rows.iter().any(|line| {
                                        let rect = line.rect().translate(t.pos.to_vec2());
                                        rect.is_positive() && !line.glyphs.is_empty()
                                            && shape.clip_rect.contains_rect(rect)
                                    }),
                                _ => false,
                            })
                        });
                        assert!(inspect.is_none() && bp.store_handoff.is_none());
                        assert_eq!(bp.focus.current, Some(id));
                        let cursor = ctx.data(|d| d.get_temp::<MemberCursor>(member_key)).map(|c| c.page);
                        let witness = ctx.data(|d| d.get_temp::<MemberPresentation>(member_presentation_key()))
                            .map(|w| w.cursor.page);
                        let memo = ctx.data(|d| d.get_temp::<FocusMemo>(focus_memo_key())).unwrap();
                        (cursor, witness, saw_member, memo.rects[0], clip)
                    };

                    let (_, _, _, raw_row, clip) = frame(&mut bp, false, false, None);
                    let header_offset = raw_row.top() - (clip.bottom() - 16.0);
                    // Only the setup places the viewport. All subsequent movement is through step_root.
                    let sc = bp.scroll.get_mut(&scroll_key).unwrap();
                    sc.pos = header_offset;
                    sc.target = header_offset;
                    let (_, _, _, folded, clip) = frame(&mut bp, false, false, None);
                    assert!(folded.intersect(clip).is_positive() && !clip.contains_rect(folded));

                    assert_eq!(frame(&mut bp, true, false, None).0, Some(0), "partial initial card opens");
                    for n in 0..3 {
                        let (page, witness, saw_member, _, _) = frame(&mut bp, true, n == 2, None);
                        assert_eq!(page, Some(0), "old action and distinct clipped A must not skip");
                        assert!(witness.is_none() && !saw_member);
                    }
                    let sc = bp.scroll.get(&scroll_key).unwrap();
                    assert!(sc.pos > header_offset && sc.pos < sc.target, "native motion did not snap");
                    let mut seen = false;
                    for _ in 0..120 {
                        let (_, witness, saw_member, _, _) = frame(&mut bp, false, true, None);
                        if witness == Some(0) {
                            assert!(saw_member, "witness requires an actual fully clipped-in text line");
                            seen = true;
                            break;
                        }
                    }
                    assert!(seen, "first body should settle into a readable region");
                    assert_eq!(frame(&mut bp, true, false, None).0, Some(1));
                    let _ = frame(&mut bp, false, true, Some(header_offset));
                    for _ in 0..120 {
                        let _ = frame(&mut bp, false, true, Some(header_offset));
                        if (bp.scroll[&scroll_key].pos - header_offset).abs() < 0.5 { break; }
                    }
                    let (page, witness, saw_member, _, _) = frame(&mut bp, true, false, None);
                    assert_eq!(page, Some(1), "clipped last page must not close");
                    assert!(witness.is_none() && !saw_member);
                    let mut seen_last = false;
                    for _ in 0..120 {
                        let (_, witness, saw_member, _, _) = frame(&mut bp, false, true, None);
                        if witness == Some(1) {
                            assert!(saw_member);
                            seen_last = true;
                            break;
                        }
                    }
                    assert!(seen_last, "short view must expose real member text without fitting the card");
                    assert_eq!(frame(&mut bp, true, false, None).0, None, "fresh A closes last readable page");
                }
            });
        }
    }

    #[test]
    fn m53p_edition_visible_member_license_refresh_retires_old_edges() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let clip = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(1250.0, 950.0));
        let mut state = state();
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 8 });
        let receipt = |turn, apps| client::Event::CurrentCatalogLicense(client::CurrentCatalogLicense {
            owner: 7, epoch: 8, turn, apps,
        });
        let catalog = |ids: &[AppId]| client::Event::Apps(ids.iter().map(|&app_id|
            model::OwnedApp { app_id, kind: "dlc".into(), ..Default::default() }
        ).collect());
        state.apply(&catalog(&[440, 442, 443]));
        state.apply(&receipt(2, None));
        state.apply(&receipt(2, Some(std::sync::Arc::new(
            std::collections::BTreeSet::from([440]),
        ))));
        let details = details(42, "USD");
        let scope = Scope::current(&state, &details, 42, false, 9, 1, "english").unwrap();
        let row_id = scope.row_id(7);
        let groups = [EditionGroup { key: None, title: None, packages: vec![
            package(7, Some("Complete Edition"), Some((2399, "USD"))),
        ] }];
        let comparison = Comparison::from_scoped_reader(scope, |_, _, _| Some(&groups[..])).unwrap();
        let apps = (440..444).map(|id| (id, format!("Expansion {id}"))).collect::<Vec<_>>();
        let terms = DisplayTerms { initial: 2399, discount: 0, apps: &apps, complete: true };
        let active = advance_members(None, row_id, member_offer(row_id, terms), apps.len()).unwrap();
        let mut paint = |state: &client::State| {
            let mut memo = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
                let p = ui.painter().with_clip_rect(clip);
                let mut y = 16.0;
                let (rows, _) = layout_rows_with_evidence(
                    &p, &comparison, None, None, 20.0, 1160.0, 1.5, 1.5, &mut y,
                    Some((active, state)), |_| Some(DisplayReceipt::Ready(terms)),
                );
                let [(id, _, layout, _, action, quote)] = rows.as_slice() else {
                    panic!("expected exactly one edition row");
                };
                assert!(layout.member_aperture(clip).unwrap().readable);
                card::paint(&p, layout, true, true, 1.5);
                memo = Some(FocusMemo {
                    app: 42, visit: 1, ids: vec![*id], actions: vec![*action],
                    quotes: vec![*quote], rects: vec![layout.rect], clip, height: y,
                    retired_contact: false, interrupted: false,
                });
            });
            let line = textures.with_frame(&mut out, |_, output| {
                output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text.starts_with("Expansion 440") =>
                        Some(text.galley.job.text.clone()),
                    _ => None,
                }).expect("current membership line is painted")
            });
            (memo.unwrap(), line)
        };
        let (before, old_line) = paint(&state);
        state.apply(&catalog(&[442, 443]));
        state.apply(&receipt(3, None));
        state.apply(&receipt(3, Some(std::sync::Arc::new(
            std::collections::BTreeSet::from([442]),
        ))));
        let (after, new_line) = paint(&state);
        let lang = i18n::language();
        assert_eq!(old_line, member_line("Expansion 440", StoreLibraryProvenance::CurrentLicense, lang));
        assert_eq!(new_line, member_line("Expansion 440", StoreLibraryProvenance::NotInCurrentCatalog, lang));
        assert_eq!(before.rects, after.rects, "not a geometry change");
        assert_eq!(before.actions, after.actions, "the same package and next page");
        assert!(focused_action_changed(&before, &after.ids, &after.actions, &after.quotes,
            &after.rects, clip, Some(row_id)), "old A must not hide the refreshed ownership label");
        let changed = projection_changed(&before, &after.ids, &after.actions, &after.quotes, &after.rects, clip);
        assert_eq!(pointer_fence(false, changed, true, false, false), (true, true));
        assert_eq!(pointer_fence(true, false, false, false, true), (true, false));
        state.apply(&receipt(4, None));
        state.apply(&receipt(4, Some(std::sync::Arc::new(
            std::collections::BTreeSet::from([442, 443]),
        ))));
        let (next, unchanged_line) = paint(&state);
        assert_eq!(unchanged_line, new_line);
        assert!(!focused_action_changed(&after, &next.ids, &next.actions, &next.quotes,
            &next.rects, clip, Some(row_id)), "an off-page receipt must not eat fresh A");
        assert!(!projection_changed(&after, &next.ids, &next.actions, &next.quotes, &next.rects, clip));
        assert_eq!(pointer_fence(false, false, true, true, false), (false, false));
    }

    #[test]
    fn w53_edition_membership_pages_use_current_catalog_at_narrow_scale() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0,0.0), egui::vec2(700.0, 1500.0));
        let mut state = state();
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 8 });
        let receipt = |apps| client::Event::CurrentCatalogLicense(client::CurrentCatalogLicense {
            owner: 7, epoch: 8, turn: 2, apps,
        });
        let licensed = Some(std::sync::Arc::new(std::collections::BTreeSet::from([440])));
        state.apply(&receipt(None)); // Admit this turn before its result can prove membership.
        assert_eq!(store_library_provenance(&state,440,false), StoreLibraryProvenance::Unknown);
        assert_eq!(store_library_provenance(&state,441,false), StoreLibraryProvenance::Unknown);
        state.apply(&client::Event::Apps(vec![
            model::OwnedApp { app_id: 440, kind: "dlc".into(), ..Default::default() },
        ]));
        assert_eq!(store_library_provenance(&state,440,false), StoreLibraryProvenance::BrowseOnly);
        state.apply(&receipt(licensed.clone()));
        let rows: Vec<_> = (440..453).map(|id| (id, format!("Synthetic expansion {id}"))).collect();
        let row_id = Id::new("package");
        let offer = Id::new("evidence");
        for lang in [i18n::Lang::French, i18n::Lang::SimplifiedChinese] {
            let mut cursor = None;
            let mut painted = Vec::new();
            for i in 0..5 {
                cursor = advance_members(cursor, row_id, offer, rows.len());
                let current = cursor.unwrap();
                assert_eq!(current.page, i);
                let members = member_page(&rows, current.page);
                let membership = build_membership(current, row_id, &rows, true, &state, lang).unwrap();
                let expected_lines = membership.lines.clone();
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let p = ui.painter().with_clip_rect(screen);
                    let card = card::layout(
                        &p,
                        pos2(12.0, 16.0),
                        310.0,
                        1.5,
                        1.5,
                        "Synthetic edition",
                        "Price: 10.00 USD",
                        false,
                        Some(&membership),
                    ).unwrap();
                    assert!(card.has_membership());
                    assert!(card.rect.height() > 0.0 && card.rect.height() < screen.height());
                    card::paint(&p, &card, true, true, 1.5);
                });
                textures.with_frame(&mut out, |_, output| {
                    for line in &expected_lines {
                        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                            if !t.galley.elided && t.galley.job.text == *line && shape.clip_rect.width() <= 310.0)));
                    }
                });
                painted.extend(members.iter().map(|(id,_)| *id));
            }
            assert_eq!(painted,(440..453).collect::<Vec<_>>());
            assert!(advance_members(cursor,row_id,offer,rows.len()).is_none());
            assert_eq!(advance_members(cursor,row_id,Id::new("changed offer"),rows.len()).unwrap().page,0);
        }
        assert_eq!(store_library_provenance(&state,440,false), StoreLibraryProvenance::CurrentLicense);
        assert_eq!(store_library_provenance(&state,441,false), StoreLibraryProvenance::NotInCurrentCatalog);
        state.apply(&receipt(None)); // Clear proof immediately, even while the display row remains.
        assert_eq!(store_library_provenance(&state,440,false), StoreLibraryProvenance::BrowseOnly);
        assert_eq!(store_library_provenance(&state,441,false), StoreLibraryProvenance::Unknown);
        state.apply(&receipt(licensed)); // Late completion must not reinstate the license.
        assert_eq!(store_library_provenance(&state,440,false), StoreLibraryProvenance::BrowseOnly);
        state.apply(&client::Event::Apps(vec![]));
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
                let (rows,shown) = layout_rows(&p,&comparison,selected,None,24.0,300.0,1.0,1.0,&mut y,None);
                assert_eq!(rows.len(),3);
                assert_eq!(rows[0].0,id);
                assert!(rows[0].2.name_elided());
                assert_eq!(shown,selected);
                assert!(rows.windows(2).all(|pair| pair[0].2.rect.bottom() < pair[1].2.rect.top()));
                assert_eq!(rows.iter().map(|r| r.4.quoted()).collect::<Vec<_>>(),[true,true,false]);
                for (row_id,_,row,_,action, _) in rows {
                    card::paint(&p,&row,row_id==id,action.quoted(),1.0);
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
                let (rows, shown) = layout_rows(&p, &comparison, Some(wanted), None, 24.0, 310.0, view, text_factor, &mut y,None);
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
                assert!(!rows.iter().find(|row| row.1 == 3).unwrap().4.quoted());
                for (id, _, row, _, action, _) in rows {
                    card::paint(&p, &row, id == wanted, action.quoted(), view);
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
        let before = FocusMemo { app: 42, visit: bp.page_focus_epoch, ids: vec![], actions: vec![], quotes: vec![],
            rects: vec![], clip, height: 0.0, retired_contact: false, interrupted: false };
        for (first,activated) in [(true,false),(false,true)] {
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
                bp.focus.begin(ui,None,true);
                let old = if first { before.clone() } else {
                    ui.ctx().data(|d| d.get_temp::<FocusMemo>(focus_memo_key())).unwrap()
                };
                remember_layout(&mut bp,ui,Some(&old),vec![],vec![],vec![],vec![],clip,43,0.0,fallback);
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
        let previous = FocusMemo { app: 42, visit: bp.page_focus_epoch, ids: vec![old], actions: vec![PresentedAction::Read], quotes: vec![old], rects: vec![],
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
        let before = FocusMemo { app: 42, visit: 7, ids: ids.to_vec(), actions: vec![PresentedAction::Read; 2], quotes: ids.to_vec(),
            rects: vec![row(96.0, 192.0), row(200.0, 264.0)], clip,
            height: 176.0, retired_contact: false, interrupted: false };
        let after = [row(96.0, 160.0), row(168.0, 264.0)];
        assert!(!projection_changed(&before, &ids, &[PresentedAction::Read; 2], &ids, &before.rects, clip));
        assert!(projection_changed(&before, &ids, &[PresentedAction::Read; 2], &ids, &after, clip));
        assert!(projection_changed(&before, &ids, &[PresentedAction::Read; 2], &ids, &before.rects, row(96.0, 450.0)));
        assert!(projection_changed(&before, &[ids[1], ids[0]], &[PresentedAction::Read; 2], &ids, &before.rects, clip));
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
                remember_layout(&mut bp,ui,previous.as_ref(),ids.to_vec(),vec![PresentedAction::Read; 2],ids.to_vec(),rects.to_vec(),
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
            ids: vec![a, b, delisted, c], actions: vec![PresentedAction::Read; 4], quotes: vec![a, b, delisted, c], rects: (0..4).map(row).collect(),
            clip, height: 256.0, retired_contact: false, interrupted: false };
        let now = vec![newcomer, c, a, b]; // same height, different ordering, no old SKU
        bp.focus.current = Some(delisted);
        for first in [true, false] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, true);
                let old = if first { previous.clone() } else {
                    ui.ctx().data(|d| d.get_temp::<FocusMemo>(focus_memo_key())).unwrap()
                };
                remember_layout(&mut bp, ui, Some(&old), now.clone(), vec![PresentedAction::Read; 4], now.clone(),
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
                let action = if known { PresentedAction::Read } else { PresentedAction::Unavailable };
                remember_layout(&mut bp, ui, old.as_ref(), vec![sku], vec![action], vec![sku],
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
            let (rows, _) = layout_rows(&p, &comparison, None, None, 20.0, 440.0, 1.0, 1.5, &mut y,None);
            let choices: Vec<_> = rows.iter().map(|(id, package, _, _, _, _)| (*package, *id)).collect();
            assert_eq!(choices, [(1, scope.row_id(1)), (2, sku), (3, scope.row_id(3))]);
            assert_eq!(recover_edition(&mut bp, ui, Some(&scope), &choices), Some(anchor));
            assert_eq!(bp.focus.current, Some(sku));
            for (id, _, row, _, action, _) in rows {
                let hit = bp.focus.item(ui, id, row.rect, clip, Place::Page);
                assert!(!hit.activated);
                assert_eq!(hit.focused, id == sku);
                card::paint(&p, &row, hit.focused, action.quoted(), 1.0);
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
        let lines: Vec<_> = output.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some(t.galley.job.text.as_str()),
            _ => None,
        }).collect();
        assert!(lines.iter().any(|text| text.contains("24.99 USD")));
        assert!(lines.iter().any(|text| text.contains("0.00 USD")));
        assert!(!lines.iter().any(|text| text.contains("15.00 EUR") || text.contains("99.99 USD")));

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
                    remember_layout(&mut bp, ui, old.as_ref(), vec![sku], vec![PresentedAction::Read], vec![sku], vec![edition], clip, 42,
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
    fn m42d_same_named_edition_reorder_reveals_the_same_package_without_stale_touch() {
        use crate::bigpicture::{Page, focus::Scroller};
        use crate::builtin::store::NativeShelf;
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

        for (lang, title) in [
            (
                i18n::Lang::English,
                "Complete Deluxe Collector Edition with additional campaigns, regional bonuses, \
                 expanded soundtrack and a long provider title",
            ),
            (
                i18n::Lang::SimplifiedChinese,
                "\u{8d85}\u{957f}\u{5b8c}\u{6574}\u{6536}\u{85cf}\u{7248}\u{672c} \u{2013} \
                 \u{5b8c}\u{6574}\u{8d85}\u{957f}\u{6536}\u{85cf}\u{7248}\u{672c}\u{5185}\u{5bb9} \
                 \u{5b8c}\u{6574}\u{8d85}\u{957f}\u{6536}\u{85cf}\u{7248}\u{672c}\u{5185}\u{5bb9}",
            ),
        ] {
            crate::builtin::with_language(lang, || {
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                ui::install_fonts(&ctx);
                let mut textures = crate::test_textures::FrameTextures::default();
                let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(290.0, 1200.0));
                let mut bp = BigPicture { active: true, ..Default::default() };
                let shelf = Page::StoreShelf(NativeShelf::Specials, 7);
                let opener = Id::unique(("m42d-store-shelf-opener", lang.steam_name()));
                bp.open(shelf.clone(), 0.0);
                bp.focus.current = Some(opener);
                bp.open(Page::StoreApp(42), 0.1);

                let state = state();
                let details = details(42, "USD");
                let scope = Scope::current(&state, &details, 42, false, 9,
                    bp.page_focus_epoch, lang.steam_name()).unwrap();
                let wanted = scope.row_id(7);
                let neighbor = scope.row_id(8);
                assert_ne!(wanted, neighbor);
                bp.focus.current = Some(wanted);
                let fallback = Id::unique("m42d untouched main action");
                let before = [EditionGroup { key: None, title: None, packages: vec![
                    package(7, Some(title), Some((1499, "USD"))),
                    package(8, Some(title), Some((2499, "USD"))),
                ] }];
                let after = [EditionGroup { key: None, title: None, packages: vec![
                    package(8, Some(title), None),
                    package(7, Some(title), Some((1799, "USD"))),
                ] }];
                let mut tick = 0.0;
                let mut frame = |bp: &mut BigPicture, refreshed: bool, clip: Rect, scroll: f32,
                                 events: Vec<Event>, confirm: bool| {
                    tick += 0.1;
                    let groups = if refreshed { &after } else { &before };
                    let comparison = Comparison::from_scoped_reader(scope.clone(), |_, _, _|
                        Some(groups.as_slice())).unwrap();
                    let mut inspect = None;
                    let mut moved_target = None;
                    let mut fallback_activated = false;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), time: Some(tick + 1.0), events,
                        focused: true, ..Default::default()
                    }, |ui| {
                        bp.focus.begin(ui, None, confirm);
                        let start = 48.0 - scroll;
                        let mut y = start;
                        inspect = show_comparison(bp, ui, &mut y, &state, 42, fallback,
                            Some(&comparison), Some(&scope), EditionCopy::PriceMissing,
                            ComparisonPaint {
                                start, left: 18.0, width: 254.0, s: 1.0, text_factor: 1.5,
                                clip: clip.intersect(ui.clip_rect()),
                            }, |_| None);
                        let main_action = Rect::from_min_size(pos2(18.0, y + 8.0), egui::vec2(254.0, 52.0));
                        fallback_activated = bp.focus.item(ui, fallback, main_action, clip, Place::Page).activated;
                        if bp.focus.moved {
                            moved_target = bp.focus.focused().map(|(rect, _)| rect);
                        }
                        bp.focus.end(&[wanted, neighbor], fallback);
                    });
                    let visible_copy = textures.with_frame(&mut out, |_, output| {
                        output.shapes.iter().filter_map(|shape| match &shape.shape {
                            egui::Shape::Text(text) if shape.clip_rect.is_positive() && !text.galley.elided =>
                                Some((shape.clip_rect, text.galley.job.text.clone())),
                            _ => None,
                        }).collect::<Vec<_>>()
                    });
                    assert!(!fallback_activated && bp.store_handoff.is_none());
                    let memo = ctx.data(|d| d.get_temp::<FocusMemo>(focus_memo_key())).unwrap();
                    let anchor = ctx.data(|d| d.get_temp::<EditionReturn>(edition_return_key())).unwrap();
                    assert_eq!((anchor.package, bp.focus.current), (7, Some(wanted)));
                    (inspect, moved_target, memo, visible_copy)
                };

                let (_, _, initial, _) = frame(&mut bp, false, screen, 0.0, vec![], false);
                assert_eq!(initial.ids, [wanted, neighbor]);
                let clip = Rect::from_min_max(pos2(0.0, 0.0),
                    pos2(screen.right(), initial.rects[0].bottom() + 2.0));
                let (_, _, warm, _) = frame(&mut bp, false, clip, 0.0, vec![], false);
                assert!(clip.contains_rect(warm.rects[0]));
                let tap = warm.rects[0].center();
                let primary = |pressed| Event::PointerButton {
                    pos: tap, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
                };
                let touch = |phase| Event::Touch {
                    device_id: TouchDeviceId(42), id: TouchId(1), phase, pos: tap, force: None,
                };
                assert_eq!(frame(&mut bp, false, clip, 0.0,
                    vec![touch(TouchPhase::Start), Event::PointerMoved(tap), primary(true)], false).0, None);
                let (inspect, moved, refreshed, _) = frame(&mut bp, true, clip, 0.0, vec![], false);
                assert_eq!(refreshed.ids, [neighbor, wanted]);
                assert_eq!(refreshed.actions, [PresentedAction::Unavailable, PresentedAction::Read]);
                assert!(refreshed.rects[0].contains(tap), "same point now hits the other package");
                let exact = refreshed.rects[1];
                assert!(!exact.intersect(clip).is_positive());
                assert_eq!(inspect, None);
                assert_eq!(moved, Some(exact), "refresh must reveal the actual package before another confirm");
                let (inspect, _, drained, copy) = frame(&mut bp, true, clip, 0.0,
                    vec![touch(TouchPhase::End), primary(false)], false);
                assert_eq!(inspect, None);
                assert!(!drained.retired_contact);
                assert!(!copy.iter().any(|(_, text)| text.contains(EditionCopy::InspectUnavailable.text(lang))),
                    "the old release cannot act on the replacement's unavailable description");

                let mut scroller = Scroller::default();
                scroller.reveal(exact.top() - clip.top(), exact.bottom() - clip.top(),
                    clip.height(), clip.height() * 0.2);
                let current_scroll = scroller.target;
                assert!(current_scroll > 0.0);
                let (_, moved, settled, copy) = frame(&mut bp, true, clip, current_scroll, vec![], false);
                assert!(moved.is_none(), "a stable repaint is not another reveal");
                let focused_clip = settled.rects[1].intersect(settled.clip);
                assert!(focused_clip.is_positive());
                assert!(copy.iter().any(|(r, text)| *r == focused_clip && text.contains("17.99 USD")));
                assert!(!copy.iter().any(|(_, text)| text.contains("14.99 USD") || text.contains("24.99 USD")));
                assert_eq!(frame(&mut bp, true, clip, current_scroll, vec![], true).0, Some(7));
                let (_, _, disclosed, copy) = frame(&mut bp, true, clip, current_scroll, vec![], false);
                let focused_clip = disclosed.rects[1].intersect(disclosed.clip);
                assert!(copy.iter().any(|(r, text)| *r == focused_clip && text == title),
                    "only the focused offer supplies the full name of the identical-title pair");

                bp.back(20.0);
                assert_eq!(bp.page(), shelf);
                assert_eq!(bp.focus.current, Some(opener));
            });
        }
    }


    #[test]
    fn m46a_same_order_quote_reflow_reveals_exact_focused_package() {
        let wanted = Id::unique(("m46a edition", 8u32));
        let neighbor = Id::unique(("m46a edition", 7u32));
        let ids = [neighbor, wanted];
        let title = "Collector's Edition extra-long soundtrack and campaign bundle";
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(500.0, 1000.0));

        for width in [170.0, 254.0] {
            let measure = |amount: &str| {
                let mut pair = Vec::new();
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), ..Default::default()
                }, |ui| {
                    let p = ui.painter();
                    let first = card::layout(p, pos2(20.0, 20.0), width, 1.0, 1.5,
                        title, amount, false, None).unwrap();
                    let second = card::layout(p, pos2(20.0, first.rect.bottom() + 5.0),
                        width, 1.0, 1.5, title, "Price: 33.00 USD", false, None).unwrap();
                    card::paint(p, &first, false, true, 1.0);
                    card::paint(p, &second, true, true, 1.0);
                    pair = vec![first.rect, second.rect];
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                pair
            };
            let base = "Price: 12.00 USD";
            let before = measure(base);
            let discounted = "Price: 12.00 USD\nOriginal price: 24.00 USD  (-50%)\nSelect to browse included apps";
            let after = measure(discounted);

            let clip = Rect::from_min_max(pos2(0.0, 0.0),
                pos2(screen.right(), before[1].top() + 4.0));
            assert!(before[1].intersect(clip).is_positive());
            assert!(!after[1].intersect(clip).is_positive(),
                "new terms must wrap enough to push the original focused row offscreen");
            let previous = FocusMemo {
                app: 42, visit: 1, ids: ids.to_vec(), actions: vec![PresentedAction::Read; 2],
                quotes: ids.to_vec(), rects: before.clone(), clip, height: before[1].bottom(),
                retired_contact: false, interrupted: false,
            };

            assert_eq!(changed_focus_left_clip(&previous, &ids, &after, clip, Some(wanted)),
                Some(wanted), "reveal the previously painted package, not the homonymous neighbor");
            let translated: Vec<_> = before.iter().map(|rect| rect.translate(egui::vec2(0.0, 80.0))).collect();
            assert_eq!(changed_focus_left_clip(&previous, &ids, &translated, clip, Some(wanted)), None,
                "uniform scrolling is not comparative reflow");
            assert_eq!(changed_focus_left_clip(&previous, &ids, &before, clip, Some(wanted)), None,
                "a stable frame never requests another reveal");
            assert_eq!(changed_focus_left_clip(&previous, &ids, &after, screen, Some(wanted)), None,
                "a still-visible target does not steal the scroll");
            assert_eq!(changed_focus_left_clip(&previous, &ids[..1], &after[..1], clip, Some(wanted)), None,
                "a vanished package cannot become its same-title neighbor");
            assert_eq!(changed_focus_left_clip(&previous, &[wanted, neighbor], &[after[1], after[0]],
                clip, Some(wanted)), Some(wanted), "the original reorder recovery remains valid");
        }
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
                let (rows, _) = layout_rows(ui.painter(), &comparison, None, None, 20.0, 540.0, 1.0, 1.5, &mut y, None);
                assert_eq!(rows.iter().map(|row| row.4.quoted()).collect::<Vec<_>>(), [true, false, false]);
                for (_, _, row, _, action, _) in rows { card::paint(ui.painter(), &row, false, action.quoted(), 1.0); }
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

    #[test]
    fn w53_edition_membership_bottom_clip_scrolls_into_view_and_keeps_full_name_stable() {
        use crate::bigpicture::focus::Scroller;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(1280.0, 1080.0));
        let clip = Rect::from_min_size(pos2(0.0, 60.0), egui::vec2(1280.0, 960.0));
        let mut state = state();
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 8 });
        state.apply(&client::Event::CurrentCatalogLicense(client::CurrentCatalogLicense {
            owner: 7,
            epoch: 8,
            turn: 2,
            apps: Some(std::sync::Arc::new(std::collections::BTreeSet::from([440]))),
        }));
        let members: Vec<_> = (440..453).map(|id| (id, format!("DLC {id}"))).collect();
        let cases = [
            (
                i18n::Lang::SimplifiedChinese, "豪华\n合集", "全新剧情扩展与数字设定集",
                "豪华终极典藏合集版本含全部剧情扩展包原声音乐数字设定集季票外观礼包与多年更新内容超长发行商版本标题用于测试省略展开与滚入稳定性验证",
            ),
            (
                i18n::Lang::French, "Édition\nDeluxe", "chapitres bonus et extensions narratives",
                "Édition Deluxe Ultime Complète avec toutes les extensions narratives, la bande originale, les packs cosmétiques et les chapitres bonus supplémentaires",
            ),
            (
                i18n::Lang::Russian, "Издание\nЛюкс", "сюжетные дополнения и бонусные главы",
                "Максимальное расширенное коллекционное издание со всеми сюжетными дополнениями, официальным саундтреком, сезонным пропуском и бонусными главами",
            ),
        ];
        for (lang, short, clause, original_title) in cases {
            crate::builtin::with_language(lang, || {
                let d = details(42, "USD");
                let scope = Scope::current(&state, &d, 42, false, 9, 1, lang.steam_name()).unwrap();
                let id = scope.row_id(7);
                let offer = id.with("synthetic-13-members");
                let amount = format!(
                    "{}\n{}",
                    comparison_amount(&format!("{}: 24.99 USD", t!("Price")), "USD", 4999, 50),
                    EditionCopy::Next.text(lang),
                );
                // Select a real two-line overflow using the installed face, the same quote,
                // card width and member pages as the press/reveal frames below.
                const WIDTH: f32 = 1120.0;
                let pages: Vec<_> = (0..5).map(|page| build_membership(
                    MemberCursor { row: id, offer, page }, id, &members, true, &state, lang,
                ).expect("all five member pages")).collect();
                let mut measure = |name: &str| {
                    let mut geometry = None;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), ..Default::default()
                    }, |ui| {
                        let p = ui.painter().with_clip_rect(clip);
                        let layout = |disclose, membership: Option<&card::MembershipContent>|
                            card::layout(&p, pos2(80.0, clip.top()), WIDTH, 1.5, 1.5,
                                name, &amount, disclose, membership);
                        geometry = (|| {
                            let compact = layout(false, None)?;
                            card::paint(&p, &compact, true, true, 1.5);
                            let open = layout(true, None)?;
                            let expanded = pages.iter().map(|page| {
                                layout(true, Some(page)).map(|row| row.rect.height())
                            }).collect::<Option<Vec<_>>>()?;
                            Some((compact.name_elided(), open.is_disclosed(),
                                [compact.rect.height(), open.rect.height()], expanded))
                        })();
                    });
                    let galley = textures.with_frame(&mut out, |_, output| {
                        output.shapes.iter().find_map(|s| match &s.shape {
                            egui::Shape::Text(t) if t.galley.job.text == name => Some((
                                t.galley.elided, t.galley.rows.len(), t.galley.job.wrap.max_width,
                                t.galley.size(),
                            )),
                            _ => None,
                        })
                    });
                    let galley = galley.unwrap_or_else(|| panic!(
                        "{lang:?} width={WIDTH}: compact name galley missing for {name:?}"));
                    let (elided, disclosed, headers, expanded) = geometry.unwrap_or_else(|| panic!(
                        "{lang:?} width={WIDTH} galley={galley:?}: incomplete card layout"));
                    assert_eq!(galley.0, elided, "paint and layout disagree: {galley:?}");
                    (elided, disclosed, headers, expanded, galley)
                };
                let (elided, disclosed, _, _, galley) = measure(short);
                assert!(!elided && !disclosed && galley.1 == 2,
                    "{lang:?} width={WIDTH}: two short lines need no disclosure: {galley:?}");

                let mut diagnostics = Vec::new();
                let (title, headers, first_expanded) = std::iter::once(original_title.to_owned())
                    .chain((1..=16).map(|n| vec![clause; n].join(" · ")))
                    .find_map(|title| {
                        let (elided, disclosed, headers, expanded, galley) = measure(&title);
                        let fits = expanded.iter().all(|&h| h > 0.0 && h <= clip.height());
                        diagnostics.push((title.chars().count(), galley, expanded.clone()));
                        (elided && disclosed && fits).then(|| (title, headers, expanded[0]))
                    }).unwrap_or_else(|| panic!(
                        "{lang:?} width={WIDTH} clip={clip:?}: no elided title with five fitting pages; (chars, compact galley, page heights)={diagnostics:?}"));
                let caption = title.as_str();
                for initial_disclosed in [false, true] {
                    let mut bp = BigPicture { active: true, ..Default::default() };
                    bp.focus.current = Some(id);
                    let mut scroller = Scroller::default();
                    let content_top = 1200.0;
                    // The header is visible, but the first page will extend past the bottom.
                    let header = headers[usize::from(initial_disclosed)];
                    assert!(header < first_expanded && first_expanded <= clip.height());
                    let available = (header + first_expanded) * 0.5;
                    scroller.pos = content_top + available - clip.height();
                    scroller.target = scroller.pos;
                    let mut cursor: Option<MemberCursor> = None;
                    let mut disclosed = initial_disclosed.then_some(id);
                    let mut visited = Vec::new();
                    for page_idx in 0..5 {
                        // Frame 1: A press while card sits near clip.bottom().
                        let mut toggled = None;
                        let mut shown = None;
                        let mut press_hit = None;
                        let mut press_out = ctx.run_ui(
                            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                            |ui| {
                                bp.focus.begin(ui, None, true);
                                let p = ui.painter().with_clip_rect(clip);
                                let y = clip.top() + content_top - scroller.pos;
                                let membership = cursor.and_then(|c| build_membership(c, id, &members, true, &state, lang));
                                let Some(row) = card::layout(
                                    &p, pos2(80.0, y), WIDTH, 1.5, 1.5,
                                    caption, &amount, disclosed == Some(id), membership.as_ref(),
                                ) else { return; };
                                if row.is_disclosed() { shown = Some(id); }
                                let hit = bp.focus.item(ui, id, row.rect, clip, Place::Page);
                                press_hit = Some((row.name_elided(), row.rect, hit.focused, hit.activated));
                                cursor = advance_members(cursor, id, offer, members.len());
                                toggled = disclosure_toggle_for_activation(id, shown, cursor, true);
                                card::paint(&p, &row, hit.focused, true, 1.5);
                            },
                        );
                        textures.finish(&mut press_out);
                        let (elided, rect, focused, activated) = press_hit.expect("press row layout");
                        assert!(elided && focused && activated && rect.intersect(clip).is_positive());
                        if page_idx == 0 { assert!(clip.contains_rect(rect)); }
                        disclosed = name_disclosure(shown, bp.focus.current, toggled);
                        assert_eq!(cursor.map(|c| c.page), Some(page_idx));
                        assert_eq!(disclosed, Some(id), "full name must remain stably open across page {page_idx}");

                        // Frame 2: Expanded card lays out inside unified row.rect and requests reveal if clipped.
                        let active_membership = build_membership(cursor.unwrap(), id, &members, true, &state, lang).unwrap();
                        let expected_lines = active_membership.lines.clone();
                        let mut expanded_hit = None;
                        let mut expand_out = ctx.run_ui(
                            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                            |ui| {
                                bp.focus.begin(ui, None, false);
                                let p = ui.painter().with_clip_rect(clip);
                                let y = clip.top() + content_top - scroller.pos;
                                let Some(row) = card::layout(
                                    &p, pos2(80.0, y), WIDTH, 1.5, 1.5,
                                    caption, &amount, disclosed == Some(id), Some(&active_membership),
                                ) else { return; };
                                let hit = bp.focus.item(ui, id, row.rect, clip, Place::Page);
                                expanded_hit = Some((row.has_membership(), row.is_disclosed(),
                                    row.rect, hit.focused, bp.focus.focused()));
                                if !clip.contains_rect(row.rect) {
                                    bp.focus.moved = true;
                                }
                                card::paint(&p, &row, hit.focused, true, 1.5);
                            },
                        );
                        textures.finish(&mut expand_out);
                        let (has_members, open, rect, focused, target) =
                            expanded_hit.expect("expanded row layout");
                        assert!(has_members && open && focused);
                        assert_eq!(target, Some((rect, Place::Page)));
                        if page_idx == 0 {
                            assert!(rect.bottom() > clip.bottom(), "expanded card starts clipped past clip.bottom()");
                        }
                        if bp.focus.moved {
                            let (r, place) = bp.focus.focused().unwrap();
                            assert_eq!(place, Place::Page);
                            let top = r.top() - (clip.top() - scroller.pos);
                            scroller.reveal(top, top + r.height(), clip.height(), clip.height() * 0.2);
                            scroller.clamp(content_top + r.height() + 400.0, clip.height());
                            scroller.pos = scroller.target;
                        }

                        // Frame 3: After scroll reveal, entire card (full name + membership page) fits in clip.
                        let mut settled_hit = None;
                        let mut settled_out = ctx.run_ui(
                            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                            |ui| {
                                bp.focus.begin(ui, None, false);
                                let p = ui.painter().with_clip_rect(clip);
                                let y = clip.top() + content_top - scroller.pos;
                                let Some(row) = card::layout(
                                    &p, pos2(80.0, y), WIDTH, 1.5, 1.5,
                                    caption, &amount, disclosed == Some(id), Some(&active_membership),
                                ) else { return; };
                                let hit = bp.focus.item(ui, id, row.rect, clip, Place::Page);
                                settled_hit = Some((row.rect, hit.focused, hit.activated));
                                card::paint(&p, &row, hit.focused, true, 1.5);
                            },
                        );
                        textures.with_frame(&mut settled_out, |_, output| {
                            let (revealed_rect, focused, activated) = settled_hit.expect("revealed row layout");
                            assert!(focused && !activated);
                            assert!(clip.contains_rect(revealed_rect), "expanded card must scroll completely into clip");
                            let full_shape = output.shapes.iter().find_map(|shape| match &shape.shape {
                                egui::Shape::Text(t) if t.galley.job.text == caption && !t.galley.elided => Some(shape.clip_rect),
                                _ => None,
                            }).expect("disclosed full name must be painted");
                            assert!(clip.contains_rect(full_shape));
                            for line in &expected_lines {
                                let member_shape = output.shapes.iter().find_map(|shape| match &shape.shape {
                                    egui::Shape::Text(t) if t.galley.job.text == *line && !t.galley.elided => Some(shape.clip_rect),
                                    _ => None,
                                }).expect("membership line must be painted without elision");
                                assert_eq!(member_shape, full_shape, "membership shares the unified card clip");
                            }
                        });
                        assert_eq!(bp.focus.current, Some(id));
                        assert!(bp.store_handoff.is_none());
                        visited.extend(member_page(&members, page_idx).iter().map(|(app, _)| *app));
                    }
                    assert_eq!(visited, (440..453).collect::<Vec<_>>());

                    // 6th A press after page 5/5 cleanly closes both membership and full name.
                    let closed = advance_members(cursor, id, offer, members.len());
                    assert!(closed.is_none());
                    let toggle = disclosure_toggle_for_activation(id, disclosed, closed, true);
                    assert_eq!(name_disclosure(disclosed, bp.focus.current, toggle), None);
                }
            });
        }
    }

    #[test]
    fn w53_editions_identity_hints_distinguish_eur_missing_free_zero_and_non_free_zero() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(720.0, 1400.0));
        let state = state();
        let d = details(42, "USD");
        for lang in i18n::Lang::ALL {
            crate::builtin::with_language(lang, || {
                let copies = [
                    EditionCopy::PriceMissing.text(lang),
                    EditionCopy::CurrencyUnavailable.text(lang),
                    EditionCopy::FreeReadOnly.text(lang),
                    EditionCopy::InspectUnavailable.text(lang),
                ];
                for (i, a) in copies.iter().enumerate() {
                    assert!(!a.trim().is_empty());
                    for b in &copies[i + 1..] {
                        assert_ne!(a, b);
                    }
                }
                assert_eq!(
                    row_price_state(&package(1, Some("EU"), None), "USD", Some(EditionPriceAbsence::CurrencyMismatch)),
                    RowPriceState::CurrencyMismatch
                );
                assert_eq!(
                    row_price_state(&package(2, Some("Missing"), None), "USD", Some(EditionPriceAbsence::Missing)),
                    RowPriceState::Missing
                );
                assert_eq!(
                    row_price_state(&package(3, Some("EU direct"), Some((1999, "EUR"))), "USD", None),
                    RowPriceState::CurrencyMismatch
                );

                let scope = Scope::current(&state, &d, 42, false, 9, 1, lang.steam_name()).unwrap();
                let unavailable_groups = [EditionGroup {
                    key: None,
                    title: None,
                    packages: vec![
                        package(10, Some("EU Offer"), Some((1999, "EUR"))),
                        package(11, Some("Missing Offer"), None),
                    ],
                }];
                let uninspectable = Comparison::from_scoped_reader(scope.clone(), |_, _, _| {
                    Some(unavailable_groups.as_slice())
                }).unwrap();
                assert!(!uninspectable.has_inspectable_row());
                let eur_row_id = scope.row_id(10);
                for notice in [None, Some(eur_row_id)] {
                    let mut out = ctx.run_ui(
                        egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                        |ui| {
                            let mut y = 16.0;
                            let (rows, _) = layout_rows(
                                ui.painter(), &uninspectable, None, notice,
                                20.0, 620.0, 1.0, 1.5, &mut y, None,
                            );
                            assert_eq!(rows.iter().map(|r| r.4.quoted()).collect::<Vec<_>>(), [false, false]);
                            for (_, _, row, _, action, _) in rows {
                                card::paint(ui.painter(), &row, false, action.quoted(), 1.0);
                            }
                        },
                    );
                    textures.with_frame(&mut out, |_, output| {
                        let texts: Vec<_> = output.shapes.iter().filter_map(|s| match &s.shape {
                            egui::Shape::Text(t) if !t.galley.elided => Some(t.galley.job.text.as_str()),
                            _ => None,
                        }).collect();
                        assert!(!texts.iter().any(|txt| txt.contains(inspect_note())), "inspect_note must hide when no rows are inspectable");
                        assert!(texts.iter().any(|txt| txt.contains(EditionCopy::CurrencyUnavailable.text(lang))));
                        assert!(texts.iter().any(|txt| txt.contains(EditionCopy::PriceMissing.text(lang))));
                        assert_eq!(
                            texts.iter().any(|txt| txt.contains(EditionCopy::InspectUnavailable.text(lang))),
                            notice.is_some()
                        );
                        assert!(!texts.iter().any(|txt| txt.contains("EUR") || txt.contains("19.99")));
                    });
                }

                let zero_groups = [EditionGroup {
                    key: None,
                    title: None,
                    packages: vec![
                        package(20, Some("Base Edition"), Some((0, "USD"))),
                        package(21, Some("Paid Expansion"), Some((2499, "USD"))),
                    ],
                }];
                for is_free in [true, false] {
                    let mut cmp = Comparison::from_scoped_reader(scope.clone(), |_, _, _| {
                        Some(zero_groups.as_slice())
                    }).unwrap();
                    cmp.is_free = is_free;
                    assert!(cmp.has_inspectable_row());
                    let mut out = ctx.run_ui(
                        egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                        |ui| {
                            let mut y = 16.0;
                            let (rows, _) = layout_rows(
                                ui.painter(), &cmp, None, None,
                                20.0, 620.0, 1.0, 1.5, &mut y, None,
                            );
                            assert_eq!(rows.iter().map(|r| r.4.quoted()).collect::<Vec<_>>(), [true, true]);
                            for (_, _, row, _, action, _) in rows {
                                card::paint(ui.painter(), &row, false, action.quoted(), 1.0);
                            }
                        },
                    );
                    textures.with_frame(&mut out, |_, output| {
                        let texts: Vec<_> = output.shapes.iter().filter_map(|s| match &s.shape {
                            egui::Shape::Text(t) if !t.galley.elided => Some(t.galley.job.text.as_str()),
                            _ => None,
                        }).collect();
                        assert!(texts.iter().any(|txt| txt.contains(inspect_note())));
                        let zero_text = texts.iter().find(|txt| txt.contains("0.00 USD")).expect("0.00 USD format must remain");
                        let paid_text = texts.iter().find(|txt| txt.contains("24.99 USD")).expect("paid quote must render");
                        assert_eq!(zero_text.contains(EditionCopy::FreeReadOnly.text(lang)), is_free);
                        assert!(!paid_text.contains(EditionCopy::FreeReadOnly.text(lang)));
                    });
                }
            });
        }
    }

    #[test]
    fn w53_editions_non_free_non_payable_retains_readonly_fallback_without_suspend() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(720.0, 900.0));
        let online = state();

        let mut missing_price = details(42, "USD");
        missing_price.price = None;
        missing_price.price_text = None;
        assert!(matches!(
            plan_section(true, &online, &missing_price, 42, false, 9, 1, "english", false),
            SectionPlan::Fallback { reason: EditionCopy::PriceMissing, .. }
        ));

        let mut eur_on_usd_wallet = details(42, "EUR");
        eur_on_usd_wallet.price.as_mut().unwrap().final_ = Some(1999);
        assert!(matches!(
            plan_section(true, &online, &eur_on_usd_wallet, 42, false, 9, 1, "english", false),
            SectionPlan::Fallback { reason: EditionCopy::CurrencyUnavailable, .. }
        ));

        let mut missing_final = details(42, "USD");
        missing_final.price.as_mut().unwrap().final_ = None;
        assert!(matches!(
            plan_section(true, &online, &missing_final, 42, false, 9, 1, "english", false),
            SectionPlan::Fallback { reason: EditionCopy::PriceMissing, .. }
        ));

        let mut free_app = details(42, "USD");
        free_app.is_free = true;
        free_app.price.as_mut().unwrap().final_ = Some(0);
        assert!(matches!(
            plan_section(true, &online, &free_app, 42, false, 9, 1, "english", false),
            SectionPlan::FreeWithoutComparison { .. }
        ));

        assert!(matches!(
            plan_section(true, &online, &missing_price, 43, false, 9, 1, "english", false),
            SectionPlan::Suspend { can_resume: false }
        ));
        assert!(matches!(
            plan_section(true, &online, &missing_price, 42, true, 9, 1, "english", false),
            SectionPlan::Suspend { can_resume: false }
        ));
        assert!(matches!(
            plan_section(false, &online, &missing_price, 42, false, 9, 1, "english", false),
            SectionPlan::Hidden
        ));
        let mut offline = online.clone();
        offline.apply(&client::Event::Link(client::Link::Offline));
        assert!(matches!(
            plan_section(true, &offline, &missing_price, 42, false, 9, 1, "english", false),
            SectionPlan::Suspend { can_resume: true }
        ));

        for lang in i18n::Lang::ALL {
            crate::builtin::with_language(lang, || {
                for reason in [EditionCopy::PriceMissing, EditionCopy::CurrencyUnavailable] {
                    let mut out = ctx.run_ui(
                        egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                        |ui| {
                            let p = ui.painter().with_clip_rect(screen);
                            let mut y = 24.0;
                            paint_fallback(&p, 24.0, 640.0, 1.5, 1.5 * 1.5, reason, lang, &mut y);
                            assert!(y > 24.0 && y < screen.height());
                        },
                    );
                    textures.with_frame(&mut out, |_, output| {
                        let texts: Vec<_> = output.shapes.iter().filter_map(|s| match &s.shape {
                            egui::Shape::Text(t) if !t.galley.elided => Some(t.galley.job.text.as_str()),
                            _ => None,
                        }).collect();
                        let unknown = format!("{}: {}", t!("Price"), t!("Unknown"));
                        assert!(texts.iter().any(|txt| *txt == unknown.as_str()));
                        assert!(texts.iter().any(|txt| *txt == reason.text(lang)));
                        assert!(texts.iter().any(|txt| *txt == quote_note()));
                        assert!(!texts.iter().any(|txt| txt.contains(inspect_note())));
                        assert!(!texts.iter().any(|txt| txt.contains("EUR") || txt.contains("19.99")));
                    });
                }
            });
        }
    }

    #[test]
    fn w53_editions_unmapped_wallet_iso_draws_unverified_copy_not_region_conflict() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(640.0, 360.0));
        let lang = i18n::Lang::English;
        let mut cases = Vec::new();

        crate::builtin::with_language(lang, || {
            for (wallet, market, declared) in [(29, "HK", "HKD"), (16, "KR", "KRW"), (9, "NO", "NOK")] {
                let mut online = state();
                online.wallet = Some((100, wallet));
                let product = details(42, declared);
                assert_eq!(browse_market(&online, 42, false, 9).as_deref(), Some(market));
                assert_eq!(model::currency(wallet).0, "");
                let SectionPlan::Fallback { scope: None, reason } =
                    plan_section(true, &online, &product, 42, false, 9, 1, "english", false)
                else {
                    panic!("an unverified denomination must not expose comparison rows");
                };

                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        let mut y = 24.0;
                        paint_fallback(ui.painter(), 24.0, 560.0, 1.0, 1.5, reason, lang, &mut y);
                        assert!(y > 24.0 && y < screen.height());
                    },
                );
                textures.with_frame(&mut out, |_, output| {
                    let texts: Vec<_> = output.shapes.iter().filter_map(|s| match &s.shape {
                        egui::Shape::Text(t) if !t.galley.elided => Some(t.galley.job.text.clone()),
                        _ => None,
                    }).collect();
                    assert!(texts.iter().any(|s| *s == format!("{}: {}", t!("Price"), t!("Unknown"))));
                    assert!(texts.iter().any(|s| s == quote_note()));
                    assert!(!texts.iter().any(|s| s.contains(declared) || s.contains("99.99") || s.contains(inspect_note())));
                    cases.push((market, reason, texts));
                });
            }

            for (_, reason, texts) in &cases {
                assert_eq!(*reason, EditionCopy::TermsUnknown, "fallbacks: {cases:?}");
                assert!(texts.iter().any(|s| s == EditionCopy::TermsUnknown.text(lang)));
                assert!(!texts.iter().any(|s| s == EditionCopy::CurrencyUnavailable.text(lang)));
            }
        });

        let mut online = state();
        online.wallet = Some((100, 29));
        let mut missing_amount = details(42, "HKD");
        missing_amount.price.as_mut().unwrap().final_ = None;
        assert!(matches!(
            plan_section(true, &online, &missing_amount, 42, false, 9, 1, "english", false),
            SectionPlan::Fallback { scope: None, reason: EditionCopy::PriceMissing, .. }
        ));
    }
}

#[cfg(test)]
mod m56d_projection_tests {
    use super::*;

    #[test]
    fn unseen_discount_refresh_does_not_spend_visible_sibling_or_stale_scroll_contact() {
        let ids = [Id::unique(("edition", 7)), Id::unique(("edition", 8)), Id::unique(("edition", 9))];
        let name = "Language pack extended edition";
        let apps = [(42, "Base".to_owned()), (77, "Extra language pack".to_owned())];
        let terms = DisplayTerms { initial: 3999, discount: 25, apps: &apps, complete: true };
        let repriced = DisplayTerms { discount: 30, ..terms };
        let group = (Some("bundle"), Some("Editions"));
        let q = |idx: usize, price, receipt| quote_witness(ids[idx], group, name, price, false, receipt);
        let before_quote = [
            q(0, RowPriceState::Quoted(1999), None),
            q(1, RowPriceState::Missing, None),
            q(2, RowPriceState::Quoted(2999), Some(DisplayReceipt::Ready(terms))),
        ];
        let after_quote = [
            before_quote[0],
            before_quote[1],
            q(2, RowPriceState::Quoted(2799), Some(DisplayReceipt::Ready(repriced))),
        ];
        assert_ne!(before_quote[2], after_quote[2]);
        let actions = [
            PresentedAction::Read, PresentedAction::Unavailable,
            PresentedAction::Members { offer: member_offer(ids[2], terms), next: None },
        ];
        let rect = |y| Rect::from_min_size(pos2(10.0, y), egui::vec2(280.0, 60.0));
        let rects = [rect(20.0), rect(90.0), rect(160.0)];
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(300.0, 150.0));
        let old = FocusMemo {
            app: 42, visit: 9, ids: ids.to_vec(), actions: actions.to_vec(),
            quotes: before_quote.to_vec(), rects: rects.to_vec(), clip,
            height: 220.0, retired_contact: false, interrupted: false,
        };
        // A hidden discount refresh must not consume the visible base edition's
        // independent confirm or ongoing contact, despite identical provider names.
        assert!(!projection_changed(&old, &ids, &actions, &after_quote, &rects, clip));
        assert!(!focused_action_changed(&old, &ids, &actions, &after_quote, &rects, clip, Some(ids[0])));
        assert_eq!(visible_action_at(&actions, &rects, clip, 1), Some(PresentedAction::Unavailable));
        assert_eq!(visible_action_at(&actions, &rects, clip, 2), None);
        let hidden = FocusMemo { quotes: after_quote.to_vec(), ..old.clone() };
        // Scroll moves the newly repriced edition onto the same screen position
        // as another card: retire old touch, do not spend old A merely on reveal.
        let scrolled = [rect(-120.0), rect(-50.0), rect(20.0)];
        assert!(projection_changed(&hidden, &ids, &actions, &after_quote, &scrolled, clip));
        assert!(focused_action_changed(&hidden, &ids, &actions, &after_quote, &scrolled, clip, Some(ids[2])));
        assert_eq!(visible_action_at(&actions, &scrolled, clip, 2), Some(actions[2]));
        assert_eq!(pointer_fence(false, true, true, false, false), (true, true));
        assert_eq!(pointer_fence(true, false, false, false, true), (true, false));
        assert_eq!(pointer_fence(false, false, true, true, false), (false, false));
        let settled = FocusMemo { rects: scrolled.to_vec(), ..hidden };
        assert!(!projection_changed(&settled, &ids, &actions, &after_quote, &scrolled, clip));
        assert!(!focused_action_changed(&settled, &ids, &actions, &after_quote, &scrolled, clip, Some(ids[2])));
        // A newly visible amount change, with exactly the same actions and
        // geometry, must still fence the stale confirm and contact.
        let mut new_quote = after_quote;
        new_quote[2] = q(2, RowPriceState::Quoted(2599), Some(DisplayReceipt::Ready(repriced)));
        assert!(projection_changed(&settled, &ids, &actions, &new_quote, &scrolled, clip));
        assert!(focused_action_changed(&settled, &ids, &actions, &new_quote, &scrolled, clip, Some(ids[2])));
        assert_eq!(previous_browse_row(ids[2], &ids, &ids[..2]), Some(ids[1]));
    }
}
