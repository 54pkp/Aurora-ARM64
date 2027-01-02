//! Steam Chat's begin, cloud upload, and commit flow. The commit delivers the
//! image to the conversation, so it must not be followed by a text message.

use std::io::{Cursor, Read};
use std::path::Path;
use std::time::Duration;

use image::{ImageFormat, ImageReader};
use model::{SteamId, steam_id_to_account};
use proto::{CEconGetTradeOfferAccessTokenRequest, CEconGetTradeOfferAccessTokenResponse};
use reqwest::{Response, StatusCode, header, multipart::Form};
use serde::{Deserialize, Deserializer};

use crate::{ChatAttachment, ChatRecipient, market::Web};

pub(crate) const HOST: &str = "steam-chat.com";
const ORIGIN: &str = "https://steam-chat.com";
const CHAT_REFERER: &str = "https://steam-chat.com/chat/";
const MAX_IMAGE_BYTES: usize = 30 * 1024 * 1024;

pub(crate) struct ChatImage {
    bytes: Vec<u8>,
    name: String,
    mime: &'static str,
    width: u32,
    height: u32,
    file_id: String,
}

pub(crate) fn read_image(
    attachment: ChatAttachment,
    steam_root: Option<&Path>,
    me: SteamId,
) -> Result<ChatImage, String> {
    let path = match attachment {
        ChatAttachment::Image(path) => path,
        ChatAttachment::LastScreenshot => {
            crate::ingame::last_screenshot(steam_root, steam_id_to_account(me))
                .ok_or("No local screenshots found.")?
                .path
        }
        ChatAttachment::TradeOfferUrl => return Err("Expected an image attachment.".into()),
    };
    let file = std::fs::File::open(&path).map_err(|e| e.to_string())?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_file() {
        return Err("Choose a regular image file.".into());
    }
    let mut bytes = Vec::new();
    file.take((MAX_IMAGE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("image");
    prepare_image(bytes, file_name)
}

fn prepare_image(bytes: Vec<u8>, file_name: &str) -> Result<ChatImage, String> {
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err("Steam Chat images can be up to 30 MiB.".into());
    }
    let reader = ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mime = match reader.format() {
        Some(ImageFormat::Png) => "image/png",
        Some(ImageFormat::Jpeg) => "image/jpeg",
        Some(ImageFormat::Gif) => "image/gif",
        Some(ImageFormat::WebP) => "image/webp",
        _ => return Err("Choose a PNG, JPEG, GIF, or WebP image.".into()),
    };
    let (width, height) = reader.into_dimensions().map_err(|e| e.to_string())?;
    if width == 0 || height == 0 {
        return Err("Choose a valid non-empty image.".into());
    }
    let file_id = auth::random_hex(20);
    let file_name = sanitize_file_name(file_name);
    Ok(ChatImage {
        bytes,
        name: format!("{file_id}_{file_name}"),
        mime,
        width,
        height,
        file_id,
    })
}

fn sanitize_file_name(file_name: &str) -> String {
    let cleaned: String = file_name
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\'))
        .collect();
    let trimmed: String = cleaned.trim().chars().take(160).collect();
    if trimmed.is_empty() || trimmed.chars().all(|c| c == '.') {
        "image".to_string()
    } else {
        trimmed
    }
}

impl ChatImage {
    fn form(&self, web: &Web, language: &str) -> Form {
        Form::new()
            .text("sessionid", web.session_id.clone())
            .text("l", language.to_owned())
            .text("file_name", self.name.clone())
            .text("file_sha", self.file_id.clone())
            .text("file_type", self.mime)
            .text("file_image_width", self.width.to_string())
            .text("file_image_height", self.height.to_string())
    }
}

#[derive(Deserialize)]
struct Begin {
    result: UploadTarget,
    timestamp: serde_json::Value,
    hmac: String,
}

#[derive(Deserialize)]
struct UploadTarget {
    #[serde(deserialize_with = "upload_https")]
    use_https: bool,
    url_host: String,
    url_path: String,
    ugcid: serde_json::Value,
    request_headers: Vec<UploadHeader>,
}

#[derive(Deserialize)]
struct UploadHeader {
    name: String,
    value: String,
}

fn upload_https<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Flag {
        Bool(bool),
        Number(u8),
    }

    match Flag::deserialize(deserializer)? {
        Flag::Bool(flag) => Ok(flag),
        Flag::Number(0) => Ok(false),
        Flag::Number(1) => Ok(true),
        Flag::Number(_) => Err(serde::de::Error::custom("invalid Steam HTTPS flag")),
    }
}

