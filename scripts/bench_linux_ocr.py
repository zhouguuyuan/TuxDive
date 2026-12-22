"""Compare full and incremental OCR on synthetic JPEGs. No screen access or model calls."""

import asyncio
import io
import os
from statistics import median
from time import perf_counter

from PIL import Image, ImageDraw, ImageFont

from freefall.capture.visual import VisualObserver
from freefall.types import Frame


def menu(score):
    image = Image.new("RGB", (1280, 720), "white")
    draw = ImageDraw.Draw(image)
    font = ImageFont.truetype("DejaVuSans-Bold.ttf", 28)
    labels = ["MISSION READY", "NEW GAME", "START GAME", f"SCORE {score}", "LOAD GAME", "GAME OPTIONS", "EXIT MENU"]
    for index, label in enumerate(labels):
        draw.text((125, index * 94 + 35), label, font=font, fill="black")
    out = io.BytesIO()
    image.save(out, "JPEG", quality=70)
    return Frame(out.getvalue(), *image.size, 0)


async def main():
    os.environ.update(TUXDIVE_VISUAL="ocr", TUXDIVE_OCR_LANG="eng")
    frames = [menu("1200"), menu("3400")]
    observer = VisualObserver()
    times = [[], []]
    for n in range(10):
        results: dict[int, list[tuple[str, list[int]]]] = {}
        for path in [n % 2, 1 - n % 2]:
            reader = observer if path else VisualObserver()
            start = perf_counter()
            data = await reader.observe(frames[n % 2], "linux")
            elapsed = (perf_counter() - start) * 1000
            if not data or data.get("ocr") != "tesseract":
                raise RuntimeError("Install tesseract-ocr with English data or check TUXDIVE_OCR_TIMEOUT")
            results[path] = [(w["text"], w["xywh"]) for w in data["words"]]
            if n:
                times[path].append(elapsed)
        if results[0] != results[1] or not any(text == ("3400" if n % 2 else "1200") for text, _ in results[0]):
            raise RuntimeError(f"OCR mismatch or missing score on sample {n}: {results}")
    for name, samples in zip(("fresh", "incremental"), times):
        print(f"{name}: n={len(samples)} median={median(samples):.2f} ms")


if __name__ == "__main__":
    asyncio.run(main())
