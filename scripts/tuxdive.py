#!/usr/bin/python3 -I
"""TuxDive 的 GTK 4 前端。

系统 GTK 与项目虚拟环境分开：本文件用系统 Python 运行，只通过子进程管道
和 JSON 行与 .venv 里的 Brain、tuxdive-session 通信。模型文本只作为显示，
授权回答只能来自共享/确认对话框里用户的点击。
"""

import collections
import datetime
import json
import os
from pathlib import Path
import queue
import secrets
import shutil
import subprocess
import sys
import threading

import gi

gi.require_version("Gdk", "4.0")
gi.require_version("Gtk", "4.0")
from gi.repository import Gdk, GLib, Gtk  # noqa: E402

BIN = Path(__file__).resolve().parent
PY = [str(BIN / "python"), "-I", "-m", "freefall.desktop"]
FREEFALL = str(BIN / "freefall")
MODES = ["dry-run", "guide", "background", "demo"]
MODE_LABELS = ["仅预演", "操作指导", "后台操作", "离线演示"]
SPEECH = ["whisper:small", "whisper:turbo", "parakeet:v3", "canary:180m-flash"]
DEFAULT_SETTINGS = {
    "mode": "dry-run",
    "target": "",
    "width": 1280,
    "speech": "whisper:small",
    "speak": False,
}


def config_dir():
    base = os.environ.get("XDG_CONFIG_HOME") or str(Path.home() / ".config")
    return Path(base) / "tuxdive"


def data_dir():
    base = os.environ.get("XDG_DATA_HOME") or str(Path.home() / ".local" / "share")
    return Path(base) / "tuxdive"


def load_json(path, default):
    try:
        data = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return default
    return data if isinstance(data, type(default)) else default


def save_json(path, data):
    path = Path(path)
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        tmp = path.with_name(path.name + ".tmp")
        tmp.write_text(json.dumps(data, ensure_ascii=False, indent=1), encoding="utf-8")
        os.replace(tmp, path)
    except OSError:
        pass


def load_settings():
    out = dict(DEFAULT_SETTINGS)
    saved = load_json(config_dir() / "settings.json", {})
    for key, value in DEFAULT_SETTINGS.items():
        candidate = saved.get(key)
        if isinstance(candidate, bool) == isinstance(value, bool) and isinstance(candidate, type(value)):
            out[key] = candidate
    if out["mode"] not in MODES:
        out["mode"] = "dry-run"
    if out["speech"] not in SPEECH:
        out["speech"] = "whisper:small"
    out["width"] = min(7680, max(320, int(out["width"])))
    return out


def save_settings(data):
    save_json(config_dir() / "settings.json", data)


def load_history():
    items = load_json(data_dir() / "history.json", [])
    return [item for item in items if isinstance(item, dict) and isinstance(item.get("task"), str)]


def save_history(items):
    save_json(data_dir() / "history.json", items[:100])


def spawn(args, env=None, drain=False, job=None):
    proc = subprocess.Popen(
        args,
        env=env,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
        bufsize=1,
    )
    if drain and job is not None:
        threading.Thread(target=job.drain_stderr, args=(proc,), daemon=True).start()
    return proc


def reap(proc):
    if proc is None:
        return
    for stream in (proc.stdin,):
        try:
            if stream:
                stream.close()
        except OSError:
            pass
    try:
        proc.wait(timeout=2)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait()
    for stream in (proc.stdout, proc.stderr):
        try:
            if stream:
                stream.close()
        except OSError:
            pass


