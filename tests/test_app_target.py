import asyncio
import json
from types import SimpleNamespace

import pytest

from freefall import app_target, desktop
from freefall.app_target import App, choose_app, infer_app, local_target

FIREFOX = App(10, 1, ("firefox", "Firefox"))
GEDIT = App(11, 2, ("gedit",))
GIMP = App(12, 3, ("gimp-2.10", "GNU Image Manipulation Program"))
APPS = [FIREFOX, GEDIT, GIMP]
CFG = SimpleNamespace(decider="structured:orchestra:sub")


def model(monkeypatch, reply):
    seen = {}

    class Fake:
        async def stream(self, messages, *, images=(), tools=(), max_tokens=800):
            seen.update(messages=messages, images=images)
            yield reply

    def provider(spec, cfg):
        seen["spec"] = spec
        return Fake()

    monkeypatch.setattr(app_target, "get_provider", provider)
    return seen


def test_local_match_needs_no_model():
    assert local_target("用 Firefox 搜索天气", APPS) is FIREFOX
    assert local_target("在浏览器里打开新闻", APPS) is FIREFOX
    assert local_target("帮我修一下这张照片", APPS) is None
    assert local_target("用 Firefox 打开，再贴到 gedit", APPS) is None


@pytest.mark.parametrize(
    "task,name",
    [
        ("帮我看看这个网页上的文章讲了什么", "firefox"),
        ("Summarize this WEB PAGE", "firefox"),
        ("读一下最新的邮件", "thunderbird"),
        ("检查电子表格里的公式", "soffice.bin"),
        ("解释命令行里的错误", "ptyxis"),
        ("看看微信里谁回复了我", "wechat"),
    ],
)
def test_clear_task_skips_model(monkeypatch, task, name):
    monkeypatch.setattr(app_target, "get_provider", lambda *_: pytest.fail("unexpected model call"))
    target = App(20, 2, (name,))
    assert asyncio.run(choose_app(task, CFG, lambda: [GEDIT, target])) is target


def test_local_hints_must_agree():
    browsers = [FIREFOX, App(21, 3, ("chrome",))]
    assert local_target("总结网页", browsers) is None
    assert local_target("总结Firefox里的网页", browsers) is FIREFOX
    assert local_target("把网页内容贴到 gedit", APPS) is None
    assert local_target("把这个网页用邮件发给我", APPS) is None
    assert local_target("check the webpagebuilder", APPS) is None
    assert local_target("打开微信", [App(22, 4, ("slack",))]) is None


def test_model_chooses_among_open_app_names_only(monkeypatch):
    seen = model(monkeypatch, '```json\n{"app": 3, "confidence": 0.92}\n```')
    assert asyncio.run(infer_app("帮我修一下这张照片的红眼", APPS, CFG)) is GIMP
    system, user = seen["messages"]
    payload = json.loads(user.content)
    assert seen["spec"] == "orchestra:sub" and not seen["images"]
    assert payload == {
        "apps": "1. firefox / Firefox\n2. gedit\n3. gimp-2.10 / GNU Image Manipulation Program",
        "task": "帮我修一下这张照片的红眼",
    }
    assert "10" not in user.content.replace("gimp-2.10", "")  # 不发送 PID 或启动时间


@pytest.mark.parametrize("reply", ['{"app":0,"confidence":0.9}', '{"app":2,"confidence":0.5}'])
def test_uncertain_answers_select_nothing(monkeypatch, reply):
    model(monkeypatch, reply)
    assert asyncio.run(infer_app("解释当前窗口", APPS, CFG)) is None


@pytest.mark.parametrize(
    "reply",
    [
        "I cannot tell.",
        '{"app":4,"confidence":0.9}',
        '{"app":"2","confidence":0.9}',
        '{"app":true,"confidence":0.9}',
        '{"app":2}',
        '{"app":1,"confidence":0.9} {"app":2,"confidence":0.9}',
    ],
)
def test_unreadable_answers_fail_clearly(monkeypatch, reply):
    model(monkeypatch, reply)
    with pytest.raises(RuntimeError, match="unreadable"):
        asyncio.run(infer_app("写一段笔记", APPS, CFG))


def test_duplicate_instances_are_not_guessed(monkeypatch):
    model(monkeypatch, '{"app":1,"confidence":0.95}')
    assert asyncio.run(infer_app("写一段笔记", [GEDIT, App(13, 4, ("gedit",))], CFG)) is None


def test_desktop_infrastructure_is_not_a_candidate(monkeypatch):
    rows = (
        b'[{"pid":1,"start_time":1,"names":["gnome-shell"]},'
        b'{"pid":2,"start_time":1,"names":["xdg-desktop-por","xdg-desktop-portal-gtk"]},'
        b'{"pid":3,"start_time":1,"names":["chrome","Chromium"]}]'
    )
    monkeypatch.setattr(app_target.subprocess, "check_output", lambda *a, **k: rows)
    assert [app.pid for app in app_target.open_apps()] == [3]


def test_listing_failure_leaves_the_choice_to_the_system_dialog():
    def broken():
        raise RuntimeError("no accessibility bus")

    assert asyncio.run(choose_app("explain this", CFG, broken)) is None


def test_background_requires_a_match_but_read_only_modes_share_a_screen():
    async def nothing(task, cfg):
        return None

    async def gimp(task, cfg):
        return GIMP

    with pytest.raises(ValueError, match="No single open app"):
        asyncio.run(desktop.select_app({"text": "修图", "mode": "background"}, CFG, nothing))
    assert asyncio.run(desktop.select_app({"text": "解释当前窗口", "mode": "guide"}, CFG, nothing)) is None
    assert asyncio.run(desktop.select_app({"text": "修图", "mode": "background"}, CFG, gimp)) == {
        "pid": 12,
        "start_time": 3,
        "label": "gimp-2.10",
    }
    with pytest.raises(ValueError, match="Enter a task"):
        asyncio.run(desktop.select_app({"text": "  ", "mode": "dry-run"}, CFG, gimp))
