# Wave 46B: Decky Clash loopback fixture

An offline QA fixture, **not** a proxy, Mihomo instance, Decky backend,
dashboard build, or device acceptance result. It never resolves DNS, makes
upstream requests, runs another process, or reads real subscriptions,
credentials or live config. It binds to literal IPv4 127.0.0.1 only and starts
on a new OS-assigned port by default. A requested port must be free: do not
use a live controller's port or connect a real installation/account to this.

## Run

Python 3.9+, standard library only. From this directory:

    python -B -m unittest discover -s . -p "test_*.py" -v
    python -B mock_clash.py
    python -B live_server.py --port 0
    python -B mock_clash.py --mode live --port 0

The foreground server prints a JSON manifest with the allocated loopback
controller URL, temporary root, config file, baseline SHA-256 and unapplied
XDG paths. Product status is NOT_TESTED. Use the public fake literal
agy-clash-fixture-NOT-A-SECRET as the Authorization: Bearer value on HTTP;
for a WebSocket GET only it can instead be the token query value. Duplicate
Host/Authorization headers and ambiguous WebSocket token sources are rejected.
Use the printed literal loopback origin. Do not supply any real token. There is no
LAN bind, remote forwarding, or CORS permission.

config.example.json is a seed for this suite only; **do not pass it to
Mihomo**. Proxy traffic ports are zero, with no real proxies/providers. Only
the owned copy gets the allocated port. Core start/stop is a memory change:
stopped controller endpoints return fixture 503, not a real service stop.

## API contract

| Surface | Deterministic behavior |
| --- | --- |
| GET /version, /configs; PATCH /configs | Synthetic version and mode. Only mode: rule, global or direct is writable. No reload, config paths or restart. |
| GET /proxies, /proxies/AGY; PUT /proxies/AGY | Fixture DIRECT and AGY-ALT choices, initially DIRECT. |
| GET /proxies/{name}/delay | Constant synthetic latency; URL and timeout never cause probing. |
| GET /connections; DELETE /connections[/id] | Two fake entries; delete one or all in memory. |
| GET /traffic, /memory, /logs; WebSocket on those or /connections | Bounded deterministic NDJSON / RFC 6455 text frames, then EOF/normal close. Log rows never include request text. |
| GET /__qa__/state; PATCH /__qa__/config | Fixture-only core status and alpha/beta profile. Enabling external access is denied atomically. |
| GET/POST /__qa__/subscriptions | List or import built-in fixture alpha/beta via fixture field. No URLs. |
| PATCH/DELETE /__qa__/subscriptions/{id} | Change name to a synthetic agy-* label or delete that entry. |
| POST /__qa__/subscriptions/{id}/copy or /update | Copy to a fresh ID or increment revision without fetching. |
| PUT /__qa__/subscriptions/order | JSON object with ids in a complete new permutation. |
| GET/POST /__qa__/geo | Report or increment a fake revision; no fetch or file access. |
| GET /__qa__/backup/snapshot | Project only synthetic mode, profile, subscriptions and geo revision. |
| PROPFIND /__qa__/dav/; PUT/GET /__qa__/dav/backup.json | Empty-body collection probe; store the exact current projection as one fixed in-memory JSON object; download it. No arbitrary URLs, path writes, archives or real WebDAV credentials. |
| POST /__qa__/backup/restore | Restore only the exact saved synthetic object. Wrong/missing objects leave state untouched. Listener, token and runtime connections are not restored. |
| POST /__qa__/reset | Empty object or no body restores initial in-memory state and clears the mock backup. |

Responses carry X-Agy-Fixture: agy-clash-mock. Controller paths align with
the repository local-bridge fixtures for /version, /configs, /proxies,
/traffic, /memory and /logs. /__qa__ is **not** a Clash or Decky protocol.
docs/odin3-decky-compat.zh-CN.md and the Decky preview fixtures expect
get_version, get_config, get_subscription_list, get_dashboard_list, get_ip
and delayed check_update. A separate, explicitly configured QA adapter must
map them or report unsupported. Mock transport tests do not exercise the
actual Decky authorization boundary. Production/suite runners are unchanged.

## Snapshot, restore and stop gate

1. Start only an isolated mock consumer and server. Record source SHA,
   scenario, manifest port, owned root and fixture_sha256. Leave live daemons,
   real plugin data and accounts alone.
2. The manifest's fixture_env_not_applied paths are for the **mock consumer's
   child environment only**. The harness doesn't set them globally or change
   its own environment. Don't inherit production HOME/config overrides, seed
   from live data, or mount or link other directories into the fixture.
3. Stop consumers before Ctrl+C. In-memory reset is POST /__qa__/reset;
   stateless disk restoration is discard the owned root and recreate it. On
   normal exit or handled failure the fixture removes only its own temp
   root. Compare fixture bytes/SHA; exact bytes require the same selected
   port because the fixture stores it. Reuse a port only if free and verify
   the old root and listener are gone. Force kill may leave files; don't
   recursively clean arbitrary paths. This is not an OS security sandbox for
   third-party processes.
4. Report action sequence, endpoints/status, manifest port and before/after
   fixture digest. Missing evidence or failed cleanup blocks further QA.
   Never overwrite live files as recovery.

## P01a/b ledger coverage

At 0935250c, docs/odin3-features.zh-CN.md lists 18 P01a/b rows, 15 not
already PASS. Fixture preparation only:

