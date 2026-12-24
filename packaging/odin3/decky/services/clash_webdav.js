// Clash WebDAV error passthrough bridge (P05b).
// Preserves structured upstream error details (HTTP status code, error code,
// sanitized message, auth/network/TLS/timeout failure cause, retryability)
// cleanly to callers instead of swallowing errors into opaque nulls/booleans.

const MAX_MESSAGE_LEN = 512;
const CONTROL_CHARS = /[\x00-\x1f\x7f]/;

const HTTP_STATUS_TEXT = Object.freeze({
  400: "Bad Request",
  401: "Unauthorized",
  403: "Forbidden",
  404: "Not Found",
  405: "Method Not Allowed",
  408: "Request Timeout",
  409: "Conflict",
  412: "Precondition Failed",
  413: "Payload Too Large",
  423: "Locked",
  429: "Too Many Requests",
  500: "Internal Server Error",
  502: "Bad Gateway",
  503: "Service Unavailable",
  504: "Gateway Timeout",
});

const NETWORK_CODE_CAUSES = Object.freeze({
  ECONNREFUSED: "connection_refused",
  ENOTFOUND: "dns_lookup_failed",
  EAI_AGAIN: "dns_lookup_failed",
  ECONNRESET: "connection_reset",
  EHOSTUNREACH: "host_unreachable",
  ENETUNREACH: "network_unreachable",
  EPIPE: "broken_pipe",
  UND_ERR_CONNECT: "connection_failed",
  UND_ERR_SOCKET: "socket_error",
});

const TIMEOUT_CODES = new Set([
  "ETIMEDOUT",
  "ESOCKETTIMEDOUT",
  "UND_ERR_CONNECT_TIMEOUT",
  "UND_ERR_HEADERS_TIMEOUT",
  "UND_ERR_BODY_TIMEOUT",
  "ABORT_ERR",
  "WEBDAV_TIMEOUT",
]);

const TLS_CODES = new Set([
  "DEPTH_ZERO_SELF_SIGNED_CERT",
  "SELF_SIGNED_CERT_IN_CHAIN",
  "CERT_HAS_EXPIRED",
  "CERT_NOT_YET_VALID",
  "UNABLE_TO_VERIFY_LEAF_SIGNATURE",
  "ERR_TLS_CERT_ALTNAME_INVALID",
  "ERR_SSL_WRONG_VERSION_NUMBER",
  "WEBDAV_TLS_ERROR",
]);

// Redact credentials embedded in URLs, Authorization headers, or key-value fields
// while keeping HTTP status codes, hostnames, paths, error codes, and causes intact.
export function redactWebDavSecrets(value) {
  if (typeof value !== "string" || !value) return "";
  let clean = value
    .replace(/((?:https?|webdavs?):\/\/)([^/\s@]+)@/gi, "$1[REDACTED]@")
    .replace(/(authorization\s*[:=]\s*)(?:basic|bearer|digest)\s+[^\s,;]+/gi, "$1[REDACTED]")
    .replace(
      /\b(webdav_?(?:pass(?:word)?|secret|token|user(?:name)?)|password|passwd|secret|token|api_?key)(\s*[:=]\s*)(?:"[^"]*"|'[^']*'|[^\s,;]+)/gi,
      "$1$2[REDACTED]",
    )
    .replace(/[\r\n]+/g, " ")
    .trim();
  if (clean.length > MAX_MESSAGE_LEN) {
    clean = clean.slice(0, MAX_MESSAGE_LEN - 3) + "...";
  }
  return clean;
}

function parseHttpStatus(value) {
  if (typeof value === "number" && Number.isInteger(value) && value >= 100 && value <= 599) {
    return value;
  }
  if (typeof value === "string" && /^[1-5]\d{2}$/.test(value.trim())) {
    return Number(value.trim());
  }
  return null;
}

