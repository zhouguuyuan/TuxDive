"""Synthetic images only. Exercise both ends of the Linux OCR process boundary."""

import asyncio
import ctypes.util
import shutil
import signal
import subprocess
import sys
import threading
from pathlib import Path

import pytest
from PIL import Image, ImageDraw, ImageFont
from brain_host import as_brain_host
from test_server import client
from test_visual import FONT, canvas

from freefall.capture import _tesseract, visual
from freefall.capture.canvas import CanvasVision

CJK = Path("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc")
native = pytest.mark.skipif(
    sys.platform != "linux"
    or not shutil.which("tesseract")
    or not FONT.exists()
    or ctypes.util.find_library("tesseract") != "libtesseract.so.5",
    reason="needs Linux, Tesseract 5 and DejaVu",
)


@pytest.fixture
def observer(monkeypatch):
    monkeypatch.setenv("TUXDIVE_VISUAL", "ocr")
    monkeypatch.setenv("TUXDIVE_OCR_LANG", "eng")
    monkeypatch.setenv("TUXDIVE_OCR_TIMEOUT", "5")
    monkeypatch.delenv("TUXDIVE_OCR_ENGINE", raising=False)
    reader = visual.VisualObserver()
    yield reader
    reader.close()


def observe(reader, frame):
    data = asyncio.run(reader.observe(frame, "linux"))
    assert data is not None
    return data


def process(reader):
    proc = reader._worker._process
    assert proc is not None and proc.poll() is None
    return proc


def test_no_process_without_valid_opt_in(observer, monkeypatch):
    def unexpected(*args, **kwargs):
        pytest.fail("unexpected child process")

    monkeypatch.setattr(subprocess, "Popen", unexpected)
    frame = canvas()
    for mode in ("auto", "off", "regions"):
        monkeypatch.setenv("TUXDIVE_VISUAL", mode)
        asyncio.run(observer.observe(frame, "linux"))
    monkeypatch.setenv("TUXDIVE_VISUAL", "ocr")
    monkeypatch.setenv("TUXDIVE_OCR_LANG", "../invalid")
    assert observe(observer, frame)["ocr"] in ("invalid-language", "not-installed")


@native
@pytest.mark.parametrize("lang", ["eng", "chi_sim+eng"])
def test_native_matches_cli_including_confidence_and_resets_between_requests(observer, monkeypatch, lang):
    if lang != "eng" and (
        not CJK.exists() or "chi_sim" not in subprocess.check_output(["tesseract", "--list-langs"], text=True)
    ):
        pytest.skip("needs Chinese data and Noto CJK")
    font = ImageFont.truetype(str(FONT if lang == "eng" else CJK), 28, index=0 if lang == "eng" else 2)
    worker = observer._worker
    proc = None
    for psm, score in (("3", "1200"), ("11", "3400"), ("3", "1200")):
        image = Image.new("L", (800, 80), 255)
        ImageDraw.Draw(image).text((85, 8), ("SCORE " if lang == "eng" else "当前分数 ") + score, font=font, fill=0)
        result = visual._ocr(image, lang, psm, worker)
        if proc is None:
            proc = process(observer)
        assert process(observer) is proc
        with monkeypatch.context() as env:
            env.setenv("TUXDIVE_OCR_ENGINE", "cli")
            expected = visual._ocr(image, lang, psm, visual.OCRWorker())
        assert result == expected and any(w["text"] == score for w in result["words"])


@native
def test_canvas_identity_and_language_rotate_worker(observer, monkeypatch):
    def read(node, label):
        frame = canvas(label)
        frame.meta["canvas_boxes"] = [[node, 200, 140, 240, 100]]
        assert observe(observer, frame)["canvases"][0]["ocr"] == "tesseract"
        return process(observer)

    first = read(1, "PLAY")
    assert read(1, "NEXT") is first
    second = read(2, "NEXT")
    assert first.returncode is not None
    monkeypatch.setenv("TUXDIVE_OCR_LANG", "eng+eng")
    third = read(2, "NEXT")
    assert second.returncode is not None
    monkeypatch.setenv("TUXDIVE_VISUAL", "regions")
    observe(observer, canvas())
    assert third.returncode is not None