class Job:
    def __init__(self, ui):
        self.ui = ui
        self.cancelled = threading.Event()
        self.brain = self.client = None
        self.stderr_tail = collections.deque(maxlen=20)
        self.meta = None
        self.replies = []

    def drain_stderr(self, proc):
        try:
            for line in proc.stderr:
                line = line.strip()
                if line:
                    self.stderr_tail.append(line[:500])
        except (OSError, ValueError):
            pass

    def send(self, line):
        try:
            self.client.stdin.write(line + "\n")
            self.client.stdin.flush()
        except (OSError, ValueError):
            self.cancel()

    def cancel(self):
        self.cancelled.set()
        for proc in (self.client, self.brain):
            if proc and proc.poll() is None:
                try:
                    proc.terminate()
                except OSError:
                    pass

    def post(self, kind, message):
        GLib.idle_add(self.ui.receive, self, kind, message)

    def run(self, request):
        status = "失败"
        try:
            if "argv" in request:
                self.command(request)
            else:
                self.session(request)
            status = "已结束"
        except (OSError, ValueError, KeyError, RuntimeError, subprocess.TimeoutExpired) as exc:
            tail = " | ".join(list(self.stderr_tail)[-3:])
            self.post("error", f"{exc}（{tail}）" if tail else str(exc))
        finally:
            reap(self.client)
            reap(self.brain)
            self.post("end", "已停止" if self.cancelled.is_set() else status)

    def command(self, request):
        self.client = spawn(request["argv"])
        if self.cancelled.is_set():
            return
        out, err = self.client.communicate(timeout=request.get("timeout", 90))
        if self.client.returncode:
            detail = (err or out).strip() or f"退出码 {self.client.returncode}"
            raise RuntimeError(detail)
        self.post(request.get("kind", "log"), out.strip())

    def session(self, request):
        env = dict(os.environ, FREEFALL_OWNER_TOKEN=secrets.token_hex(32))
        self.brain = spawn([*PY, "demo" if request["demo"] else "brain"], env, drain=True, job=self)
        if self.cancelled.is_set():
            return
        ready_line = queue.Queue()

        def read_ready():
            try:
                ready_line.put(self.brain.stdout.readline())
            except (OSError, ValueError):
                ready_line.put("")

        threading.Thread(target=read_ready, daemon=True).start()
        try:
            line = ready_line.get(timeout=15)
        except queue.Empty:
            raise RuntimeError("Brain 启动超时，请检查 Orchestra 和终端错误") from None
        if not line:
            raise RuntimeError("Brain 未启动，请检查 orchestra url 和终端错误")
        threading.Thread(target=self._drain_stdout, args=(self.brain,), daemon=True).start()
        ready = json.loads(line)
        env["FREEFALL_OWNER_BRAIN"] = f"ws://127.0.0.1:{int(ready['port'])}/v1/session"
        self.post("log", f"规划：{ready['planner']}　决策：{ready['decider']}")
        self.client = spawn([str(BIN / "tuxdive-session")], env, drain=True, job=self)
        if self.cancelled.is_set():
            return
        self.send(json.dumps(request))
        for line in self.client.stdout:
            line = line.strip()
            if not line:
                continue
            event = json.loads(line)
            self.post(event["kind"], event["text"])
        if self.client.wait():
            raise RuntimeError("会话未正常完成")

    @staticmethod
    def _drain_stdout(proc):
        try:
            for _ in proc.stdout:
                pass
        except (OSError, ValueError):
            pass


def button(label, action):
    widget = Gtk.Button(label=label)
    widget.connect("clicked", action)
    return widget


def column(spacing=10):
    return Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=spacing)


def row(spacing=8):
    return Gtk.Box(spacing=spacing)


def scrolled(child):
    view = Gtk.ScrolledWindow(child=child, vexpand=True, hexpand=True)
    view.set_min_content_height(120)
    return view


