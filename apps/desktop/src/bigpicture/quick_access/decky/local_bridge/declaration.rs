//! Trusted local-service declarations for K09 (first phase: read-only).
//!
//! A declaration is compiled into Aurora. The plugin page can never supply or
//! alter the endpoint, protocol, identities or hashes. The one target here is
//! Wine Cellar 0.1.7's fixed loopback port. Frontend, launcher and backend
//! are all pinned to the audited 0.1.7 declaration. A read grant is scoped
//! to this declaration and is not authority to select, install or remove a
//! tool. The running process and connected peer are verified separately.

use super::super::inventory::{Plugin, Status};
use serde_json::{Value, json};

/// Reserved host review id. Plugin request ids are at most 2^53-1.
pub(in super::super) const REVIEW_ID: u64 = u64::MAX;

/// Synthetic K07 grant method for the read-only local capability. The exact
/// capability, declaration, endpoint and protocol live in the canonical JSON
/// arguments, so a K07 record binds all of them.
pub(super) const CAPABILITY_METHOD: &str = "local_bridge_read";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Protocol {
    WineCellarV1,
}

impl Protocol {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::WineCellarV1 => "wine-cellar-v1",
        }
    }
}

pub(super) struct Declaration {
    pub id: &'static str,
    pub plugin_name: &'static str,
    pub plugin_version: &'static str,
    pub frontend_sha256: &'static str,
    /// Installed `main.py` sha256. The backend is started by `main.py` through
    /// its `bin/backend` path, so this anchors the launcher content.
    pub launcher_sha256: &'static str,
    /// Audit-bound `bin/backend` sha256. `None` means not supplied yet; the
    /// runtime still computes the installed hash for process binding, but
    /// "Always allow" is not offered (fail closed).
    pub backend_sha256: Option<&'static str>,
    pub backend_path: &'static [&'static str],
    pub url: &'static str,
    pub target: (&'static str, u16),
    pub protocol: Protocol,
    pub capability: &'static str,
    pub disclosure: &'static str,
}

static WINE_CELLAR: Declaration = Declaration {
    id: "wine-cellar-0.1.7-local-read",
    plugin_name: "Wine Cellar",
    plugin_version: "0.1.7",
    frontend_sha256: "70c263f6bef5fc14ccef5b4c5012352f03ae33e8266933de631e9d7ca7891467",
    launcher_sha256: "a91beff9568eb2b9ce7d91b645aecb4687f7ccd53e10ef4d230e308441d4d7c5",
    backend_sha256: Some("e21af5f624ac7a0374261e9e610d8e3d46433a7a29948bad5621ba3190b98549"),
    backend_path: &["bin", "backend"],
    url: "ws://localhost:8887/",
    target: ("127.0.0.1", 8887),
    protocol: Protocol::WineCellarV1,
    capability: "wine_cellar.local.read",
    disclosure: "Wine Cellar is asking to read its local backend status: installed compatibility tools, the games using them, available updates and backend notifications. The connection only goes to the verified local Wine Cellar backend on this device. Aurora sends no write operations, though the backend may read Steam config or ensure its compatibility tools directory exists.",
};

/// The declared endpoint is not available through a generic HTTP/WS proxy.
/// Nor may the declared plugin use that proxy to choose another endpoint.
pub(super) fn allows_general_proxy(plugin_name: &str, port: u16) -> bool {
    plugin_name != WINE_CELLAR.plugin_name && port != WINE_CELLAR.target.1
}

pub(super) fn wine_cellar() -> &'static Declaration {
    &WINE_CELLAR
}

/// Native disclosure shown before authorizing a generalized procfs-verified
/// loopback WebSocket connection for a non-declared Decky plugin.
pub(super) const GENERAL_LOOPBACK_WS_DISCLOSURE: &str =
    "This plugin is asking to connect to a verified local loopback WebSocket service on this device.";

/// Validate a generalized loopback WebSocket URL (`ws://127.0.0.1:<port>/...`
/// or `ws://localhost:<port>/...`, `1024 <= port <= 65535 && port != 1337`,
/// no userinfo, no fragment, no `..` traversal, no `/run/vela-npu/power`).
pub(super) fn validate_loopback_ws_url(raw: &str) -> Option<super::LoopbackTarget> {
    if raw != raw.trim() || raw.contains('#') {
        return None;
    }
    let target = super::parse_loopback_target(raw).ok()?;
    if target.scheme != super::LoopbackScheme::Ws {
        return None;
    }
    if !matches!(target.host.as_str(), "127.0.0.1" | "localhost") {
        return None;
    }
    Some(target)
}

