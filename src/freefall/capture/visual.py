"""Read-only Linux observations from the exact JPEG already selected for sharing."""

from __future__ import annotations

import asyncio
import io
import json
import math
import os
import re
import shutil
import subprocess
import weakref

from PIL import Image, ImageChops, ImageDraw, ImageFilter

from ..platforms import resolve_platform
from ..types import Frame


_EDGE = [0] * 96 + [255] * 160
_CHANGE = [0] * 25 + [255] * 231
_WORD_LIMIT = 32


def _regions(mask: Image.Image, size: tuple[int, int]) -> list[list[int]]:
    # 仅在缩略图上做连通域。密集纹理不等同于数百个控件。
    w, h = mask.size
    bits = bytearray(mask.tobytes())
    if bits.count(255) > w * h // 3:
        return []
    boxes = []
    for i, active in enumerate(bits):
        if not active:
            continue
        stack = [i]
        bits[i] = 0
        left = right = i % w
        top = bottom = i // w
        count = 0
        while stack:
            j = stack.pop()
            y, x = divmod(j, w)
            count += 1
            left, right = min(left, x), max(right, x)
            bottom = max(bottom, y)
            for k in (j - 1 if x else j, j + 1 if x + 1 < w else j, j - w, j + w):
                if 0 <= k < len(bits) and bits[k]:
                    bits[k] = 0
                    stack.append(k)
        if count < 12 or right - left < 3 or bottom - top < 2:
            continue
        if (right - left + 1) * (bottom - top + 1) > w * h * 0.85:
            continue
        x0, y0 = left * size[0] // w, top * size[1] // h
        x1, y1 = math.ceil((right + 1) * size[0] / w), math.ceil((bottom + 1) * size[1] / h)
        boxes.append((count, [x0, y0, x1 - x0, y1 - y0]))
    return sorted((box for _, box in sorted(boxes, reverse=True)[:12]), key=lambda b: (b[1], b[0]))


def _words(tsv: str, size: tuple[int, int]) -> list[dict]:
    words = []
    for line in tsv.splitlines():
        cols = line.split("\t", 11)
        if len(cols) != 12 or cols[0] != "5":
            continue
        try:
            x, y, w, h = map(int, cols[6:10])
            score = float(cols[10])
        except ValueError:
            continue
        if not (60 <= score <= 100 and 0 <= x < x + w <= size[0] and 0 <= y < y + h <= size[1]):
            continue
        text = "".join(c for c in cols[11] if c.isprintable()).strip()[:64]
        if text:
            words.append({"text": text, "xywh": [x, y, w, h], "confidence": round(score)})
        if len(words) >= _WORD_LIMIT:
            break
    return words


def _ocr(gray: Image.Image, lang: str, psm: str = "3") -> dict:
    # 不把外部 JPEG、文件名、令牌或模型配置传给子进程。仅传入已解码的灰度像素。
    exe = shutil.which("tesseract")
    if not exe:
        return {"ocr": "not-installed"}
    if not re.fullmatch(r"[a-zA-Z_]{2,20}(?:\+[a-zA-Z_]{2,20}){0,3}", lang):
        return {"ocr": "invalid-language"}
    pgm = f"P5\n{gray.width} {gray.height}\n255\n".encode() + gray.tobytes()
    try:
        result = subprocess.run(
            [exe, "stdin", "stdout", "-l", lang, "--psm", psm, "-c", "tessedit_create_tsv=1"],
            input=pgm,
            capture_output=True,
            timeout=float(os.environ.get("TUXDIVE_OCR_TIMEOUT", "1.5")),
            check=True,
            env={
                "OMP_THREAD_LIMIT": "1",
                "LC_ALL": "C.UTF-8",
                **{k: os.environ[k] for k in ("TESSDATA_PREFIX",) if k in os.environ},
            },
        )
    except subprocess.TimeoutExpired:
        return {"ocr": "timeout"}
    except (OSError, subprocess.CalledProcessError):
        return {"ocr": "unavailable"}
    return {"ocr": "tesseract", "words": _words(result.stdout.decode(errors="replace"), gray.size)}


def _decode(frame: Frame, *, draft: bool) -> Image.Image | None:
    size = (frame.width, frame.height)
    if min(size) < 8 or frame.width * frame.height > 8_388_608:
        return None
    try:
        with Image.open(io.BytesIO(frame.jpeg), formats=["JPEG"]) as image:
            if image.size != size:
                return None
            if draft:
                image.draft("L", (288, 162))
            return image.convert("L")
    except (OSError, ValueError, Image.DecompressionBombError):
        return None


def _context(frame: Frame, lang: str | None):
    return (
        frame.width,
        frame.height,
        frame.display,
        frame.meta.get("display"),
        frame.meta.get("region"),
        frame.meta.get("windows"),
        frame.meta.get("hold_generation"),
        lang,
    )


def _band(gray: Image.Image, top: int, bottom: int) -> tuple[int, int] | None:
    # 保留整行上下文，只有穿过连续的纯色行才切分，避免切开旧词或刚出现的新词。
    if bottom - top >= gray.height // 2:
        return None

    def cut(edge, direction):
        for margin in range(12, 77, 4):
            y = edge + direction * margin
            if y <= 0 or y >= gray.height:
                return max(0, min(y, gray.height))
            start = y if direction < 0 else y - 4
            lo, hi = gray.crop((0, start, gray.width, start + 4)).getextrema()
            if lo == hi:
                return y
        return None

    first, last = cut(top, -1), cut(bottom, 1)
    if first is None or last is None or last - first > gray.height // 2:
        return None
    return first, last