| Row(s) | Supported preparation and outstanding gap |
| --- | --- |
| P01a.02–.04 | Synthetic core, config and connections; real read authorization untested. |
| P01a.05 | Fixture mode/profile change and restoration; not live config. |
| P01a.06 | API/stream shapes; real dashboard activation/return untested. |
| P01a.07 | Negative external-access guard only, no positive LAN test. |
| P01b.01–.06 | Fake import/edit/copy/order/update/delete; actual plugin RPC untested. |
| P01b.07 | Synthetic geo revision and reset; arbitrary source rejected; no actual geo download. |
| P01b.09–.10 | Fixed-path local DAV-shaped probe/PUT/GET, exact synthetic restore and zero-mutation rejection; no real archive, plugin, server, or credentials. |

The round-trip regression blocks controller reads and mode writes while
the fixture core is stopped, then checks resumed mode, profile and
connections. Mixed invalid mutations must leave both views unchanged.
Reset restores the complete synthetic state; the original owned config
bytes are unchanged and the temporary root is removed. This exercises
fixture endpoints only, not production plugin RPCs or authorization.

The loopback backup sequence is GET snapshot, PROPFIND the fixed collection,
PUT the snapshot, mutate synthetic state, GET the stored object and POST it
to restore. The suite checks exact snapshot equality, actual readback of
its fields, and unchanged state on missing, stale or unauthorized requests.
The external-access item has denial coverage only; this suite never opens
a LAN listener. All 15 rows above are preparation, not product PASS.

No status changes for P01a.01, P01a.08 or P01b.08. Persistent streams,
ping/pong, unlisted dashboard/provider endpoints, plugin reconnect/device
authorization and real device actions are not implemented or tested.

## Wave 90: Live QAM Decky Clash UI Loopback Harness (`P01a.05` + `P01b.01–.07/.09–.10`)

To allow **real Odin 3 QAM → Decky Clash ARM64 UI** verification of the 10 remaining
automatable Clash SSoT items without touching real subscriptions, external servers,
or user credentials, this directory now provides four composable modules:

- **`live_server.py` (`LiveLoopbackServer`)**: IPv4 `127.0.0.1`-only loopback server
  directly callable by the real Decky Clash ARM64 plugin backend:
  - **Synthetic YAML subscription service** (`GET`/`HEAD` `/<slug>.yaml` and
    `/sub/<slug>.yaml`, no auth, matching `subscription.py:download_sub`/`update_sub`):
    serves harmless Mihomo-compatible YAML (`mixed-port: 0`, `allow-lan: false`,
    `proxies: []`, distinct `AGY-TEST-*` `select` group over `DIRECT`/`REJECT`,
    `rules:` ending in `MATCH,DIRECT` so `config.py`'s `skip-steam-rules + rules`
    merges cleanly). Pre-seeded with `agy-test-sub-1` (`alpha`), `agy-test-sub-2`
    (`beta`), and `agy-test-sub-edited`, plus deterministic negative routes
    (`agy-test-fail-500`, `agy-test-fail-404`, `agy-test-invalid-yaml`). Supports
    authenticated revision bumps (`v1 → v2`) and fault toggling (`http_500`,
    `invalid_yaml`, `http_404`) via `POST /__qa__/live/subs/{revision,fault}`.
  - **RFC 4918 WebDAV service** (`/webdav/` and `/webdav/agy-test-*.zip`, HTTP Basic
    Auth using public synthetic `agy-test-webdav-user` /
    `agy-test-webdav-NOT-A-SECRET`, matching `webdav_backup.py`): supports
    `OPTIONS`, `PROPFIND` (`207 Multi-Status`, `Depth: 0|1`), `PUT` (`201`/`204`,
    bounded RAM-only storage up to 16 MiB, zero disk writes), `GET`/`HEAD` (`200`
    exact uploaded bytes), `DELETE`, and fault/negative-zip injection (`http_404`,
    `http_500`, `not_zip`, `traversal`, `absolute`, `backslash`, `corrupt`). Wipes
    all in-memory zip buffers on `/__qa__/live/reset` and `server_close()`.
  - **Control & audit plane** (`/__qa__/live/{status,audit,reset,...}`, Bearer
    `agy-clash-fixture-NOT-A-SECRET`): exposes only opaque SHA-256/count metadata
    and strictly redacted request logs; never records credentials, query strings,
    or uploaded zip contents/member names.
- **`redaction.py`**: Fail-closed leak detector (`assert_redacted`,
  `scan_text_for_leaks`, `redact_text`, `redact_url`, `assert_synthetic_yaml_safe`)
  enforcing zero external URLs, proxy URIs (`vmess://`, `vless://`, `trojan://`,
  `ss://`, `hy2://`, `tuic://`), Basic/Bearer tokens, URL userinfo, sensitive query
  params, secret fields, or synthetic fixture credentials in receipts/logs without
  echoing matched values in exceptions.
- **`restore_guard.py` (`ByteExactRestoreGuard`)**: Opaque byte-exact snapshot,
  exclusive `0o600` private backup, atomic `os.replace` restore, symlink refusal,
  `P01b.07` Geo file update verification (`verify_geo_files_updated`), and post-exit
  100% SHA-256 verification (including on exceptions). Public receipts contain only
  opaque `path_sha256` / `content_sha256` / byte counts—never raw user filenames.
- **`p01_harness.py` (`LiveLoopbackSession`)**: Combines `LiveLoopbackServer`,
  `ByteExactRestoreGuard`, `P01_LIVE_ITEMS` (all 10 SSoT IDs), and real-plugin
  protocol contract helpers. Offline unit tests always report
  `product_status: NOT_TESTED`; SSoT PASS still requires real Odin 3 QAM UI runs.