class Window(Gtk.ApplicationWindow):
    def __init__(self, app, test):
        super().__init__(application=app, title="TuxDive", default_width=820, default_height=700)
        self.job = self.dialog = self.speech_proc = None
        self.test = test
        self.loading = True
        self.verified = self.saw_reply = False
        self.first_run = not (config_dir() / "settings.json").exists()
        self.history = load_history()
        self.settings = load_settings()
        self.connect("close-request", self.closing)

        top = Gtk.HeaderBar()
        self.set_titlebar(top)
        self.state = Gtk.Label(label="就绪")
        top.pack_start(self.state)
        self.stop_hint = Gtk.Label(label="急停：启动会话后显示")
        top.pack_start(self.stop_hint)
        self.stop = button("停止", lambda _: self.cancel())
        self.stop.add_css_class("destructive-action")
        self.stop.set_sensitive(False)
        top.pack_end(self.stop)

        root = column(0)
        self.set_child(root)
        self.stack = Gtk.Stack(transition_type=Gtk.StackTransitionType.NONE, hexpand=True, vexpand=True)
        switch = Gtk.StackSwitcher(stack=self.stack, halign=Gtk.Align.CENTER)
        switch.set_margin_top(8)
        switch.set_margin_bottom(4)
        root.append(switch)
        root.append(self.stack)
        self.stack.add_titled(self.task_tab(), "task", "任务")
        self.stack.add_titled(self.history_tab(), "history", "历史")
        self.stack.add_titled(self.voice_tab(), "voice", "语音与备注")
        self.stack.add_titled(self.settings_tab(), "settings", "设置")
        self.stack.add_titled(self.diagnostics_tab(), "diag", "诊断")
        self.apply_settings()
        self.loading = False
        self.render_history()
        self.present()
        self.key = Gtk.EventControllerKey()
        self.key.connect("key-pressed", self.on_key)
        self.add_controller(self.key)
        if test:
            self.select_mode("demo")
            self.task_entry.set_text("demo")
            self.start.emit("clicked")
            GLib.timeout_add_seconds(25, self.expire)
        elif self.first_run:
            GLib.idle_add(self.welcome)

    def welcome(self):
        if self.dialog:
            return False
        dialog = Gtk.MessageDialog(
            transient_for=self,
            modal=True,
            message_type=Gtk.MessageType.INFO,
            buttons=Gtk.ButtonsType.OK,
            text="欢迎使用 TuxDive",
        )
        dialog.set_secondary_text(
            "• 默认是仅预演（dry-run）：只规划和显示命令，不向桌面注入输入。\n"
            "• 真实模式会通过本机 Orchestra 网关调用 Super 规划、Sub 决策；画面与任务可能被转发到远程模型并产生费用。\n"
            "• 后台模式只操作指定应用，启动后显示系统急停快捷键，随时可按停止或 Esc 取消。\n"
            "• 本地听写需要先在“语音与备注”下载 Whisper 模型；录音不会上传。\n"
            "• 首次启动的真实屏幕共享由桌面 Portal 对话框决定，拒绝或拒绝授权不会回退到其他捕获方式。"
        )
        dialog.connect("response", lambda d, _r: self.close_dialog(d))
        self.dialog = dialog
        dialog.present()
        return False

    def close_dialog(self, dialog):
        if self.dialog is dialog:
            self.dialog = None
        dialog.destroy()

    # ------------------------------------------------------------------ tabs

    def task_tab(self):
        page = column()
        for side in ("start", "end", "top", "bottom"):
            getattr(page, "set_margin_" + side)(16)
        title = Gtk.Label(label="希望桌面助手做什么？", xalign=0)
        title.add_css_class("title-2")
        page.append(title)
        intro = Gtk.Label(
            xalign=0,
            wrap=True,
            label=(
                "第一次使用：输入任务 → 选择模式（默认仅预演，不注入输入）→ 开始。"
                "真实模式会弹出系统共享/急停授权，日志中的共享与操作确认都需要你亲自点击。"
            ),
        )
        page.append(intro)
        self.task_entry = Gtk.Entry(placeholder_text="输入任务，例如：说明当前窗口里的选项")
        page.append(self.task_entry)
        controls = row()
        page.append(controls)
        self.mode = Gtk.DropDown.new_from_strings(MODE_LABELS)
        self.mode.connect("notify::selected", self.describe)
        self.target = Gtk.Entry(hexpand=True, placeholder_text="私有应用名或 pid:N，留空共享屏幕")
        self.start = button("开始", self.begin)
        self.start.add_css_class("suggested-action")
        for item in (self.mode, self.target, self.start):
            controls.append(item)
        self.hint = Gtk.Label(xalign=0, wrap=True)
        page.append(self.hint)
        options = Gtk.Expander(label="本次截图宽度")
        options.set_expanded(False)
        width_row = row()
        self.width = Gtk.SpinButton.new_with_range(320, 7680, 80)
        self.width.connect("value-changed", self.changed)
        width_row.append(Gtk.Label(label="最大宽度"))
        width_row.append(self.width)
        width_row.append(Gtk.Label(label="像素（320–7680）", xalign=0))
        options.set_child(width_row)
        page.append(options)
        logbar = row()
        logbar.append(Gtk.Label(label="本次运行记录", xalign=0, hexpand=True))
        logbar.append(button("清空显示", lambda _: self.buffer.set_text("")))
        page.append(logbar)
        self.logview = Gtk.TextView(
            editable=False,
            cursor_visible=False,
            wrap_mode=Gtk.WrapMode.WORD_CHAR,
            left_margin=10,
            right_margin=10,
            top_margin=10,
            bottom_margin=10,
        )
        self.buffer = self.logview.get_buffer()
        page.append(scrolled(self.logview))
        return page

    def history_tab(self):
        page = column()
        for side in ("start", "end", "top", "bottom"):
            getattr(page, "set_margin_" + side)(16)
        bar = row()
        bar.append(Gtk.Label(label="本机历史记录（只保存在本机）", xalign=0, hexpand=True))
        bar.append(button("刷新", lambda _: self.refresh_history()))
        bar.append(button("清空历史", self.clear_history))
        page.append(bar)
        self.history_box = Gtk.ListBox(selection_mode=Gtk.SelectionMode.NONE)
        self.history_box.set_valign(Gtk.Align.START)
        page.append(scrolled(self.history_box))
        return page

    def voice_tab(self):
        page = column()
        for side in ("start", "end", "top", "bottom"):
            getattr(page, "set_margin_" + side)(16)
        heading = Gtk.Label(label="本地听写", xalign=0)
        heading.add_css_class("title-4")
        page.append(heading)
        page.append(
            Gtk.Label(
                xalign=0,
                wrap=True,
                label="录音只交给本机已安装的语音模型，不会上传；识别结果只填入任务框，不会自动开始。",
            )
        )
        speech_row = row()
        self.speech = Gtk.DropDown.new_from_strings(SPEECH)
        self.speech.connect("notify::selected", self.changed)
        speech_row.append(self.speech)
        speech_row.append(button("本地听写 8 秒", self.dictate))
        speech_row.append(button("刷新语音模型状态", self.speech_status))
        page.append(speech_row)
        model_row = row()
        model_row.append(button("下载所选模型", self.install_speech))
        model_row.append(button("删除所选模型", self.remove_speech))
        model_row.append(Gtk.Label(label="模型下载到 ~/.freefall/models，删除后需要重新下载", xalign=0, wrap=True))
        page.append(model_row)
        self.speech_label = Gtk.Label(xalign=0, wrap=True, label="语音模型状态：未检查")
        page.append(self.speech_label)
        self.speak = Gtk.Switch(valign=Gtk.Align.CENTER)
        self.speak.connect("notify::active", self.changed)
        speak_row = row()
        speak_row.append(self.speak)
        speak_row.append(Gtk.Label(label="朗读回复（本机 spd-say；停止时一并取消）", xalign=0))
        page.append(speak_row)
        page.append(Gtk.Separator())
        heading = Gtk.Label(label="应用备注", xalign=0)
        heading.add_css_class("title-4")
        page.append(heading)
        notes_row = row()
        self.app_name = Gtk.Entry(placeholder_text="应用名")
        self.note = Gtk.Entry(placeholder_text="该应用内的指令", hexpand=True)
        notes_row.append(self.app_name)
        notes_row.append(self.note)
        page.append(notes_row)
        buttons = row()
        buttons.append(button("添加备注", self.add_note))
        buttons.append(button("删除该应用备注", self.remove_note))
        buttons.append(button("查看全部", self.list_notes))
        buttons.append(button("清空全部备注", self.clear_notes))
        page.append(buttons)
        self.notes_view = Gtk.TextView(
            editable=False, cursor_visible=False, wrap_mode=Gtk.WrapMode.WORD_CHAR, left_margin=8, top_margin=8
        )
        self.notes_buffer = self.notes_view.get_buffer()
        page.append(scrolled(self.notes_view))
        return page

    def settings_tab(self):
        page = column()
        for side in ("start", "end", "top", "bottom"):
            getattr(page, "set_margin_" + side)(16)
        heading = Gtk.Label(label="模型与决策", xalign=0)
        heading.add_css_class("title-4")
        page.append(heading)
        page.append(
            Gtk.Label(
                xalign=0,
                wrap=True,
                label=(
                    "规划器：本机 Orchestra 的 Super 角色（orchestra:super → agentos-superior）\n"
                    "快速决策：本机 Orchestra 的 Sub 角色（structured:orchestra:sub → agentos-subordinate）\n"
                    "网关仅允许本机 127.0.0.1；可在环境变量 TUXDIVE_ORCHESTRA_URL 指定。"
                    "界面不保存 API Key，也不自行切换或回退到其他模型。"
                ),
            )
        )
        page.append(Gtk.Separator())
        heading = Gtk.Label(label="数据与费用说明", xalign=0)
        heading.add_css_class("title-4")
        page.append(heading)
        page.append(
            Gtk.Label(
                xalign=0,
                wrap=True,
                label=(
                    "• 本机 Orchestra 网关不等于推理一定在本机：任务文本与共享画面可能被转发到远程模型并产生费用。\n"
                    "• 本地听写不上传录音；只有点击“开始”的任务才会进入 Brain。\n"
                    "• 历史记录、设置和应用备注只保存在本机用户目录。\n"
                    "• 默认仅预演；后台模式只对指定应用执行无障碍操作，需要系统急停快捷键。\n"
                    "• Drive 真实输入尚未通过接管与按键释放验收，当前界面不提供。"
                ),
            )
        )
        page.append(Gtk.Separator())
        heading = Gtk.Label(label="急停与快捷键", xalign=0)
        heading.add_css_class("title-4")
        page.append(heading)
        self.shortcut_label = Gtk.Label(
            xalign=0, wrap=True, label="系统急停键在每次启动真实模式时由桌面环境绑定并显示在顶栏。"
        )
        page.append(self.shortcut_label)
        page.append(Gtk.Label(xalign=0, wrap=True, label="窗口快捷键：Ctrl+Enter 开始，Esc 停止当前会话。"))
        page.append(Gtk.Separator())
        defaults = row()
        defaults.append(button("恢复默认设置", self.reset_settings))
        defaults.append(Gtk.Label(xalign=0, label="修改模式、宽度、语音与朗读开关会自动保存。"))
        page.append(defaults)
        return page

    def diagnostics_tab(self):
        page = column()
        for side in ("start", "end", "top", "bottom"):
            getattr(page, "set_margin_" + side)(16)
        bar = row()
        bar.append(Gtk.Label(label="环境、Orchestra 与本地依赖检查（不发送屏幕或麦克风）", xalign=0, hexpand=True))
        bar.append(button("运行诊断", self.diagnose))
        page.append(bar)
        self.diag_view = Gtk.TextView(
            editable=False, cursor_visible=False, wrap_mode=Gtk.WrapMode.WORD_CHAR, left_margin=8, top_margin=8
        )
        self.diag_buffer = self.diag_view.get_buffer()
        page.append(scrolled(self.diag_view))
        return page

    # ------------------------------------------------------------------ settings / history

    def apply_settings(self):
        self.select_mode(self.settings["mode"])
        self.target.set_text(self.settings["target"])
        self.width.set_value(self.settings["width"])
        self.speech.set_selected(SPEECH.index(self.settings["speech"]))
        self.speak.set_active(self.settings["speak"])
        self.describe()

    def current_settings(self):
        return {
            "mode": MODES[self.mode.get_selected()],
            "target": self.target.get_text().strip(),
            "width": self.width.get_value_as_int(),
            "speech": SPEECH[self.speech.get_selected()],
            "speak": self.speak.get_active(),
        }

    def changed(self, *_):
        if self.loading:
            return
        self.settings = self.current_settings()
        save_settings(self.settings)

    def select_mode(self, mode):
        self.mode.set_selected(MODES.index(mode) if mode in MODES else 0)

    def reset_settings(self):
        self.settings = dict(DEFAULT_SETTINGS)
        self.loading = True
        self.apply_settings()
        self.loading = False
        save_settings(self.settings)
        self.log("已恢复默认设置。")

    def render_history(self):
        while child := self.history_box.get_first_child():
            self.history_box.remove(child)
        if not self.history:
            self.history_box.append(Gtk.Label(label="还没有历史记录。", xalign=0, margin_top=8))
            return
        for index, item in enumerate(self.history):
            line = row()
            line.set_margin_top(4)
            line.set_margin_bottom(4)
            when = str(item.get("time", ""))[:16].replace("T", " ")
            mode = item.get("mode", "")
            text = item.get("task", "").replace("\n", " ")[:70]
            status = item.get("status", "")
            line.append(Gtk.Label(label=f"{when}  {mode}  {status}  {text}", xalign=0, hexpand=True))
            again = button("载入", lambda _b, i=index: self.load_history_item(i))
            delete = button("删除", lambda _b, i=index: self.delete_history_item(i))
            line.append(again)
            line.append(delete)
            self.history_box.append(line)

    def refresh_history(self):
        self.history = load_history()
        self.render_history()

    def load_history_item(self, index):
        item = self.history[index]
        self.task_entry.set_text(item.get("task", ""))
        mode = item.get("mode", "dry-run")
        self.select_mode(mode)
        self.target.set_text(item.get("target", ""))
        self.stack.set_visible_child_name("task")
        self.log(f"已载入历史任务（{mode}）。")

    def delete_history_item(self, index):
        if 0 <= index < len(self.history):
            self.history.pop(index)
            save_history(self.history)
            self.render_history()

    def confirm(self, title, text, action):
        dialog = Gtk.MessageDialog(transient_for=self, modal=True, text=title, secondary_text=text)
        dialog.add_button("取消", Gtk.ResponseType.NO)
        dialog.add_button("确定", Gtk.ResponseType.YES)
        dialog.set_default_response(Gtk.ResponseType.NO)

        def answer(d, response):
            d.destroy()
            if response == Gtk.ResponseType.YES:
                action()

        dialog.connect("response", answer)
        dialog.present()

    def clear_history(self, _):
        if not self.history:
            return
        self.confirm("清空全部历史记录？", "只删除本机保存的运行记录，不可恢复。", self.do_clear_history)

    def do_clear_history(self):
        self.history = []
        save_history(self.history)
        self.render_history()

    # ------------------------------------------------------------------ actions

    def describe(self, *_):
        mode = MODES[self.mode.get_selected()]
        self.target.set_sensitive(mode != "demo")
        self.changed()
        note = {
            "dry-run": "仅预演，不注入输入。",
            "guide": "只提供操作指导，不注入输入。",
            "background": "仅对指定应用执行真实无障碍操作；需要系统急停。",
        }.get(mode)
        self.hint.set_text(
            note + " 任务与画面将经 Orchestra 的 Super / Sub 转发，可能使用远程模型并产生费用。"
            if note
            else "使用内置脚本和模拟画面，不采集屏幕、不调用模型。"
        )

    def log(self, text):
        self.buffer.insert(self.buffer.get_end_iter(), text + "\n")
        self.logview.scroll_to_iter(self.buffer.get_end_iter(), 0, False, 0, 1)
        if self.test:
            print(text, flush=True)

    def begin(self, _):
        mode = MODES[self.mode.get_selected()]
        task = self.task_entry.get_text().strip()
        target = None if mode == "demo" else self.target.get_text().strip() or None
        if not task or (mode == "background" and not target):
            self.log("请填写任务；后台操作还需要指定应用。")
            return
        self.log(f"\n{mode} · {target or ('模拟画面' if mode == 'demo' else '屏幕')}\n{task}")
        self.launch(
            dict(
                mode="dry-run" if mode == "demo" else mode,
                demo=mode == "demo",
                private=target,
                text=task,
                width=self.width.get_value_as_int(),
            ),
            meta={"task": task, "mode": mode, "target": target or ""},
        )

    def dictate(self, _):
        self.log("本地听写：录音 8 秒，识别结果仅填入任务框。")
        self.launch({"argv": [*PY, "dictate", SPEECH[self.speech.get_selected()]], "kind": "voice"})

    def speech_status(self, *_):
        self.launch({"argv": [FREEFALL, "speech-model", "status"], "kind": "speech"})

    def install_speech(self, _):
        spec = SPEECH[self.speech.get_selected()]
        self.log(f"下载语音模型 {spec}（只从官方发布地址下载并校验 SHA-256）……")
        self.launch(
            {"argv": [FREEFALL, "speech-model", "install", spec], "kind": "log", "timeout": 1800},
            meta={"refresh": "speech"},
        )

    def remove_speech(self, _):
        spec = SPEECH[self.speech.get_selected()]
        self.confirm(
            f"删除语音模型 {spec}？",
            "模型文件会从本机删除，下次听写前需要重新下载。",
            lambda: self.launch(
                {"argv": [FREEFALL, "speech-model", "remove", spec], "kind": "log"},
                meta={"refresh": "speech"},
            ),
        )

    def notes(self, action, *args):
        self.launch({"argv": [FREEFALL, "notes", "--json", action, *args], "kind": "notes"})

    def add_note(self, _):
        app, note = self.app_name.get_text().strip(), self.note.get_text().strip()
        if app and note:
            self.notes("add", app, note)
        else:
            self.notes("list")

    def remove_note(self, _):
        app = self.app_name.get_text().strip()
        if app:
            self.notes("remove", app)
        else:
            self.notes("list")

    def list_notes(self, *_):
        self.notes("list")

    def clear_notes(self, _):
        self.confirm("清空全部应用备注？", "所有应用备注会被删除，不可恢复。", lambda: self.notes("clear"))

    def diagnose(self, _):
        self.launch({"argv": [*PY, "status"], "kind": "diag", "timeout": 20})

    def launch(self, request, meta=None):
        if self.job:
            return
        self.job = Job(self)
        self.job.meta = meta
        self.controls_sensitive(False)
        self.stop.set_sensitive(True)
        self.state.set_text("运行中")
        threading.Thread(target=self.job.run, args=(request,), daemon=True).start()

    def controls_sensitive(self, on):
        self.start.set_sensitive(on)
        self.mode.set_sensitive(on)
        self.target.set_sensitive(on and MODES[self.mode.get_selected()] != "demo")
        self.task_entry.set_sensitive(on)

    # ------------------------------------------------------------------ events

    def receive(self, job, kind, text):
        if job is not self.job:
            return
        if kind == "end":
            if self.dialog:
                self.dialog.destroy()
                self.dialog = None
            if meta := job.meta:
                if "task" in meta:
                    entry = dict(
                        time=datetime.datetime.now().isoformat(timespec="seconds"),
                        task=meta["task"],
                        mode=meta["mode"],
                        target=meta["target"],
                        status=text,
                        reply=job.replies[-5:],
                    )
                    self.history.insert(0, entry)
                    save_history(self.history)
                    self.render_history()
            refresh = (job.meta or {}).get("refresh")
            self.job = None
            if refresh == "speech":
                GLib.idle_add(self.speech_status)
            self.controls_sensitive(True)
            self.stop.set_sensitive(False)
            self.state.set_text(text)
            self.log(text)
            if self.test:
                app = self.get_application()
                app.passed = text == "已结束" and self.verified and self.saw_reply
                app.quit()
        elif job.cancelled.is_set():
            return
        elif kind in ("share", "confirm"):
            self.ask(job, kind, text)
        elif kind == "voice":
            self.task_entry.set_text(text)
        elif kind == "speech":
            lines = []
            for line in text.splitlines():
                if line.endswith(" ready"):
                    lines.append(line[: -len(" ready")] + "：已安装，就绪")
                elif line.endswith(" missing"):
                    lines.append(line[: -len(" missing")] + "：未安装")
                else:
                    lines.append(line)
            self.speech_label.set_text("语音模型状态：\n" + "\n".join(lines))
        elif kind == "notes":
            self.show_notes(text)
        elif kind == "diag":
            self.show_diagnostics(text)
        elif kind == "stop":
            self.stop_hint.set_text(text)
            if self.shortcut_label:
                self.shortcut_label.set_text(text + "（由桌面环境绑定；窗口内 Esc 也可停止会话）")
            self.log(text)
        else:
            if text.startswith("brain verified:"):
                self.verified = True
            if text.startswith("say: "):
                job.replies.append(text[5:])
                self.saw_reply = True
                self.speak_reply(text[5:])
            elif text.startswith("status: ") and text != "status: Listening":
                self.saw_reply = True
            if text.startswith("error") or kind == "error":
                job.replies.append(text)
            self.log(text)

    def ask(self, job, kind, text):
        label = "允许本次共享" if kind == "share" else "仅批准此操作"
        prompt = ("任务与共享画面可能转发至外部模型。\n" if kind == "share" else "") + text
        dialog = Gtk.MessageDialog(transient_for=self, modal=True, text=label + "？", secondary_text=prompt)
        dialog.add_button("拒绝", Gtk.ResponseType.NO)
        dialog.add_button(label, Gtk.ResponseType.YES)
        dialog.set_default_response(Gtk.ResponseType.NO)

        def answer(d, response):
            if self.job is job and self.dialog is d:
                self.dialog = None
                d.destroy()
                job.send("yes" if response == Gtk.ResponseType.YES else "no")

        dialog.connect("response", answer)
        self.dialog = dialog
        dialog.present()

    def show_notes(self, text):
        try:
            data = json.loads(text)
        except ValueError:
            self.notes_buffer.set_text(text)
            return
        lines = []
        if not data.get("ok", False):
            lines.append(f"错误：{data.get('error') or '未知错误'}")
        apps = data.get("apps") or {}
        if not apps:
            lines.append("还没有应用备注。")
        for app, notes in sorted(apps.items()):
            lines.append(f"{app}：")
            for note in notes:
                lines.append(f"  - {note}")
        if data.get("enabled") is False:
            lines.append("注意：配置中 app_notes 已关闭，这些备注不会发送给模型。")
        self.notes_buffer.set_text("\n".join(lines))

    def show_diagnostics(self, text):
        checks = []
        for name in ("tuxdive-session", "freefall-portal", "freefall", "orchestra"):
            path = shutil.which(name) if name == "orchestra" else (str(BIN / name) if (BIN / name).exists() else None)
            checks.append(f"{name}: {path or '未找到'}")
        checks.append(f"spd-say: {shutil.which('spd-say') or '未找到'}")
        checks.append(f"xdg-open: {shutil.which('xdg-open') or '未找到'}")
        checks.append(f"gio: {shutil.which('gio') or '未找到'}")
        try:
            info = json.dumps(json.loads(text), ensure_ascii=False, indent=1)
        except ValueError:
            info = text
        self.diag_buffer.set_text("\n".join(checks) + "\n\n" + info + "\n")

    def speak_reply(self, text):
        if not self.speak.get_active():
            return
        spd = shutil.which("spd-say")
        if not spd:
            return
        self.stop_speaking()
        try:
            self.speech_proc = subprocess.Popen(
                [spd, "-N", "tuxdive", "-w", text],
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
        except OSError:
            self.speech_proc = None

    def stop_speaking(self):
        proc, self.speech_proc = self.speech_proc, None
        if proc and proc.poll() is None:
            try:
                proc.terminate()
            except OSError:
                pass
        spd = shutil.which("spd-say")
        if spd:
            try:
                subprocess.run(
                    [spd, "-N", "tuxdive", "-C"],
                    timeout=2,
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )
            except (OSError, subprocess.SubprocessError):
                pass

    def on_key(self, _controller, keyval, _keycode, state):
        if keyval == Gdk.KEY_Escape and self.job:
            self.cancel()
            return True
        if keyval in (Gdk.KEY_Return, Gdk.KEY_KP_Enter) and state & Gdk.ModifierType.CONTROL_MASK:
            self.begin(None)
            return True
        return False

    def cancel(self):
        self.stop_speaking()
        if self.job:
            self.job.cancel()
            self.state.set_text("正在停止")

    def expire(self):
        if self.job:
            self.cancel()
        return False

    def closing(self, *_):
        self.cancel()
        self.stop_speaking()
        if not self.loading:
            save_settings(self.current_settings())
        return False


if __name__ == "__main__":
    test = sys.argv[1:] == ["--self-test"]
    app = Gtk.Application(application_id="io.github.tuxdive.Desktop", flags=0)
    app.passed = False

    def activate(application):
        if window := application.get_active_window():
            window.present()
        else:
            Window(application, test)

    app.connect("activate", activate)
    result = app.run([sys.argv[0]])
    sys.exit(1 if test and not app.passed else result)