function extractStatusFromMessage(message) {
  if (typeof message !== "string" || !message) return null;
  const patterns = [
    /\bHTTP(?:\/\d(?:\.\d)?)?\s+([45]\d{2})\b/i,
    /\bstatus(?:\s+code)?\s*[:=]\s*([45]\d{2})\b/i,
    /\bstatus\s+([45]\d{2})\b/i,
    /^([45]\d{2})\s+[A-Za-z]/,
  ];
  for (const re of patterns) {
    const match = re.exec(message);
    if (match) {
      const code = parseHttpStatus(match[1]);
      if (code !== null) return code;
    }
  }
  return null;
}

function safeRead(obj, key) {
  if (!obj || typeof obj !== "object") return undefined;
  try {
    return obj[key];
  } catch {
    return undefined;
  }
}

function extractRawErrorFields(input) {
  if (input === null || input === undefined) {
    return {kind: "empty", status: null, statusText: null, upstreamCode: null, message: "", causeText: null};
  }
  if (input === false) {
    return {kind: "boolean_false", status: null, statusText: null, upstreamCode: null, message: "", causeText: null};
  }
  if (typeof input === "string") {
    const message = redactWebDavSecrets(input);
    const status = extractStatusFromMessage(message);
    return {kind: "string", status, statusText: null, upstreamCode: null, message, causeText: null};
  }
  if (typeof input !== "object") {
    return {
      kind: "primitive",
      status: null,
      statusText: null,
      upstreamCode: null,
      message: redactWebDavSecrets(String(input)),
      causeText: null,
    };
  }

  const nestedError = safeRead(input, "error");
  const nestedResponse = safeRead(input, "response");
  const nestedCause = safeRead(input, "cause");

  let status = parseHttpStatus(safeRead(input, "status"))
    ?? parseHttpStatus(safeRead(input, "statusCode"))
    ?? parseHttpStatus(safeRead(input, "httpStatus"))
    ?? parseHttpStatus(safeRead(input, "http_status"))
    ?? parseHttpStatus(safeRead(nestedResponse, "status"))
    ?? parseHttpStatus(safeRead(nestedResponse, "statusCode"))
    ?? parseHttpStatus(safeRead(nestedError, "status"))
    ?? parseHttpStatus(safeRead(nestedError, "statusCode"))
    ?? parseHttpStatus(safeRead(nestedCause, "status"));

  const rawStatusText = safeRead(input, "statusText")
    ?? safeRead(nestedResponse, "statusText")
    ?? safeRead(nestedError, "statusText");
  const statusText = typeof rawStatusText === "string" && rawStatusText.trim()
    ? redactWebDavSecrets(rawStatusText)
    : null;

  const rawCode = safeRead(input, "code")
    ?? safeRead(input, "errorCode")
    ?? safeRead(input, "error_code")
    ?? safeRead(nestedError, "code")
    ?? safeRead(nestedCause, "code");
  let upstreamCode = typeof rawCode === "string" && rawCode.trim()
    ? redactWebDavSecrets(rawCode).slice(0, 64)
    : null;
  if (!upstreamCode) {
    const errName = safeRead(input, "name") ?? safeRead(nestedError, "name");
    if (errName === "AbortError" || errName === "TimeoutError") {
      upstreamCode = errName;
    }
  }

  const messageCandidates = [
    safeRead(input, "message"),
    typeof nestedError === "string" ? nestedError : safeRead(nestedError, "message"),
    safeRead(input, "detail"),
    safeRead(input, "reason"),
    typeof safeRead(input, "body") === "string" ? safeRead(input, "body") : null,
  ];
  let message = "";
  for (const candidate of messageCandidates) {
    if (typeof candidate === "string" && candidate.trim()) {
      message = redactWebDavSecrets(candidate);
      break;
    }
  }

  let causeText = null;
  if (typeof nestedCause === "string" && nestedCause.trim()) {
    causeText = redactWebDavSecrets(nestedCause);
  } else if (nestedCause && typeof nestedCause === "object") {
    const cCode = safeRead(nestedCause, "code");
    const cMsg = safeRead(nestedCause, "message");
    if (typeof cCode === "string" && cCode.trim()) {
      causeText = redactWebDavSecrets(cCode);
    } else if (typeof cMsg === "string" && cMsg.trim()) {
      causeText = redactWebDavSecrets(cMsg);
    }
  }

  if (status === null) {
    status = extractStatusFromMessage(message) ?? extractStatusFromMessage(causeText ?? "");
  }

  return {kind: "object", status, statusText, upstreamCode, message, causeText};
}

