//! Read-only inventory. Advertised colorops are a prerequisite, never
//! evidence that the driver can allocate them with a given framebuffer.
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::{self, Read};
use std::process::Stdio;
use std::time::Duration;

mod lut;

use crate::bigpicture::system::display_ergonomics::ManagedHdrMappingId;

/// Phase-1 managed runtime mapping IDs map strictly to the two embedded,
/// SHA-256-pinned G22 tables built into the paired wlroots patch. Custom
/// EV/mid/sat/shoulder vectors remain offline/preview-only and never grant
/// runtime activation or persistence.
#[allow(dead_code)]
pub(crate) fn reviewed_g22_mapping_token(id: ManagedHdrMappingId) -> &'static str {
    match id {
        ManagedHdrMappingId::Stock => lut::tuning::Tuning::REVIEWED_STOCK_ID,
        ManagedHdrMappingId::SoftHighlights => lut::tuning::Tuning::REVIEWED_SOFT_ID,
    }
}

#[allow(dead_code)]
pub(crate) fn reviewed_g22_mapping_digest(id: ManagedHdrMappingId) -> &'static str {
    match id {
        ManagedHdrMappingId::Stock => lut::tuning::Tuning::REVIEWED_STOCK_DIGEST,
        ManagedHdrMappingId::SoftHighlights => lut::tuning::Tuning::REVIEWED_SOFT_DIGEST,
    }
}

#[allow(dead_code)]
pub(crate) fn reviewed_g22_mapping_from_token(token: &str) -> Option<ManagedHdrMappingId> {
    let expected = ManagedHdrMappingId::from_token(token)?;
    let parsed = lut::tuning::Tuning::parse(token).ok()?;
    let reviewed = parsed.reviewed_builtin_id()?;
    (reviewed == reviewed_g22_mapping_token(expected)).then_some(expected)
}

// These entry points consume no account settings and never open DRM.
// The binary is a pair of colorop DATA payloads, not a calibration file.
pub(super) fn model() -> super::Result<()> {
    use lut::{Method, Tables};
    let mut results = serde_json::Map::new();
    for (name, method) in [("uniform", Method::Uniform), ("neutral", Method::Neutral)] {
        let table = Tables::build(100., 650., method).ok_or("bad panel model")?;
        let s = table.stats();
        results.insert(
            name.to_owned(),
            serde_json::json!({
                "bytes":table.bytes().len(),
                "gray_levels":4097, "gray_error":s.gray, "gray_tint":s.tint, "reversals":s.reversal,
                "colors":s.colors,"max_rgb_error":s.max_rgb,"worst_rgb":s.worst,"p99_rgb_error":s.p99
            }),
        );
    }
    let data = serde_json::json!({
        "scope":"model","physical":null,"encoding":"native_gamma22",
        "peak_nits":650,"white_nits":100,"entries":[lut::IGC,lut::EDGE.pow(3)],
        "precision_assumption":[12,10],"methods":results
    });
    println!("{data}");
    Ok(())
}

