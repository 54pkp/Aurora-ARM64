//! Read-only validation for the signed-in player's single current selection.
//! A selection is not a personal catalog and a template name is not a file path.
use super::{LayoutDocument, community};
use model::{AppId, SteamId};
use net::Connection;
use proto::{CMsgProtoBufHeader, CPublishedFileGetDetailsResponse, PublishedFileDetails};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CurrentReadError {
    Offline, Revoked, WrongOwner, NoSelection, WrongTarget, MissingDescriptor,
    Duplicate, Ambiguous, PermissionDenied, Rejected, Transport, Malformed, TooLarge,
    NoDetails, WrongFile, WrongApp, UnprovenOwner, ForeignPrivate, TemplateOnly,
    UnsafeUrl, FetchFailed, InvalidDocument, ConflictingBody,
}

impl CurrentReadError {
    pub fn reason(self) -> &'static str {
        use CurrentReadError::*;
        match self {
            Offline => "Current controller lookup requires an online connection",
            Revoked => "The current controller request was retired",
            WrongOwner => "The current controller response belongs to another account",
            NoSelection => "Steam returned no current controller selection",
            WrongTarget => "No current configuration for this app and controller",
            MissingDescriptor => "The selected configuration has no unambiguous descriptor",
            Duplicate => "Steam returned a duplicate current-configuration row",
            Ambiguous => "Steam returned multiple competing current configurations",
            PermissionDenied => "Permission to read this controller configuration was denied",
            Rejected => "Steam rejected the current controller lookup",
            Transport => "Current controller lookup unavailable",
            Malformed => "Invalid current controller response",
            TooLarge => "Current controller response exceeds its limit",
            NoDetails => "No details for the selected controller file",
            WrongFile => "Details do not identify the selected controller binding",
            WrongApp => "The selected controller file does not belong to this game",
            UnprovenOwner => "The selected file's creator could not be verified",
            ForeignPrivate => "Another player's non-public or unverified layout cannot be previewed",
            TemplateOnly => "A template name was returned without a verified layout body",
            UnsafeUrl => "Untrusted controller layout download address",
            FetchFailed => "The selected controller layout could not be read",
            InvalidDocument => "Invalid current controller layout document",
            ConflictingBody => "The controller layout body conflicts with its selected descriptor",
        }
    }
}

/// The actor supplies the *original* request/epoch/transport/controller guard,
/// not the identity of whoever happens to be signed in at response time.
pub(super) fn access(active: bool, online: bool, actual: SteamId, owner: SteamId) -> Result<(), CurrentReadError> {
    if !active { Err(CurrentReadError::Revoked) }
    else if !online { Err(CurrentReadError::Offline) }
    else if owner == 0 || actual != owner { Err(CurrentReadError::WrongOwner) }
    else { Ok(()) }
}

/// Do not even construct the next request after revocation, and discard a
/// response received during a generation change (including same-owner ABA).
pub(super) async fn guarded<F: std::future::Future>(
    check: &impl Fn() -> Result<(), CurrentReadError>, start: impl FnOnce() -> F,
) -> Result<F::Output, CurrentReadError> {
    check()?;
    let value = start().await;
    check()?;
    Ok(value)
}

// Connection::request_with correlates the target job ID. Never downgrade to
// a non-authenticated UM if the connection changes between admission and send.
pub(super) async fn authenticated<Req: prost::Message, Res: prost::Message + Default>(
    conn: &Connection, owner: SteamId, method: &'static str, request: &Req,
    limit: usize, check: &impl Fn() -> Result<(), CurrentReadError>,
) -> Result<Res, CurrentReadError> {
    let header = CMsgProtoBufHeader { target_job_name: Some(method.into()), ..Default::default() };
    let packet = guarded(check, || conn.request_with(net::emsg::SERVICE_METHOD_CALL_FROM_CLIENT, header, request))
        .await?.map_err(|_| CurrentReadError::Transport)?;
    if packet.emsg != net::emsg::SERVICE_METHOD_RESPONSE ||
        packet.header.target_job_name.as_deref().is_some_and(|n| !n.is_empty() && n != method) {
        return Err(CurrentReadError::Malformed);
    }
    if packet.header.steamid.is_some_and(|id| id != 0 && id != owner) {
        return Err(CurrentReadError::WrongOwner);
    }
    match packet.header.eresult {
        Some(net::eresult::OK) => {}
        Some(net::eresult::ACCESS_DENIED) => return Err(CurrentReadError::PermissionDenied),
        Some(_) => return Err(CurrentReadError::Rejected),
        None => return Err(CurrentReadError::Malformed),
    }
    if packet.body.len() > limit { return Err(CurrentReadError::TooLarge); }
    packet.body().map_err(|_| CurrentReadError::Malformed)
}

