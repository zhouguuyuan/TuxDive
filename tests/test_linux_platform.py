"""Linux platform detection, X11 display/capture selection and honest CLI limits."""

from __future__ import annotations

import sys
from types import SimpleNamespace

import pytest

from freefall import cli, platforms
from freefall.brain.prompt import build_context
from freefall.capture import backends, displays
from freefall.capture.backends import CaptureError
from freefall.live.agent import LIVE_PROMPT, live_prompt
from freefall.types import DisplayGeometry, Frame


def test_local_platform_recognizes_linux(monkeypatch):
    monkeypatch.setattr(platforms, "sys", SimpleNamespace(platform="linux"))
    assert platforms.local_platform() == "linux"
    monkeypatch.setattr(platforms, "sys", SimpleNamespace(platform="win32"))
    assert platforms.local_platform() == "windows"
    monkeypatch.setattr(platforms, "sys", SimpleNamespace(platform="darwin"))
    assert platforms.local_platform() == "macos"


def test_linux_display_server_detects_wayland_before_x11():
    assert displays.linux_display_server({"XDG_SESSION_TYPE": "wayland", "DISPLAY": ":0"}) == "wayland"
    assert displays.linux_display_server({"WAYLAND_DISPLAY": "wayland-0", "DISPLAY": ":0"}) == "wayland"
    assert displays.linux_display_server({"XDG_SESSION_TYPE": "x11"}) == "x11"
    assert displays.linux_display_server({"DISPLAY": ":0"}) == "x11"
    assert displays.linux_display_server({}) == "none"


def test_linux_monitors_become_physical_pixel_displays_with_main_first():
    out = displays._linux_monitors_to_displays(
        [
            {"left": 1920, "top": 0, "width": 1920, "height": 1080},
            {"left": 0, "top": 0, "width": 2560, "height": 1440, "is_primary": True},
        ]
    )
    assert [(d.display_id, d.x, d.width_pt, d.height_pt, d.scale, d.is_main) for d in out] == [
        (1, 0.0, 2560.0, 1440.0, 1.0, True),
        (2, 1920.0, 1920.0, 1080.0, 1.0, False),
    ]
    # Without is_primary metadata the first monitor is the main one.
    no_primary = displays._linux_monitors_to_displays([{"left": 0, "top": 0, "width": 1280, "height": 720}])
    assert no_primary[0].is_main and no_primary[0].scale == 1.0


def test_linux_list_displays_uses_mss_monitors_and_refuses_wayland(monkeypatch):
    class FakeMSS:
        monitors = [
            {"left": 0, "top": 0, "width": 1920, "height": 1200},
            {"left": 0, "top": 0, "width": 1920, "height": 1080, "is_primary": True},
        ]

        def __enter__(self):
            return self

        def __exit__(self, *exc):
            return False

    monkeypatch.setattr(displays, "sys", SimpleNamespace(platform="linux"))
    monkeypatch.setattr(displays, "linux_display_server", lambda env=None: "x11")
    monkeypatch.setitem(sys.modules, "mss", SimpleNamespace(MSS=FakeMSS))
    out = displays.list_displays()
    assert len(out) == 1 and out[0].width_pt == 1920 and out[0].height_pt == 1080 and out[0].scale == 1.0

    monkeypatch.setattr(displays, "linux_display_server", lambda env=None: "wayland")
    with pytest.raises(RuntimeError, match="freefall-linux"):
        displays.list_displays()


def test_linux_capture_selection_and_explicit_refusals(monkeypatch):
    monkeypatch.setattr(backends, "sys", SimpleNamespace(platform="linux"))
    monkeypatch.setattr(displays, "linux_display_server", lambda env=None: "x11")
    assert isinstance(backends.make_backend("auto"), backends.MSSBackend)
    assert isinstance(backends.make_backend("mss"), backends.MSSBackend)
    with pytest.raises(CaptureError, match="macOS-only"):
        backends.make_backend("sck")
    with pytest.raises(CaptureError, match="requires macOS"):
        backends.make_backend("auto", ["some.app"])

    monkeypatch.setattr(displays, "linux_display_server", lambda env=None: "wayland")
    from freefall.capture.portal import PortalBackend

    assert isinstance(backends.make_backend("auto"), PortalBackend)
    with pytest.raises(CaptureError, match="--capture-backend auto"):
        backends.make_backend("mss")
    with pytest.raises(CaptureError, match="requires macOS"):
        backends.make_backend("auto", ["some.app"])


def test_linux_doctor_reports_cli_limits_instead_of_macos_checks(monkeypatch):
    monkeypatch.setattr(cli, "_microphone_row", lambda: ("Microphone", "ok", "fake"))
    monkeypatch.setattr(displays, "linux_display_server", lambda env=None: "wayland")
    monkeypatch.setattr("freefall.capture.portal.installed", lambda: False)
    rows = cli._perm_checks_linux()
    assert [name for name, _, _ in rows] == ["Screen capture", "Input injection", "Microphone"]
    assert rows[0][1] == "unavailable" and "make linux-portal" in rows[0][2]
    monkeypatch.setattr("freefall.capture.portal.installed", lambda: True)
    _, status, hint = cli._perm_checks_linux()[0]
    assert status == "unverified" and "PipeWire" in hint
    assert rows[1][1] == "unavailable" and "dry-run only" in rows[1][2]
    assert all(status not in {"MISSING", "DENIED"} for _, status, _ in rows)

    monkeypatch.setattr(displays, "linux_display_server", lambda env=None: "x11")
    assert cli._perm_checks_linux()[0] == ("Screen capture", "ok", "X11 capture via mss")


def test_linux_turn_context_reports_display_in_pixels(monkeypatch):
    import freefall.brain.prompt as prompt

    monkeypatch.setattr(prompt, "local_platform", lambda: "linux")
    frame = Frame(b"", 1280, 720, t=0.0, display=DisplayGeometry(1, 0, 0, 1920, 1080, 1.0))
    context = build_context(task="hi", frame=frame, turn=1, max_turns=1, held="none", confirmed=[], feedback=[])
    assert "of display 1 (1920x1080 px)" in context


def test_live_prompt_follows_the_clients_platform():
    assert "Linux PC" in live_prompt("linux") and "press ctrl+a" in live_prompt("linux")
    assert "press cmd+a" not in live_prompt("linux") and "Mac" not in live_prompt("linux")
    assert "Mac" in live_prompt("macos") and "press cmd+a" in live_prompt("macos")
    assert "Windows PC" in live_prompt("windows") and "press ctrl+a" in live_prompt("windows")
    assert LIVE_PROMPT == live_prompt()


def test_linux_refuses_python_cli_live_mode(monkeypatch, capsys):
    # Only cmd_run's platform branch is under test; no capture or input starts.
    monkeypatch.setattr(
        cli,
        "sys",
        SimpleNamespace(platform="linux", stderr=sys.stderr, stdout=sys.stdout),
    )
    rc = cli.cmd_run(
        SimpleNamespace(
            live=True,
            voice_file=None,
            voice=False,
            text="hi",
            yes_live=False,
            no_tap=False,
            config=None,
            provider="openai:gpt-6-luna",
            decider="local",
            max_turns=None,
            fps=None,
            display=None,
            stt=None,
            stt_language=None,
            runs_dir=None,
            pointer=None,
            app_provider=None,
            exclude_app=None,
            key_env=None,
        )
    )
    assert rc == 2
    assert "freefall-linux" in capsys.readouterr().err
