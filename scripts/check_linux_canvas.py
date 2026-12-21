#!/usr/bin/python3 -I
"""Check the installed Canvas reader against an isolated, local Chromium page."""

import argparse
import html
import json
import os
from pathlib import Path
import runpy
import select
import statistics
import subprocess
import sys
import tempfile
import time


def check_stream(command, endpoint, reference, root):
    from PIL import Image, ImageDraw

    cold, warm = [], []
    observations: list[str] = []
    with subprocess.Popen([*command, "--stream"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as proc:
        assert proc.stdin and proc.stdout
        try:
            for i in range(8):
                start = time.perf_counter()
                proc.stdin.write(endpoint if not i else "\n")
                proc.stdin.flush()
                assert select.select([proc.stdout], [], [], 6)[0], "stream timed out"
                line = proc.stdout.readline()
                elapsed = time.perf_counter() - start
                observations.append(line)
                sample = json.loads(line)
                assert "private-fixture-value" not in line and "file://" not in line
                assert sample["viewportCSS"] == reference["viewportCSS"]
                assert sample["canvases"] == reference["canvases"]
                if not i:
                    assert "layerDelta" not in sample
                    continue
                assert set(sample["layerDelta"]) == {"changed", "removed"}
                warm.append(elapsed)
                start = time.perf_counter()
                single = subprocess.check_output(command, input=endpoint, text=True, timeout=6)
                cold.append(time.perf_counter() - start)
                assert json.loads(single)["canvases"] == sample["canvases"]
            proc.stdin.close()
            assert proc.wait(timeout=3) == 0
        finally:
            if proc.poll() is None:
                proc.kill()
    print(
        f"7 paired reads, median ms: one-shot {statistics.median(cold) * 1000:.2f}, warm {statistics.median(warm) * 1000:.2f}"
    )

    # No browser screenshots: synthesize matching JPEGs at 2x with an explicit content origin.
    view = reference["viewportCSS"]
    w, h = int(view["width"] * 2), int(view["height"] * 2)
    paths = []
    for i in range(2):
        image = Image.new("RGB", (w + 50, h + 90), "black")
        draw = ImageDraw.Draw(image)
        draw.rectangle((60, 80, 90, 105), fill="white")
        draw.rectangle((50 + i * 80, 160, 90 + i * 80, 190), fill="white")
        path = root / f"frame-{i}.jpg"
        image.save(path, quality=90)
        paths.append(path)
    output = subprocess.check_output(
        [sys.executable, "-I", "-m", "freefall.capture.canvas", "--viewport", "20", "60", str(w), str(h), *paths],
        input="".join(observations[-2:]),
        text=True,
        timeout=6,
        env={**os.environ, "TUXDIVE_VISUAL": "regions"},
    )
    before, after = map(json.loads, output.splitlines())
    assert [c["xywh"] for c in before] == [[20, 60, 246, 70], [30, 140, 246, 90]], before
    assert all(c["regions"] for c in before)
    assert not after[0]["changes"] and after[1]["changes"], after
    print("Matched JPEG crops:", [c["xywh"] for c in after], "motion only in the nested canvas")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--reader", default=".venv/bin/tuxdive-canvas")
    parser.add_argument("--chromium", default="chromium")
    parser.add_argument(
        "--discovery", type=int, choices=(0, 1000), help="benchmark desktop discovery with N text spans"
    )
    args = parser.parse_args()
    helpers = runpy.run_path(str(Path(__file__).with_name("bench_linux_cdp.py")))
    snap = Path.home() / "snap/chromium/common"
    with tempfile.TemporaryDirectory(dir=snap if snap.is_dir() else None) as tmp:
        root = Path(tmp)
        page = root / "fixture.html"
        inner = (
            '<body style="margin:0"><canvas width="123" height="45" style="display:block;will-change:transform"></canvas>'
            '<script>const c=document.querySelector("canvas"),x=c.getContext("2d");let n=0;'
            'setInterval(()=>{x.fillStyle="#123456";x.fillRect(n++%20,2,8,8)},40);</script>'
        )
        wrapper = f'<body style="margin:0"><iframe style="display:block;border:3px solid" srcdoc="{html.escape(inner)}"></iframe>'
        body = (
            '<!doctype html><body style="margin:0;height:1800px"><canvas width="123" height="45" style="display:block;will-change:transform"></canvas>'
            f'<iframe style="display:block;border:2px solid" srcdoc="{html.escape(wrapper)}"></iframe><input type="password" value="private-fixture-value">'
            '<script>onload=()=>{scrollTo(0,10);c.style.background="linear-gradient(red,blue)";document.title="fixture-ready"};'
            'const c=document.querySelector("canvas"),x=c.getContext("2d");'
            "let tick=0;setInterval(()=>{c.style.background=`linear-gradient(red,blue ${tick%40+30}%)`;"
            'x.fillStyle="#654321";x.fillRect(tick++%20,2,8,8)},40);</script>'
        )
        if args.discovery is not None:
            body = (
                '<!doctype html><body style="margin:0"><canvas style="display:block;will-change:transform"></canvas>'
                + "<span>item</span>" * args.discovery
                + '<script>onload=()=>document.title="fixture-ready"</script>'
            )
        page.write_text(body, encoding="utf-8")
        profile = root / "profile"
        browser = subprocess.Popen(
            [
                args.chromium,
                "--headless",
                "--disable-gpu",
                "--force-device-scale-factor=2",
                "--no-first-run",
                "--disable-background-networking",
                "--disable-component-update",
                "--remote-debugging-port=0",
                f"--user-data-dir={profile}",
                page.as_uri(),
            ],
            start_new_session=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        try:
            port, _ = helpers["wait_active_port"](profile)
            deadline = time.monotonic() + 5
            while True:
                targets = helpers["json_list"](port)
                target = next((t for t in targets if t.get("type") == "page" and t.get("url") == page.as_uri()), None)
                if target and target.get("title") == "fixture-ready":
                    break
                if time.monotonic() > deadline:
                    raise RuntimeError("fixture page did not open")
                time.sleep(0.05)
            endpoint = target["webSocketDebuggerUrl"] + "\n"
            if args.discovery is not None:
                output = subprocess.check_output(
                    [
                        "cargo",
                        "test",
                        "--locked",
                        "--release",
                        "-j1",
                        "--manifest-path",
                        "clients/Cargo.toml",
                        "-p",
                        "freefall-linux",
                        "--lib",
                        "--",
                        "--ignored",
                        "--exact",
                        "cdp::canvas::desktop::tests::chromium_discovery",
                        "--nocapture",
                    ],
                    env=dict(os.environ, CANVAS_FIXTURE_PID=str(browser.pid)),
                    input=endpoint,
                    text=True,
                )
                assert "11 paired projections" in output, output
                print(f"{args.discovery} spans: {output}")
                return
            # A different PID must be rejected before sending the page path.
            denied = subprocess.run(
                [args.reader, str(os.getpid())], input=endpoint, text=True, capture_output=True, timeout=6
            )
            assert denied.returncode != 0 and not denied.stdout and "does not own" in denied.stderr, denied.stderr
            data = subprocess.check_output([args.reader, str(browser.pid)], input=endpoint, text=True, timeout=6)
            assert "private-fixture-value" not in data and page.as_uri() not in data
            result = json.loads(data)
            frames = result["documents"]
            assert len(frames) == 3 and len({f["frameId"] for f in frames}) == 3, frames
            canvases = result["canvases"]
            assert len(canvases) == 2, canvases
            main_canvas, nested = canvases
            assert result["viewportCSS"]["pageY"] == 10, result["viewportCSS"]
            assert main_canvas.get("viewportXYWH") == [0, 0, 123, 35], main_canvas
            assert nested.get("viewportXYWH") == [5, 40, 123, 45], nested
            child = frames[nested["documentIndex"]]
            parent = frames[child["parentDocumentIndex"]]
            assert parent["parentDocumentIndex"] == main_canvas["documentIndex"] == 0
            assert child["ownerBackendNodeId"] != parent["ownerBackendNodeId"]
            for canvas in canvases:
                assert canvas["frameId"] == frames[canvas["documentIndex"]]["frameId"]
                # DOMSnapshot bounds in this Chromium build include the 2x device scale.
                assert canvas["documentXYWH"] == [0, 0, 246, 90], canvas
            assert result["layerStatus"] == "available" and all(c["layerIds"] for c in canvases), canvases
            assert isinstance(result["painted"], list)
            assert set(main_canvas["layerIds"]).isdisjoint(nested["layerIds"])
            print(
                result["layerStatus"],
                "painted clips:",
                len(result["painted"]),
                "documents:",
                len(frames),
                "canvas layer counts:",
                [len(c["layerIds"]) for c in canvases],
            )
            if os.environ.get("TUXDIVE_CDP_PAINT_COMMANDS") == "1":
                # The gradient produces a picture even when the 2D backing texture does not.
                summaries = result["paintCommands"]
                failures = result["paintCommandFailures"]
                owners = {layer: c for c in canvases for layer in c["layerIds"]}
                assert len(summaries) + len(failures) == len(owners)
                for entry in summaries + failures:
                    owner = owners[entry["layerId"]]
                    assert entry["backendNodeId"] == owner["backendNodeId"]
                    assert entry["documentIndex"] == owner["documentIndex"]
                assert any(
                    entry["layerId"] in main_canvas["layerIds"] and entry["commands"].get("drawRect", 0) > 0
                    for entry in summaries
                ), (summaries, failures)
                print("paint command summaries:", summaries, "failed stages:", [f["stage"] for f in failures])
            else:
                assert "paintCommands" not in result and "paintCommandFailures" not in result
                check_stream([args.reader, str(browser.pid)], endpoint, result, root)
        finally:
            browser.terminate()
            try:
                browser.wait(timeout=5)
            except subprocess.TimeoutExpired:
                browser.kill()
                browser.wait()
            # The network process can finish writing the profile after the browser exits.
            deadline = time.monotonic() + 2
            while time.monotonic() < deadline:
                try:
                    os.killpg(browser.pid, 0)
                except ProcessLookupError:
                    break
                time.sleep(0.02)


if __name__ == "__main__":
    main()
