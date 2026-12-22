import asyncio
import io
import shutil
from pathlib import Path

import pytest
from PIL import Image, ImageDraw, ImageFont

from freefall.capture import visual
from freefall.types import Frame

FONT = Path("/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf")


def frame_at(y, **meta):
    image = Image.new("L", (640, 360), 255)
    if y is not None:
        ImageDraw.Draw(image).rectangle((72, y, 130, y + 10), fill=0)
    out = io.BytesIO()
    image.save(out, "JPEG", quality=70)
    return Frame(out.getvalue(), 640, 360, 0, meta=meta)


def word(text, y):
    return {"text": text, "xywh": [30, y, 40, 10], "confidence": 93}


@pytest.fixture
def calls(monkeypatch):
    seen = []
    monkeypatch.setenv("TUXDIVE_VISUAL", "ocr")
    monkeypatch.setenv("TUXDIVE_OCR_LANG", "eng")

    def read(image, lang, psm, worker):
        seen.append((image.size, lang, psm))
        words = [word("static", 20), word("old", 170)] if psm == "3" else [word("new", 16)]
        return {"ocr": "tesseract", "words": words}

    monkeypatch.setattr(visual, "_ocr", read)
    return seen


@pytest.mark.parametrize("cropped", [False, True])
def test_edit_delete_and_rollback_to_global_coordinates(calls, cropped):
    monitor = visual.VisualObserver()
    meta = {"canvas_boxes": [[5, 24, 8, 560, 304]]} if cropped else {}
    frames = [frame_at(y, changed_rect=[0, 0, 1, 1], **meta) for y in (176, 180, None)]

    def read(frame):
        result = asyncio.run(monitor.observe(frame, "linux"))
        assert result is not None
        return result["canvases"][0] if cropped else result

    first = read(frames[0])
    second = read(frames[1])
    assert [w["text"] for w in second["words"]] == ["static", "new"]
    assert second["words"][0] == first["words"][0]
    assert second["words"][1]["xywh"] == [54 if cropped else 30, 180, 40, 10]
    assert calls[1][0][1] < calls[0][0][1] // 2 and calls[1][2] == "11"
    assert read(frames[2])["words"] == first["words"][:1]
    assert len(calls) == 2  # 纯色区域直接清空，不能带回旧文字。


@pytest.mark.parametrize("cropped", [False, True])
def test_generation_display_region_language_and_disabled_mode_clear_history(calls, monkeypatch, cropped):
    monitor = visual.VisualObserver()
    meta = {"canvas_boxes": [[1, 10, 10, 550, 300]]} if cropped else {}
    frames = []
    for field, value in [
        ("display", 1),
        ("display", 2),
        ("region", [1, 2, 3, 4]),
        ("windows", [[1, 2, 3, 4]]),
        ("hold_generation", 2),
    ]:
        meta[field] = value
        frames.append(frame_at(176, **meta))
        asyncio.run(monitor.observe(frames[-1], "linux"))
    monkeypatch.setenv("TUXDIVE_OCR_LANG", "chi_sim")
    asyncio.run(monitor.observe(frames[-1], "linux"))
    monkeypatch.setenv("TUXDIVE_VISUAL", "off")
    assert asyncio.run(monitor.observe(frames[-1], "linux")) is None
    monkeypatch.setenv("TUXDIVE_VISUAL", "ocr")
    asyncio.run(monitor.observe(frames[-1], "linux"))
    assert len(calls) == 7 and all(psm == "3" for _, _, psm in calls)


def test_exact_pixel_diff_rejects_risky_cuts_and_saturated_results(calls):
    old = Image.new("L", (400, 300), 255)
    gray = old.copy()
    gray.putpixel((10, 150), 254)  # 缩略图会漏掉这个变化。

    def check(words):
        return visual._read_words(gray, "eng", (old, {"ocr": "tesseract", "words": words}), visual.OCRWorker())

    check([])
    assert calls[-1][2] == "11"
    check([{"xywh": [8, 146, 40, 18]}])  # 旧词触及变化行，下一处空白可完整包住它。
    assert calls[-1] == ((400, 29), "eng", "11")
    check([word("overlap", 136)])
    check([word("limit", 10)] * 32)
    check([word("limit", 10)] * 31)
    assert [c[2] for c in calls] == ["11", "11", "3", "3", "11", "3"]
    for im in (gray, old):
        ImageDraw.Draw(im).line((50, 0, 50, 299), fill=0)
    check([])
    assert calls[-1][0] == gray.size
    gray.putpixel((5, 0), 0)
    gray.putpixel((5, 299), 0)
    check([])
    assert calls[-1][0] == gray.size


def test_partial_failure_does_not_return_or_reuse_stale_words(monkeypatch, calls):
    monitor = visual.VisualObserver()
    first, second, again = (frame_at(y) for y in (176, 180, 180))
    asyncio.run(monitor.observe(first, "linux"))
    with monkeypatch.context() as patch:
        patch.setattr(visual, "_ocr", lambda *_: {"ocr": "timeout"})
        failed = asyncio.run(monitor.observe(second, "linux"))
    assert failed is not None and failed["ocr"] == "timeout" and "words" not in failed
    recovered = asyncio.run(monitor.observe(again, "linux"))
    assert recovered is not None and recovered["ocr"] == "tesseract"
    assert calls[-1][0] == (640, 360) and len(calls) == 2


@pytest.mark.skipif(not shutil.which("tesseract") or not FONT.exists(), reason="needs Tesseract and DejaVu")
def test_local_tesseract_matches_fresh_labels(monkeypatch):
    monkeypatch.setenv("TUXDIVE_VISUAL", "ocr")
    monkeypatch.setenv("TUXDIVE_OCR_LANG", "eng")
    monkeypatch.setenv("TUXDIVE_OCR_TIMEOUT", "10")
    monitor = visual.VisualObserver()
    frames = []
    for score in ("1200", "3400"):
        image = Image.new("RGB", (960, 540), "white")
        draw = ImageDraw.Draw(image)
        font = ImageFont.truetype(str(FONT), 30)
        for y, text in [(40, "MISSION READY"), (220, "SCORE " + score), (420, "START GAME")]:
            draw.text((120, y), text, font=font, fill="black")
        out = io.BytesIO()
        image.save(out, "JPEG", quality=70)
        frame = Frame(out.getvalue(), *image.size, 0)
        frames.append(frame)
        got = asyncio.run(monitor.observe(frame, "linux"))
        fresh = asyncio.run(visual.VisualObserver().observe(frame, "linux"))
        assert got is not None and fresh is not None
        assert [w["text"] for w in got["words"]] == [w["text"] for w in fresh["words"]]
        assert any(w["text"] == score and 218 <= w["xywh"][1] <= 240 for w in got["words"])