@native
def test_offline_canvas_and_session_do_not_share_a_process(observer):
    vision = CanvasVision()
    frame = canvas()
    frame.meta["canvas_boxes"] = [[5, 200, 140, 240, 100]]
    try:
        assert vision.observe_boxes(frame) == observe(observer, frame)["canvases"]
        proc = process(vision)
        assert process(observer).pid != proc.pid
        frame.meta["hold_generation"] = 1
        vision.observe_boxes(frame)
        assert proc.returncode is not None
    finally:
        vision._worker.close()


@native
def test_timeout_reaps_stalled_child_and_same_frame_can_recover(observer, monkeypatch):
    observe(observer, canvas())
    proc = process(observer)
    proc.send_signal(signal.SIGSTOP)
    frame = canvas("NEXT")
    with monkeypatch.context() as env:
        env.setenv("TUXDIVE_OCR_TIMEOUT", "0.05")
        data = observe(observer, frame)
    assert data["ocr"] == "timeout" and "words" not in data and proc.returncode is not None
    assert observe(observer, frame)["ocr"] == "tesseract"
    assert process(observer) is not proc


@native
def test_dead_worker_falls_back_to_cli_until_context_changes(observer):
    observe(observer, canvas())
    dead = process(observer)
    dead.kill()
    dead.wait()
    data = observe(observer, canvas("NEXT"))
    assert data["ocr"] == "tesseract" and observer._worker._fallback
    assert observer._worker._process is None
    frame = canvas("NEXT")
    frame.meta["region"] = [0, 0, 640, 360]
    observe(observer, frame)
    assert process(observer) is not dead


@native
def test_missing_library_keeps_cli_and_limits_child_environment(observer, monkeypatch, tmp_path):
    script = tmp_path / "missing.py"
    script.write_text("import ctypes\nctypes.CDLL('libmissing-ocr-test.so')\n")
    monkeypatch.setattr(_tesseract, "__file__", str(script))
    monkeypatch.setenv("OCR_TEST_SECRET", "not-for-child")
    popen = subprocess.Popen
    launches = []

    def spawn(args, **kwargs):
        launches.append(args[0])
        assert set(kwargs["env"]) <= {"OMP_THREAD_LIMIT", "LC_ALL", "TESSDATA_PREFIX"}
        assert kwargs["env"]["OMP_THREAD_LIMIT"] == "1"
        return popen(args, **kwargs)

    monkeypatch.setattr(subprocess, "Popen", spawn)
    for label in ("PLAY", "NEXT"):
        assert observe(observer, canvas(label))["ocr"] == "tesseract"
    assert launches == [sys.executable, shutil.which("tesseract"), shutil.which("tesseract")]


@native
def test_cancellation_cannot_restart_a_revoked_worker(observer, monkeypatch):
    async def run():
        await observer.observe(canvas(), "linux")
        proc = process(observer)
        old = observer._worker
        entered, resume = threading.Event(), threading.Event()
        read = old.read

        def pause(*args):
            entered.set()
            assert resume.wait(3)
            return read(*args)

        monkeypatch.setattr(old, "read", pause)
        task = asyncio.create_task(observer.observe(canvas("NEXT"), "linux"))
        try:
            assert await asyncio.to_thread(entered.wait, 2)
            task.cancel()
            with pytest.raises(asyncio.CancelledError):
                await task
            assert proc.returncode is not None and old is not observer._worker
        finally:
            resume.set()
        await observer.observe(canvas(), "linux")
        assert process(observer) is not proc and old._process is None

    asyncio.run(run())


def test_hold_during_observe_suppresses_even_the_original_jpeg(monkeypatch):
    async def run():
        async with client() as (_, session):

            async def revoke(frame, platform):
                session.note_frames_held("capture paused")
                session.note_frames_held(None)
                return None

            monkeypatch.setattr(session.visual, "observe", revoke)
            with pytest.raises(ValueError, match="fresh frame"):
                await session.call("observe")

    asyncio.run(run())


@native
@pytest.mark.usefixtures("observer")
def test_session_shares_one_engine_and_revokes_on_hold_and_disconnect(monkeypatch):
    as_brain_host(monkeypatch, "linux")

    async def run():
        async with client(platform="linux") as (_, session):
            brain = session.brain(planning=True)
            assert brain.visual is session.visual
            await brain.visual.observe(canvas(), "linux")
            first = process(session.visual)
            session.note_frames_held("capture paused")
            assert first.returncode is not None
            session.note_frames_held(None)
            await session.visual.observe(canvas(), "linux")
            second = process(session.visual)
        assert second.returncode is not None

    asyncio.run(run())