fn detail_for(details: &[PublishedFileDetails], id: u64, app: AppId, owner: SteamId)
    -> Result<&PublishedFileDetails, CurrentReadError> {
    use CurrentReadError::*;
    let d = match details {
        [] => return Err(NoDetails),
        [d] => d,
        many if many.iter().all(|d| d.publishedfileid == Some(id)) => return Err(Duplicate),
        _ => return Err(Ambiguous),
    };
    // A denial may intentionally omit all descriptive fields. This is a
    // terminal failure, never evidence of a selection or permission to fetch.
    if id != 0 && d.publishedfileid.is_none_or(|v| v == id)
        && d.result == Some(net::eresult::ACCESS_DENIED as u32) { return Err(PermissionDenied); }
    if id == 0 || d.publishedfileid != Some(id) || d.file_type != Some(community::DETAIL_CONTROLLER_BINDING) { return Err(WrongFile); }
    if d.result != Some(1) || d.banned() || d.incompatible() { return Err(Rejected); }
    if owner == 0 || !d.creator.is_some_and(|creator| creator != 0) { return Err(UnprovenOwner); }
    // No protobuf default for public visibility: absence is *not* evidence of
    // public access. A foreign shared/private/friends/unlisted file is never fetched.
    if d.creator != Some(owner) && d.visibility != Some(0) { return Err(ForeignPrivate); }
    community::download_detail(details, id, Some(app)).ok_or(WrongApp)
}

pub(crate) fn unique_root(text: &str) -> Result<(), CurrentReadError> {
    let root = vdf::parse(text.strip_prefix('\u{feff}').unwrap_or(text)).map_err(|_| CurrentReadError::InvalidDocument)?;
    let mut sections = root.iter().filter(|(key, _)| key.eq_ignore_ascii_case("controller_mappings"));
    if !sections.next().is_some_and(|(_, v)| v.as_obj().is_some()) || sections.next().is_some() {
        return Err(CurrentReadError::ConflictingBody);
    }
    Ok(())
}

/// A stored/current document may omit its controller kind, but an explicit
/// declaration must not depend on which duplicate key a reader picks.
pub(crate) fn declared_controller_kind(
    doc: &LayoutDocument,
) -> Result<Option<&str>, CurrentReadError> {
    let mut declarations = doc
        .mappings()
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case("controller_type"));
    let Some((_, value)) = declarations.next() else {
        return Ok(None);
    };
    if declarations.next().is_some() {
        return Err(CurrentReadError::ConflictingBody);
    }
    value
        .as_str()
        .filter(|kind| !kind.is_empty() && kind.trim() == *kind && !kind.chars().any(char::is_control))
        .map(Some)
        .ok_or(CurrentReadError::ConflictingBody)
}

fn verify_body(doc: &LayoutDocument, id: u64, app: AppId) -> Result<(), CurrentReadError> {
    declared_controller_kind(doc)?;
    // Some real VDFs omit identity fields. In that case provenance is the exact,
    // authorized GetDetails row + its approved URL, never the displayed title.
    for (names, expected) in [
        (&["appid", "app_id"][..], u64::from(app)),
        (&["publishedfileid", "published_file_id"][..], id),
    ] {
        let mut declared = doc.mappings().iter().filter(|(k, _)| names.iter().any(|n| k.eq_ignore_ascii_case(n)));
        if let Some((_, v)) = declared.next() {
            if declared.next().is_some() || v.as_str().and_then(|s| s.parse::<u64>().ok()) != Some(expected) {
                return Err(CurrentReadError::ConflictingBody);
            }
        }
    }
    Ok(())
}

fn verify_length(declared: Option<u64>, actual: usize) -> Result<(), CurrentReadError> {
    // The authenticated descriptor may omit its length. When it supplies one,
    // do not accept a truncated body which happens to remain parseable.
    if declared.is_some_and(|n| n != actual as u64) { return Err(CurrentReadError::ConflictingBody); }
    Ok(())
}

