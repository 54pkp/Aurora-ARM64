"""Deterministic, IPv4 loopback-only Clash/Decky QA fixture (Python 3.9+)."""
import argparse
import base64
import binascii
import hashlib
import json
import re
import socket
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from socketserver import TCPServer
from urllib.parse import parse_qs, unquote, urlsplit

HOST = "127.0.0.1"
FAKE_TOKEN = "agy-clash-fixture-NOT-A-SECRET"
MARKER = "agy-clash-mock"
FIXTURES = ("alpha", "beta")
PROXIES = ("DIRECT", "AGY-ALT")
MODES = ("rule", "global", "direct")
STREAMS = ("/traffic", "/memory", "/logs", "/connections")
MAX_BODY = 4096
MAX_SUBS = 8
DAV_DIRECTORY = "/dav/"
DAV_OBJECT = "/dav/backup.json"
DAV_MULTISTATUS = (
    b'<?xml version="1.0" encoding="utf-8"?>'
    b'<D:multistatus xmlns:D="DAV:"><D:response>'
    b'<D:href>/__qa__/dav/</D:href><D:propstat><D:prop>'
    b'<D:resourcetype><D:collection/></D:resourcetype>'
    b'</D:prop><D:status>HTTP/1.1 200 OK</D:status>'
    b'</D:propstat></D:response></D:multistatus>'
)


class Problem(Exception):
    """Only fixed, synthetic messages are issued to clients."""


