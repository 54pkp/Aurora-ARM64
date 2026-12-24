// Unit tests for P05b Clash WebDAV structured error passthrough.
import {test} from "node:test";
import assert from "node:assert/strict";
import {
  WebDavBridgeError,
  redactWebDavSecrets,
  classifyWebDavError,
  passthroughWebDavResult,
  validateWebDavUrl,
  createClashWebDavService,
} from "./clash_webdav.js";
import {createBridge} from "./bridge.js";

test("P05b redactWebDavSecrets scrubs credentials while preserving HTTP status and host diagnostics", () => {
  const raw = "HTTP 401 Unauthorized for https://odin_user:supersecret@dav.example.com/clash/ "
    + "Authorization: Basic dXNlcjpwYXNz webdav_password=hunter2 token=tok_live_999";
  const clean = redactWebDavSecrets(raw);
  assert.match(clean, /HTTP 401 Unauthorized/);
  assert.match(clean, /https:\/\/\[REDACTED\]@dav\.example\.com\/clash\//);
  assert.match(clean, /Authorization: \[REDACTED\]/);
  assert.match(clean, /webdav_password=\[REDACTED\]/);
  assert.match(clean, /token=\[REDACTED\]/);
  assert.doesNotMatch(clean, /supersecret|dXNlcjpwYXNz|hunter2|tok_live_999/);
});

test("P05b classifyWebDavError preserves HTTP status codes, auth/client/server categories, and retryability", () => {
  const cases = [
    [{status: 401, statusText: "Unauthorized", error: "Bad credentials"}, 401, "WEBDAV_AUTH_FAILED", "auth", "invalid_credentials", false],
    [{statusCode: 403, message: "Forbidden on /clash/backup.zip"}, 403, "WEBDAV_FORBIDDEN", "auth", "access_denied", false],
    [{http_status: 404, error: "Remote archive missing"}, 404, "WEBDAV_NOT_FOUND", "http_client", "resource_not_found", false],
    [{status: "409", message: "Parent directory missing"}, 409, "WEBDAV_CONFLICT", "http_client", "resource_conflict", false],
    [{status: 412, message: "ETag mismatch"}, 412, "WEBDAV_PRECONDITION_FAILED", "http_client", "precondition_failed", false],
    [{status: 413, message: "Backup exceeds quota"}, 413, "WEBDAV_PAYLOAD_TOO_LARGE", "http_client", "payload_too_large", false],
    [{status: 429, message: "Rate limited"}, 429, "WEBDAV_RATE_LIMITED", "http_client", "rate_limited", true],
    [{status: 500, message: "Internal error"}, 500, "WEBDAV_SERVER_ERROR", "http_server", "upstream_http_500", true],
    [{status: 502, message: "Bad Gateway"}, 502, "WEBDAV_BAD_GATEWAY", "http_server", "upstream_http_502", true],
    [{status: 503, message: "Service Unavailable"}, 503, "WEBDAV_SERVICE_UNAVAILABLE", "http_server", "upstream_http_503", true],
    [{status: 504, message: "Gateway Timeout"}, 504, "WEBDAV_GATEWAY_TIMEOUT", "http_server", "upstream_http_504", true],
  ];
  for (const [input, status, code, category, cause, retryable] of cases) {
    const err = classifyWebDavError(input);
    assert.equal(err.status, status);
    assert.equal(err.code, code);
    assert.equal(err.category, category);
    assert.equal(err.cause, cause);
    assert.equal(err.retryable, retryable);
    assert.ok(err.message.length > 0);
  }
});

test("P05b classifyWebDavError preserves network, DNS, timeout, TLS, and opaque null/false failures", () => {
  const refused = Object.assign(new Error("connect ECONNREFUSED 127.0.0.1:8080"), {code: "ECONNREFUSED"});
  const cRefused = classifyWebDavError(refused);
  assert.equal(cRefused.status, null);
  assert.equal(cRefused.code, "WEBDAV_NETWORK_ERROR");
  assert.equal(cRefused.upstreamCode, "ECONNREFUSED");
  assert.equal(cRefused.category, "network");
  assert.equal(cRefused.cause, "connection_refused");
  assert.equal(cRefused.retryable, true);

  const dns = Object.assign(new Error("getaddrinfo ENOTFOUND dav.invalid"), {code: "ENOTFOUND"});
  const cDns = classifyWebDavError(dns);
  assert.equal(cDns.code, "WEBDAV_NETWORK_ERROR");
  assert.equal(cDns.cause, "dns_lookup_failed");
  assert.equal(cDns.retryable, true);

  const timeout = Object.assign(new Error("The operation was aborted"), {name: "AbortError"});
  const cTimeout = classifyWebDavError(timeout);
  assert.equal(cTimeout.code, "WEBDAV_TIMEOUT");
  assert.equal(cTimeout.category, "timeout");
  assert.equal(cTimeout.cause, "request_timeout");
  assert.equal(cTimeout.retryable, true);

  const tls = Object.assign(new Error("self-signed certificate"), {code: "DEPTH_ZERO_SELF_SIGNED_CERT"});
  const cTls = classifyWebDavError(tls);
  assert.equal(cTls.code, "WEBDAV_TLS_ERROR");
  assert.equal(cTls.category, "tls");
  assert.equal(cTls.retryable, false);

  // Opaque null/undefined/false never produce empty/opaque failure without diagnostics.
  const empty = classifyWebDavError(null);
  assert.equal(empty.code, "WEBDAV_EMPTY_RESPONSE");
  assert.equal(empty.category, "protocol");
  assert.equal(empty.cause, "empty_response");

  const boolFalse = classifyWebDavError(false);
  assert.equal(boolFalse.code, "WEBDAV_OPERATION_FAILED");
  assert.equal(boolFalse.cause, "opaque_boolean_failure");
});

test("P05b passthroughWebDavResult never swallows upstream errors into null/false and supports throwOnError", () => {
  const ok = passthroughWebDavResult({ok: true, status: 201, data: {etag: "\"abc\""}});
  assert.equal(ok.ok, true);
  assert.equal(ok.status, 201);
  assert.deepEqual(ok.data, {etag: "\"abc\""});
  assert.equal(ok.error, null);

  // HTTP 401 without explicit ok:false is still detected as an auth error!
  const authErr = passthroughWebDavResult({status: 401, statusText: "Unauthorized", error: "Invalid password"});
  assert.equal(authErr.ok, false);
  assert.equal(authErr.status, 401);
  assert.equal(authErr.data, null);
  assert.equal(authErr.error.code, "WEBDAV_AUTH_FAILED");
  assert.equal(authErr.error.category, "auth");
  assert.equal(authErr.error.cause, "invalid_credentials");

  // Opaque null/false become structured errors instead of null/false.
  assert.equal(passthroughWebDavResult(null).error.code, "WEBDAV_EMPTY_RESPONSE");
  assert.equal(passthroughWebDavResult(false).error.code, "WEBDAV_OPERATION_FAILED");

  // throwOnError throws WebDavBridgeError carrying structured fields and JSON serialization.
  assert.throws(
    () => passthroughWebDavResult({status: 503, error: "Upstream overloaded"}, {throwOnError: true}),
    err => {
      assert.ok(err instanceof WebDavBridgeError);
      assert.equal(err.status, 503);
      assert.equal(err.code, "WEBDAV_SERVICE_UNAVAILABLE");
      assert.equal(err.retryable, true);
      assert.equal(err.toJSON().status, 503);
      return true;
    },
  );
});

test("P05b createClashWebDavService passes through upstream errors cleanly across bridge and raw RPC modes", async () => {
  let reply;
  const bridge = createBridge({
    context: {language: "en", strictConsent: false},
    async request(method, args) {
      if (typeof reply === "function") return reply(method, args);
      return reply;
    },
  });
  const dav = createClashWebDavService(bridge);

  // Invalid URL config rejected cleanly with structured validation error.
  for (const badUrl of ["", "not-a-url", "file:///etc/passwd", "javascript:alert(1)", "https://dav.test/\n"]) {
    assert.equal(validateWebDavUrl(badUrl).ok, false);
    const badCfg = await dav.testConnection({url: badUrl});
    assert.equal(badCfg.ok, false);
    assert.equal(badCfg.error.code, "WEBDAV_INVALID_CONFIG");
    assert.equal(badCfg.error.category, "validation");
  }

  // Upstream 401 auth failure with secret in URL -> status/code/cause preserved, secret scrubbed.
  reply = () => Promise.reject(Object.assign(
    new Error("HTTP 401 Unauthorized for https://alice:topsecret@dav.example.com/clash"),
    {status: 401, code: "ERR_WEBDAV_AUTH"},
  ));
  const authRes = await dav.testConnection({url: "https://dav.example.com/clash"});
  assert.equal(authRes.ok, false);
  assert.equal(authRes.status, 401);
  assert.equal(authRes.error.code, "WEBDAV_AUTH_FAILED");
  assert.equal(authRes.error.upstreamCode, "ERR_WEBDAV_AUTH");
  assert.equal(authRes.error.category, "auth");
  assert.equal(authRes.error.cause, "invalid_credentials");
  assert.doesNotMatch(authRes.error.message, /topsecret/);

  // Upstream network failure ECONNREFUSED preserved cleanly.
  reply = () => Promise.reject(Object.assign(new Error("connect ECONNREFUSED 127.0.0.1:443"), {code: "ECONNREFUSED"}));
  const netRes = await dav.backup({target: "backup.zip"});
  assert.equal(netRes.ok, false);
  assert.equal(netRes.status, null);
  assert.equal(netRes.error.code, "WEBDAV_NETWORK_ERROR");
  assert.equal(netRes.error.cause, "connection_refused");
  assert.equal(netRes.error.retryable, true);

  // throwOnError rejects with WebDavBridgeError carrying full details.
  await assert.rejects(
    dav.restore({file: "missing.zip"}, {throwOnError: true}),
    err => err instanceof WebDavBridgeError && err.code === "WEBDAV_NETWORK_ERROR" && err.cause === "connection_refused",
  );

  // Success path passes data cleanly.
  reply = {ok: true, status: 200, data: {files: ["clash-2026.tar.gz"]}};
  const listRes = await dav.listBackups();
  assert.equal(listRes.ok, true);
  assert.equal(listRes.status, 200);
  assert.deepEqual(listRes.data, {files: ["clash-2026.tar.gz"]});

  // Read-only mode blocks write operations with structured WEBDAV_READ_ONLY error, allows read.
  bridge.restrict();
  const roBackup = await dav.backup({target: "backup.zip"});
  assert.equal(roBackup.ok, false);
  assert.equal(roBackup.error.code, "WEBDAV_READ_ONLY");
  assert.equal((await dav.listBackups()).ok, true);

  // Disposed bridge fails cleanly with BRIDGE_DISPOSED.
  bridge.dispose();
  const disp = await dav.listBackups();
  assert.equal(disp.ok, false);
  assert.equal(disp.error.code, "BRIDGE_DISPOSED");
});