function classifyHttpStatus(status) {
  if (status === 401) {
    return {category: "auth", code: "WEBDAV_AUTH_FAILED", cause: "invalid_credentials", retryable: false};
  }
  if (status === 403) {
    return {category: "auth", code: "WEBDAV_FORBIDDEN", cause: "access_denied", retryable: false};
  }
  if (status === 404) {
    return {category: "http_client", code: "WEBDAV_NOT_FOUND", cause: "resource_not_found", retryable: false};
  }
  if (status === 405) {
    return {category: "http_client", code: "WEBDAV_METHOD_NOT_ALLOWED", cause: "method_not_allowed", retryable: false};
  }
  if (status === 408) {
    return {category: "timeout", code: "WEBDAV_TIMEOUT", cause: "request_timeout", retryable: true};
  }
  if (status === 409) {
    return {category: "http_client", code: "WEBDAV_CONFLICT", cause: "resource_conflict", retryable: false};
  }
  if (status === 412) {
    return {category: "http_client", code: "WEBDAV_PRECONDITION_FAILED", cause: "precondition_failed", retryable: false};
  }
  if (status === 413) {
    return {category: "http_client", code: "WEBDAV_PAYLOAD_TOO_LARGE", cause: "payload_too_large", retryable: false};
  }
  if (status === 423) {
    return {category: "http_client", code: "WEBDAV_LOCKED", cause: "resource_locked", retryable: true};
  }
  if (status === 429) {
    return {category: "http_client", code: "WEBDAV_RATE_LIMITED", cause: "rate_limited", retryable: true};
  }
  if (status >= 400 && status < 500) {
    return {category: "http_client", code: "WEBDAV_CLIENT_ERROR", cause: `upstream_http_${status}`, retryable: false};
  }
  if (status === 502) {
    return {category: "http_server", code: "WEBDAV_BAD_GATEWAY", cause: "upstream_http_502", retryable: true};
  }
  if (status === 503) {
    return {category: "http_server", code: "WEBDAV_SERVICE_UNAVAILABLE", cause: "upstream_http_503", retryable: true};
  }
  if (status === 504) {
    return {category: "http_server", code: "WEBDAV_GATEWAY_TIMEOUT", cause: "upstream_http_504", retryable: true};
  }
  return {category: "http_server", code: "WEBDAV_SERVER_ERROR", cause: `upstream_http_${status}`, retryable: true};
}

