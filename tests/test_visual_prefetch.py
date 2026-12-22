"""Synthetic Linux frames: delivery order, exact consumption and authorization."""

import asyncio
import json
import threading

import pytest
from brain_host import as_brain_host
from test_elements import SEARCH, payload
from test_server import ack, client, until
from test_visual import canvas

from freefall.capture import visual
from freefall.providers.fake import FakeProvider
from freefall.server.session import HEADER


@pytest.fixture(autouse=True)
def linux(monkeypatch):
    as_brain_host(monkeypatch, "linux")
    monkeypatch.setenv("TUXDIVE_VISUAL", "regions")
    monkeypatch.delenv("TUXDIVE_VISUAL_PREFETCH", raising=False)


async def finish(reader):
    assert reader._runner is not None
    async with asyncio.timeout(3):
        await reader._runner


def test_latest_only_queue_and_inflight_join(monkeypatch):
    async def run():
        reader = visual.VisualObserver()
        entered, resume = threading.Event(), threading.Event()
        seen = []
        extract = visual._extract

        def blocking(frame, *args):
            seen.append(frame.seq)
            if len(seen) == 1:
                entered.set()
                assert resume.wait(3)
            return extract(frame, *args)

        monkeypatch.setattr(visual, "_extract", blocking)
        frames = [canvas(moved=i * 10) for i in range(8)]
        for i, frame in enumerate(frames):
            frame.seq = i
        try:
            reader.prefetch(frames[0])
            assert await asyncio.to_thread(entered.wait, 2)
            runner = reader._runner
            for frame in frames[1:]:
                reader.prefetch(frame)
                assert reader._runner is runner
            resume.set()
            await finish(reader)
            assert seen == [0, 7]
            result = await reader.observe(frames[7], "linux")
            assert result and "changes" not in result and seen == [0, 7]
            entered.clear()
            resume.clear()
            seen.clear()
            reader.prefetch(frames[3], selected=True)
            assert await asyncio.to_thread(entered.wait, 2)
            reader.prefetch(frames[4])
            asyncio.get_running_loop().call_soon(resume.set)
            data = await reader.observe(frames[3], "linux")
            assert data and data["changes"] and seen == [3]
        finally:
            resume.set()
            reader.close()

    asyncio.run(run())


@pytest.mark.parametrize("crop", [False, True])
def test_previews_do_not_advance_motion_or_ocr_history(crop, monkeypatch):
    monkeypatch.setenv("TUXDIVE_VISUAL", "ocr")
    calls = []

    def read(image, lang, psm, worker):
        calls.append((image.size, psm))
        return {"ocr": "tesseract", "words": []}

    monkeypatch.setattr(visual, "_ocr", read)

    async def run():
        reader, reference = visual.VisualObserver(), visual.VisualObserver()
        first, skipped, last = (canvas(moved=d) for d in (0, 150, 80))
        if crop:
            for frame in (first, skipped, last):
                frame.meta["canvas_boxes"] = [[5, 100, 20, 500, 324]]
        for r in (reader, reference):
            await r.observe(first, "linux")
        expected = await reference.observe(last, "linux")
        for frame in (skipped, last):
            reader.prefetch(frame)
            await finish(reader)
        before = len(calls)
        actual = await reader.observe(last, "linux")
        assert before == 5 and len(calls) == before
        assert actual == expected and actual is not None
        assert (actual["canvases"][0] if crop else actual)["changes"]
        reader.close()
        reference.close()

    asyncio.run(run())


def test_same_seq_different_frame_or_late_metadata_cannot_consume_preview(monkeypatch):
    async def run():
        reader = visual.VisualObserver()
        a, b = canvas(), canvas("NEXT")
        assert a.seq == b.seq
        reader.prefetch(a)
        await finish(reader)
        assert await reader.observe(b, "linux") == await visual.VisualObserver().observe(b, "linux")
        reader.prefetch(a)
        await finish(reader)
        a.meta["canvas_boxes"] = [[1, 200, 140, 240, 100]]
        result = await reader.observe(a, "linux")
        assert result and result["canvases"][0]["xywh"] == [200, 140, 240, 100]
        reader.prefetch(b)
        await finish(reader)
        monkeypatch.setenv("TUXDIVE_VISUAL", "off")
        assert await reader.observe(b, "linux") is None
        assert reader._ready is None and reader._last is None
        reader.close()

    asyncio.run(run())


def test_late_canvas_metadata_replaces_an_inflight_full_frame(monkeypatch):
    async def run():
        reader = visual.VisualObserver()
        frame = canvas()
        original = visual._extract
        loop = asyncio.get_running_loop()

        def late(*args):
            loop.call_soon_threadsafe(frame.meta.update, {"canvas_boxes": [[3, 200, 140, 240, 100]]})
            return original(*args)

        monkeypatch.setattr(visual, "_extract", late)
        result = await reader.observe(frame, "linux")
        assert result and result["canvases"][0]["backendNodeId"] == 3
        assert reader._last is None
        reader.close()

    asyncio.run(run())


