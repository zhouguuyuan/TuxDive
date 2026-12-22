"""Compare CLI and resident OCR on synthetic JPEGs. No screen access or model calls."""

import argparse
import asyncio
import io
import os
from statistics import median
from time import perf_counter

from PIL import Image, ImageDraw, ImageFont

from freefall.capture.visual import VisualObserver
from freefall.elements import ElementStore
from freefall.types import Frame


def menu(score, lang):
    image = Image.new("RGB", (1280, 720), "white")
    draw = ImageDraw.Draw(image)
    if lang == "eng":
        font = ImageFont.truetype("DejaVuSans-Bold.ttf", 28)
        labels = ["MISSION READY", "NEW GAME", "START GAME", f"SCORE {score}", "LOAD GAME", "GAME OPTIONS", "EXIT MENU"]
    else:
        font = ImageFont.truetype("NotoSansCJK-Regular.ttc", 28, index=2)
        labels = ["准备就绪", "NEW GAME", "开始游戏", f"当前分数 {score}", "加载游戏", "GAME OPTIONS", "EXIT MENU"]
    for index, label in enumerate(labels):
        draw.text((125, index * 94 + 35), label, font=font, fill="black")
    out = io.BytesIO()
    image.save(out, "JPEG", quality=70)
    return Frame(out.getvalue(), *image.size, 0)


async def measure(lang):
    os.environ.update(TUXDIVE_VISUAL="ocr", TUXDIVE_OCR_LANG=lang)
    scores = ["1200", "3400"]
    frames = [menu(score, lang) for score in scores]
    paths = [(engine, scope) for engine in ("cli", "native") for scope in ("full", "incremental")]
    readers = {path: VisualObserver() for path in paths}
    samples = {path: [] for path in paths}
    processes = {}
    try:
        for n in range(10):
            results = {}
            for engine, scope in paths[:: -1 if n % 2 else 1]:
                path = engine, scope
                os.environ["TUXDIVE_OCR_ENGINE"] = engine
                reader = readers[path]
                if scope == "full":
                    reader._last = None  # 只禁用帧间复用，不重启引擎。
                start = perf_counter()
                data = await reader.observe(frames[n % 2], "linux")
                samples[path].append((perf_counter() - start) * 1000)
                if not data or data.get("ocr") != "tesseract":
                    raise RuntimeError(f"Check Tesseract language data and TUXDIVE_OCR_TIMEOUT: {lang} {path}")
                if engine == "native":
                    proc = reader._worker and reader._worker._process
                    if not proc or proc.poll() is not None or processes.setdefault(path, proc) is not proc:
                        raise RuntimeError("Native worker unavailable or restarted; not a resident measurement")
                results[path] = data["words"]
            for scope in ("full", "incremental"):
                if results["cli", scope] != results["native", scope]:
                    raise RuntimeError(f"Word, box or confidence mismatch: {lang} {scope} sample {n}")
            full, local = ([(w["text"], w["xywh"]) for w in results["cli", scope]] for scope in ("full", "incremental"))
            if full != local or not any(text == scores[n % 2] for text, _ in full):
                raise RuntimeError(f"Incremental mismatch or missing score: {lang} sample {n}")
    finally:
        for reader in readers.values():
            reader.close()
    for path, times in samples.items():
        print(f"{lang} {' '.join(path)}: first={times[0]:.2f} ms, n={len(times) - 1} median={median(times[1:]):.2f} ms")


async def pipeline(lang, delay):
    """Isolate the overlap with a controlled AX delivery delay, not a measured desktop latency."""
    os.environ.update(TUXDIVE_VISUAL="ocr", TUXDIVE_OCR_LANG=lang)
    os.environ.pop("TUXDIVE_OCR_ENGINE", None)
    os.environ.pop("TUXDIVE_VISUAL_PREFETCH", None)
    loop = asyncio.get_running_loop()
    readers = [VisualObserver(), VisualObserver()]
    frames = [menu(score, lang) for score in ("1200", "3400")]
    store = ElementStore()
    button = dict(n=1, role="AXButton", title="Start", x=124, y=223, w=205, h=44)
    store.receive(dict(table="t", frame_seq=1, frame=[1280, 720], elements=[button]))
    held: dict[int, Frame] = {}
    total, residual = [[], []], [[], []]
    processes = {}
    try:
        for n in range(10):
            results = []
            for i, path in enumerate((n % 2, 1 - n % 2)):
                reader = readers[path]
                sample = frames[n % 2]
                frame = Frame(sample.jpeg, sample.width, sample.height, 0, seq=2 + 2 * n + i)
                update = dict(unchanged=True, table="t", frame_seq=frame.seq, frame=[1280, 720])
                start = perf_counter()
                if delay:
                    loop.call_later(delay / 1000, store.receive, update)
                else:
                    store.receive(update)
                if path:
                    reader.prefetch(frame, selected=True, expect_elements=True)
                table = await store.wait_for(frame.seq, frame.width, frame.height)
                arrived = perf_counter()
                if not table or table.frame_seq != frame.seq:
                    raise RuntimeError("AX delivery failed")
                data = await reader.observe(frame, "linux", has_elements=True)
                end = perf_counter()
                proc = reader._worker and reader._worker._process
                if not proc or proc.poll() is not None or processes.setdefault(path, proc) is not proc:
                    raise RuntimeError("Expected a resident native worker; check Tesseract 5 and language data")
                score = "3400" if n % 2 else "1200"
                if not data or not any(w["text"] == score for w in data.get("words", [])):
                    raise RuntimeError(f"Missing score on {lang} sample {n}")
                results.append(data)
                if n:
                    total[path].append((end - start) * 1000)
                    residual[path].append((end - arrived) * 1000)
                # 模拟帧环仍持有前一帧，不能让弱引用在交替测试时提前失效。
                held[path] = frame
            if results[0] != results[1]:
                raise RuntimeError(f"Observation mismatch on {lang} sample {n}")
    finally:
        for reader in readers:
            reader.close()
    for path, name in enumerate(("serial", "prefetch")):
        print(
            f"{lang} AX={delay} ms {name} n={len(total[path])} total={median(total[path]):.2f} ms "
            f"after AX={median(residual[path]):.2f} ms"
        )


async def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pipeline", action="store_true", help="compare serial and concurrent AX + OCR")
    args = parser.parse_args()
    for lang in ("eng", "chi_sim+eng"):
        if args.pipeline:
            for delay in (0, 30):
                await pipeline(lang, delay)
        else:
            await measure(lang)


if __name__ == "__main__":
    asyncio.run(main())
