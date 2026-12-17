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

    def locate(args, **kw):
        assert args == ["orchestra", "url"]
        return "http://127.0.0.1:8888/\n"

    monkeypatch.setattr(orchestra.subprocess, "check_output", locate)
    assert orchestra.gateway() == "http://127.0.0.1:8888/v1"
    with pytest.raises(ConfigError):
        get_provider("orchestra:other")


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


def test_linux_prompt_prefers_open_over_super(monkeypatch):
    from freefall.brain.prompt import system_prompt

    linux = system_prompt(platform="linux", app_client=True)
    assert 'open "Name"' in linux
    assert 'open "Firefox"' in linux
    assert "Press win (the Super key)" not in linux
    assert "copy X Y W H" not in linux
    mac = system_prompt(platform="macos", app_client=True)
    assert "Press win (the Super key)" not in mac
    plain = system_prompt(platform="linux", app_client=False)
    assert '- To open an app or a folder, or to switch to an app, write open "Name"' not in plain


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
