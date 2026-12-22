import asyncio
from types import SimpleNamespace

import pytest

from freefall import app_target, desktop
from freefall.app_target import App, choose_app, infer_app, local_target
from freefall.decide.base import Answer

FIREFOX = App(10, 1, ("firefox", "Firefox"))
GEDIT = App(11, 2, ("gedit",))
GIMP = App(12, 3, ("gimp-2.10", "GNU Image Manipulation Program"))
APPS = [FIREFOX, GEDIT, GIMP]
CFG = SimpleNamespace(decider="structured:orchestra:sub")


def decider(monkeypatch, choice, confidence=None, probabilities=None):
    seen = {}

    class Fake:
        async def decide(self, questions, *, text="", images=(), state=None):
            seen.update(question=questions[0], text=text, images=images)
            return [Answer("app", "choice", choice=choice, confidence=confidence, probabilities=probabilities)]

    monkeypatch.setattr(app_target, "get_decider", lambda spec, cfg: Fake())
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
    monkeypatch.setattr(app_target, "get_decider", lambda *_: pytest.fail("unexpected model call"))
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
    seen = decider(monkeypatch, "gimp-2.10 / GNU Image Manipulation Program", probabilities=None)
    assert asyncio.run(infer_app("帮我修一下这张照片的红眼", APPS, CFG)) is GIMP
    question = seen["question"]
    assert question.options[-1] == "unknown" and "firefox / Firefox" in question.options
    assert seen["text"] == "帮我修一下这张照片的红眼" and not seen["images"]


@pytest.mark.parametrize(
    "choice,confidence,probabilities",
    [
        ("unknown", None, None),
        ("gedit", 0.5, None),
        ("gedit", None, {"gedit": 0.4}),
    ],
)
def test_uncertain_answers_select_nothing(monkeypatch, choice, confidence, probabilities):
    decider(monkeypatch, choice, confidence, probabilities)
    assert asyncio.run(infer_app("解释当前窗口", APPS, CFG)) is None


def test_duplicate_instances_are_not_guessed(monkeypatch):
    decider(monkeypatch, "gedit")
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