// Classify any upstream WebDAV failure (HTTP object, backend payload, Error,
// network/TLS/timeout exception, string, or opaque null/false) into a structured
// diagnostic error descriptor.
export function classifyWebDavError(input, options = {}) {
  const opts = options && typeof options === "object" ? options : {};
  const operation = typeof opts.operation === "string" && opts.operation.trim() ? opts.operation.trim() : null;
  const extracted = extractRawErrorFields(input);
  const status = extracted.status;
  const statusText = extracted.statusText ?? (status !== null ? (HTTP_STATUS_TEXT[status] ?? null) : null);
  const upstreamCode = extracted.upstreamCode;
  const upperCode = upstreamCode ? upstreamCode.toUpperCase() : "";
  const combinedText = `${extracted.message} ${extracted.causeText ?? ""}`.trim();

  let category = "unknown";
  let code = "WEBDAV_UNKNOWN_ERROR";
  let cause = extracted.causeText ?? "unknown_error";
  let retryable = false;

  if (extracted.kind === "empty") {
    category = "protocol";
    code = "WEBDAV_EMPTY_RESPONSE";
    cause = "empty_response";
    retryable = false;
  } else if (extracted.kind === "boolean_false") {
    category = "unknown";
    code = "WEBDAV_OPERATION_FAILED";
    cause = "opaque_boolean_failure";
    retryable = false;
  } else if (status !== null && status >= 400) {
    ({category, code, cause, retryable} = classifyHttpStatus(status));
    if (extracted.causeText && !cause.startsWith("invalid_") && !cause.startsWith("access_")) {
      cause = extracted.causeText;
    }
  } else if (upperCode === "BRIDGE_READ_ONLY" || upperCode === "WEBDAV_READ_ONLY") {
    category = "auth";
    code = "WEBDAV_READ_ONLY";
    cause = "read_only";
    retryable = false;
  } else if (upperCode === "BRIDGE_DISPOSED" || upperCode === "BRIDGE_EXPIRED") {
    category = "protocol";
    code = upperCode;
    cause = "bridge_session_closed";
    retryable = false;
  } else if (upperCode === "WEBDAV_INVALID_CONFIG") {
    category = "validation";
    code = "WEBDAV_INVALID_CONFIG";
    cause = extracted.causeText ?? "invalid_config";
    retryable = false;
  } else if (TIMEOUT_CODES.has(upperCode) || upperCode === "ABORTERROR" || upperCode === "TIMEOUTERROR"
      || /\btimed?\s*out\b|\btimeout\b|\baborted\b/i.test(combinedText)) {
    category = "timeout";
    code = "WEBDAV_TIMEOUT";
    cause = "request_timeout";
    retryable = true;
  } else if (TLS_CODES.has(upperCode) || upperCode.startsWith("ERR_TLS_") || upperCode.startsWith("ERR_SSL_")
      || /\b(?:tls|ssl|x509|certificate|self[- ]signed|cert_has_expired)\b/i.test(combinedText)) {
    category = "tls";
    code = "WEBDAV_TLS_ERROR";
    cause = "tls_handshake_failed";
    retryable = false;
  } else if (Object.hasOwn(NETWORK_CODE_CAUSES, upperCode)
      || /\b(?:econnrefused|enotfound|econnreset|ehostunreach|enetunreach|connection refused|dns|network error|fetch failed|socket hang up)\b/i.test(combinedText)) {
    category = "network";
    code = "WEBDAV_NETWORK_ERROR";
    if (Object.hasOwn(NETWORK_CODE_CAUSES, upperCode)) {
      cause = NETWORK_CODE_CAUSES[upperCode];
    } else if (/econnrefused|connection refused/i.test(combinedText)) {
      cause = "connection_refused";
    } else if (/enotfound|dns/i.test(combinedText)) {
      cause = "dns_lookup_failed";
    } else if (/econnreset|socket hang up/i.test(combinedText)) {
      cause = "connection_reset";
    } else if (/ehostunreach|enetunreach/i.test(combinedText)) {
      cause = "host_unreachable";
    } else {
      cause = "network_failure";
    }
    retryable = true;
  } else if (/\b(?:unauthorized|invalid credentials|authentication failed|bad username|bad password|access denied|forbidden)\b/i.test(combinedText)) {
    category = "auth";
    code = /forbidden|access denied/i.test(combinedText) ? "WEBDAV_FORBIDDEN" : "WEBDAV_AUTH_FAILED";
    cause = code === "WEBDAV_FORBIDDEN" ? "access_denied" : "invalid_credentials";
    retryable = false;
  } else if (upstreamCode) {
    code = upstreamCode;
    category = "unknown";
    cause = extracted.causeText ?? upstreamCode.toLowerCase();
  }

  let message = extracted.message;
  if (!message) {
    if (status !== null) {
      message = statusText ? `WebDAV HTTP ${status} ${statusText}` : `WebDAV HTTP ${status}`;
    } else if (code === "WEBDAV_EMPTY_RESPONSE") {
      message = "WebDAV backend returned empty response";
    } else if (code === "WEBDAV_OPERATION_FAILED") {
      message = "WebDAV operation failed without upstream error detail";
    } else if (category === "timeout") {
      message = "WebDAV request timed out";
    } else if (category === "tls") {
      message = "WebDAV TLS certificate verification failed";
    } else if (category === "network") {
      message = `WebDAV network failure (${cause})`;
    } else {
      message = "WebDAV operation failed";
    }
  }

  return Object.freeze({
    status,
    statusText,
    code,
    upstreamCode,
    category,
    message,
    cause,
    retryable,
    operation,
    upstream: Object.freeze({
      status,
      statusText,
      code: upstreamCode,
      message: extracted.message || null,
    }),
  });
}

