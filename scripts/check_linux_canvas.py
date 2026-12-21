#!/usr/bin/python3 -I
"""Check the installed Canvas reader against an isolated, local Chromium page."""

import argparse
import html
import json
import os
from pathlib import Path
import runpy
import subprocess
import tempfile
import time


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--reader", default=".venv/bin/tuxdive-canvas")
    parser.add_argument("--chromium", default="chromium")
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
        wrapper = f'<iframe srcdoc="{html.escape(inner)}"></iframe>'
        page.write_text(
            '<!doctype html><body style="margin:0"><canvas width="123" height="45" style="display:block;will-change:transform"></canvas>'
            f'<iframe srcdoc="{html.escape(wrapper)}"></iframe><input type="password" value="private-fixture-value">'
            '<script>onload=()=>{c.style.background="linear-gradient(red,blue)";document.title="fixture-ready"};'
            'const c=document.querySelector("canvas"),x=c.getContext("2d");'
            "let tick=0;setInterval(()=>{c.style.background=`linear-gradient(red,blue ${tick%40+30}%)`;"
            'x.fillStyle="#654321";x.fillRect(tick++%20,2,8,8)},40);</script>',
            encoding="utf-8",
        )
        profile = root / "profile"
        browser = subprocess.Popen(
            [
                args.chromium,
                "--headless",
                "--disable-gpu",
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
            child = frames[nested["documentIndex"]]
            parent = frames[child["parentDocumentIndex"]]
            assert parent["parentDocumentIndex"] == main_canvas["documentIndex"] == 0
            assert child["ownerBackendNodeId"] != parent["ownerBackendNodeId"]
            for canvas in canvases:
                assert canvas["frameId"] == frames[canvas["documentIndex"]]["frameId"]
                assert canvas["documentXYWH"] == [0, 0, 123, 45], canvas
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
