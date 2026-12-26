"""GTK 启动的独占 Brain；不复用其他进程的默认端口。"""

import json
import os
import sys
from contextlib import aclosing

from .config import Config
from .providers.orchestra import DECIDER, PLANNER, gateway


def desktop_config(demo=False):
    return Config(
        provider="fake:demo" if demo else PLANNER,
        decider="local" if demo else DECIDER,
        stt="off",
        grounder="",
        confirmations=True,
    )


NO_APP = "No single open app matches this task. Open the relevant window or describe the task more specifically."


async def select_app(request, cfg, choose=None):
    """只凭任务文本选应用。Background 必须唯一命中；其余模式改由用户在系统对话框中选屏幕。"""
    from .app_target import choose_app

    task, mode = request.get("text"), request.get("mode")
    if not isinstance(task, str) or not task.strip():
        raise ValueError("Enter a task first.")
    app = await (choose or choose_app)(task, cfg)
    if app is None:
        if mode == "background":
            raise ValueError(NO_APP)
        return None
    return {"pid": app.pid, "start_time": app.start_time, "label": app.names[0]}


def run_brain(demo, *, automatic=False):
    from concurrent.futures import ThreadPoolExecutor

    from ._owner import take_owner_token

    token = take_owner_token()
    if not token:
        raise RuntimeError("Start the session from TuxDive")
    # 每次启动都重新确认网关；先移除凭据，再让查询覆盖 asyncio 和服务模块的导入。
    with ThreadPoolExecutor(max_workers=1) as pool:
        discovery = None if demo else pool.submit(gateway)
        import asyncio

        from .cli import exit_with_app
        from .server import Hub, listen, ws_logger

        cfg = desktop_config(demo)
        if discovery is not None:
            # 在网关查询期间加载请求模块和首帧所需的解码器，不连接、不采集。
            from PIL import Image

            from .providers import _http  # noqa: F401

            Image.preinit()
            if not discovery.done():
                # HTTPX 到首次创建传输层时才导入 httpcore；只在仍等待网关时预加载。
                import httpcore  # noqa: F401

            os.environ["TUXDIVE_ORCHESTRA_URL"] = discovery.result().removesuffix("/v1")

    async def serve():
        target = None
        if automatic and not demo:
            # 在 exit_with_app 接管 stdin 之前读取界面发来的唯一一行请求。
            request = json.loads(sys.stdin.buffer.readline())
            if not isinstance(request, dict):
                raise ValueError("Enter a task first.")
            target = await select_app(request, cfg)
        exit_with_app()
        hub = Hub(cfg, owner_token=token)
        async with listen(
            hub.websocket, "127.0.0.1", 0, max_size=8 << 20, origins=[None], logger=ws_logger()
        ) as server:
            port = server.sockets[0].getsockname()[1]
            print(json.dumps(dict(port=port, planner=cfg.provider, decider=cfg.decider, target=target)), flush=True)
            await asyncio.Future()

    asyncio.run(serve())


def _orchestra_models(url):
    import urllib.request

    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    request = urllib.request.Request(url + "/models", headers={"accept": "application/json"})
    with opener.open(request, timeout=2) as response:
        data = json.load(response)
    return [str(item["id"]) for item in data.get("data", []) if isinstance(item, dict) and item.get("id")]


def status():
    """Local diagnostics for the GTK app: no screen, microphone or model call."""
    from . import __version__
    from .audio import local_speech

    info = {
        "version": __version__,
        "planner": PLANNER,
        "decider": DECIDER,
        "orchestra": {"url": None, "models": [], "error": None},
        "speech": {"python_supported": None, "runtime": None, "models": {}, "error": None},
    }
    try:
        url = gateway()
        info["orchestra"]["url"] = url
        try:
            info["orchestra"]["models"] = _orchestra_models(url)
        except Exception as exc:
            info["orchestra"]["error"] = f"{type(exc).__name__}: {exc}"
    except Exception as exc:
        info["orchestra"]["error"] = str(exc)
    try:
        info["speech"] = {
            "python_supported": bool(local_speech.python_supported()),
            "runtime": bool(local_speech.runtime_available()),
            "models": {spec: bool(local_speech.installed(spec)) for spec in local_speech.MODELS},
            "error": None,
        }
    except Exception as exc:
        info["speech"]["error"] = f"{type(exc).__name__}: {exc}"
    return info


async def dictate(spec):
    import asyncio

    from .audio.local_speech import is_local, problem
    from .audio.sources import mic_chunks
    from .audio.stt import make_stt

    if not is_local(spec):
        raise ValueError("Choose an installed local speech model")
    if why := problem(spec):
        raise RuntimeError(why)
    stt = make_stt(spec, Config(stt=spec))
    pcm = bytearray()
    async with asyncio.timeout(12), aclosing(mic_chunks()) as chunks:
        async for data, rate in chunks:
            pcm.extend(data)
            if len(pcm) >= 2 * rate * 8:
                break
    return await stt.transcribe(bytes(pcm), rate)


if __name__ == "__main__":
    try:
        match sys.argv[1:]:
            case ["dictate", model]:
                import asyncio

                print(asyncio.run(dictate(model)))
            case ["brain"] | ["demo"]:
                run_brain(sys.argv[1] == "demo")
            case ["task"]:
                run_brain(False, automatic=True)
            case ["status"]:
                print(json.dumps(status(), ensure_ascii=False, indent=1))
            case _:
                raise ValueError("Expected task, brain, demo, status or dictate MODEL")
    except Exception as exc:
        sys.exit(str(exc) or type(exc).__name__)