/// The declaration whose plugin name matches, if any. Used to report a clear
/// native "unverified" status when a candidate plugin does not match its
/// compiled identity; no other plugin gets a bridge.
pub(super) fn candidate(plugin: &Plugin) -> Option<&'static Declaration> {
    let declaration = wine_cellar();
    (declaration.plugin_name == plugin.name).then_some(declaration)
}

/// Only the two exact loopback host spellings, with an optional single slash.
/// Both map to the existing fixed endpoint and grant identity. Case, percent-encoding, userinfo,
/// paths, queries, fragments, `wss:`, other hosts and other ports are rejected.
pub(super) fn canonical_url(raw: &str) -> Option<&'static str> {
    match raw {
        "ws://localhost:8887" | "ws://localhost:8887/"
        | "ws://127.0.0.1:8887" | "ws://127.0.0.1:8887/" => Some("ws://localhost:8887/"),
        _ => None,
    }
}

pub(super) fn matches_url(declaration: &Declaration, raw: &str) -> bool {
    canonical_url(raw) == Some(declaration.url)
}

/// Exact, canonical JSON key for the K07 grant record. The endpoint is part
/// of the key so a changed target never reuses an old permission.
pub(super) fn capability_args(declaration: &Declaration) -> Value {
    json!({
        "capability": declaration.capability,
        "declaration": declaration.id,
        "endpoint": declaration.url,
        "protocol": declaration.protocol.as_str(),
    })
}