pub(super) fn stream(method: &std::ffi::OsStr) -> super::Result<()> {
    use std::io::{IsTerminal, Write};
    // The existing uniform/neutral exports are native gamma-2.2, not PQ.
    if method == std::ffi::OsStr::new("dsi650-pq") {
        if !dsi_hdr_requested() {
            return Err("DSI HDR experiment not selected".into());
        }
        let mut out = io::stdout().lock();
        if out.is_terminal() {
            return Err("binary tables require a file or pipe".into());
        }
        let tables = lut::Tables::build(100., 650., lut::Method::Uniform).ok_or("invalid DSI model")?;
        let (shaper, cube) = tables.dsi650_pq_payloads().ok_or("invalid DSI LUT pair")?;
        out.write_all(&shaper)?;
        out.write_all(&cube)?;
        out.flush()?;
        return Ok(());
    }
    // The native panel exports are explicit SOURCE fits only. They have no
    // runtime activation side effect and are never standard PQ-output LUTs.
    let name = method.to_str().unwrap_or("");
    let tuned = name.starts_with("g22-auto:").then(|| lut::tuning::Tuning::parse(name)).transpose()?;
    let source = lut::native::Source::parse(name);
    if tuned.is_some() || source.is_some() {
        if !dsi_native_hdr_requested() {
            return Err("native DSI HDR experiment not selected, or standard PQ gate conflicts".into());
        }
        let mut out = io::stdout().lock();
        if out.is_terminal() {
            return Err("binary tables require a file or pipe".into());
        }
        let bytes = match (source, tuned) {
            (Some(src), None) => lut::native::payload(src),
            (None, Some(t)) => lut::Tables::tuned_bytes(t).ok_or("invalid native G22 model")?,
            _ => return Err("ambiguous native export method".into()),
        };
        out.write_all(&bytes)?;
        out.flush()?;
        return Ok(());
    }
    let kind = match method.to_str() {
        Some("uniform") => lut::Method::Uniform,
        Some("neutral") => lut::Method::Neutral,
        _ => return Err("expected uniform, neutral, dsi650-pq, srgb-to-native, g22-709-to-native, pq2020-to-native or g22-auto:<preset>".into()),
    };
    let mut out = io::stdout().lock();
    if out.is_terminal() {
        return Err("binary tables require a file or pipe".into());
    }
    let table = lut::Tables::build(100., 650., kind).ok_or("bad panel model")?;
    out.write_all(&table.bytes())?;
    out.flush()?;
    Ok(())
}

pub(crate) fn dsi_hdr_configured(gate: Option<&str>, peak: Option<&str>) -> bool {
    gate == Some("1") && peak == Some("650")
}

// Distinct experiment selection. Setting both gates does not select either
// output encoding; explicit native intent never relaxes the older PQ gate.
fn dsi_standard_exclusive(standard: Option<&str>, native: Option<&str>, peak: Option<&str>) -> bool {
    native != Some("1") && dsi_hdr_configured(standard, peak)
}

fn dsi_native_hdr_configured(native: Option<&str>, standard: Option<&str>, peak: Option<&str>) -> bool {
    native == Some("1") && standard != Some("1") && peak == Some("650")
}

pub(crate) fn dsi_hdr_requested() -> bool {
    dsi_standard_exclusive(std::env::var("WLR_ODIN_DSI_HDR").ok().as_deref(),
        std::env::var("WLR_ODIN_DSI_NATIVE_HDR").ok().as_deref(),
        std::env::var("ARMADA_HDR_NITS").ok().as_deref())
}

// Offline export authorization only; does not prove connector or source.
fn dsi_native_hdr_requested() -> bool {
    dsi_native_hdr_configured(std::env::var("WLR_ODIN_DSI_NATIVE_HDR").ok().as_deref(),
        std::env::var("WLR_ODIN_DSI_HDR").ok().as_deref(),
        std::env::var("ARMADA_HDR_NITS").ok().as_deref())
}

const MAX_BYTES: usize = 256 * 1024;
const ATOMIC: u32 = 1 << 31;
const OBJECT: u32 = 64;
const IMMUTABLE: u32 = 4;
const BLOB: u32 = 16;
const ENUM: u32 = 8;
const BITMASK: u32 = 32;
const RANGE: u32 = 2;
const AR24: u32 = u32::from_le_bytes(*b"AR24");
const XR24: u32 = u32::from_le_bytes(*b"XR24");

#[derive(Deserialize)]
struct Prop {
    name: String,
    flags: u32,
    constant: Option<u64>,
    #[serde(default)]
    options: Vec<(u64, String)>,
    bounds: Option<[u64; 2]>,
}

fn prop<'a>(props: &'a [Prop], name: &str) -> Option<&'a Prop> {
    let mut matches = props.iter().filter(|p| p.name == name);
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}
// Existence of a blob property does not imply a bound blob or writable state.
fn blob_property(props: &[Prop], name: &str) -> bool {
    prop(props, name).is_some_and(|p| p.flags & !(ATOMIC | IMMUTABLE) == BLOB)
}