export class WebDavBridgeError extends Error {
  constructor(details) {
    const normalized = details && typeof details === "object" && Object.hasOwn(details, "category")
      ? details
      : classifyWebDavError(details);
    super(normalized.message);
    this.name = "WebDavBridgeError";
    this.status = normalized.status;
    this.statusText = normalized.statusText;
    this.code = normalized.code;
    this.upstreamCode = normalized.upstreamCode;
    this.category = normalized.category;
    this.cause = normalized.cause;
    this.retryable = normalized.retryable;
    this.operation = normalized.operation;
    this.upstream = normalized.upstream;
  }

  toJSON() {
    return {
      name: this.name,
      status: this.status,
      statusText: this.statusText,
      code: this.code,
      upstreamCode: this.upstreamCode,
      category: this.category,
      message: this.message,
      cause: this.cause,
      retryable: this.retryable,
      operation: this.operation,
      upstream: this.upstream,
    };
  }
}

// Convert a raw WebDAV RPC return value into a structured result without ever
// swallowing errors into opaque null/false values.
export function passthroughWebDavResult(rawResult, options = {}) {
  const opts = options && typeof options === "object" ? options : {};
  const fail = input => {
    const error = classifyWebDavError(input, opts);
    if (opts.throwOnError === true) throw new WebDavBridgeError(error);
    return Object.freeze({
      ok: false,
      status: error.status,
      data: null,
      error,
    });
  };

  if (rawResult === null || rawResult === undefined || rawResult === false) {
    return fail(rawResult);
  }
  if (rawResult === true) {
    return Object.freeze({ok: true, status: 200, data: true, error: null});
  }
  if (rawResult instanceof Error) {
    return fail(rawResult);
  }
  if (typeof rawResult !== "object") {
    return fail({
      code: "WEBDAV_UNEXPECTED_RESPONSE",
      message: redactWebDavSecrets(String(rawResult)),
      cause: "unexpected_primitive_response",
    });
  }

  const status = parseHttpStatus(safeRead(rawResult, "status"))
    ?? parseHttpStatus(safeRead(rawResult, "statusCode"))
    ?? parseHttpStatus(safeRead(rawResult, "httpStatus"))
    ?? parseHttpStatus(safeRead(rawResult, "http_status"));

  const explicitError = safeRead(rawResult, "error");
  const hasExplicitFailure = safeRead(rawResult, "ok") === false
    || safeRead(rawResult, "success") === false
    || (status !== null && status >= 400)
    || (explicitError !== undefined && explicitError !== null && explicitError !== false && explicitError !== "");

  if (hasExplicitFailure) {
    return fail(rawResult);
  }

  const data = Object.hasOwn(rawResult, "data") ? rawResult.data : rawResult;
  return Object.freeze({
    ok: true,
    status: status ?? 200,
    data,
    error: null,
  });
}

export function validateWebDavUrl(rawUrl) {
  if (typeof rawUrl !== "string" || !rawUrl.trim() || rawUrl.length > 2048 || CONTROL_CHARS.test(rawUrl)) {
    return {
      ok: false,
      error: classifyWebDavError({
        code: "WEBDAV_INVALID_CONFIG",
        message: "Invalid WebDAV server URL",
        cause: "invalid_url",
      }),
    };
  }
  let parsed;
  try {
    parsed = new URL(rawUrl.trim());
  } catch {
    return {
      ok: false,
      error: classifyWebDavError({
        code: "WEBDAV_INVALID_CONFIG",
        message: "Malformed WebDAV server URL",
        cause: "malformed_url",
      }),
    };
  }
  if (parsed.protocol !== "https:" && parsed.protocol !== "http:") {
    return {
      ok: false,
      error: classifyWebDavError({
        code: "WEBDAV_INVALID_CONFIG",
        message: `Unsupported WebDAV URL scheme: ${parsed.protocol}`,
        cause: "unsupported_scheme",
      }),
    };
  }
  return {ok: true, url: parsed.href};
}