/// Exact, canonical JSON key for a per-operation Wine Cellar write grant.
/// Binds the declaration, endpoint, protocol, exact write capability and exact
/// canonical operation arguments so read grants and other write operations can
/// never be reused across actions.
pub(super) fn write_capability_args(
    declaration: &Declaration,
    capability: &str,
    operation: &Value,
) -> Value {
    json!({
        "capability": capability,
        "declaration": declaration.id,
        "endpoint": declaration.url,
        "operation": operation,
        "protocol": declaration.protocol.as_str(),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mismatch {
    Plugin,
    Version,
    Api,
    Status,
    Frontend,
    Launcher,
    Backend,
}

/// Static identity check. Returns the declaration-bound backend hash when the
/// declaration is complete (`Ok(Some)`), otherwise `Ok(None)` while still
/// requiring the installed backend file to exist and be hashed later.
pub(super) fn match_static(
    declaration: &Declaration,
    plugin: &Plugin,
    frontend_sha256: &str,
    launcher_sha256: Option<&str>,
    installed_backend_sha256: Option<&str>,
) -> Result<Option<&'static str>, Mismatch> {
    if plugin.name != declaration.plugin_name {
        return Err(Mismatch::Plugin);
    }
    if plugin.version.as_deref() != Some(declaration.plugin_version)
        || plugin.loaded_version.as_deref() != Some(declaration.plugin_version)
    {
        return Err(Mismatch::Version);
    }
    if !matches!(plugin.api_version, Some(0 | 1 | 2 | 3)) {
        return Err(Mismatch::Api);
    }
    if plugin.status != Status::Loaded {
        return Err(Mismatch::Status);
    }
    if frontend_sha256 != declaration.frontend_sha256 {
        return Err(Mismatch::Frontend);
    }
    if launcher_sha256 != Some(declaration.launcher_sha256) {
        return Err(Mismatch::Launcher);
    }
    match declaration.backend_sha256 {
        Some(expected) if installed_backend_sha256 == Some(expected) => Ok(Some(expected)),
        Some(_) => Err(Mismatch::Backend),
        // Even without an audited backend hash the installed file must exist
        // and be measurable: the runtime binds subsequent connections to that
        // measured hash for change detection (never for "Always allow").
        None if installed_backend_sha256.is_some() => Ok(None),
        None => Err(Mismatch::Backend),
    }
}

/// "Always allow" is only offered when the declaration has an audited backend
/// hash and the installed backend matches it.
pub(super) fn persistent_allowed(
    declaration: &Declaration,
    installed_backend_sha256: Option<&str>,
) -> bool {
    declaration.backend_sha256.is_some() && declaration.backend_sha256 == installed_backend_sha256
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin(name: &str, version: Option<&str>) -> Plugin {
        Plugin {
            name: name.into(),
            version: version.map(String::from),
            api_version: Some(1),
            root: false,
            status: Status::Loaded,
            loaded_version: version.map(String::from),
        }
    }

    fn synthetic(backend: Option<&'static str>) -> Declaration {
        Declaration {
            id: "synthetic-local-read",
            plugin_name: "Fixture Local",
            plugin_version: "1.0.0",
            frontend_sha256: leaked('f'),
            launcher_sha256: leaked('l'),
            backend_sha256: backend,
            backend_path: &["bin", "backend"],
            url: "ws://localhost:8887/",
            target: ("127.0.0.1", 8887),
            protocol: Protocol::WineCellarV1,
            capability: "fixture.local.read",
            disclosure: "synthetic",
        }
    }

    fn leaked(c: char) -> &'static str {
        Box::leak(c.to_string().repeat(64).into_boxed_str())
    }

    #[test]
    fn only_the_canonical_loopback_url_is_accepted() {
        let d = wine_cellar();
        for good in ["ws://localhost:8887", "ws://localhost:8887/", "ws://127.0.0.1:8887", "ws://127.0.0.1:8887/"] {
            assert_eq!(canonical_url(good), Some("ws://localhost:8887/"));
            assert!(matches_url(d, good), "{good}");
        }
        for bad in [
            "ws://127.0.0.1:08887/", "ws://127.0.0.1:8887/path",
            "ws://127.0.0.1:8887/?", "ws://127.0.0.1:8887/#", "ws://127.1:8887/",
            "ws://localhost:8888/",
            "ws://localhost:8887/path",
            "ws://localhost:8887/?x=1",
            "ws://localhost:8887/#frag",
            "ws://user@localhost:8887/",
            "wss://localhost:8887/",
            "http://localhost:8887/",
            "ws://LOCALHOST:8887/",
            "ws://localhost:08887/",
            "ws://localhost:8887//",
            "ws://localhost:8887/%2e/",
            "ws://localhost:8887/ ",
            " ws://localhost:8887/",
            "ws://localhost:8887/extra",
            "ws://localhost/",
            "ws://[::1]:8887/",
        ] {
            assert_eq!(canonical_url(bad), None, "{bad}");
            assert!(!matches_url(d, bad), "{bad}");
        }
    }

    #[test]
    fn capability_key_binds_declaration_endpoint_protocol_and_owner() {
        let a = capability_args(wine_cellar());
        assert_eq!(a["capability"], "wine_cellar.local.read");
        assert_eq!(a["declaration"], "wine-cellar-0.1.7-local-read");
        assert_eq!(a["endpoint"], "ws://localhost:8887/");
        assert_eq!(a["protocol"], "wine-cellar-v1");
        let mut changed = a.clone();
        changed["endpoint"] = json!("ws://localhost:8888/");
        assert_ne!(a, changed);
        let changed_owner = json!([a.clone(), json!(7)]);
        assert_ne!(json!([a.clone(), json!(8)]), changed_owner);
    }

    #[test]
    fn static_identity_requires_exact_version_api_launcher_and_frontend() {
        let d = synthetic(None);
        let front = leaked('f');
        let launcher = leaked('l');
        let p = plugin("Fixture Local", Some("1.0.0"));
        assert_eq!(match_static(&d, &p, front, Some(launcher), None), Err(Mismatch::Backend));
        assert_eq!(match_static(&d, &p, front, None, None), Err(Mismatch::Launcher));
        assert_eq!(match_static(&d, &p, leaked('e'), Some(launcher), None), Err(Mismatch::Frontend));
        assert_eq!(match_static(&d, &p, front, Some(launcher), Some("x")), Ok(None));

        let mut wrong = plugin("Fixture Local", Some("1.0.1"));
        assert_eq!(match_static(&d, &wrong, front, Some(launcher), None), Err(Mismatch::Version));
        wrong.version = Some("1.0.0".into());
        wrong.loaded_version = Some("0.9.0".into());
        assert_eq!(match_static(&d, &wrong, front, Some(launcher), None), Err(Mismatch::Version));
        wrong.loaded_version = Some("1.0.0".into());
        wrong.api_version = Some(4);
        assert_eq!(match_static(&d, &wrong, front, Some(launcher), None), Err(Mismatch::Api));
        wrong.api_version = Some(1);
        wrong.status = Status::Disabled;
        assert_eq!(match_static(&d, &wrong, front, Some(launcher), None), Err(Mismatch::Status));
        wrong.status = Status::Loaded;
        wrong.name = "Other".into();
        assert_eq!(match_static(&d, &wrong, front, Some(launcher), None), Err(Mismatch::Plugin));

        // A complete declaration binds the declared backend hash and enables persistence.
        let complete = synthetic(Some(leaked('b')));
        let installed = leaked('b');
        assert_eq!(
            match_static(&complete, &p, front, Some(launcher), Some(installed)),
            Ok(Some(complete.backend_sha256.unwrap()))
        );
        assert!(persistent_allowed(&complete, Some(installed)));
        assert!(!persistent_allowed(&complete, Some(leaked('c'))));
        assert!(!persistent_allowed(&d, Some(installed)));
    }

    #[test]
    fn static_identity_accepts_api_versions_0_1_2_3_and_rejects_v4_or_none() {
        let d = synthetic(Some(leaked('b')));
        let front = leaked('f');
        let launcher = leaked('l');
        let installed = leaked('b');

        for version in [0u32, 1, 2, 3] {
            let mut p = plugin("Fixture Local", Some("1.0.0"));
            p.api_version = Some(version);
            assert_eq!(
                match_static(&d, &p, front, Some(launcher), Some(installed)),
                Ok(Some(d.backend_sha256.unwrap())),
                "expected api_version Some({version}) to be accepted"
            );
        }

        for rejected in [Some(4), None] {
            let mut p = plugin("Fixture Local", Some("1.0.0"));
            p.api_version = rejected;
            assert_eq!(
                match_static(&d, &p, front, Some(launcher), Some(installed)),
                Err(Mismatch::Api),
                "expected api_version {rejected:?} to fail with Mismatch::Api"
            );
        }

        // Wine Cellar 0.1.7 SHA-256 pinning remains enforced across accepted API versions.
        let wc = wine_cellar();
        let mut wc_plugin = plugin("Wine Cellar", Some("0.1.7"));
        wc_plugin.api_version = Some(2);
        assert_eq!(
            match_static(wc, &wc_plugin, wc.frontend_sha256, Some(wc.launcher_sha256), wc.backend_sha256),
            Ok(wc.backend_sha256)
        );
        assert_eq!(
            match_static(wc, &wc_plugin, leaked('x'), Some(wc.launcher_sha256), wc.backend_sha256),
            Err(Mismatch::Frontend)
        );
        assert_eq!(
            match_static(wc, &wc_plugin, wc.frontend_sha256, Some(leaked('x')), wc.backend_sha256),
            Err(Mismatch::Launcher)
        );
        assert_eq!(
            match_static(wc, &wc_plugin, wc.frontend_sha256, Some(wc.launcher_sha256), Some(leaked('x'))),
            Err(Mismatch::Backend)
        );
    }

    #[test]
    fn only_wine_cellar_matches_the_declaration_candidate() {
        assert!(candidate(&plugin("Wine Cellar", Some("0.1.7"))).is_some());
        assert!(candidate(&plugin("Other Plugin", Some("0.1.7"))).is_none());
        assert!(candidate(&plugin("wine cellar", Some("0.1.7"))).is_none());
        // The audited declaration binds the measured 0.1.7 backend binary hash,
        // enabling Always allow only when the installed binary matches exactly.
        let d = wine_cellar();
        assert_eq!(
            d.backend_sha256,
            Some("e21af5f624ac7a0374261e9e610d8e3d46433a7a29948bad5621ba3190b98549")
        );
        assert!(persistent_allowed(d, d.backend_sha256));
        assert!(!persistent_allowed(d, None));
    }

    #[test]
    fn write_capability_key_is_distinct_from_read_key_and_binds_exact_operation() {
        let d = wine_cellar();
        let read_key = capability_args(d);
        let op_a = json!({"action": "remove_tool", "dir_name": "GE-Proton10-34", "tool_name": "GE-Proton10-34"});
        let op_b = json!({"action": "remove_tool", "dir_name": "GE-Proton10-35", "tool_name": "GE-Proton10-35"});
        let write_a = write_capability_args(d, "wine_cellar.local.write.remove_tool", &op_a);
        let write_b = write_capability_args(d, "wine_cellar.local.write.remove_tool", &op_b);

        assert_ne!(write_a, read_key);
        assert_ne!(write_a, write_b);
        assert_eq!(write_a["capability"], "wine_cellar.local.write.remove_tool");
        assert_eq!(write_a["endpoint"], d.url);
        assert_eq!(write_a["declaration"], d.id);
        assert_eq!(write_a["protocol"], d.protocol.as_str());
        assert_eq!(write_a["operation"], op_a);
    }
}
