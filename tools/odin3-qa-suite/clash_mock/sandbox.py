"""Own one disposable XDG fixture; never import, mount, or restore live data."""
from contextlib import contextmanager
import hashlib
import json
from pathlib import Path
from tempfile import TemporaryDirectory

from mock_clash import FAKE_TOKEN, HOST, MARKER

SAMPLE = Path(__file__).with_name("config.example.json")
EXPECTED = {
    "external-controller": f"{HOST}:0", "secret": FAKE_TOKEN,
    "allow-lan": False, "port": 0, "socks-port": 0, "mixed-port": 0,
    "redir-port": 0, "tproxy-port": 0, "mode": "rule", "proxies": [],
    "proxy-providers": {}, "rules": [],
}


@contextmanager
def isolated_fixture(port):
    """Return a manifest for an owned, fresh root, then remove that root only."""
    if type(port) is not int or not 0 < port <= 65535:
        raise ValueError("require the allocated fixture listener port")
    template = json.loads(SAMPLE.read_text(encoding="utf-8"))
    if template != EXPECTED:
        raise ValueError("unexpected sample fixture; refusing to copy it")
    # Build from constants, not input, so equality quirks cannot copy unsafe values.
    tagged = dict(EXPECTED, **{"external-controller": f"{HOST}:{port}"})
    baseline = (json.dumps(tagged, sort_keys=True, indent=2) + "\n").encode("ascii")
    with TemporaryDirectory(prefix="agy-clash-mock-") as owned:
        root = Path(owned)
        env = {key: str(root / part) for key, part in (
            ("XDG_CONFIG_HOME", "config"), ("XDG_DATA_HOME", "data"), ("XDG_CACHE_HOME", "cache")
        )}
        for directory in env.values():
            Path(directory).mkdir()
        # Intentionally not a live app's config path or an auto-discovery location.
        config = Path(env["XDG_CONFIG_HOME"]) / "agy-clash-controller.json"
        with config.open("xb") as handle:
            handle.write(baseline)
        yield {"mock": MARKER, "root": str(root), "fixture_config": str(config),
               "controller": f"http://{HOST}:{port}",
               "fixture_sha256": hashlib.sha256(baseline).hexdigest(),
               "fixture_env_not_applied": env, "product_status": "NOT_TESTED"}