def _read_words(gray: Image.Image, lang: str, prior) -> dict:
    if not prior or prior[1].get("ocr") != "tesseract":
        return _ocr(gray, lang)
    old, data = prior
    words = data["words"]
    # 缩略图的变化阈值及客户端的 changed_rect 都可能漏报，必须检查 OCR 的全部输入。
    changed = ImageChops.difference(old, gray).getbbox()
    if not changed:
        return {"ocr": "tesseract", "words": words}
    band = _band(gray, changed[1], changed[3])
    if not band or len(words) == _WORD_LIMIT:
        return _ocr(gray, lang)
    top, bottom = band
    above, below = [], []
    for word in words:
        _, y, _, h = word["xywh"]
        if y + h <= top:
            above.append(word)
        elif y >= bottom:
            below.append(word)
        elif y < top or y + h > bottom:
            return _ocr(gray, lang)
    crop = gray.crop((0, top, gray.width, bottom))
    lo, hi = crop.getextrema()
    if lo != hi:
        update = _ocr(crop, lang, "11")
        if update["ocr"] != "tesseract":
            return update
        kept = len(above) + len(below)
        if kept + len(update["words"]) >= _WORD_LIMIT or (not update["words"] and kept < len(words)):
            return _ocr(gray, lang)
        for word in update["words"]:
            x, y, w, h = word["xywh"]
            above.append({**word, "xywh": [x, y + top, w, h]})
    return {"ocr": "tesseract", "words": above + below}


def _extract(frame: Frame, lang: str | None, prior):
    gray = _decode(frame, draft=not lang)
    if gray is None:
        return None
    # 仅在上一帧仍由会话持有时才解码对照，不额外缓存整屏像素。
    old = _decode(prior[0], draft=False) if lang and prior and prior[2].get("ocr") == "tesseract" else None
    return _analyze(
        gray,
        (frame.width, frame.height),
        lang,
        prior[1] if prior else None,
        (old, prior[2]) if old is not None else None,
    )


def _analyze(gray: Image.Image, size: tuple[int, int], lang: str | None, previous: Image.Image | None, prior_ocr=None):
    scale = min(1, 288 / max(size))
    small = gray.resize((max(1, round(size[0] * scale)), max(1, round(size[1] * scale))), Image.Resampling.BILINEAR)
    edges = small.filter(ImageFilter.FIND_EDGES)
    ImageDraw.Draw(edges).rectangle((0, 0, edges.width - 1, edges.height - 1), outline=0)
    mask = edges.point(_EDGE).filter(ImageFilter.MaxFilter(3))
    data = {"source": "pixels", "regions": _regions(mask, size)}
    if previous is not None and previous.size == small.size:
        diff = ImageChops.difference(previous, small).point(_CHANGE)
        data["changes"] = _regions(diff.filter(ImageFilter.MaxFilter(3)), size)
    if lang:
        data.update(_read_words(gray, lang, prior_ocr))
    return data, small


class VisualObserver:
    """One observer per consumer; no frame data in global caches or on disk."""

    def __init__(self):
        self._last = None
        self._canvas = None
        self._lock = asyncio.Lock()

    async def observe(self, frame: Frame, platform: str | None, *, has_elements: bool = False) -> dict | None:
        mode = os.environ.get("TUXDIVE_VISUAL", "auto")
        lang = os.environ.get("TUXDIVE_OCR_LANG", "eng") if mode == "ocr" else None
        key = _context(frame, lang)
        async with self._lock:
            if mode not in {"auto", "regions", "ocr"} or resolve_platform(platform) != "linux":
                self._last = self._canvas = None
                return None
            if frame.meta.get("canvas_boxes"):
                from .canvas import CanvasVision

                if self._canvas is None:
                    self._canvas = CanvasVision()
                crops = await asyncio.to_thread(self._canvas.observe_boxes, frame)
                if crops:
                    self._last = None
                    return {"source": "pixels", "canvases": crops}
            self._canvas = None
            if mode == "auto" and has_elements:
                self._last = None
                return None
            prior = None
            if self._last and self._last[0] == key:
                _, ref, small, data = self._last
                old = ref()
                if old is not None:
                    if old is frame:
                        return data
                    if old.jpeg == frame.jpeg and data.get("ocr") in (None, "tesseract"):
                        repeated = {**data, "changes": []}
                        self._last = (key, weakref.ref(frame), small, repeated)
                        return repeated
                    prior = old, small, data
            result = await asyncio.to_thread(_extract, frame, lang, prior)
            if not result:
                self._last = None
                return None
            data, small = result
            self._last = (key, weakref.ref(frame), small, data)
            return data


def visual_lines(data: dict | None, frame: Frame, space: str, *, text: bool = True) -> list[str]:
    """Prompt lines; `text=False` (run logs) keeps boxes and replaces OCR text with a count."""
    if not data:
        return []

    def box(xywh):
        if space == "norm1000":
            return [round(n * 1000 / dim) for n, dim in zip(xywh, (frame.width, frame.height) * 2)]
        return xywh

    lines = []
    for crop in data.get("canvases", []):
        lines.append(f"Canvas {box(crop['xywh'])}:")
        lines.extend(visual_lines(crop, frame, space, text=text))
    for kind in ("regions", "changes"):
        if data.get(kind):
            lines.append(f"{kind}: " + " ".join(str(box(b)) for b in data[kind]))
    words = data.get("words", [])
    if words and not text:
        return lines + [f"OCR: {len(words)} words (text not logged)"]
    for word in words:
        lines.append(f"OCR {word['confidence']}% {box(word['xywh'])} {json.dumps(word['text'], ensure_ascii=False)}")
    return lines