class Fixture:
    def __init__(self):
        self.lock = threading.Lock()
        self.reset()

    def reset(self):
        self.running = True
        self.profile = FIXTURES[0]
        self.mode = MODES[0]
        self.selected = PROXIES[0]
        self.connections = ["agy-connection-1", "agy-connection-2"]
        self.subscriptions = []
        self.serial = 0
        self.geo_revision = 0
        self.backup_bytes = None
        self.add("alpha")
        self.add("beta")

    def add(self, fixture):
        if fixture not in FIXTURES or len(self.subscriptions) >= MAX_SUBS:
            raise Problem(400, "unknown fixture or subscription limit")
        self.serial += 1
        item = {"id": f"agy-sub-{self.serial}", "fixture": fixture,
                "name": f"agy-{fixture}-{self.serial}", "revision": 0}
        self.subscriptions.append(item)
        return item

    def connection_view(self):
        return {"downloadTotal": 2048, "uploadTotal": 1024, "connections": [
            {"id": cid, "metadata": {"network": "tcp", "host": "example.invalid"},
             "chains": [self.selected], "upload": 512, "download": 1024,
             "start": "2026-01-01T00:00:00Z"} for cid in self.connections
        ]}

    def controller(self, method, path, body):
        if not self.running:
            raise Problem(503, "synthetic core stopped")
        if path == "/version" and method == "GET":
            return 200, {"meta": True, "version": "v0.0.0-agy-mock"}
        if path == "/configs":
            if method == "GET":
                return 200, {"mode": self.mode, "allow-lan": False, "port": 0,
                             "mixed-port": 0, "socks-port": 0}
            if method == "PATCH":
                if set(body) != {"mode"} or body["mode"] not in MODES:
                    raise Problem(400, "only the fixture mode is writable")
                self.mode = body["mode"]
                return 204, None
        proxy_data = {name: {"name": name, "type": "Direct" if name == "DIRECT" else "Mock",
                             "alive": True, "history": []} for name in PROXIES}
        proxy_data["AGY"] = {"name": "AGY", "type": "Selector", "now": self.selected,
                             "all": list(PROXIES), "history": []}
        if path == "/proxies" and method == "GET":
            return 200, {"proxies": proxy_data}
        if path.startswith("/proxies/"):
            pieces = path.split("/")
            if len(pieces) == 3 and pieces[2] in proxy_data:
                if method == "GET":
                    return 200, proxy_data[pieces[2]]
                if method == "PUT" and pieces[2] == "AGY":
                    if set(body) != {"name"} or body["name"] not in PROXIES:
                        raise Problem(400, "unknown fixture proxy")
                    self.selected = body["name"]
                    return 204, None
            if len(pieces) == 4 and pieces[3] == "delay" and pieces[2] in proxy_data and method == "GET":
                # Request URL/timeouts are inert; never resolve or contact them.
                return 200, {"delay": 42 if pieces[2] == "DIRECT" else 73}
        if path == "/connections" and method == "GET":
            return 200, self.connection_view()
        if method == "DELETE" and (path == "/connections" or path.startswith("/connections/")):
            if path == "/connections":
                self.connections.clear()
            else:
                cid = path.removeprefix("/connections/")
                if cid not in self.connections:
                    raise Problem(404, "unknown fixture connection")
                self.connections.remove(cid)
            return 204, None
        raise Problem(404, "unsupported fixture route")

    def stream(self, path):
        if not self.running:
            raise Problem(503, "synthetic core stopped")
        return {
            "/traffic": [{"up": 256, "down": 512}, {"up": 512, "down": 1024}],
            "/memory": [{"inuse": 1048576, "oslimit": 8388608}],
            "/logs": [{"type": "info", "payload": "agy fixture: redacted synthetic event"}],
            "/connections": [self.connection_view()],
        }[path]

    def backup_view(self):
        return {"format": "agy-clash-backup-v1", "mode": self.mode,
                "current": self.profile, "geo_revision": self.geo_revision,
                "subscriptions": self.subscriptions}

    def qa(self, method, path, body):
        if path == "/geo" and method == "GET":
            return 200, {"source": "fixture", "revision": self.geo_revision}
        if path == "/geo" and method == "POST" and not body:
            self.geo_revision += 1
            return 200, {"source": "fixture", "revision": self.geo_revision}
        if path == "/backup/snapshot" and method == "GET":
            return 200, self.backup_view()
        if path == DAV_DIRECTORY and method == "PROPFIND" and not body:
            return 207, DAV_MULTISTATUS
        if path == DAV_OBJECT and method == "PUT":
            candidate = encode(self.backup_view(), sort_keys=True)
            if encode(body, sort_keys=True) != candidate:
                raise Problem(409, "snapshot is not current synthetic state")
            status = 201 if self.backup_bytes is None else 204
            # Keep one immutable, fixture-generated object; no paths or disk writes.
            self.backup_bytes = candidate
            return status, None
        if ((path == DAV_OBJECT and method == "GET")
                or (path == "/backup/restore" and method == "POST")):
            if self.backup_bytes is None:
                raise Problem(404, "synthetic backup is empty")
            if method == "GET":
                return 200, json.loads(self.backup_bytes)
            if encode(body, sort_keys=True) != self.backup_bytes:
                raise Problem(409, "backup does not match stored synthetic snapshot")
            snapshot = json.loads(self.backup_bytes)
            self.mode = snapshot["mode"]
            self.profile = snapshot["current"]
            self.geo_revision = snapshot["geo_revision"]
            self.subscriptions = snapshot["subscriptions"]
            # Preserve the ever-increasing allocation counter across restoration.
            return 204, None
        if path == "/state" and method == "GET":
            return 200, {"mock": MARKER, "config": {
                "status": self.running, "current": self.profile, "allow_remote_access": False,
                "enhanced_mode": "redir-host", "autostart": False, "skip_steam_download": False,
                "override_dns": False, "dashboard": None},
                "subscriptions": self.subscriptions, "dashboard": {"simulated": True}}
        if path == "/reset" and method == "POST" and not body:
            self.reset()
            return 204, None
        if path == "/config" and method == "PATCH":
            if not body or set(body) - {"status", "current", "allow_remote_access"}:
                raise Problem(400, "unsupported fixture config")
            if ("status" in body and type(body["status"]) is not bool
                    or "current" in body and body["current"] not in FIXTURES
                    or "allow_remote_access" in body and type(body["allow_remote_access"]) is not bool):
                raise Problem(400, "invalid fixture config")
            if body.get("allow_remote_access"):
                raise Problem(403, "external access is never enabled")
            self.running = body.get("status", self.running)
            self.profile = body.get("current", self.profile)
            return 204, None
        if path == "/subscriptions" and method == "GET":
            return 200, {"subscriptions": self.subscriptions}
        if path == "/subscriptions" and method == "POST" and set(body) == {"fixture"}:
            return 201, self.add(body["fixture"])
        if path == "/subscriptions/order" and method == "PUT":
            ids = body.get("ids") if set(body) == {"ids"} else None
            current = {item["id"]: item for item in self.subscriptions}
            if (not isinstance(ids, list) or len(ids) != len(current)
                    or not all(isinstance(cid, str) for cid in ids) or set(ids) != set(current)):
                raise Problem(400, "invalid fixture order")
            self.subscriptions = [current[cid] for cid in ids]
            return 204, None
        pieces = path.split("/")
        if pieces[1:2] == ["subscriptions"] and len(pieces) in (3, 4):
            item = next((x for x in self.subscriptions if x["id"] == pieces[2]), None)
            if item is not None:
                if len(pieces) == 3 and method == "PATCH":
                    name = body.get("name") if set(body) == {"name"} else None
                    if not isinstance(name, str) or not re.fullmatch(r"agy-[a-z0-9-]{1,40}", name):
                        raise Problem(400, "name must be a synthetic agy label")
                    item["name"] = name
                    return 200, item
                if len(pieces) == 3 and method == "DELETE":
                    self.subscriptions.remove(item)
                    return 204, None
                if len(pieces) == 4 and method == "POST" and not body:
                    if pieces[3] == "copy":
                        copied = self.add(item["fixture"])
                        copied["revision"] = item["revision"]
                        return 201, copied
                    if pieces[3] == "update":
                        item["revision"] += 1
                        return 200, item
        raise Problem(404, "unsupported mock-only route")