// Create a Clash WebDAV service wrapper around either a Decky bridge object
// (using callRaw) or a bare async request(method, args) handler.
export function createClashWebDavService(bridgeOrRequest, options = {}) {
  const defaultOpts = options && typeof options === "object" ? options : {};
  const isBridge = Boolean(bridgeOrRequest && typeof bridgeOrRequest === "object");

  async function call(method, args = {}, callOpts = {}) {
    const mergedOpts = {...defaultOpts, ...callOpts, operation: method};
    const isWrite = mergedOpts.write === true;

    const fail = errInput => {
      const error = classifyWebDavError(errInput, mergedOpts);
      if (mergedOpts.throwOnError === true) throw new WebDavBridgeError(error);
      return Object.freeze({ok: false, status: error.status, data: null, error});
    };

    if (typeof method !== "string" || !/^[a-zA-Z][a-zA-Z0-9_]{0,95}$/.test(method)) {
      return fail({code: "WEBDAV_INVALID_CONFIG", message: "Invalid WebDAV RPC method", cause: "invalid_method"});
    }

    if (isBridge) {
      if (bridgeOrRequest.live === false) {
        return fail({code: "BRIDGE_DISPOSED", message: "Decky bridge session is disposed", cause: "bridge_disposed"});
      }
      if (isWrite && bridgeOrRequest.readOnly === true) {
        return fail({code: "WEBDAV_READ_ONLY", message: "WebDAV write blocked in read-only mode", cause: "read_only"});
      }
    }

    const invoker = isBridge
      ? (typeof bridgeOrRequest.callRaw === "function"
        ? (m, a) => bridgeOrRequest.callRaw(m, a, {write: isWrite})
        : null)
      : (typeof bridgeOrRequest === "function" ? bridgeOrRequest : null);

    if (!invoker) {
      return fail({code: "WEBDAV_BRIDGE_UNAVAILABLE", message: "WebDAV RPC handler is unavailable", cause: "missing_rpc"});
    }

    let rawResult;
    try {
      rawResult = await invoker(method, args);
    } catch (err) {
      return fail(err);
    }
    return passthroughWebDavResult(rawResult, mergedOpts);
  }

  return Object.freeze({
    call,
    async testConnection(config = {}, callOpts = {}) {
      const mergedOpts = {...defaultOpts, ...callOpts, operation: "test_webdav", write: false};
      if (!config || typeof config !== "object" || Array.isArray(config)) {
        const error = classifyWebDavError({
          code: "WEBDAV_INVALID_CONFIG",
          message: "WebDAV configuration must be an object",
          cause: "invalid_config",
        }, mergedOpts);
        if (mergedOpts.throwOnError === true) throw new WebDavBridgeError(error);
        return Object.freeze({ok: false, status: null, data: null, error});
      }
      const checked = validateWebDavUrl(config.url);
      if (!checked.ok) {
        const error = classifyWebDavError(checked.error, mergedOpts);
        if (mergedOpts.throwOnError === true) throw new WebDavBridgeError(error);
        return Object.freeze({ok: false, status: null, data: null, error});
      }
      return call("test_webdav", {...config, url: checked.url}, mergedOpts);
    },
    backup: (args = {}, callOpts = {}) => call("backup_to_webdav", args, {...callOpts, write: true}),
    restore: (args = {}, callOpts = {}) => call("restore_from_webdav", args, {...callOpts, write: true}),
    listBackups: (args = {}, callOpts = {}) => call("list_webdav_backups", args, {...callOpts, write: false}),
  });
}