fn decimal(value: &serde_json::Value) -> Result<String, String> {
    let number = match value {
        serde_json::Value::String(s) => s.parse::<u64>().ok(),
        serde_json::Value::Number(n) => n.as_u64(),
        _ => None,
    };
    number
        .map(|n| n.to_string())
        .ok_or("Invalid upload metadata from Steam.".into())
}

/// Delivery outcome, not upload progress. Once a successful PUT has
/// entered commit, absence of a conclusive receipt must not imply "not sent".
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AttachmentDelivery {
    NotSubmitted(String),
    Rejected(String),
    Accepted,
    Unconfirmed,
}

#[derive(Debug, PartialEq, Eq)]
enum CommitOutcome {
    Accepted,
    Rejected(String),
    Unconfirmed,
}

#[derive(Debug, PartialEq, Eq)]
enum CommitIssue {
    Rejected,
    Unconfirmed,
}

/// Each stage is one-shot. A failed PUT still closes the allocated upload
/// with success=0, but that cleanup cannot deliver a message or turn its
/// failure into an uncertain success. Both recipient kinds share this path.
async fn deliver_attachment_once<T, U, B, P, C, PF, CF>(
    recipient: ChatRecipient,
    begin: B,
    put: P,
    commit: C,
) -> AttachmentDelivery
where
    B: std::future::Future<Output = Result<T, String>>,
    P: FnOnce(T) -> PF,
    PF: std::future::Future<Output = (U, Result<(), String>)>,
    C: FnOnce(ChatRecipient, U, bool) -> CF,
    CF: std::future::Future<Output = CommitOutcome>,
{
    let ticket = match begin.await {
        Ok(ticket) => ticket,
        Err(reason) => return AttachmentDelivery::NotSubmitted(reason),
    };
    let (commit_ticket, sent) = put(ticket).await;
    let receipt = commit(recipient, commit_ticket, sent.is_ok()).await;
    if let Err(reason) = sent {
        return AttachmentDelivery::NotSubmitted(reason);
    }
    match receipt {
        CommitOutcome::Accepted => AttachmentDelivery::Accepted,
        CommitOutcome::Rejected(reason) => AttachmentDelivery::Rejected(reason),
        CommitOutcome::Unconfirmed => AttachmentDelivery::Unconfirmed,
    }
}

pub(crate) async fn upload(
    web: &Web,
    recipient: ChatRecipient,
    image: ChatImage,
) -> AttachmentDelivery {
    deliver_attachment_once(
        recipient,
        async move {
            let size = image.bytes.len();
            let response = web
                .http
                .post(format!("{ORIGIN}/chat/beginfileupload/"))
                .header(header::ORIGIN, ORIGIN)
                .header(header::REFERER, CHAT_REFERER)
                .query(&[("l", "english")])
                .multipart(
                    image
                        .form(web, "english")
                        .text("file_size", size.to_string()),
                )
                .send()
                .await
                .map_err(|_| "Couldn't contact Steam Chat.")?;
            let begin = begin_details(response).await?;
            let ugcid = decimal(&begin.result.ugcid)?;
            let timestamp = decimal(&begin.timestamp)?;
            Ok((image, begin, ugcid, timestamp))
        },
        |(mut image, begin, ugcid, timestamp)| async move {
            let sent = put_image(&begin.result, std::mem::take(&mut image.bytes)).await;
            ((image, ugcid, timestamp, begin.hmac), sent)
        },
        |recipient, (image, ugcid, timestamp, hmac), success| async move {
            let commit = image
                .form(web, "english")
                .text("success", if success { "1" } else { "0" })
                .text("ugcid", ugcid)
                .text("timestamp", timestamp)
                .text("hmac", hmac)
                .text("spoiler", "0");
            let commit = match recipient {
                ChatRecipient::Friend(to) => commit.text("friend_steamid", to.to_string()),
                ChatRecipient::Group { group_id, chat_id } => commit
                    .text("chat_group_id", group_id.to_string())
                    .text("chat_id", chat_id.to_string()),
            };
            let response = web
                .http
                .post(format!("{ORIGIN}/chat/commitfileupload/"))
                .header(header::ORIGIN, ORIGIN)
                .header(header::REFERER, CHAT_REFERER)
                .multipart(commit)
                .send()
                .await;
            if !success {
                // Existing success=0 cleanup: ignore its response, retaining
                // the original PUT failure as the definite delivery outcome.
                return CommitOutcome::Unconfirmed;
            }
            let Ok(response) = response else {
                // The request may have reached Steam before the error.
                return CommitOutcome::Unconfirmed;
            };
            if let Some(outcome) = commit_status_outcome(response.status().as_u16()) {
                return outcome;
            }
            commit_body_outcome(response.json::<serde_json::Value>().await.ok())
        },
    ).await
}

