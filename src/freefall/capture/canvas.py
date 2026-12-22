"""Match a selected page's Canvas observations to explicitly supplied JPEG frames."""

from __future__ import annotations

import argparse
import io
import json
import math
import os
import sys
from pathlib import Path

from PIL import Image

from ..types import Frame
from ._tesseract import OCRWorker
from .visual import _analyze, _context, _decode


def _calibration(frame: Frame, view: dict, placement: tuple[int, int, int, int]):
    x, y, w, h = placement
    width, height = view.get("width", 0), view.get("height", 0)
    if not all(type(n) is int for n in placement) or not (
        0 <= x < x + w <= frame.width and 0 <= y < y + h <= frame.height
    ):
        return None
    if not all(type(n) in (int, float) and 0 < n <= 1_000_000 for n in (width, height)):
        return None
    # Allow at most a pixel of rounding on the shorter edge. Neither DPR nor
    # browser zoom alone describes the final downscaled JPEG.
    if abs(w * height - h * width) > max(width, height):
        return None
    return w / width, h / height


def _crop(rect, view, placement, scale):
    if (
        not isinstance(rect, list)
        or len(rect) != 4
        or not all(type(n) in (float, int) and 0 <= n <= 1_000_000 for n in rect)
    ):
        return None
    x, y, w, h = rect
    if x + w > view["width"] or y + h > view["height"]:
        return None
    ox, oy, _, _ = placement
    sx, sy = scale
    # Round inwards: OCR must never expand into neighboring pixels.
    left, top = ox + math.ceil(x * sx), oy + math.ceil(y * sy)
    right, bottom = ox + math.floor((x + w) * sx), oy + math.floor((y + h) * sy)
    if right - left < 8 or bottom - top < 8:
        return None
    return left, top, right, bottom


def _translate(data, x, y):
    def move(box):
        return [x + box[0], y + box[1], *box[2:]]

    result = dict(data)
    for field in ("regions", "changes"):
        if field in data:
            result[field] = [move(box) for box in data[field]]
    if "words" in data:
        result["words"] = [{**word, "xywh": move(word["xywh"])} for word in data["words"]]
    return result


class CanvasVision:
    """One instance per selected page, borrowing the session worker or owning an offline one."""

    def __init__(self, worker: OCRWorker | None = None):
        self._worker = worker or OCRWorker()
        self._last = {}
        self._context = None

    def observe(self, frame: Frame, snapshot: dict, viewport_xywh: tuple[int, int, int, int]) -> list[dict]:
        view = snapshot.get("viewportCSS")
        scale = _calibration(frame, view, viewport_xywh) if isinstance(view, dict) else None
        crops = []
        if scale:
            for canvas in snapshot["canvases"][:16]:
                box = _crop(canvas.get("viewportXYWH"), view, viewport_xywh, scale)
                if box and canvas.get("frameId"):
                    crops.append((canvas["frameId"], canvas["documentIndex"], canvas["backendNodeId"], box))
        return self._observe(frame, crops, scale)

    def observe_boxes(self, frame: Frame) -> list[dict]:
        crops = [
            (None, None, node, (x, y, x + w, y + h))
            for node, x, y, w, h in frame.meta["canvas_boxes"]
            if w >= 8 and h >= 8
        ]
        return self._observe(frame, crops, (frame.width, frame.height))

    def _observe(self, frame: Frame, crops: list, scale) -> list[dict]:
        previous, self._last = self._last, {}
        mode = os.environ.get("TUXDIVE_VISUAL", "auto")
        if mode not in {"auto", "regions", "ocr"}:
            self._worker.bind(None)
            return []
        lang = os.environ.get("TUXDIVE_OCR_LANG", "eng") if mode == "ocr" else None
        context = _context(frame, lang)
        self._worker.bind((context, crops, scale))
        if context != self._context:
            previous = {}
        self._context = context
        gray = None
        results = []
        budget = frame.width * frame.height
        for frame_id, document, node, box in crops:
            x, y, right, bottom = box
            w, h = right - x, bottom - y
            if w * h > budget:
                continue
            if gray is None:
                gray = _decode(frame, draft=False)
                if gray is None:
                    return []
            budget -= w * h
            crop = gray.crop(box)
            key = (frame_id, document, node, box, scale)
            prior = previous.get(key)
            if prior and prior[0] == crop and prior[2].get("ocr") in (None, "tesseract"):
                small, data = prior[1], {**prior[2], "changes": []}
            else:
                data, small = _analyze(
                    crop,
                    crop.size,
                    lang,
                    prior[1] if prior else None,
                    (prior[0], prior[2]) if prior else None,
                    self._worker,
                )
            self._last[key] = crop, small, data
            results.append(
                {
                    **({"documentIndex": document} if document is not None else {}),
                    "backendNodeId": node,
                    "xywh": [x, y, w, h],
                    **_translate(data, x, y),
                }
            )
            if len(results) == 4:
                break
        return results


def main():
    parser = argparse.ArgumentParser(description="Read one tuxdive-canvas JSON line per JPEG from stdin.")
    parser.add_argument(
        "--viewport",
        required=True,
        nargs=4,
        type=int,
        metavar=("X", "Y", "W", "H"),
        help="web content rectangle in JPEG pixels, excluding browser chrome and scrollbars",
    )
    parser.add_argument("frames", nargs="+", type=Path)
    args = parser.parse_args()
    vision = CanvasVision()
    for seq, path in enumerate(args.frames):
        line = sys.stdin.readline(8_388_609)
        if not line or len(line) > 8_388_608:
            parser.error("expected one Canvas observation per JPEG (max 8 MiB)")
        try:
            snapshot = json.loads(line)
            with path.open("rb") as file:
                jpeg = file.read(16_777_217)
            if len(jpeg) > 16_777_216:
                parser.error("JPEG exceeds 16 MiB")
            with Image.open(io.BytesIO(jpeg), formats=["JPEG"]) as image:
                frame = Frame(jpeg, image.width, image.height, 0.0, seq=seq)
            result = vision.observe(frame, snapshot, tuple(args.viewport))
        except (OSError, ValueError, TypeError, AttributeError, KeyError, Image.DecompressionBombError):
            parser.error("invalid JPEG or Canvas observation")
        if not result:
            parser.error("no usable Canvas crop; check viewport placement, image size and page geometry")
        print(json.dumps(result, ensure_ascii=False), flush=True)


if __name__ == "__main__":
    main()