def test_prefetch_exception_retries_on_demand_without_logging_screen_content(monkeypatch, caplog):
    async def run():
        reader = visual.VisualObserver()
        frame = canvas()

        def failed(*args):
            raise RuntimeError("secret-screen-label")

        with monkeypatch.context() as patch:
            patch.setattr(visual, "_extract", failed)
            reader.prefetch(frame)
            await finish(reader)
        assert "secret-screen-label" not in caplog.text and "RuntimeError" in caplog.text
        data = await reader.observe(frame, "linux")
        assert data and data["regions"]
        reader.close()

    asyncio.run(run())


@pytest.mark.parametrize("hold", [True, False])
def test_cancellation_or_hold_discards_pending_pixels(monkeypatch, hold):
    async def run():
        async with client(platform="linux") as (_, session):
            brain = session.planning = session.brain(planning=True)
            reader = brain.visual
            entered, resume = threading.Event(), threading.Event()
            extract = visual._extract
            seen = []

            def block(frame, *args):
                seen.append(frame.seq)
                entered.set()
                assert resume.wait(3)
                return extract(frame, *args)

            monkeypatch.setattr(visual, "_extract", block)
            try:
                for seq in (18, 19):
                    session.media(HEADER.pack(1, 0.5, seq) + canvas().jpeg)
                    await session.receive(json.dumps({"type": "media.frame.meta", "data": {"seq": seq}}))
                    if seq == 18:
                        assert await asyncio.to_thread(entered.wait, 2)
                active = reader._runner
                if hold:
                    session.note_frames_held("paused")
                else:
                    reader.stop_prefetch()
                resume.set()
                with pytest.raises(asyncio.CancelledError):
                    await active
                assert seen == [18] and reader._ready is reader._pending is reader._last is None
                if hold:
                    session.note_frames_held(None)
                    brain.prefetch(session.ring.newest())
                    assert reader._runner is None
                else:
                    assert await reader.observe(session.ring.newest(), "linux")
                    assert seen == [18, 19]
            finally:
                resume.set()
                session.planning = None

    asyncio.run(run())


def test_only_valid_latest_metadata_during_planning_starts_work(monkeypatch):
    async def run():
        async with client(platform="linux", target_app="Fixture", capture="app") as (_, session):
            brain = session.brain(planning=True)
            reader = brain.visual

            async def meta(seq, **extra):
                await session.receive(json.dumps({"type": "media.frame.meta", "data": dict(seq=seq, **extra)}))

            await meta(17)
            session.planning = brain
            for seq in (18, 19):
                session.media(HEADER.pack(1, 0.5, seq) + canvas().jpeg)
            brain.prefetch(session.ring.newest())
            await meta(18)
            with pytest.raises(ValueError, match="outside frame"):
                await meta(19, canvas_boxes=[[1, 639, 20, 10, 10]])
            assert reader._runner is None
            monkeypatch.setenv("TUXDIVE_VISUAL_PREFETCH", "0")
            await meta(19)
            assert reader._runner is None
            monkeypatch.delenv("TUXDIVE_VISUAL_PREFETCH")
            monkeypatch.setenv("TUXDIVE_VISUAL", "auto")
            await meta(19)
            assert reader._runner is None  # 有结构表来源时 auto 不预读整帧。
            await meta(19, canvas_boxes=[[3, 200, 140, 240, 100]])
            await finish(reader)
            result = await reader.observe(session.ring.newest(), "linux", has_elements=True)
            assert result["canvases"][0]["backendNodeId"] == 3
            session.planning = None

    asyncio.run(run())


def test_real_turn_overlaps_ax_wait_and_consumes_verified_canvas_once(monkeypatch):
    monkeypatch.setenv("TUXDIVE_VISUAL", "ocr")

    async def run():
        async with client(platform="linux", target_app="Fixture", capture="app") as (ws, session):
            provider = FakeProvider(script='done "ok"\n')
            brain = session.brain(planning=True, model=provider)
            brain.cfg.verify_done = False
            session.elements.receive(payload(SEARCH))
            session.media(HEADER.pack(1, 0.5, 18) + canvas().jpeg)
            meta = dict(seq=18, canvas_boxes=[[7, 200, 140, 240, 100]])
            await session.receive(json.dumps({"type": "media.frame.meta", "data": meta}))
            reading = asyncio.Event()
            calls = []
            loop = asyncio.get_running_loop()

            def read(image, *args):
                calls.append(image.size)
                loop.call_soon_threadsafe(reading.set)
                return {"ocr": "tesseract", "words": [{"text": "MARKER", "xywh": [5, 6, 18, 9], "confidence": 98}]}

            monkeypatch.setattr(visual, "_ocr", read)
            original = session.elements.wait_for

            async def wait(seq, width, height, **kwargs):
                async with asyncio.timeout(2):
                    await reading.wait()
                session.elements.receive(payload(SEARCH, table="t2", seq=18, size=(640, 360)))
                return await original(seq, width, height, **kwargs)

            monkeypatch.setattr(session.elements, "wait_for", wait)
            async with asyncio.timeout(4):
                work = asyncio.create_task(brain.run("Read the menu"))
                command = (await until(ws, "computer.commands"))["cmds"][0]
                await ack(ws, command)
                assert (await work).status == "done"
            assert calls == [(240, 100)]
            message = provider.calls[0]["messages"][1].content
            assert "Search" in message and "MARKER" in message and "Canvas" in message

    asyncio.run(run())