/// Explicit client/refusal statuses are a rejection. Timeout/conflict,
/// redirects, unexpected protocol status and server errors do not prove
/// that the server failed to commit an already uploaded attachment.
fn commit_status_outcome(status: u16) -> Option<CommitOutcome> {
    if (200..300).contains(&status) {
        None
    } else if matches!(status, 400 | 401 | 403 | 404 | 405 | 413 | 415 | 422 | 429) {
        Some(CommitOutcome::Rejected(format!("Steam Chat couldn't deliver the attachment (HTTP {status}).")))
    } else {
        Some(CommitOutcome::Unconfirmed)
    }
}

fn commit_body_outcome(body: Option<serde_json::Value>) -> CommitOutcome {
    match body.as_ref().map(verify_commit_response) {
        Some(Ok(())) => CommitOutcome::Accepted,
        Some(Err(CommitIssue::Rejected)) =>
            CommitOutcome::Rejected("Steam Chat rejected the attachment.".into()),
        Some(Err(CommitIssue::Unconfirmed)) | None => CommitOutcome::Unconfirmed,
    }
}

fn verify_commit_response(body: &serde_json::Value) -> Result<(), CommitIssue> {
    match body.get("success") {
        Some(serde_json::Value::Bool(true)) => Ok(()),
        Some(serde_json::Value::Bool(false)) => Err(CommitIssue::Rejected),
        Some(serde_json::Value::Number(n)) if n.as_u64() == Some(1) => Ok(()),
        Some(serde_json::Value::Number(n)) if n.as_u64() == Some(0) => Err(CommitIssue::Rejected),
        // Unsupported success encodings or missing fields are not acceptance,
        // but neither are they an explicit server refusal.
        _ => Err(CommitIssue::Unconfirmed),
    }
}

async fn begin_details(response: Response) -> Result<Begin, String> {
    let status = response.status();
    if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        return Err(format!(
            "Steam Chat rejected the upload session ({status})."
        ));
    }
    if !status.is_success() {
        return Err(format!("Steam Chat couldn't start the upload ({status})."));
    }
    response
        .json()
        .await
        .map_err(|_| "Steam Chat returned an invalid upload response.".into())
}

fn storage_url(target: &UploadTarget) -> Result<reqwest::Url, String> {
    if !target.use_https
        || target.url_host.is_empty()
        || target.url_host.chars().any(char::is_whitespace)
        || target.url_host.contains(['/', '\\', '?', '#', '@'])
        || !target.url_path.starts_with('/')
        || target.url_path.starts_with("//")
    {
        return Err("Steam Chat returned an invalid storage URL.".into());
    }
    let url = reqwest::Url::parse(&format!("https://{}{}", target.url_host, target.url_path))
        .map_err(|_| "Steam Chat returned an invalid storage URL.")?;
    if url.scheme() != "https" || url.host_str().is_none() {
        return Err("Steam Chat returned an invalid storage URL.".into());
    }
    Ok(url)
}

async fn put_image(target: &UploadTarget, bytes: Vec<u8>) -> Result<(), String> {
    let url = storage_url(target)?;
    // Storage uses its own signed headers. Keep it separate from the Steam login session.
    let storage = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| e.to_string())?;
    let mut request = storage.put(url).body(bytes);
    for h in &target.request_headers {
        if !h.name.eq_ignore_ascii_case("host") && !h.name.eq_ignore_ascii_case("content-length") {
            request = request.header(h.name.as_str(), h.value.as_str());
        }
    }
    let response = request
        .send()
        .await
        .map_err(|_| "Couldn't upload the image to Steam storage.")?;
    if !response.status().is_success() {
        return Err(format!(
            "Steam storage rejected the upload ({}).",
            response.status()
        ));
    }
    Ok(())
}