pub(super) async fn published(conn: &Connection, id: u64, app: AppId, owner: SteamId,
    check: &impl Fn() -> Result<(), CurrentReadError>) -> Result<LayoutDocument, CurrentReadError> {
    let response: CPublishedFileGetDetailsResponse = authenticated(conn, owner, "PublishedFile.GetDetails#1",
        &community::details_request(id), 1024 * 1024, check).await?;
    let detail = detail_for(&response.publishedfiledetails, id, app, owner)?;
    if detail.file_size.is_some_and(|n| n > super::MAX_BYTES as u64) { return Err(CurrentReadError::TooLarge); }
    let (text, doc) = community::read_layout_body(detail.file_url(), check).await?;
    verify_length(detail.file_size, text.len())?;
    // LayoutDocument validates the first mappings object. Reject a second root
    // rather than letting a different consumer interpret a second layout.
    unique_root(&text)?;
    check()?;
    verify_body(&doc, id, app)?;
    Ok(doc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use CurrentReadError::*;

    fn row(id: u64, creator: SteamId, visibility: Option<u32>) -> PublishedFileDetails {
        PublishedFileDetails {
            publishedfileid: Some(id), result: Some(1), file_type: Some(12),
            creator: Some(creator), visibility, creator_appid: Some(241100),
            consumer_appid: Some(41), title: Some("Synthetic same title".into()),
            ..Default::default()
        }
    }

    #[test]
    fn w52_descriptor_private_other_unknown_and_incomplete_are_never_content_authority() {
        let owner = model::account_to_steam_id(7);
        let other = model::account_to_steam_id(8);
        let exact = |d: PublishedFileDetails| detail_for(&[d], 9, 41, owner).map(|d| d.publishedfileid());
        assert_eq!(exact(row(9, owner, Some(2))), Ok(9)); // own explicitly selected item
        assert_eq!(exact(row(9, other, Some(0))), Ok(9)); // independently public, not personal
        for visibility in [None, Some(1), Some(2), Some(3), Some(44)] {
            assert_eq!(exact(row(9, other, visibility)), Err(ForeignPrivate));
        }
        assert_eq!(exact(row(9, 0, Some(0))), Err(UnprovenOwner));
        assert_eq!(exact(row(10, owner, Some(0))), Err(WrongFile));
        let mut wrong_app = row(9, owner, Some(0));
        wrong_app.consumer_appid = Some(73);
        assert_eq!(exact(wrong_app), Err(WrongApp));
        let mut untyped = row(9, owner, Some(0));
        untyped.file_type = None;
        assert_eq!(exact(untyped), Err(WrongFile));
        let mut denied = row(9, owner, Some(0));
        denied.result = Some(15);
        assert_eq!(exact(denied), Err(PermissionDenied));
        assert_eq!(exact(PublishedFileDetails { result: Some(15), ..Default::default() }), Err(PermissionDenied));
        let mut rejected = row(9, owner, Some(0));
        rejected.result = Some(2);
        assert_eq!(exact(rejected), Err(Rejected));
    }

    #[test]
    fn w52_descriptor_same_names_repeated_and_competing_details_do_not_pick_the_first() {
        let me = model::account_to_steam_id(7);
        let a = row(9, me, Some(0));
        let b = row(10, me, Some(0));
        let classify = |rows: &[PublishedFileDetails]| detail_for(rows, 9, 41, me).map(|d| d.publishedfileid());
        assert_eq!(classify(&[]), Err(NoDetails));
        assert_eq!(classify(&[a.clone(), a.clone()]), Err(Duplicate));
        assert_eq!(classify(&[a.clone(), b.clone()]), Err(Ambiguous));
        assert_eq!(classify(&[b, a]), Err(Ambiguous));
    }

    #[test]
    fn w52_descriptor_scope_revocation_offline_and_wrong_owner_are_distinct() {
        let me = model::account_to_steam_id(7);
        let other = model::account_to_steam_id(8);
        assert_eq!(access(true, true, me, me), Ok(()));
        assert_eq!(access(false, true, me, me), Err(Revoked)); // same Steam ID after epoch/serial/request change
        assert_eq!(access(true, false, me, me), Err(Offline));
        assert_eq!(access(true, true, other, me), Err(WrongOwner));
    }

    #[tokio::test]
    async fn w52_descriptor_drops_midflight_result_and_never_starts_successor_after_revoke() {
        use std::cell::Cell;
        let generation = Cell::new(13);
        let calls = Cell::new(0);
        let check = || access(generation.get() == 13, true, 7, 7);
        let result = guarded(&check, || async {
            calls.set(calls.get() + 1);
            generation.set(14);
            9u64
        }).await;
        assert_eq!(result, Err(Revoked));
        let next = guarded(&check, || {
            calls.set(calls.get() + 1); // even constructing a new request is forbidden
            std::future::ready(11u64)
        }).await;
        assert_eq!(next, Err(Revoked));
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn w52_current_body_does_not_pick_a_controller_from_ambiguous_metadata() {
        let check = |raw: &str| {
            let text = format!(r#""controller_mappings" {{ "title" "Same" "appid" "41" "publishedfileid" "9" {raw} }}"#);
            let doc = LayoutDocument::parse(&text).map_err(|_| InvalidDocument)?;
            verify_body(&doc, 9, 41)
        };
        assert_eq!(check(""), Ok(())); // no declaration; still needs the authenticated descriptor
        assert_eq!(check(r#""controller_type" "controller_xboxone""#), Ok(()));
        for raw in [
            r#""controller_type" "controller_xboxone" "CONTROLLER_TYPE" "controller_ps5""#,
            r#""controller_type" "controller_ps5" "controller_type" "controller_ps5""#,
            r#""controller_type" """#,
            r#""controller_type" " controller_xboxone ""#,
            r#""controller_type" { "name" "controller_xboxone" }"#,
        ] {
            assert_eq!(check(raw), Err(ConflictingBody), "{raw}");
        }
    }

    #[test]
    fn w52_descriptor_checks_declared_body_ids_not_title_or_a_different_app() {
        let check = |raw: &str| {
            let text = format!(r#""controller_mappings" {{ "title" "Same" {raw} }}"#);
            let doc = LayoutDocument::parse(&text).map_err(|_| InvalidDocument)?;
            verify_body(&doc, 9, 41)
        };
        assert_eq!(verify_length(Some(99), 98), Err(ConflictingBody));
        assert_eq!(verify_length(Some(98), 98), Ok(()));
        assert_eq!(verify_length(None, 98), Ok(()));
        assert_eq!(check(""), Ok(())); // no guessed identity from text
        assert_eq!(check(r#""appid" "41" "publishedfileid" "9""#), Ok(()));
        assert_eq!(check(r#""appid" "42""#), Err(ConflictingBody));
        assert_eq!(check(r#""publishedfileid" "19""#), Err(ConflictingBody));
        assert_eq!(check(r#""appid" "41" "APP_ID" "41""#), Err(ConflictingBody));
        assert_eq!(check(r#""publishedfileid" { }"#), Err(ConflictingBody));
        assert!(LayoutDocument::parse(r#""not_a_layout" { }"#).is_err());
        assert_eq!(unique_root(r#""controller_mappings" {}"#), Ok(()));
        assert_eq!(unique_root(r#""controller_mappings" {} "Controller_Mappings" {}"#), Err(ConflictingBody));
    }

    // The response's published ID and request instance, not its localized
    // title or the previous action-set caption, tie it to the shown controller.
    #[tokio::test]
    async fn m55n_current_same_title_device_and_action_set_change() {
        use std::cell::Cell;
        fn document(kind: &str, id: u64, set: &str) -> LayoutDocument {
            let raw = format!(
                r#""controller_mappings" {{
                    "title" "同名布局" "appid" "41" "published_file_id" "{id}"
                    "controller_type" "{kind}"
                    "actions" {{ "{set}" {{ "title" "同名动作集" }} }}
                    "preset" {{ "name" "{set}" "id" "0" }}
                    "misc_action_set_settings" {{ "cursor_visible_action_set_key" "{set}" }}
                }}"#
            );
            unique_root(&raw).unwrap();
            LayoutDocument::parse(&raw).unwrap()
        }

        let current = Cell::new(11);
        let old = document("controller_xboxone", 9, "Drive");
        let play = document("controller_ps5", 12, "Play");
        let returned = document("controller_xboxone", 15, "Walk");
        assert_eq!(old.title(), play.title());
        assert_eq!(old.title(), returned.title());

        let stopped = guarded(&|| access(current.get() == 11, true, 7, 7), || async {
            current.set(12); // second device selected while the first body was pending
            current.set(13); // back to the same device, with a fresh action-set choice
            verify_body(&old, 9, 41)
        })
        .await;
        assert_eq!(stopped, Err(Revoked));

        assert_eq!(verify_body(&play, 12, 41), Ok(()));
        assert_eq!(declared_controller_kind(&play), Ok(Some("controller_ps5")));
        assert_eq!(play.cursor_action_sets().unwrap().visible.as_deref(), Some("Play"));
        assert_eq!(verify_body(&old, 15, 41), Err(ConflictingBody));

        let accepted = guarded(&|| access(current.get() == 13, true, 7, 7), || async {
            verify_body(&returned, 15, 41)
        })
        .await;
        assert_eq!(accepted, Ok(Ok(())));
        assert_eq!(declared_controller_kind(&returned), Ok(Some("controller_xboxone")));
        assert_eq!(returned.cursor_action_sets().unwrap().visible.as_deref(), Some("Walk"));
    }

    #[test]
    fn m55n_current_missing_metadata_does_not_fill_device_or_action_choice() {
        let text = r#""controller_mappings" {
            "title" "controller_ps5" "appid" "41" "publishedfileid" "12"
            "actions" { "Play" { "title" "Play" } }
            "preset" { "name" "Play" "id" "0" }
            "misc_action_set_settings" { "cursor_visible_action_set_key" "Missing" }
        }"#;
        unique_root(text).unwrap();
        let doc = LayoutDocument::parse(text).unwrap();
        assert_eq!(verify_body(&doc, 12, 41), Ok(())); // verified selection identity, not device proof
        assert_eq!(declared_controller_kind(&doc), Ok(None));
        assert_eq!(doc.editable_action_sets().unwrap()[0].0, "Play");
        assert_eq!(doc.cursor_action_sets().unwrap().visible, None);
    }
}