fn constant(props: &[Prop], name: &str, kind: u32) -> Option<u64> {
    prop(props, name).filter(|p| p.flags & !ATOMIC == (kind | IMMUTABLE))?.constant
}

#[derive(Deserialize)]
struct Op {
    id: u32,
    next: u32,
    props: Vec<Prop>,
}
impl Op {
    fn compatible(&self, kind: u64, size: u64, interpolation: &str) -> bool {
        self.id > 0
            && constant(&self.props, "TYPE", ENUM) == Some(kind)
            && constant(&self.props, "SIZE", RANGE) == Some(size)
            && prop(&self.props, "NEXT").is_some_and(|p| {
                p.flags & !ATOMIC == (OBJECT | IMMUTABLE) && p.constant.is_none_or(|v| v == u64::from(self.next))
            })
            && prop(&self.props, "DATA").is_some_and(|p| p.flags & !ATOMIC == BLOB)
            && prop(&self.props, "BYPASS").is_some_and(|p| p.flags & !ATOMIC == RANGE && p.bounds == Some([0, 1]))
            && prop(&self.props, interpolation).is_some_and(|p| {
                p.flags & !(IMMUTABLE | ATOMIC) == ENUM
                    && p.options.len() == 1
                    && p.options[0].0 == 0
                    && p.constant.is_none_or(|v| v == 0)
            })
    }
}

#[derive(Deserialize)]
struct Plane {
    id: u32,
    formats: Vec<u32>,
    props: Vec<Prop>,
    pipelines: Vec<Vec<Op>>,
}
impl Plane {
    fn pair(&self) -> bool {
        let Some(heads) = prop(&self.props, "COLOR_PIPELINE").filter(|p| p.flags & !ATOMIC == ENUM) else {
            return false;
        };
        heads.options.iter().any(|(v, _)| *v == 0)
            && self.pipelines.iter().any(|path| {
                let [a, b] = path.as_slice() else { return false };
                a.id != b.id
                    && a.next == b.id
                    && b.next == 0
                    && heads.options.iter().any(|(v, _)| *v == u64::from(a.id))
                    && a.compatible(1, 257, "LUT1D_INTERPOLATION")
                    && b.compatible(4, 17, "LUT3D_INTERPOLATION")
            })
    }
}

#[derive(Deserialize)]
struct Inventory {
    panel_crtc: u32,
    connector: u32,
    complete: bool,
    plane_color_api: bool,
    connector_props: Vec<Prop>,
    crtc_props: Vec<Prop>,
    planes: Vec<Plane>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(crate) struct Report {
    pub primary: usize,
    pub overlay: usize,
    pub rotated_argb: usize,
    pub rotated_xrgb: usize,
    pub plane_color_api: bool,
    pub hdr_metadata_property: bool,
    pub crtc_lut: bool,
}

impl Report {
    // Inventory is only a prerequisite, never an assertion of active PQ or calibrated luminance.
    pub(crate) fn dsi_lut_candidate(&self) -> bool {
        self.plane_color_api && self.primary > 0 && self.hdr_metadata_property
    }
}

fn inspect(data: &[u8]) -> Option<Report> {
    if data.len() > MAX_BYTES {
        return None;
    }
    let i: Inventory = serde_json::from_slice(data).ok()?;
    if !i.complete || i.panel_crtc == 0 || i.connector == 0 || i.planes.is_empty() {
        return None;
    }
    let mut summary = Report {
        primary: 0,
        overlay: 0,
        rotated_argb: 0,
        rotated_xrgb: 0,
        plane_color_api: i.plane_color_api,
        hdr_metadata_property: blob_property(&i.connector_props, "HDR_OUTPUT_METADATA"),
        crtc_lut: blob_property(&i.crtc_props, "DPU_3D_LUT"),
    };
    let mut seen = HashSet::new();
    for plane in i.planes {
        if plane.id == 0 || !seen.insert(plane.id) {
            return None;
        }
        // Connector and CRTC properties are independent of the plane color API.
        if !i.plane_color_api {
            continue;
        }
        let kind = constant(&plane.props, "type", ENUM)?;
        if !plane.pair() {
            continue;
        }
        match kind {
            1 => {
                summary.primary += 1;
                if prop(&plane.props, "rotation")
                    .is_some_and(|p| p.flags & !ATOMIC == BITMASK && p.options.iter().any(|(v, _)| *v == 3))
                {
                    summary.rotated_argb += usize::from(plane.formats.contains(&AR24));
                    summary.rotated_xrgb += usize::from(plane.formats.contains(&XR24));
                }
            }
            0 => summary.overlay += 1,
            _ => {}
        }
    }
    Some(summary)
}

// No Wayland connection or account access is needed to replay a report.
pub(crate) fn sample() -> Option<Report> {
    let file = std::fs::File::open("/app/color.json").ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes).ok()?;
    inspect(&bytes)
}

