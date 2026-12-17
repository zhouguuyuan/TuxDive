"""Exercise the capture-only socket protocol without a real desktop or a provider."""

import asyncio
import os
import sys
from base64 import b64decode
from io import BytesIO
from types import SimpleNamespace

import pytest
from PIL import Image

from freefall import cli
from freefall.capture import displays, portal
from freefall.capture.backends import CaptureError, open_capture
from freefall.config import Config
from freefall.server.session import Session

pytestmark = pytest.mark.skipif(sys.platform != "linux", reason="Linux helper process")


@pytest.fixture
def helper(tmp_path, monkeypatch):
    script = tmp_path / "freefall-portal"
    monkeypatch.setattr(portal, "HELPER", script)
    monkeypatch.setattr(displays, "linux_display_server", lambda: "wayland")
    monkeypatch.setattr(displays, "pick_display", lambda _: pytest.fail("unexpected X11 enumeration"))
    children = []
    popen = portal.subprocess.Popen

    def spawn(*args, **kwargs):
        child = popen(*args, **kwargs)
        children.append(child)
        return child

    monkeypatch.setattr(
        portal, "subprocess", SimpleNamespace(Popen=spawn, TimeoutExpired=portal.subprocess.TimeoutExpired)
    )

    def install(body):
        script.write_text(f"#!{sys.executable} -I\nimport os, struct, time\n" + body)
        script.chmod(0o700)
        return children

    yield install
    assert all(child.poll() is not None for child in children)


STREAM = """
while os.read(0, 1) == b'\\x01':
    header = struct.pack('>II', 128, 96)
    os.write(1, header[:3])
    data = header[3:] + bytes([0, 255, 0]) * 128 * 96
    while data:
        data = data[os.write(1, data):]
"""


def test_bench_and_offline_run(helper, tmp_path, monkeypatch, capsys):
    children = helper(STREAM)
    cfg = Config(provider="fake:demo", decider="local", runs_dir=str(tmp_path), data_dir=str(tmp_path))
    monkeypatch.setattr(cli, "_config_from_args", lambda _: cfg)
    assert cli.main(["bench", "capture", "-n", "2"]) == 0
    assert cli.main(["run", "--text", "hi"]) == 0
    assert len(children) == 2
    assert "wayland-pipewire" in capsys.readouterr().out


def test_shared_observers_and_revocation(helper):
    children = helper(STREAM)

    async def run():
        s = Session(Config(provider="fake", decider="local", max_edge=64, log_sessions=False))
        try:
            results = await asyncio.gather(s.call("observe"), s.call("observe"))
            assert len(children) == 1
            for result in results:
                with Image.open(BytesIO(b64decode(result["jpeg"]))) as image:
                    assert image.size == (64, 48)
                    assert image.getpixel((0, 0))[1] > 245
            children[0].terminate()
            async with asyncio.timeout(3):
                while not s.frames_held:
                    await asyncio.sleep(0.01)
            with pytest.raises(ValueError, match="sharing stopped"):
                await s.call("observe")
        finally:
            await s.close()

    asyncio.run(run())


@pytest.mark.parametrize("payload", [b"", bytes(8), b"\xff" * 8, bytes.fromhex("0000000400000004ff")])
def test_invalid_frame_closes_helper(helper, payload):
    helper(f"os.read(0, 1); os.write(1, {payload!r})")

    async def run():
        with pytest.raises(CaptureError):
            async with open_capture("auto", [], 0):
                pytest.fail("invalid frame accepted")

    asyncio.run(run())


def test_no_silent_fallback(helper):
    async def run():
        for index, excludes, hint in [(1, [], "--display 0"), (0, ["private"], "macOS"), (0, [], "make linux-portal")]:
            with pytest.raises(CaptureError, match=hint):
                async with open_capture("auto", excludes, index):
                    pytest.fail("unsafe fallback")

    asyncio.run(run())


@pytest.mark.parametrize("close_session", [True, False])
def test_close_during_picker(helper, close_session):
    children = helper("os.read(0, 1); time.sleep(30)")

    async def run():
        s = Session(Config(log_sessions=False))
        observing = asyncio.create_task(s.call("observe"))
        async with asyncio.timeout(3):
            while not children:
                await asyncio.sleep(0.01)
            if close_session:
                await s.close()
            else:
                observing.cancel()
            with pytest.raises(asyncio.CancelledError):
                await observing
            assert children[0].poll() is not None
            if not close_session:
                await s.close()

    asyncio.run(run())


@pytest.mark.skipif(os.getenv("FREEFALL_TEST_WAYLAND") != "1", reason="requires interactive monitor selection")
def test_real_wayland():
    """Select a monitor and move a window for five seconds. No frames leave this process."""
    from freefall.capture.capturer import Capturer
    from freefall.clock import SessionClock

    async def run():
        assert displays.linux_display_server() == "wayland"
        async with open_capture("auto", [], 0) as (backend, display, cursor):
            assert isinstance(backend, portal.PortalBackend) and cursor is None
            capture = Capturer(backend, display, SessionClock(), max_edge=960)
            nonblack = 0
            for _ in range(20):
                frame = capture.capture_once()
                if frame:
                    with Image.open(BytesIO(frame.jpeg)) as image:
                        nonblack += int(image.getbbox() is not None)
                await asyncio.sleep(0.25)
            print(display.width_pt, display.height_pt, capture.stats, "changes", capture.ring.changes)
            assert nonblack and capture.ring.changes > 1, "Expected a visible change on the shared monitor"
        assert backend.proc.poll() is not None

    asyncio.run(run())