def encode(obj, *, sort_keys=False):
    return json.dumps(obj, ensure_ascii=True, separators=(",", ":"),
                      sort_keys=sort_keys).encode("ascii")


class MockServer(ThreadingHTTPServer):
    allow_reuse_address = False

    def __init__(self, port=0):
        self.fixture = Fixture()
        super().__init__((HOST, port), Handler)

    def server_bind(self):
        if hasattr(socket, "SO_EXCLUSIVEADDRUSE"):
            self.socket.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
        # HTTPServer.server_bind reverse-resolves the address via getfqdn.
        # The fixture already knows its literal IPv4 address; never query DNS.
        TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address

    def handle_error(self, _request, _address):
        # Do not log query strings, request bodies or peer exception details.
        pass


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    timeout = 3

    def log_message(self, _format, *args):
        pass

    def reply(self, status, data=b"", content_type="application/json"):
        self.close_connection = True
        self.send_response(status)
        self.send_header("X-Agy-Fixture", MARKER)
        self.send_header("Cache-Control", "no-store")
        self.send_header("Connection", "close")
        self.send_header("Content-Length", str(len(data)))
        if data:
            self.send_header("Content-Type", content_type)
        self.end_headers()
        if data:
            self.wfile.write(data)

    def payload(self):
        lengths = self.headers.get_all("Content-Length", [])
        if self.headers.get("Transfer-Encoding") is not None or len(lengths) > 1:
            raise Problem(400, "invalid request framing")
        size = lengths[0] if lengths else "0"
        if not re.fullmatch(r"[0-9]{1,5}", size) or int(size) > MAX_BODY:
            raise Problem(413, "fixture payload too large")
        if not int(size):
            return {}
        contents = self.rfile.read(int(size))
        try:
            parsed = json.loads(contents) if len(contents) == int(size) else None
        except (ValueError, RecursionError):
            parsed = None
        if not isinstance(parsed, dict):
            raise Problem(400, "expected a JSON object")
        return parsed

    def websocket(self, rows):
        if (self.headers.get("Upgrade", "").lower() != "websocket"
                or "upgrade" not in {s.strip().lower() for s in self.headers.get("Connection", "").split(",")}
                or self.headers.get("Sec-WebSocket-Version") != "13"):
            raise Problem(400, "unsupported stream upgrade")
        key = self.headers.get("Sec-WebSocket-Key", "")
        try:
            valid_key = len(base64.b64decode(key, validate=True)) == 16
        except (ValueError, binascii.Error):
            valid_key = False
        if not valid_key:
            raise Problem(400, "invalid stream handshake")
        guid = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
        # RFC 6455 handshake digest, not an integrity/security feature.
        digest = hashlib.sha1((key + guid).encode("ascii"), usedforsecurity=False).digest()
        accept = base64.b64encode(digest).decode("ascii")
        self.close_connection = True
        self.send_response(101)
        self.send_header("Upgrade", "websocket")
        self.send_header("Connection", "Upgrade")
        self.send_header("Sec-WebSocket-Accept", accept)
        self.send_header("X-Agy-Fixture", MARKER)
        self.end_headers()
        for row in rows:
            data = encode(row)
            length = bytes([len(data)]) if len(data) < 126 else b"\x7e" + len(data).to_bytes(2, "big")
            self.wfile.write(b"\x81" + length + data)
        self.wfile.write(b"\x88\x02\x03\xe8")

    def dispatch(self):
        self.close_connection = True
        try:
            port = self.server.server_address[1]
            target = urlsplit(self.path)
            allowed_host = {f"{HOST}:{port}", HOST} if port == 80 else {f"{HOST}:{port}"}
            hosts = self.headers.get_all("Host", [])
            if (target.scheme or target.netloc or target.fragment or not target.path.startswith("/")
                    or len(hosts) != 1 or hosts[0] not in allowed_host):
                raise Problem(400, "literal loopback origin required")
            path = unquote(target.path, errors="strict")
            query = parse_qs(target.query, keep_blank_values=True, max_num_fields=16)
            upgrade = self.headers.get("Upgrade") is not None
            auth = self.headers.get_all("Authorization", [])
            tokens = query.get("token", [])
            ws_stream = self.command == "GET" and path in STREAMS and upgrade
            if len(auth) > 1 or (ws_stream and tokens and (auth or len(tokens) != 1)):
                raise Problem(400, "ambiguous fixture token")
            bearer = auth == [f"Bearer {FAKE_TOKEN}"]
            ws_token = ws_stream and not auth and tokens == [FAKE_TOKEN]
            if not bearer and not ws_token:
                raise Problem(401, "fixture token required")
            fixture = self.server.fixture
            if self.command == "GET" and (upgrade or path in STREAMS[:-1]):
                if path not in STREAMS:
                    raise Problem(404, "unsupported fixture stream")
                with fixture.lock:
                    rows = fixture.stream(path)
                if upgrade:
                    self.websocket(rows)
                else:
                    self.reply(200, b"".join(encode(row) + b"\n" for row in rows), "application/x-ndjson")
                return
            body = self.payload() if self.command in ("POST", "PUT", "PATCH", "PROPFIND") else {}
            with fixture.lock:
                if path.startswith("/__qa__/"):
                    status, obj = fixture.qa(self.command, path[len("/__qa__"):], body)
                else:
                    status, obj = fixture.controller(self.command, path, body)
                if isinstance(obj, bytes):
                    data, content_type = obj, "application/xml; charset=utf-8"
                else:
                    data = b"" if obj is None else encode(obj)
                    content_type = "application/json"
            self.reply(status, data, content_type)
        except Problem as error:
            status, message = error.args
            self.reply(status, encode({"error": message}))
        except (ValueError, UnicodeError):
            self.reply(400, encode({"error": "invalid fixture request"}))

    do_GET = do_PATCH = do_PUT = do_POST = do_DELETE = do_PROPFIND = dispatch


def main():
    from sandbox import isolated_fixture

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=0, help="local fixture port; 0 selects an unused port")
    parser.add_argument(
        "--mode",
        choices=("synthetic", "live"),
        default="synthetic",
        help="synthetic: controller+__qa__ fixture; live: real-UI loopback YAML subscription + WebDAV server",
    )
    args = parser.parse_args()
    if not 0 <= args.port <= 65535:
        parser.error("port out of range")
    if args.mode == "live":
        from live_server import main as live_main
        raise SystemExit(live_main(["--port", str(args.port)]))
    with MockServer(args.port) as server, isolated_fixture(server.server_address[1]) as manifest:
        print(json.dumps(manifest, ensure_ascii=True), flush=True)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass


if __name__ == "__main__":
    main()