pub(super) fn replay() -> super::Result<()> {
    let mut bytes = Vec::new();
    io::stdin().take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    let report = inspect(&bytes).ok_or("incomplete panel inventory")?;
    println!("{}", serde_json::to_string(&report)?);
    Ok(())
}

async fn collect_helper_output(
    mut stdout: impl tokio::io::AsyncRead + Unpin,
    wait_for_success: impl std::future::Future<Output = io::Result<bool>>,
    deadline: tokio::time::Instant,
) -> Option<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    use tokio::time::{Instant, timeout_at};

    timeout_at(deadline, async {
        if Instant::now() >= deadline {
            return None;
        }
        // One fixed buffer, including the extra byte that proves overflow.
        // MAX_BYTES exactly is only accepted after EOF, not after a short read.
        let mut bytes = vec![0; MAX_BYTES + 1];
        let mut filled = 0;
        while filled < bytes.len() {
            let count = stdout.read(&mut bytes[filled..]).await.ok()?;
            if count == 0 {
                break;
            }
            filled += count;
            if Instant::now() >= deadline {
                return None;
            }
        }
        if filled > MAX_BYTES || Instant::now() >= deadline {
            return None;
        }
        if !wait_for_success.await.ok()? || Instant::now() >= deadline {
            return None;
        }
        bytes.truncate(filled);
        Some(bytes)
    })
    .await
    .ok()
    .flatten()
}

