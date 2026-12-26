import asyncio
import json

import httpx
import pytest

from freefall.cli import _vendor_has_key
from freefall.config import ConfigError
from freefall.decide import get_decider
from freefall.decide.base import Question
from freefall.desktop import desktop_config
from freefall.providers import _http, get_provider, orchestra
from freefall.providers.base import Message, ProviderError
from freefall.safety.egress import is_local
from freefall.types import Frame


@pytest.mark.parametrize(
    "url",
    [
        "",
        "http://localhost:9",
        "http://127.0.0.1:65536",
        "http://127.0.0.1:0",
        "http://127.0.0.1:2/v1",
        "https://example.org:9",
    ],
)
def test_gateway_rejects_other_destinations(monkeypatch, url):
    monkeypatch.setenv("TUXDIVE_ORCHESTRA_URL", url)
    with pytest.raises(ConfigError):
        orchestra.gateway()


def test_discovery(monkeypatch):
    monkeypatch.delenv("TUXDIVE_ORCHESTRA_URL", raising=False)
    monkeypatch.setattr(orchestra, "_command_path", lambda name: "/tmp/praxismesh")

    def locate(args, **kw):
        assert args == ["/tmp/praxismesh", "orchestra", "status"]
        assert kw["stdin"] is kw["stderr"] is orchestra.subprocess.DEVNULL
        return '{"status":"ready","running":true,"url":"http://127.0.0.1:8888"}'

    monkeypatch.setattr(orchestra.subprocess, "check_output", locate)
    assert orchestra.gateway() == "http://127.0.0.1:8888/v1"
    with pytest.raises(ConfigError):
        get_provider("orchestra:other")


def test_discovery_falls_back_only_when_praxismesh_is_missing(monkeypatch):
    monkeypatch.delenv("TUXDIVE_ORCHESTRA_URL", raising=False)
    monkeypatch.setattr(orchestra, "_command_path", lambda name: None)

    def locate(args, **kw):
        assert args == ["orchestra", "url"]
        assert kw["stdin"] is kw["stderr"] is orchestra.subprocess.DEVNULL
        return "http://127.0.0.1:8888/\n"

    monkeypatch.setattr(orchestra.subprocess, "check_output", locate)
    assert orchestra.gateway() == "http://127.0.0.1:8888/v1"


@pytest.mark.parametrize(
    "status",
    [
        '{"status":"starting","running":true,"url":"http://127.0.0.1:8888"}',
        '{"status":"ready","running":false,"url":"http://127.0.0.1:8888"}',
        '{"status":"ready","running":true,"url":"http://localhost:8888"}',
        "not json",
    ],
)
def test_discovery_does_not_fall_back_after_praxismesh_is_found(monkeypatch, status):
    monkeypatch.delenv("TUXDIVE_ORCHESTRA_URL", raising=False)
    monkeypatch.setattr(orchestra, "_command_path", lambda name: "/tmp/praxismesh")
    monkeypatch.setattr(orchestra.subprocess, "check_output", lambda *args, **kwargs: status)

    with pytest.raises(ConfigError):
        orchestra.gateway()


def test_discovery_adds_local_bin_to_command_search(monkeypatch):
    monkeypatch.setenv("PATH", "/usr/bin")
    seen = {}

    def locate(name, *, path):
        seen["name"] = name
        seen["path"] = path
        return "/home/test/.local/bin/praxismesh"

    monkeypatch.setattr(orchestra.shutil, "which", locate)
    assert orchestra._command_path("praxismesh") == "/home/test/.local/bin/praxismesh"
    assert seen == {
        "name": "praxismesh",
        "path": "/usr/bin:" + orchestra.os.path.expanduser("~/.local/bin"),
    }


def test_offline_brain_setup_does_not_load_http_client():
    import subprocess
    import sys
    from pathlib import Path

    # pytest 本身已加载 httpx；在新解释器内检查真实导入路径。
    script = """
import sys
sys.path.insert(0, sys.argv[1])
from freefall import desktop
assert 'asyncio' not in sys.modules
from freefall.server import Hub
hub = Hub(desktop.desktop_config(demo=True), owner_token='x' * 64)
assert 'httpx' not in sys.modules and 'httpcore' not in sys.modules
"""
    subprocess.run([sys.executable, "-I", "-c", script, str(Path(__file__).resolve().parents[1] / "src")], check=True)