pub(crate) async fn trade_offer_url(conn: &net::Connection, me: SteamId) -> Result<String, String> {
    let response: CEconGetTradeOfferAccessTokenResponse = conn
        .call(
            "Econ.GetTradeOfferAccessToken#1",
            &CEconGetTradeOfferAccessTokenRequest::default(),
        )
        .await
        .map_err(|e| e.to_string())?;
    let token = response.trade_offer_access_token();
    if token.is_empty() {
        return Err("Steam didn't return a trade offer token.".into());
    }
    Ok(format!(
        "https://steamcommunity.com/tradeoffer/new/?partner={}&token={}",
        steam_id_to_account(me),
        crate::market::encode(token),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_large_steam_upload_ids_exact() {
        assert_eq!(
            decimal(&serde_json::json!("18446744073709551615")).unwrap(),
            "18446744073709551615"
        );
        assert_eq!(
            decimal(&serde_json::json!(u64::MAX)).unwrap(),
            "18446744073709551615"
        );
        assert!(decimal(&serde_json::json!(1.5)).is_err());
    }

    #[test]
    fn accepts_boolean_and_numeric_upload_https_flags() {
        for flag in [serde_json::json!(true), serde_json::json!(1)] {
            let begin: Begin = serde_json::from_value(serde_json::json!({
                "result": {
                    "use_https": flag,
                    "url_host": "storage.example",
                    "url_path": "/image",
                    "ugcid": "18446744073709551615",
                    "request_headers": [{"name": "content-type", "value": "image/png"}]
                },
                "timestamp": 123,
                "hmac": "signature"
            }))
            .unwrap();

            assert!(begin.result.use_https);
            assert_eq!(decimal(&begin.result.ugcid).unwrap(), u64::MAX.to_string());
        }
    }

    fn tiny_gif() -> Vec<u8> {
        let mut encoded = Vec::new();
        image::codecs::gif::GifEncoder::new(&mut encoded)
            .encode(&[0, 0, 0, 255], 1, 1, image::ExtendedColorType::Rgba8)
            .unwrap();
        encoded
    }

    #[test]
    fn detects_gif_from_bytes_regardless_of_name() {
        let encoded = tiny_gif();
        let image = prepare_image(encoded.clone(), "test.png").unwrap();
        assert_eq!(image.mime, "image/gif");
        assert_eq!((image.width, image.height), (1, 1));
        assert_eq!(image.bytes, encoded);
        assert!(prepare_image(b"not an image".to_vec(), "test.png").is_err());
    }

    #[test]
    fn read_image_rejects_directory() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_image(ChatAttachment::Image(dir.path().to_path_buf()), None, 0).is_err());
    }

    #[test]
    fn prepare_image_falls_back_for_empty_or_invalid_file_names() {
        let gif = tiny_gif();
        for bad_name in ["", "\x00\r\n\t", "   ", "/", "\\", "/\\", ".", "..", "../.."] {
            let image = prepare_image(gif.clone(), bad_name).unwrap();
            assert_eq!(image.name, format!("{}_image", image.file_id));
        }
        let sanitized = prepare_image(gif, "dir/sub\\pic\n.gif").unwrap();
        assert_eq!(sanitized.name, format!("{}_dirsubpic.gif", sanitized.file_id));
    }

    #[test]
    fn prepare_image_rejects_zero_dimensions() {
        for (w, h) in [(0u16, 0u16), (0, 1), (1, 0)] {
            let mut gif = tiny_gif();
            gif[6..8].copy_from_slice(&w.to_le_bytes());
            gif[8..10].copy_from_slice(&h.to_le_bytes());
            assert!(prepare_image(gif, "zero.gif").is_err());
        }
    }

    #[test]
    fn storage_url_rejects_empty_whitespace_host_and_double_slash_path() {
        let make_target = |use_https: bool, url_host: &str, url_path: &str| UploadTarget {
            use_https,
            url_host: url_host.to_string(),
            url_path: url_path.to_string(),
            ugcid: serde_json::json!("1"),
            request_headers: Vec::new(),
        };

        let valid = storage_url(&make_target(true, "storage.example", "/image")).unwrap();
        assert_eq!(valid.as_str(), "https://storage.example/image");

        for target in [
            make_target(false, "storage.example", "/image"),
            make_target(true, "", "/image"),
            make_target(true, "", "//evil.example/image"),
            make_target(true, "   ", "/image"),
            make_target(true, "storage.example ", "/image"),
            make_target(true, "storage\texample", "/image"),
            make_target(true, "storage.example", "//evil.example/image"),
            make_target(true, "storage.example", "image"),
        ] {
            assert!(storage_url(&target).is_err());
        }
    }

    #[test]
    fn w53_attachment_commit_unknown_never_claims_not_sent_or_retries() {
        use std::cell::RefCell;
        use std::future::{Future, ready};
        use std::task::{Context, Poll, Waker};

        #[derive(Clone, Copy)]
        enum Response {
            // Entered the commit transport, but no complete response arrived.
            NoResponse,
            Reply(u16, Option<&'static [u8]>),
        }
        #[derive(Debug, PartialEq, Eq)]
        enum Stage { Begin, Put, Commit(ChatRecipient, bool) }

        fn immediate<F: Future>(future: F) -> F::Output {
            let mut future = std::pin::pin!(future);
            match future.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
                Poll::Ready(result) => result,
                Poll::Pending => panic!("pure synthetic transport must complete immediately"),
            }
        }

        // Dummy status/body metadata only, no images, URLs, headers or
        // network. Every scenario drives the production one-shot stage flow.
        for recipient in [ChatRecipient::Friend(17), ChatRecipient::Group { group_id: 4, chat_id: 9 }] {
            let run = |begin_error: Option<&str>, put_error: Option<&str>, response: Response| {
                let calls = RefCell::new(Vec::new());
                let outcome = immediate(deliver_attachment_once(
                    recipient,
                    async {
                        calls.borrow_mut().push(Stage::Begin);
                        begin_error.map_or(Ok(()), |reason| Err(reason.to_owned()))
                    },
                    |()| {
                        calls.borrow_mut().push(Stage::Put);
                        ready(((), put_error.map_or(Ok(()), |reason| Err(reason.to_owned()))))
                    },
                    |to, (), success| {
                        calls.borrow_mut().push(Stage::Commit(to, success));
                        // Deliberately allow even a positive cleanup receipt
                        // here: the production stage outcome must still retain
                        // the original failed PUT and never claim acceptance.
                        ready(match response {
                            Response::NoResponse => CommitOutcome::Unconfirmed,
                            Response::Reply(status, body) => commit_status_outcome(status)
                                .unwrap_or_else(|| commit_body_outcome(body.and_then(|b| serde_json::from_slice(b).ok()))),
                        })
                    },
                ));
                (outcome, calls.into_inner())
            };

            for pre_submit in ["expired begin", "begin transport timeout", "invalid begin metadata"] {
                let (outcome, calls) = run(Some(pre_submit), None, Response::NoResponse);
                assert_eq!(outcome, AttachmentDelivery::NotSubmitted(pre_submit.into()));
                assert_eq!(calls, vec![Stage::Begin]);
            }
            for close in [Response::NoResponse, Response::Reply(200, Some(br#"{"success":true}"#))] {
                let (outcome, calls) = run(None, Some("PUT failed"), close);
                assert_eq!(outcome, AttachmentDelivery::NotSubmitted("PUT failed".into()));
                assert_eq!(calls, vec![Stage::Begin, Stage::Put, Stage::Commit(recipient, false)]);
            }

            for (response, expected) in [
                (Response::Reply(200, Some(br#"{"success":true}"#)), AttachmentDelivery::Accepted),
                (Response::Reply(200, Some(br#"{"success":1}"#)), AttachmentDelivery::Accepted),
                (Response::Reply(200, Some(br#"{"success":false}"#)), AttachmentDelivery::Rejected("Steam Chat rejected the attachment.".into())),
                (Response::Reply(200, Some(br#"{"success":0}"#)), AttachmentDelivery::Rejected("Steam Chat rejected the attachment.".into())),
                (Response::Reply(401, None), AttachmentDelivery::Rejected("Steam Chat couldn't deliver the attachment (HTTP 401).".into())),
                (Response::Reply(403, None), AttachmentDelivery::Rejected("Steam Chat couldn't deliver the attachment (HTTP 403).".into())),
                (Response::NoResponse, AttachmentDelivery::Unconfirmed), // send error, disconnect/body arrival not proved
                (Response::Reply(200, None), AttachmentDelivery::Unconfirmed), // body read timeout/truncation
                (Response::Reply(204, Some(b"")), AttachmentDelivery::Unconfirmed),
                (Response::Reply(200, Some(b"")), AttachmentDelivery::Unconfirmed),
                (Response::Reply(200, Some(b"not-json")), AttachmentDelivery::Unconfirmed),
                (Response::Reply(200, Some(br#"{"success":"#)), AttachmentDelivery::Unconfirmed),
                (Response::Reply(200, Some(br#"{}"#)), AttachmentDelivery::Unconfirmed),
                (Response::Reply(200, Some(br#"{"success":null}"#)), AttachmentDelivery::Unconfirmed),
                (Response::Reply(200, Some(br#"{"success":2}"#)), AttachmentDelivery::Unconfirmed),
                (Response::Reply(200, Some(br#"{"success":"1"}"#)), AttachmentDelivery::Unconfirmed),
                (Response::Reply(408, None), AttachmentDelivery::Unconfirmed),
                (Response::Reply(409, None), AttachmentDelivery::Unconfirmed),
                (Response::Reply(500, None), AttachmentDelivery::Unconfirmed),
                (Response::Reply(500, Some(br#"{"success":true}"#)), AttachmentDelivery::Unconfirmed),
                (Response::Reply(403, Some(br#"{"success":true}"#)), AttachmentDelivery::Rejected("Steam Chat couldn't deliver the attachment (HTTP 403).".into())),
                (Response::Reply(503, None), AttachmentDelivery::Unconfirmed),
            ] {
                let (outcome, calls) = run(None, None, response);
                assert_eq!(outcome, expected);
                assert_eq!(calls, vec![Stage::Begin, Stage::Put, Stage::Commit(recipient, true)]);
            }
        }
    }


    // Drive genuine Pending -> Ready/drop through the production upload state
    // machine; no network, filesystem files, or runtime timers are needed.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum LifecycleStage {
        Put(u8),
        Commit(ChatRecipient, u8, bool),
    }

    struct StageResource<'a>(u8, &'a std::cell::RefCell<Vec<u8>>);

    impl Drop for StageResource<'_> {
        fn drop(&mut self) {
            self.1.borrow_mut().push(self.0);
        }
    }

    #[test]
    fn canceled_pending_put_releases_local_resource_without_commit() {
        use std::cell::RefCell;
        use std::future::{Future, pending, ready};
        use std::task::{Context, Poll, Waker};

        let dropped = RefCell::new(Vec::new());
        let stages = RefCell::new(Vec::new());
        let mut cx = Context::from_waker(Waker::noop());
        let friend = ChatRecipient::Friend(17);
        let group = ChatRecipient::Group { group_id: 4, chat_id: 9 };
        for (old, new) in [(friend, group), (group, friend)] {
            let mut first = Box::pin(deliver_attachment_once(
                old,
                ready(Ok(StageResource(1, &dropped))),
                |file| {
                    stages.borrow_mut().push(LifecycleStage::Put(file.0));
                    async move {
                        // Keep the fixture live across the pending boundary,
                        // as a PUT owns the payload while its future is live.
                        pending::<()>().await;
                        drop(file);
                        (1, Ok(()))
                    }
                },
                |recipient, ticket, success| {
                    stages.borrow_mut().push(LifecycleStage::Commit(recipient, ticket, success));
                    ready(CommitOutcome::Accepted)
                },
            ));
            assert!(first.as_mut().poll(&mut cx).is_pending());
            assert!(!dropped.borrow().contains(&1));
            drop(first);
            assert_eq!(*dropped.borrow(), [1]);
            assert_eq!(*stages.borrow(), [LifecycleStage::Put(1)]);

            // A new explicit attempt works independently, never reuses the
            // old resource, and commits solely to the newly confirmed target.
            let mut next = Box::pin(deliver_attachment_once(
                new,
                ready(Ok(StageResource(2, &dropped))),
                |file| {
                    stages.borrow_mut().push(LifecycleStage::Put(file.0));
                    drop(file);
                    ready((2, Ok(())))
                },
                |recipient, ticket, success| {
                    stages.borrow_mut().push(LifecycleStage::Commit(recipient, ticket, success));
                    ready(CommitOutcome::Accepted)
                },
            ));
            assert_eq!(next.as_mut().poll(&mut cx), Poll::Ready(AttachmentDelivery::Accepted));
            assert_eq!(*dropped.borrow(), [1, 2]);
            assert_eq!(*stages.borrow(), [
                LifecycleStage::Put(1),
                LifecycleStage::Put(2),
                LifecycleStage::Commit(new, 2, true),
            ]);
            dropped.borrow_mut().clear();
            stages.borrow_mut().clear();
        }
    }

    #[test]
    fn delayed_old_cleanup_or_commit_does_not_touch_fresh_attempt() {
        use std::cell::{Cell, RefCell};
        use std::future::{Future, poll_fn, ready};
        use std::task::{Context, Poll, Waker};

        let friend = ChatRecipient::Friend(17);
        let group = ChatRecipient::Group { group_id: 4, chat_id: 9 };
        for (old, new) in [(friend, group), (group, friend)] {
            for put_ok in [false, true] {
                let settle = Cell::new(false);
                let dropped = RefCell::new(Vec::new());
                let stages = RefCell::new(Vec::new());
                let mut cx = Context::from_waker(Waker::noop());
                let mut first = Box::pin(deliver_attachment_once(
                    old,
                    ready(Ok(())),
                    |()| {
                        stages.borrow_mut().push(LifecycleStage::Put(1));
                        let sent = if put_ok { Ok(()) } else { Err("expired PUT".to_owned()) };
                        ready((StageResource(1, &dropped), sent))
                    },
                    |recipient, ticket, success| {
                        stages.borrow_mut().push(LifecycleStage::Commit(recipient, ticket.0, success));
                        let settle = &settle;
                        async move {
                            let status = poll_fn(|_| {
                                if !settle.get() {
                                    return Poll::Pending;
                                }
                                // Success=0 cleanup is not delivery, even if
                                // its late receipt looks positive.
                                Poll::Ready(if success {
                                    CommitOutcome::Unconfirmed
                                } else {
                                    CommitOutcome::Accepted
                                })
                            }).await;
                            drop(ticket);
                            status
                        }
                    },
                ));
                for _ in 0..2 {
                    assert!(first.as_mut().poll(&mut cx).is_pending());
                    assert!(dropped.borrow().is_empty());
                    assert_eq!(*stages.borrow(), [
                        LifecycleStage::Put(1),
                        LifecycleStage::Commit(old, 1, put_ok),
                    ]);
                }

                let mut next = Box::pin(deliver_attachment_once(
                    new,
                    ready(Ok(())),
                    |()| {
                        stages.borrow_mut().push(LifecycleStage::Put(2));
                        ready((StageResource(2, &dropped), Ok(())))
                    },
                    |recipient, ticket, success| {
                        stages.borrow_mut().push(LifecycleStage::Commit(recipient, ticket.0, success));
                        drop(ticket);
                        ready(CommitOutcome::Accepted)
                    },
                ));
                assert_eq!(next.as_mut().poll(&mut cx), Poll::Ready(AttachmentDelivery::Accepted));
                assert_eq!(*dropped.borrow(), [2]);

                settle.set(true);
                let outcome = if put_ok {
                    AttachmentDelivery::Unconfirmed
                } else {
                    AttachmentDelivery::NotSubmitted("expired PUT".into())
                };
                assert_eq!(first.as_mut().poll(&mut cx), Poll::Ready(outcome));
                assert_eq!(*dropped.borrow(), [2, 1]);
                assert_eq!(*stages.borrow(), [
                    LifecycleStage::Put(1),
                    LifecycleStage::Commit(old, 1, put_ok),
                    LifecycleStage::Put(2),
                    LifecycleStage::Commit(new, 2, true),
                ]);
            }
        }
    }


    #[test]
    fn w53z_failed_preparation_and_late_begin_do_not_reuse_replaced_selection() {
        use std::cell::{Cell, RefCell};
        use std::future::{Future, poll_fn, ready};
        use std::task::{Context, Poll, Waker};

        #[derive(Debug, PartialEq, Eq)]
        enum Stage {
            Begin(ChatRecipient, String),
            Put(String),
            Commit(ChatRecipient, String, bool),
        }
        let friend = ChatRecipient::Friend(17);
        let group = ChatRecipient::Group { group_id: 4, chat_id: 9 };
        for (old, new) in [(friend, group), (group, friend)] {
            for revoke in [false, true] {
                let temp = tempfile::tempdir().unwrap();
                let path = temp.path().join("synthetic-selection.gif");
                let old_bytes = tiny_gif();
                std::fs::write(&path, &old_bytes).unwrap();
                let old_image = read_image(ChatAttachment::Image(path.clone()), None, 0).unwrap();
                assert_eq!(old_image.bytes, old_bytes);
                let old_id = old_image.file_id.clone();
                let old_name = old_image.name.clone();
                let dropped = RefCell::new(Vec::new());
                let calls = RefCell::new(Vec::new());
                let settle = Cell::new(false);
                let mut cx = Context::from_waker(Waker::noop());
                // Model only the allocated local payload, not a network request.
                let old_payload = (old_image, StageResource(1, &dropped));
                let mut first = Box::pin(deliver_attachment_once(
                    old,
                    async {
                        calls.borrow_mut().push(Stage::Begin(old, old_id.clone()));
                        let payload = old_payload;
                        poll_fn(|_| {
                            if settle.get() { Poll::Ready(()) } else { Poll::Pending }
                        }).await;
                        drop(payload);
                        Err::<(ChatImage, StageResource<'_>), _>("old begin refused".to_owned())
                    },
                    |(image, resource)| {
                        calls.borrow_mut().push(Stage::Put(image.file_id.clone()));
                        ready(((image, resource), Ok(())))
                    },
                    |to, (image, resource), success| {
                        calls.borrow_mut().push(Stage::Commit(to, image.file_id, success));
                        drop(resource);
                        ready(CommitOutcome::Accepted)
                    },
                ));
                assert!(first.as_mut().poll(&mut cx).is_pending());
                assert!(first.as_mut().poll(&mut cx).is_pending());
                assert!(dropped.borrow().is_empty());
                assert_eq!(*calls.borrow(), [Stage::Begin(old, old_id.clone())]);

                // The exact same filename now fails preparation; it cannot
                // borrow the old prepared payload merely because the path matches.
                std::fs::write(&path, b"synthetic invalid image").unwrap();
                assert!(read_image(ChatAttachment::Image(path.clone()), None, 0).is_err());
                assert_eq!(*calls.borrow(), [Stage::Begin(old, old_id.clone())]);

                // A later independently selected in-memory image has new bytes
                // and a new upload identity, despite the identical filename.
                let mut fresh_bytes = Vec::new();
                image::codecs::gif::GifEncoder::new(&mut fresh_bytes)
                    .encode(&[255, 0, 0, 255, 0, 255, 0, 255], 2, 1, image::ExtendedColorType::Rgba8)
                    .unwrap();
                std::fs::write(&path, &fresh_bytes).unwrap();
                let fresh = read_image(ChatAttachment::Image(path), None, 0).unwrap();
                assert_eq!(fresh.bytes, fresh_bytes);
                assert_eq!((fresh.width, fresh.height), (2, 1));
                assert_ne!(fresh.bytes, old_bytes);
                assert_ne!(fresh.file_id, old_id, "each prepared selection needs an independent identity");
                assert_ne!(fresh.name, old_name);
                let fresh_id = fresh.file_id.clone();

                // A revoked pending begin releases its local payload before
                // the fresh attempt. A delayed failure is instead allowed to
                // settle after the new independent attempt has completed.
                let mut first = Some(first);
                if revoke {
                    drop(first.take());
                    assert_eq!(*dropped.borrow(), [1]);
                }
                let mut next = Box::pin(deliver_attachment_once(
                    new,
                    async {
                        calls.borrow_mut().push(Stage::Begin(new, fresh_id.clone()));
                        Ok((fresh, StageResource(2, &dropped)))
                    },
                    |(image, resource)| {
                        calls.borrow_mut().push(Stage::Put(image.file_id.clone()));
                        assert_eq!(image.bytes, fresh_bytes);
                        ready(((image, resource), Ok(())))
                    },
                    |to, (image, resource), success| {
                        calls.borrow_mut().push(Stage::Commit(to, image.file_id, success));
                        drop(resource);
                        ready(CommitOutcome::Accepted)
                    },
                ));
                assert_eq!(next.as_mut().poll(&mut cx), Poll::Ready(AttachmentDelivery::Accepted));
                assert_eq!(*dropped.borrow(), if revoke { vec![1, 2] } else { vec![2] });
                drop(next);
                settle.set(true);
                if let Some(mut first) = first {
                    assert_eq!(first.as_mut().poll(&mut cx), Poll::Ready(
                        AttachmentDelivery::NotSubmitted("old begin refused".into())
                    ));
                    assert_eq!(*dropped.borrow(), [2, 1]);
                }
                assert_eq!(*calls.borrow(), [
                    Stage::Begin(old, old_id.clone()),
                    Stage::Begin(new, fresh_id.clone()),
                    Stage::Put(fresh_id.clone()),
                    Stage::Commit(new, fresh_id, true),
                ]);
            }
        }
    }

    #[test]
    fn verify_commit_response_accepts_only_true_or_one() {
        for ok in [
            serde_json::json!({"success": true}),
            serde_json::json!({"success": 1}),
        ] {
            assert!(verify_commit_response(&ok).is_ok());
        }
        for bad in [
            serde_json::json!({"success": false}),
            serde_json::json!({"success": 0}),
            serde_json::json!({"success": 2}),
            serde_json::json!({"success": 15}),
            serde_json::json!({"success": -1}),
            serde_json::json!({"success": null}),
            serde_json::json!({}),
        ] {
            assert!(verify_commit_response(&bad).is_err());
        }
    }
}