pub(crate) async fn read() -> Option<Report> {
    use tokio::time::{Instant, timeout_at};

    let exe = std::env::current_exe().ok()?;
    let helper = exe.parent()?.join("libexec/odin3-planes");
    if !helper.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let mut cmd = tokio::process::Command::new(helper);
    cmd.arg("--color-caps")
        .kill_on_drop(true)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut child = cmd.spawn().ok()?;
    let bytes = match child.stdout.take() {
        Some(stdout) => {
            collect_helper_output(
                stdout,
                async { child.wait().await.map(|status| status.success()) },
                deadline,
            )
            .await
        }
        None => None,
    };
    let Some(bytes) = bytes else {
        // Stop on overflow, failed I/O or timeout. If the same deadline
        // expires before wait can reap, leave the child to Tokio's drop reaper.
        // kill_on_drop also covers cancellation while reading or waiting.
        if !matches!(child.try_wait(), Ok(Some(_))) {
            let _ = child.start_kill();
            let _ = timeout_at(deadline, child.wait()).await;
        }
        return None;
    };
    inspect(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[tokio::test]
    async fn w52_dsi_output_reads_only_one_overflow_byte_and_does_not_wait() {
        let payload = vec![b'x'; MAX_BYTES + 513];
        let mut stdout = payload.as_slice();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let bytes = collect_helper_output(
            &mut stdout,
            async { panic!("overflow must not wait for normal exit") },
            deadline,
        )
        .await;
        assert!(bytes.is_none());
        assert_eq!(stdout.len(), 512);
    }

    #[tokio::test]
    async fn w52_dsi_output_exact_limit_requires_eof_and_success() {
        let mut payload = serde_json::to_vec(&data()).unwrap();
        payload.resize(MAX_BYTES, b' ');
        let bytes = collect_helper_output(
            payload.as_slice(),
            std::future::ready(Ok(true)),
            tokio::time::Instant::now() + Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(bytes, payload);
        assert_eq!(inspect(&bytes), report(&data()));

        let (mut writer, reader) = tokio::io::duplex(MAX_BYTES);
        tokio::io::AsyncWriteExt::write_all(&mut writer, &payload)
            .await
            .unwrap();
        // No EOF yet, so not even a valid JSON prefix at the limit is usable.
        let bytes = collect_helper_output(
            reader,
            async { panic!("the full buffer is not EOF") },
            tokio::time::Instant::now() + Duration::from_millis(25),
        )
        .await;
        assert!(bytes.is_none());
        drop(writer);
    }

    #[tokio::test]
    async fn w52_dsi_output_eof_does_not_grant_a_new_exit_budget() {
        let payload = serde_json::to_vec(&data()).unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(25);
        let bytes = collect_helper_output(
            payload.as_slice(),
            std::future::pending::<io::Result<bool>>(),
            deadline,
        )
        .await;
        assert!(bytes.is_none());
        assert!(tokio::time::Instant::now() >= deadline);

        let bytes = collect_helper_output(
            payload.as_slice(),
            std::future::ready(Ok(true)),
            deadline,
        )
        .await;
        assert!(bytes.is_none(), "a fully ready helper cannot reuse an expired budget");
    }

    #[tokio::test]
    async fn w52_dsi_output_rejects_nonzero_exit_with_valid_payload() {
        let payload = serde_json::to_vec(&data()).unwrap();
        let bytes = collect_helper_output(
            payload.as_slice(),
            std::future::ready(Ok(false)),
            tokio::time::Instant::now() + Duration::from_secs(2),
        )
        .await;
        assert!(bytes.is_none());
    }

    #[tokio::test]
    async fn w52_dsi_output_normal_pipe_preserves_valid_inventory() {
        let payload = serde_json::to_vec(&data()).unwrap();
        let (mut writer, reader) = tokio::io::duplex(64);
        let send_payload = async {
            tokio::io::AsyncWriteExt::write_all(&mut writer, &payload)
                .await
                .unwrap();
            drop(writer);
        };
        let ((), bytes) = tokio::join!(
            send_payload,
            collect_helper_output(
                reader,
                std::future::ready(Ok(true)),
                tokio::time::Instant::now() + Duration::from_secs(2),
            ),
        );
        let bytes = bytes.unwrap();
        assert_eq!(bytes, payload);
        assert_eq!(inspect(&bytes), report(&data()));
    }

    #[test]
    fn native_exports_require_exact_separate_profile_and_never_accept_dual_gate() {
        for standard in [None, Some("0"), Some("1"), Some("true"), Some(" 1")] {
            for native in [None, Some("0"), Some("1"), Some("true"), Some(" 1")] {
                for peak in [None, Some("650"), Some("650.0"), Some(" 650"), Some("1000")] {
                    let s = dsi_standard_exclusive(standard, native, peak);
                    let n = dsi_native_hdr_configured(native, standard, peak);
                    assert_eq!(s, standard == Some("1") && native != Some("1") && peak == Some("650"));
                    assert_eq!(n, native == Some("1") && standard != Some("1") && peak == Some("650"));
                    assert!(!(s && n));
                    if native == Some("1") && standard == Some("1") {
                        assert!(!s && !n);
                    }
                }
            }
        }
        assert!(dsi_hdr_configured(Some("1"), Some("650")));
    }

    fn operation(id: u32, next: u32, kind: u32, edge: usize, interpolation: &str) -> Value {
        json!({"id":id, "next":next, "props":[
          {"name":"TYPE","flags":12,"constant":kind},
          {"name":"SIZE","flags":6,"constant":edge},
          {"name":"BYPASS","flags":2,"bounds":[0,1]},
          {"name":"DATA","flags":16},
          {"name":"NEXT","flags":68},
          {"name":interpolation,"flags":8,"options":[[0,"default"]]}
        ]})
    }
    fn plane(id: u32, kind: u32) -> Value {
        json!({"id":id,"formats":[AR24],"props":[
            {"name":"type","flags":12,"constant":kind},
            {"name":"rotation","flags":32,"options":[[3,"rotate-270"]]},
            {"name":"COLOR_PIPELINE","flags":8,"options":[[0,"Bypass"],[id+1,"chain"]]}
        ],"pipelines":[[
            operation(id+1,id+2,1,257,"LUT1D_INTERPOLATION"),
            operation(id+2,0,4,17,"LUT3D_INTERPOLATION")
        ]]})
    }
    fn data() -> Value {
        json!({"complete":true, "panel_crtc":1, "connector":2, "plane_color_api":true,
            "crtc_props":[{"name":"DPU_3D_LUT","flags":16}], "connector_props":[],
            "planes":[plane(10,1),plane(20,0),plane(30,2)]})
    }
    fn report(value: &Value) -> Option<Report> {
        inspect(&serde_json::to_vec(value).unwrap())
    }
    #[test]
    fn requires_per_plane_support_with_distinct_roles() {
        let mut fixture = data();
        let r = report(&fixture).unwrap();
        assert_eq!((r.primary, r.overlay, r.rotated_argb, r.rotated_xrgb), (1, 1, 1, 0));
        assert!(!r.hdr_metadata_property && r.crtc_lut);
        fixture["plane_color_api"] = json!(false);
        let r = report(&fixture).unwrap();
        assert_eq!((r.primary, r.overlay), (0, 0));
        fixture["plane_color_api"] = json!(true);
        fixture["planes"][0]["props"][1]["options"] = json!([[0, "rotate-0"]]);
        let r = report(&fixture).unwrap();
        assert_eq!((r.primary, r.rotated_argb), (1, 0));
    }
    #[test]
    fn property_names_alone_never_indicate_hdr_or_crtc_lut_support() {
        for (flags, expected) in [
            (16u32, true), (20, true), (ATOMIC | BLOB, true), (ATOMIC | BLOB | IMMUTABLE, true),
            (0, false), (ENUM, false), (ENUM | BLOB, false), (OBJECT | BLOB, false),
        ] {
            let mut fixture = data();
            fixture["connector_props"] = json!([{"name":"HDR_OUTPUT_METADATA","flags":flags}]);
            fixture["crtc_props"][0]["flags"] = json!(flags);
            let r = report(&fixture).unwrap();
            assert_eq!((r.hdr_metadata_property, r.crtc_lut), (expected, expected));
            assert_eq!((r.primary, r.overlay), (1, 1));
        }
    }

    #[test]
    fn reject_incomplete_unlinked_or_incompatible_tables() {
        for (key, value) in [
            ("/props/2/options/1/0", json!(88)),
            ("/props/2/flags", json!(ENUM | RANGE)),
            ("/pipelines/0/0/props/0/flags", json!(IMMUTABLE | RANGE)),
            ("/pipelines/0/0/props/1/flags", json!(IMMUTABLE | ENUM)),
            ("/pipelines/0/1/props/3/flags", json!(BLOB | ENUM)),
            ("/pipelines/0/1/props/4/flags", json!(IMMUTABLE | ENUM)),
            ("/pipelines/0/0/next", json!(99)),
            ("/pipelines/0/1/next", json!(11)),
            ("/pipelines/0/0/props/1/constant", json!(256)),
            ("/pipelines/0/1/props/1/constant", json!(9)),
            ("/pipelines/0/1/props/0/constant", json!(1)),
            ("/pipelines/0/1/props/3/flags", json!(20)),
            ("/pipelines/0/1/props/4/flags", json!(64)),
            ("/pipelines/0/1/props/2/bounds", json!([0, 0])),
            ("/pipelines/0/1/props/5/options", json!([[1, "other"]])),
        ] {
            let mut fixture = data();
            *fixture["planes"][0].pointer_mut(key).unwrap() = value;
            let r = report(&fixture).unwrap();
            assert_eq!((r.primary, r.overlay), (0, 1), "{key}");
        }
    }
    #[test]
    fn conflicting_successor_cannot_qualify_the_primary() {
        let mut fixture = data();
        fixture["planes"][0]["pipelines"][0][0]["props"][4]["constant"] = json!(999);
        let r = report(&fixture).unwrap();
        assert_eq!((r.primary, r.overlay), (0, 1));
    }

    #[test]
    fn unavailable_plane_api_preserves_independent_properties() {
        let mut fixture = data();
        fixture["connector_props"] = json!([{"name":"HDR_OUTPUT_METADATA","flags":16}]);
        fixture["planes"][2]["props"][0]["flags"] = json!(8);
        assert!(report(&fixture).is_none());
        fixture["plane_color_api"] = json!(false);
        let r = report(&fixture).unwrap();
        assert!(r.hdr_metadata_property && r.crtc_lut);
        assert_eq!((r.primary, r.overlay, r.rotated_argb, r.rotated_xrgb), (0, 0, 0, 0));
        fixture["planes"][2]["id"] = json!(20);
        assert!(report(&fixture).is_none());
    }

    #[test]
    fn contradictory_interpolation_is_not_a_usable_lut() {
        for op in [0usize, 1] {
            let mut fixture = data();
            let prop = &mut fixture["planes"][0]["pipelines"][0][op]["props"][5];
            prop["flags"] = json!(12);
            prop["constant"] = json!(1);
            let r = report(&fixture).unwrap();
            assert_eq!((r.primary, r.overlay), (0, 1));
        }
    }

    #[test]
    fn cannot_report_partial_or_duplicate_inventory() {
        let mut fixture = data();
        fixture["planes"][2]["id"] = json!(20);
        assert!(report(&fixture).is_none());
        let mut fixture = data();
        fixture["complete"] = json!(false);
        assert!(report(&fixture).is_none());
        let mut payload = serde_json::to_vec(&data()).unwrap();
        payload.resize(MAX_BYTES + 1, b' ');
        assert!(inspect(&payload).is_none());
        assert!(inspect(b"").is_none());
    }

    #[test]
    fn reviewed_g22_builtin_tables_match_pinned_wlroots_digests_and_reject_custom_vectors() {
        use sha2::{Digest, Sha256};

        for id in [ManagedHdrMappingId::Stock, ManagedHdrMappingId::SoftHighlights] {
            let token = reviewed_g22_mapping_token(id);
            assert_eq!(reviewed_g22_mapping_from_token(token), Some(id));
            let tuning = lut::tuning::Tuning::parse(token).unwrap();
            assert_eq!(tuning.reviewed_builtin_id(), Some(token));
            let bytes = lut::Tables::tuned_bytes(tuning).unwrap();
            assert_eq!(bytes.len(), 82_720);
            let digest = format!("{:x}", Sha256::digest(&bytes));
            assert_eq!(digest, reviewed_g22_mapping_digest(id), "{token}");
        }

        // Custom EV vectors and non-G22 tokens are never admitted as reviewed runtime IDs.
        for rejected in [
            "g22-auto:neutral:ev=0.5",
            "g22-auto:soft-highlights:shoulder=0.7",
            "g22-auto:neutral:sat=0",
            "g22-auto:neutral:mid=1.5",
            "g22-auto:soft-highlights:ev=0,mid=1,sat=1,shoulder=0",
            "dsi650-pq",
            "uniform",
            "pq2020-to-native",
            "",
        ] {
            assert_eq!(reviewed_g22_mapping_from_token(rejected), None, "{rejected}");
        }
        assert!(lut::tuning::Tuning::parse("g22-auto:neutral:ev=0.5").unwrap().reviewed_builtin_id().is_none());
    }
}