def test_discovery_overlaps_setup_without_inheriting_owner_token(monkeypatch):
    import os
    import threading

    from freefall import desktop

    started, configured = threading.Event(), threading.Event()
    monkeypatch.setenv("FREEFALL_OWNER_TOKEN", "x" * 64)

    def discover():
        started.set()
        assert "FREEFALL_OWNER_TOKEN" not in os.environ
        assert configured.wait(3)
        raise ConfigError("gateway not ready")

    def configure(demo):
        assert started.wait(3)
        configured.set()
        return desktop_config(demo)

    monkeypatch.setattr(desktop, "gateway", discover)
    monkeypatch.setattr(desktop, "desktop_config", configure)
    with pytest.raises(ConfigError, match="gateway not ready"):
        desktop.run_brain(False, automatic=True)


def test_desktop_roles(monkeypatch):
    monkeypatch.setenv("TUXDIVE_ORCHESTRA_URL", "http://127.0.0.1:8888")
    cfg = desktop_config()
    assert cfg.confirmations and not cfg.grounder and cfg.stt == "off"
    for kind in ("provider", "decider"):
        spec = getattr(cfg, kind)
        assert _vendor_has_key(cfg, spec)
        assert not is_local(kind, spec, cfg)
    planner = get_provider(cfg.provider, cfg)
    decider = get_decider(cfg.decider, cfg)
    assert planner.name == "orchestra:super" and decider.name == "structured:orchestra:sub"
    frame = Frame(b"fixture", 1, 1, 0)
    seen = []

    def respond(req):
        assert str(req.url) == "http://127.0.0.1:8888/v1/messages"
        assert req.headers["authorization"] == "Bearer local-gateway"
        payload = json.loads(req.content)
        seen.append(payload["model"])
        assert payload["stream"] is True
        assert payload["messages"][-1]["content"][0]["source"] == dict(
            type="base64", media_type="image/jpeg", data=frame.b64()
        )
        if len(seen) == 4:
            return httpx.Response(503, text="unavailable")
        answer = ["plan", '{"answers":[{"name":"safe","probability":0.9}]}', '{"answers":[]}'][len(seen) - 1]
        event = dict(type="content_block_delta", delta=dict(type="text_delta", text=answer))
        return httpx.Response(200, text=f'data: {json.dumps(event)}\n\ndata: {{"type":"message_stop"}}\n\n')

    async def exercise():
        async with httpx.AsyncClient(transport=httpx.MockTransport(respond)) as client:
            monkeypatch.setattr(_http, "client", lambda _: client)
            assert [s async for s in planner.stream([Message("user", "hi")], images=[frame])] == ["plan"]
            questions = [Question("safe", "predicate", "safe?")]
            answers = await decider.decide(questions, images=[frame])
            assert answers[0].probability == 0.9
            with pytest.raises(ValueError):
                await decider.decide(questions, images=[frame])
            with pytest.raises(ProviderError, match="503"):
                await decider.decide(questions, images=[frame])

    asyncio.run(exercise())
    assert seen == ["agentos-superior"] + ["agentos-subordinate"] * 3


def test_desktop_status_reports_without_touching_the_network(monkeypatch):
    from freefall import desktop

    monkeypatch.setenv("TUXDIVE_ORCHESTRA_URL", "http://127.0.0.1:8888")
    monkeypatch.setattr(desktop, "_orchestra_models", lambda url: ["agentos-superior", "agentos-subordinate"])
    info = desktop.status()
    assert info["planner"] == "orchestra:super"
    assert info["decider"] == "structured:orchestra:sub"
    assert info["orchestra"] == {
        "url": "http://127.0.0.1:8888/v1",
        "models": ["agentos-superior", "agentos-subordinate"],
        "error": None,
    }
    assert info["speech"]["error"] is None and isinstance(info["speech"]["models"], dict)

    def fail(url):
        raise OSError("no gateway")

    monkeypatch.setattr(desktop, "_orchestra_models", fail)
    info = desktop.status()
    assert info["orchestra"]["models"] == [] and "no gateway" in info["orchestra"]["error"]
