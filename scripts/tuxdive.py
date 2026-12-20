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
import re
import secrets
import shutil
import subprocess
import sys
import threading

import gi

gi.require_version("Gdk", "4.0")
gi.require_version("Gtk", "4.0")
from gi.repository import Gdk, Gio, GLib, Gtk, Pango  # noqa: E402

BIN = Path(__file__).resolve().parent
APP_ID = "io.github.tuxdive.Desktop"
STOP_INFO = "系统急停键由桌面环境绑定，绑定成功后会显示在顶栏。"
PHASES = {"status: Listening": "等待中", "status: Thinking": "思考中", "status: Working": "执行中"}
SESSION_MESSAGES = {
    "brain verified: it is the brain this launch started": "已验证本次启动的 Brain。",
    "hosted services: none, the brain's planner, safety check and speech-to-text stay on this computer":
        "无托管服务：Brain 的规划、安全检查和语音识别均在本机运行。",
}
ART = BIN.parent / "share" / "tuxdive" if BIN.name == "bin" else BIN.parent / "clients/linux/packaging/tuxdive"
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
        return False
    return True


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
    return save_json(config_dir() / "settings.json", data)


HISTORY_LIMIT = 100
FAILURE_STATES = ("失败", "有操作失败")


def receipt_summary(ok, failed):
    return f"{ok} 项成功，{failed} 项失败。"


def history_counts(item):
    # 旧记录没有回执计数，不能当作零失败。只接受完整的一对非负整数。
    ok, failed = item.get("ok_count"), item.get("failed_count")
    if type(ok) is int and type(failed) is int and ok >= 0 and failed >= 0 and ok + failed:
        return ok, failed
    return None


def had_failures(item):
    counts = history_counts(item)
    return item.get("status") in FAILURE_STATES or (counts is not None and counts[1] > 0)


def load_history():
    items = load_json(data_dir() / "history.json", [])
    return [item for item in items[:HISTORY_LIMIT] if isinstance(item, dict) and isinstance(item.get("task"), str)]


def save_history(items):
    return save_json(data_dir() / "history.json", items)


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
        self.ok_count = self.failed_count = 0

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


def style(widget, *classes):
    for name in classes:
        widget.add_css_class(name)
    return widget


def icon(name, size=18):
    return Gtk.Image(icon_name=name + "-symbolic", pixel_size=size, valign=Gtk.Align.CENTER)


def label(text, kind="muted"):
    return style(Gtk.Label(label=text, xalign=0, wrap=True, wrap_mode=Pango.WrapMode.WORD_CHAR), kind)


def button(text, action, symbol=None, *classes):
    widget = style(Gtk.Button(valign=Gtk.Align.CENTER), *classes)
    if symbol:
        content = row(7)
        content.set_halign(Gtk.Align.CENTER)
        content.append(icon(symbol, 16))
        if text:
            content.append(Gtk.Label(label=text))
        widget.set_child(content)
    else:
        widget.set_label(text)
    widget.connect("clicked", action)
    return widget


def page(title, detail):
    box = style(column(16), "page")
    header = column(5)
    header.append(label(title, "heading"))
    header.append(label(detail))
    box.append(header)
    return box


def section(text, symbol):
    line = row(9)
    line.append(style(icon(symbol), "section-icon"))
    heading = label(text, "section")
    heading.set_hexpand(True)
    line.append(heading)
    return line


def empty_state(symbol, title, detail):
    box = style(column(8), "blank")
    box.set_valign(Gtk.Align.CENTER)
    box.set_halign(Gtk.Align.CENTER)
    box.set_vexpand(True)
    for child in (icon(symbol, 23), label(title, "section"), label(detail, "caption")):
        child.set_halign(Gtk.Align.CENTER)
        box.append(child)
    return box


def install_theme():
    provider = Gtk.CssProvider()
    css = (ART / "style.css").read_text(encoding="utf-8")

    def update(settings, *_):
        name = os.environ.get("GTK_THEME", settings.props.gtk_theme_name).lower()
        contrast = settings.find_property("gtk-interface-contrast")
        if ("highcontrast" in name or "high-contrast" in name
                or (contrast and settings.props.gtk_interface_contrast == Gtk.InterfaceContrast.MORE)):
            provider.load_from_data(b"")
            return
        dark = "dark" in name or settings.props.gtk_application_prefer_dark_theme
        if "GTK_THEME" not in os.environ and settings.find_property("gtk-interface-color-scheme"):
            dark = dark or settings.props.gtk_interface_color_scheme == Gtk.InterfaceColorScheme.DARK
        colors = {
            "canvas": ("#fbfbfc", "#1b1b1e"), "rail": ("#f1f1f4", "#141416"),
            "surface": ("#ffffff", "#242428"), "field": ("#f3f3f6", "#303035"),
            "ink": ("#202025", "#f2f2f4"), "muted": ("#606069", "#aaaab4"),
            "edge": ("#e0e0e5", "#343439"), "rim": ("#cdccd4", "#49494f"),
            "accent": ("#6043bf", "#bcacff"), "action": ("#6849cc", "#b7a5ff"),
            "on_action": ("#ffffff", "#20193c"), "warning": ("#b72d34", "#ff9999"),
        }
        palette = "".join(f"@define-color {key} {values[dark]};\n" for key, values in colors.items())
        provider.load_from_data((palette + css).encode())

    settings = Gtk.Settings.get_default()
    update(settings)
    for prop in (
        "gtk-theme-name", "gtk-application-prefer-dark-theme", "gtk-interface-color-scheme", "gtk-interface-contrast"
    ):
        if settings.find_property(prop):
            settings.connect(f"notify::{prop}", update)
    Gtk.StyleContext.add_provider_for_display(
        Gdk.Display.get_default(), provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION
    )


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
        super().__init__(application=app, title="TuxDive", default_width=1000, default_height=740)
        self.set_icon_name(APP_ID)
        self.add_css_class("tuxdive")
        self.job = self.dialog = self.speech_proc = None
        self.test = test
        self.loading = True
        self.verified = self.saw_reply = False
        self.history = [] if test else load_history()
        self.settings = dict(DEFAULT_SETTINGS) if test else load_settings()
        self.connect("close-request", self.closing)

        top = Gtk.HeaderBar()
        self.set_titlebar(top)
        top.pack_start(Gtk.Image(file=str(ART / "tuxdive.svg"), pixel_size=32))
        top.pack_start(style(Gtk.Label(label="TuxDive"), "brand"))
        self.stop_hint = label("", "caption")
        self.stop_hint.set_max_width_chars(30)
        top.set_title_widget(self.stop_hint)
        self.state = style(Gtk.Label(label="就绪", valign=Gtk.Align.CENTER), "status")
        self.stop = button("停止", lambda _: self.cancel(), "media-playback-stop", "destructive-action")
        self.stop.set_tooltip_text("停止当前任务 (Esc)")
        self.stop.set_visible(False)
        top.pack_end(self.stop)
        top.pack_end(self.state)

        self.root = row(0)
        self.set_child(self.root)
        self.sidebar = style(column(6), "sidebar")
        self.sidebar.set_size_request(196, -1)
        self.root.append(self.sidebar)
        content = column(0)
        self.root.append(content)
        self.unsaved_history = self.unsaved_settings = False
        self.save_notice = style(row(10), "save-notice")
        self.save_notice.set_visible(False)
        self.save_notice.append(icon("dialog-warning", 18))
        self.save_message = label("", "save-message")
        self.save_message.set_hexpand(True)
        self.save_notice.append(self.save_message)
        self.retry_save = button("重试保存", self.retry_writes, None, "flat")
        self.save_notice.append(self.retry_save)
        content.append(self.save_notice)
        self.stack = Gtk.Stack(hexpand=True, vexpand=True, hhomogeneous=False, vhomogeneous=False)
        content.append(self.stack)
        self.nav = {}
        self.wrap_rows = []
        for key, name, build in (
            ("task", "工作台", self.task_tab),
            ("history", "历史记录", self.history_tab),
            ("voice", "语音与备注", self.voice_tab),
            ("diag", "环境诊断", self.diagnostics_tab),
            ("settings", "设置", self.settings_tab),
        ):
            if key == "diag":
                self.sidebar.append(Gtk.Box(vexpand=True))
            view = scrolled(build())
            view.set_policy(Gtk.PolicyType.AUTOMATIC, Gtk.PolicyType.AUTOMATIC)
            self.stack.add_titled(view, key, name)
            item = Gtk.ToggleButton(tooltip_text=name)
            item.update_property([Gtk.AccessibleProperty.LABEL], [name])
            line = row(13)
            glyph = Gio.File.new_for_path(str(ART / f"{key}-symbolic.svg"))
            line.append(Gtk.Image(paintable=Gtk.IconPaintable.new_for_file(glyph, 20, 1), pixel_size=20))
            line.append(Gtk.Label(label=name))
            item.set_child(line)
            if self.nav:
                item.set_group(self.nav["task"])
            item.connect("clicked", lambda _, page_name=key: self.stack.set_visible_child_name(page_name))
            self.sidebar.append(item)
            self.nav[key] = item
        self.nav["task"].set_active(True)
        self.stack.connect("notify::visible-child-name", self.sync_nav)
        self.compact = self.short = self.narrow = False
        self.connect("realize", lambda w: w.get_surface().connect("layout", self.resize_nav))
        self.apply_settings(self.settings)
        self.loading = False
        self.render_history()
        self.present()
        self.key = Gtk.EventControllerKey()
        # 运行期间 Esc 必须先到达停止操作，不能被搜索框用来清空查询。
        self.key.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
        self.key.connect("key-pressed", self.on_key)
        self.add_controller(self.key)
        if test:
            self.select_mode("demo")
            self.task_buffer.set_text("demo")
            self.start.emit("clicked")
            GLib.timeout_add_seconds(25, self.expire)

    def sync_nav(self, *_):
        name = self.stack.get_visible_child_name()
        self.nav[name].set_active(True)
        if name == "history" and self.history_dirty:
            self.render_history()

    def resize_nav(self, _surface, width, height):
        short = height < 700
        if short != self.short:
            self.short = short
            if short:
                self.root.add_css_class("short")
            else:
                self.root.remove_css_class("short")
            self.task_page.set_spacing(9 if short else 16)
            self.task_scroll.set_max_content_height(92 if short else 144)
            self.shortcuts.set_visible(not short)
        narrow = width < 600
        if narrow != self.narrow:
            self.narrow = narrow
            for line in self.wrap_rows:
                line.set_orientation(Gtk.Orientation.VERTICAL if narrow else Gtk.Orientation.HORIZONTAL)
        compact = width < 840 or height < 660
        if compact == self.compact:
            return
        self.compact = compact
        if compact:
            self.root.add_css_class("compact")
        else:
            self.root.remove_css_class("compact")
        self.sidebar.set_size_request(64 if compact else 196, -1)
        for item in self.nav.values():
            line = item.get_child()
            line.get_last_child().set_visible(not compact)
            line.set_halign(Gtk.Align.CENTER if compact else Gtk.Align.FILL)

    def task_tab(self):
        box = self.task_page = style(column(16), "page", "workbench")
        header = row()
        header.set_valign(Gtk.Align.END)
        title = label("新任务", "heading")
        title.set_hexpand(True)
        header.append(title)
        box.append(header)
        composer = style(column(12), "input")
        prompt = row(12)
        self.prepared_task = ""
        self.task_entry = Gtk.TextView(wrap_mode=Gtk.WrapMode.WORD_CHAR, accepts_tab=False, right_margin=8)
        self.task_buffer = self.task_entry.get_buffer()
        example_text = "描述任务，例如：解释当前窗口的选项"
        self.task_entry.update_property(
            [Gtk.AccessibleProperty.LABEL, Gtk.AccessibleProperty.PLACEHOLDER], ["任务内容", example_text]
        )
        self.task_scroll = Gtk.ScrolledWindow(
            child=self.task_entry, hscrollbar_policy=Gtk.PolicyType.NEVER,
            propagate_natural_height=True, max_content_height=144,
        )
        editor = style(Gtk.Overlay(child=self.task_scroll, hexpand=True), "command")
        placeholder = Gtk.Label(
            label=example_text, xalign=0, valign=Gtk.Align.START, ellipsize=Pango.EllipsizeMode.END, can_target=False,
        )
        editor.add_overlay(placeholder)
        editor.set_measure_overlay(placeholder, True)
        prompt.append(editor)
        self.task_warning = style(icon("dialog-warning", 16), "input-error")
        self.task_warning.set_visible(False)
        prompt.append(self.task_warning)
        self.mic = button("", self.dictate, "audio-input-microphone", "flat", "mic")
        self.mic.set_tooltip_text("本地听写 8 秒，插入光标处或替换选中文字，不自动运行")
        self.mic.update_property([Gtk.AccessibleProperty.LABEL], ["本地听写 8 秒"])
        prompt.append(self.mic)
        composer.append(prompt)
        composer.append(Gtk.Separator())
        controls = row(10)
        self.wrap_rows.append(controls)
        self.mode = Gtk.DropDown.new_from_strings(MODE_LABELS)
        self.mode.update_property([Gtk.AccessibleProperty.LABEL], ["运行模式"])
        self.mode.connect("notify::selected", self.describe)
        self.target = Gtk.Entry(hexpand=True)
        self.target.update_property([Gtk.AccessibleProperty.LABEL], ["共享目标"])
        self.target.set_icon_from_icon_name(Gtk.EntryIconPosition.PRIMARY, "computer-symbolic")
        target_focus = Gtk.EventControllerFocus()
        target_focus.connect("leave", self.changed)
        self.target.add_controller(target_focus)
        self.demo_scope = style(row(7), "demo-scope")
        self.demo_scope.set_hexpand(True)
        self.demo_scope.append(icon("video-display", 16))
        self.demo_scope.append(style(Gtk.Label(label="模拟画面"), "caption"))
        self.start = button("开始任务", self.begin, "media-playback-start", "primary")
        self.start.set_tooltip_text("开始任务 (Ctrl+Enter)")
        for item in (self.mode, self.target, self.demo_scope, self.start):
            controls.append(item)
        composer.append(controls)
        self.invalid_entry = None
        self.input_error = label("", "input-error")
        self.input_error.set_visible(False)
        composer.append(self.input_error)
        self.target.connect("changed", lambda entry: self.input_changed(entry, entry.get_text()))
        box.append(composer)
        info = row(9)
        info.append(style(icon("security-high", 16), "shield"))
        self.hint = label("", "inline-note")
        self.hint.set_hexpand(True)
        info.append(self.hint)
        self.width = Gtk.SpinButton.new_with_range(320, 7680, 80)
        self.width.update_property([Gtk.AccessibleProperty.LABEL], ["最大截图宽度（像素）"])
        width_box = column(8)
        width_box.append(label("截图最大宽度（像素）", "section"))
        width_box.append(self.width)
        width_box.append(label("可设为 320 至 7680，自动保存。", "caption"))
        self.resolution = Gtk.MenuButton(popover=Gtk.Popover(child=width_box), valign=Gtk.Align.CENTER)
        self.resolution.set_tooltip_text("调整最大截图宽度")
        self.width.connect("value-changed", self.update_width)
        self.update_width()
        header.append(style(self.resolution, "resolution"))
        box.append(info)

        example = style(row(12), "example")
        # 保留示例行高度，开始输入时任务框不会跳动。
        blank = Gtk.Stack(vexpand=True, valign=Gtk.Align.START)
        blank.add_named(example, "demo")
        blank.add_named(Gtk.Box(), "typing")

        def task_changed(buffer):
            text = buffer.props.text
            placeholder.set_visible(not text)
            blank.set_visible_child_name("typing" if text.strip() else "demo")
            self.input_changed(self.task_entry, text)

        self.task_buffer.connect("changed", task_changed)
        # 输入法候选还未写入缓冲区时，也不要让占位文字盖住正在拼写的内容。
        self.task_entry.connect(
            "preedit-changed", lambda _, text: placeholder.set_visible(not text and not self.task_buffer.get_char_count())
        )
        self.demo = button("填入离线示例", self.prepare_demo, None, "secondary")
        self.demo.set_tooltip_text("只填入示例，点击开始后才会运行。")
        example.append(self.demo)
        example.append(label("使用模拟画面，不共享屏幕，不调用模型。", "caption"))
        box.append(blank)

        logbar = style(row(9), "logbar")
        heading = label("运行记录", "section")
        heading.set_hexpand(True)
        self.wrap_rows.append(logbar)
        links = row(4)
        links.append(heading)
        logbar.append(links)
        self.log_links = {}
        for kind, name in (("reply", "最近回复"), ("error", "最近错误")):
            link = button(name, lambda _, key=kind: jump_to_event(key), None, "flat", "jump", kind)
            link.set_tooltip_text(f"跳到运行记录中的{name}")
            links.append(link)
            self.log_links[kind] = link
        self.details = Gtk.CheckButton(label="技术细节", valign=Gtk.Align.CENTER)
        self.details.set_tooltip_text("显示会话编号、原始状态和每条成功命令的回执。错误始终显示。")
        tools = row(9)
        tools.append(self.details)
        self.clear_log = button("清空显示", lambda _: self.buffer.set_text(""), "edit-clear", "flat")
        tools.append(self.clear_log)
        logbar.append(tools)
        box.append(logbar)
        self.logview = Gtk.TextView(
            editable=False, cursor_visible=False, wrap_mode=Gtk.WrapMode.WORD_CHAR, pixels_below_lines=2
        )
        self.buffer = self.logview.get_buffer()
        self.detail_tag = self.buffer.create_tag("detail", invisible=True, family="monospace")
        self.details.connect("toggled", self.toggle_details)
        self.event_heading = self.buffer.create_tag(
            "event-heading", weight=Pango.Weight.BOLD, scale=1.08, pixels_above_lines=12, pixels_below_lines=5
        )
        self.event_body = self.buffer.create_tag("event-body", scale=1.1, pixels_below_lines=6, pixels_inside_wrap=3)
        self.context_tag = self.buffer.create_tag("context", scale=0.94)
        log = scrolled(self.logview)
        bottom = 0
        pending = 0

        def jump_to_event(kind):
            nonlocal pending
            if pending:
                GLib.source_remove(pending)
                pending = 0
            # 即时定位，避免滚动动画与紧接着的清空、隐藏日志发生冲突。
            start = self.buffer.get_iter_at_mark(self.buffer.get_mark(kind))
            self.logview.get_vadjustment().set_value(self.logview.get_iter_location(start).y)

        def scroll_after_layout(adj):
            nonlocal pending
            pending = 0
            adj.set_value(bottom)

        def follow_log(adj):
            # 首次显示时 GTK 会在同一轮排版中重置滚动位置。合并到排版后再跟随，不打断上翻阅读。
            nonlocal bottom, pending
            if not adj.get_page_size():
                return
            new_bottom = max(0, adj.get_upper() - adj.get_page_size())
            for kind, link in self.log_links.items():
                link.set_visible(new_bottom > 0 and self.buffer.get_mark(kind) is not None)
            if new_bottom > bottom and not pending and adj.get_value() >= bottom - 2:
                pending = GLib.idle_add(scroll_after_layout, adj)
            bottom = new_bottom

        self.logview.get_vadjustment().connect("changed", follow_log)

        def display_log(buffer):
            filled = buffer.get_char_count() > 0
            header.set_vexpand(not filled)
            blank.set_visible(not filled)
            logbar.set_visible(filled)
            log.set_visible(filled)
            self.clear_log.set_sensitive(filled)
            if not filled:
                self.details.set_visible(False)
                for kind, link in self.log_links.items():
                    link.set_visible(False)
                    if mark := buffer.get_mark(kind):
                        buffer.delete_mark(mark)

        self.buffer.connect("changed", display_log)
        display_log(self.buffer)
        box.append(log)
        self.shortcuts = row(7)
        self.shortcuts.set_halign(Gtk.Align.CENTER)
        for key, action in (("Enter", "换行"), ("Ctrl + Enter", "开始任务"), ("Esc", "停止")):
            self.shortcuts.append(label(key, "keycap"))
            self.shortcuts.append(label(action, "caption"))
        box.append(self.shortcuts)
        return box

    def prepare_demo(self, _):
        if self.job:
            return
        self.select_mode("demo")
        self.prepared_task = "演示一次桌面操作"
        self.task_buffer.set_text(self.prepared_task)
        self.task_entry.grab_focus()

    def history_tab(self):
        box = page("历史记录", f"仅在本机保留最近 {HISTORY_LIMIT} 条任务。展开查看结果，载入后不会自动运行。")
        bar = row()
        self.history_search = Gtk.SearchEntry(hexpand=True, placeholder_text="搜索任务、应用或回复")
        self.history_search.set_tooltip_text("搜索本机历史记录 (Ctrl+F)")
        self.history_search.update_property([Gtk.AccessibleProperty.LABEL], ["搜索本机历史记录"])
        self.history_search.connect("search-changed", self.filter_history)
        self.history_search.connect("stop-search", lambda entry: entry.set_text(""))
        bar.append(self.history_search)
        self.wrap_rows.append(bar)
        actions = self.history_actions = row(6)
        self.failures_only = style(Gtk.ToggleButton(label="仅看失败"), "failure-filter")
        self.failures_only.set_tooltip_text("显示任务失败或收到失败回执的记录")
        self.failures_only.connect("toggled", self.filter_history)
        actions.append(self.failures_only)
        self.refresh = button("刷新", lambda _: self.refresh_history(), "view-refresh", "flat")
        actions.append(self.refresh)
        self.clear_all = button("清空历史", self.clear_history, "user-trash", "flat", "remove")
        actions.append(self.clear_all)
        bar.append(actions)
        box.append(bar)
        self.history_box = style(Gtk.ListBox(selection_mode=Gtk.SelectionMode.NONE), "entries")
        self.history_box.set_valign(Gtk.Align.START)
        self.history_box.set_placeholder(empty_state("system-search", "没有匹配的记录", "换个关键词或取消筛选。"))
        self.history_empty = empty_state("document-open-recent", "还没有历史记录", "运行过的任务会保存在这里。")
        box.append(self.history_empty)
        box.append(self.history_box)
        return box

    def voice_tab(self):
        box = page("语音与备注", "录音仅在本机识别。听写结果插入任务框的光标处或替换选中文字，不自动运行。")
        self.voice_controls = box
        voice = style(column(12), "panel")
        voice.append(section("本地听写", "audio-input-microphone"))
        speech_row = row()
        self.speech = Gtk.DropDown.new_from_strings(SPEECH)
        self.speech.connect("notify::selected", self.changed)
        speech_row.append(self.speech)
        speech_row.append(button("听写 8 秒", self.dictate, "audio-input-microphone", "primary"))
        speech_row.append(button("检查状态", self.speech_status, "view-refresh", "flat"))
        voice.append(speech_row)
        model_row = row()
        model_row.append(button("下载模型", self.install_speech, "folder-download"))
        model_row.append(button("删除模型", self.remove_speech, "user-trash", "flat", "remove"))
        voice.append(model_row)
        self.speech_label = label("尚未检查模型状态。模型目录：~/.freefall/models", "caption")
        voice.append(self.speech_label)
        voice.append(Gtk.Separator())
        self.speak = Gtk.Switch(valign=Gtk.Align.CENTER)
        self.speak.connect("notify::active", self.changed)
        speak_row = row()
        speak_text = label("朗读助手回复（本机 spd-say，停止任务时一并取消）")
        speak_text.set_hexpand(True)
        speak_row.append(speak_text)
        self.speak.update_property([Gtk.AccessibleProperty.LABEL], ["朗读助手回复"])
        speak_row.append(self.speak)
        voice.append(speak_row)
        box.append(voice)
        notes = style(column(12), "panel")
        notes.append(section("应用备注", "document-edit"))
        notes_row = row()
        self.app_name = Gtk.Entry(placeholder_text="应用名", width_chars=10)
        self.note = Gtk.Entry(placeholder_text="该应用内的指令", hexpand=True)
        notes_row.append(self.app_name)
        notes_row.append(self.note)
        notes_row.append(button("添加备注", self.add_note, "list-add", "secondary"))
        notes.append(notes_row)
        buttons = row()
        buttons.append(button("查看全部", self.list_notes, "view-list", "flat"))
        buttons.append(button("删除该应用备注", self.remove_note, None, "flat", "remove"))
        buttons.append(button("清空全部备注", self.clear_notes, None, "flat", "remove"))
        notes.append(buttons)
        self.wrap_rows.extend((speech_row, notes_row, buttons))
        self.notes_view = Gtk.TextView(editable=False, cursor_visible=False, wrap_mode=Gtk.WrapMode.WORD_CHAR)
        self.notes_buffer = self.notes_view.get_buffer()
        self.notes_buffer.set_text("点击“查看全部”读取已保存的备注。")
        notes.append(scrolled(self.notes_view))
        box.append(notes)
        return box

    def settings_tab(self):
        box = page("设置", "模式、截图宽度、语音模型和朗读开关会自动保存到本机。")
        models = style(column(12), "panel")
        models.append(section("模型与决策", "preferences-system"))
        for role, name in (("任务规划", "orchestra:super → agentos-superior"),
                           ("快速决策", "structured:orchestra:sub → agentos-subordinate")):
            line = row(18)
            line.append(Gtk.Label(label=role))
            line.append(label(name))
            models.append(line)
        models.append(label("Orchestra 网关仅允许 127.0.0.1，可通过 TUXDIVE_ORCHESTRA_URL 指定。"
                            "界面不保存 API Key，不会自动切换模型。", "caption"))
        box.append(models)
        privacy = style(column(10), "panel")
        privacy.append(section("数据与授权", "security-high"))
        for note in (
            "任务启动后，任务文本与共享画面可能经本机网关转发到远程模型并产生费用。",
            "听写录音不上传。设置、历史与应用备注保存在本机用户目录。",
            "Wayland 屏幕共享需经系统授权。拒绝或撤销后会停止，不会切换到其他捕获方式。",
            "默认仅预演。后台操作仅限指定应用，必须启用系统急停。Drive 接管与按键释放尚未验收，暂不开放。",
        ):
            privacy.append(label(note))
        privacy.append(Gtk.Separator())
        privacy.append(section("急停与快捷键", "preferences-desktop-keyboard"))
        self.shortcut_label = label(STOP_INFO)
        privacy.append(self.shortcut_label)
        privacy.append(label("任务框内按 Enter 换行，Ctrl + Enter 开始任务。窗口内按 Esc 停止当前会话。"))
        box.append(privacy)
        self.reset = button("恢复默认设置", self.reset_settings, "edit-undo")
        self.reset.set_halign(Gtk.Align.START)
        box.append(self.reset)
        return box

    def diagnostics_tab(self):
        box = page("环境诊断", "检查本机依赖和 Orchestra 连接，不会采集屏幕或麦克风。")
        bar = section("检查结果", "utilities-system-monitor")
        self.check = button("运行诊断", self.diagnose, "view-refresh", "primary")
        bar.append(self.check)
        box.append(bar)
        output = style(Gtk.Stack(vexpand=True, height_request=190), "panel")
        output.add_named(empty_state("utilities-system-monitor", "尚未运行诊断", "运行后可在这里查看每项依赖的状态。"), "empty")
        self.diag_view = style(
            Gtk.TextView(editable=False, cursor_visible=False, wrap_mode=Gtk.WrapMode.WORD_CHAR), "log"
        )
        self.diag_buffer = self.diag_view.get_buffer()
        output.add_named(scrolled(self.diag_view), "text")
        self.diag_buffer.connect("changed", lambda _: output.set_visible_child_name("text"))
        box.append(output)
        return box

    # ------------------------------------------------------------------ settings / history

    def update_width(self, *_):
        self.resolution.set_label(f"{self.width.get_value_as_int()} px")
        self.changed()

    def apply_settings(self, settings):
        self.select_mode(settings["mode"])
        self.target.set_text(settings["target"])
        self.width.set_value(settings["width"])
        self.speech.set_selected(SPEECH.index(settings["speech"]))
        self.speak.set_active(settings["speak"])
        self.describe()

    def current_settings(self):
        return {
            "mode": MODES[self.mode.get_selected()],
            "target": self.target.get_text().strip(),
            "width": self.width.get_value_as_int(),
            "speech": SPEECH[self.speech.get_selected()],
            "speak": self.speak.get_active(),
        }

    def changed(self, *_, force=False):
        if self.loading or self.test:
            return
        current = self.current_settings()
        # 只把写入成功的值当成基线，避免焦点切换和退出反复写同一份配置。
        if current == self.settings and not force and not self.unsaved_settings:
            return
        self.unsaved_settings = not save_settings(current)
        if not self.unsaved_settings:
            self.settings = current
        self.update_save_notice()

    def update_save_notice(self):
        pending = []
        if self.unsaved_settings:
            pending.append("设置")
        if self.unsaved_history:
            pending.append("历史记录")
        self.save_notice.set_visible(bool(pending))
        if pending:
            self.save_message.set_text("和".join(pending) + "未保存。请检查目录权限和磁盘空间，关闭前重试。")

    def retry_writes(self, _):
        if self.unsaved_settings:
            self.changed()
        if self.unsaved_history:
            self.persist_history(self.history)

    def select_mode(self, mode):
        self.mode.set_selected(MODES.index(mode) if mode in MODES else 0)

    def reset_settings(self, _):
        self.loading = True
        self.apply_settings(DEFAULT_SETTINGS)
        self.loading = False
        self.changed(force=True)
        if not self.unsaved_settings:
            self.log("已恢复默认设置。")

    def render_history(self):
        # 首次启动和后台任务结束时不为隐藏的页面创建整页控件。
        self.history_dirty = self.stack.get_visible_child_name() != "history"
        if self.history_dirty:
            return
        while child := self.history_box.get_row_at_index(0):
            self.history_box.remove(child)
        if not self.history:
            self.history_search.set_text("")
            self.failures_only.set_active(False)
        self.history_empty.set_visible(not self.history)
        self.history_box.set_visible(bool(self.history))
        self.history_search.set_sensitive(bool(self.history))
        self.failures_only.set_sensitive(bool(self.history))
        self.filter_history()
        for index, item in enumerate(self.history):
            line = row(12)
            details = column(5)
            details.set_hexpand(True)
            text = item.get("task", "").replace("\n", " ")
            details.append(Gtk.Label(label=text, xalign=0, ellipsize=Pango.EllipsizeMode.END, width_chars=6))
            when = str(item.get("time", ""))[:16].replace("T", " ")
            mode = item.get("mode", "")
            name = MODE_LABELS[MODES.index(mode)] if mode in MODES else mode
            info = row(12)
            info.append(label(f"{when}    {name}".strip(), "caption"))
            status = str(item.get("status", ""))
            if (counts := history_counts(item)) and counts[1]:
                failed = f"{counts[1]} 项操作失败"
                status = failed if status in ("", "有操作失败") else f"{status}，{failed}"
            state = label(status, "caption")
            if had_failures(item):
                state.add_css_class("failure")
            info.append(state)
            details.append(info)
            expander = Gtk.Expander(label_widget=details, hexpand=True)
            expander.connect("notify::expanded", self.history_details, item)
            line.append(expander)
            load = button("载入", lambda _b, i=index: self.load_history_item(i), "go-jump", "secondary")
            delete = button("删除", lambda _b, i=index: self.delete_history_item(i), "user-trash", "flat", "remove")
            for action in (load, delete):
                action.set_valign(Gtk.Align.START)
                line.append(action)
            self.history_box.append(line)

    def history_filters(self):
        return self.history_search.get_text().strip().casefold(), self.failures_only.get_active()

    def filter_history(self, *_):
        if self.history_dirty:
            return
        query, failures = self.history_filters()
        filtered = bool(query) or failures
        self.clear_all.set_sensitive(bool(self.history) and not filtered)
        self.clear_all.set_tooltip_text("先清除搜索和筛选，再清空全部历史" if filtered else "清空全部本机历史")

        def matches(record):
            # GTK 只改变行的可见性，索引始终对应原始历史，不重建控件或丢失展开状态。
            item = self.history[record.get_index()]
            if failures and not had_failures(item):
                return False
            if not query:
                return True
            fields = (item["task"], item.get("target", ""), *self.history_replies(item))
            return any(query in text.casefold() for text in fields if isinstance(text, str))

        self.history_box.set_filter_func(matches if filtered else None)

    @staticmethod
    def history_replies(item):
        replies = item.get("reply")
        return [s for s in replies if isinstance(s, str) and s.strip()] if isinstance(replies, list) else []

    def history_details(self, expander, _prop, item):
        # 只为展开的记录排版长回复，所有内容均以可复制的纯文本呈现。
        if not expander.get_expanded():
            expander.set_child(None)
            return
        lines = self.history_replies(item)
        counts = history_counts(item)
        result = style(column(7), "history-result")
        for heading, text in (
            ("任务", item["task"]),
            ("目标应用", item.get("target")),
            ("命令回执", receipt_summary(*counts) if counts else None),
            ("最近的回复与错误", "\n\n".join(lines) or "这次任务没有保存回复或错误信息。"),
        ):
            if isinstance(text, str) and text:
                result.append(label(heading, "caption"))
                body = label(text, "history-text")
                body.set_selectable(True)
                result.append(body)
        expander.set_child(result)

    def refresh_history(self):
        self.history = load_history()
        self.render_history()

    def persist_history(self, items, *, removing=False):
        # 删除先落盘再更新列表；新任务保存失败时保留内存中的结果，允许重试。
        saved = save_history(items)
        if removing and not saved:
            dialog = Gtk.MessageDialog(
                transient_for=self, modal=True, buttons=Gtk.ButtonsType.CLOSE, text="未能删除历史记录",
                secondary_text="记录已保留。请检查历史目录的写入权限和可用空间后重试。",
            )
            dialog.connect("response", lambda d, _: d.destroy())
            dialog.present()
            return
        self.unsaved_history = not saved
        self.refresh.set_sensitive(saved)
        self.update_save_notice()
        if items is not self.history:
            self.history = items
            self.render_history()

    def load_history_item(self, index):
        item = self.history[index]

        def load():
            self.prepared_task = item["task"]
            self.task_buffer.set_text(self.prepared_task)
            mode = item.get("mode", "dry-run")
            if mode != "demo":
                self.target.set_text(item.get("target", ""))
            self.select_mode(mode)
            self.changed()
            self.stack.set_visible_child_name("task")
            self.task_entry.grab_focus()

        draft = self.task_buffer.props.text
        if draft.strip() and draft not in (self.prepared_task, item["task"]):
            self.confirm("替换未提交的任务？", "载入将替换工作台里的任务内容，不会自动运行。", load, "替换并载入")
        else:
            load()

    def delete_history_item(self, index):
        item = self.history[index]

        def delete():
            if index < len(self.history) and self.history[index] is item:
                self.persist_history(self.history[:index] + self.history[index + 1:], removing=True)

        task = " ".join(item["task"].split())
        preview = task if len(task) <= 70 else task[:70] + "…"
        self.confirm("删除这条历史记录？", f"{preview}\n\n任务和保存的回复将一并删除，不可恢复。", delete, "删除")

    def confirm(self, title, text, action, accept="确定"):
        dialog = Gtk.MessageDialog(transient_for=self, modal=True, text=title, secondary_text=text)
        dialog.add_button("取消", Gtk.ResponseType.NO)
        dialog.add_button(accept, Gtk.ResponseType.YES)
        dialog.set_default_response(Gtk.ResponseType.NO)

        def answer(d, response):
            d.destroy()
            if response == Gtk.ResponseType.YES:
                action()

        dialog.connect("response", answer)
        dialog.present()

    def clear_history(self, _):
        if not self.history or any(self.history_filters()):
            return
        self.confirm(
            "清空全部历史记录？", "只删除本机保存的运行记录，不可恢复。",
            lambda: self.persist_history([], removing=True), "清空全部",
        )

    # ------------------------------------------------------------------ actions

    def describe(self, *_):
        mode = MODES[self.mode.get_selected()]
        # 离线模式不展示上次的真实应用名，也不覆盖切回时要用的目标。
        self.demo_scope.set_visible(mode == "demo")
        self.target.set_visible(mode != "demo")
        self.resolution.set_visible(mode != "demo")
        self.target.set_sensitive(not self.job and mode != "demo")
        self.target.set_placeholder_text(
            "必填：应用名或 pid:N" if mode == "background" else "应用名或 pid:N，留空共享屏幕"
        )
        if mode != "background" and self.invalid_entry is self.target:
            self.set_input_error(None)
        self.changed()
        note = {
            "dry-run": "仅预演，不操作桌面。",
            "guide": "只提供指导，不操作桌面。",
            "background": "将对指定应用执行真实无障碍操作，需启用系统急停。",
        }.get(mode)
        self.hint.set_text(
            note + "任务和画面可能经 Orchestra 发往远程模型并产生费用。"
            if note
            else "使用内置脚本和模拟画面，不采集屏幕、不调用模型。"
        )

    def toggle_details(self, button):
        self.detail_tag.props.invisible = not button.get_active()

    def log(self, text, tag=None, *, display=None, event=None):
        if self.test:
            print(text, flush=True)
        if tag is self.detail_tag:
            self.details.set_visible(True)
        end = self.buffer.get_end_iter()
        if event:
            # 只按协议事件定位，回复正文里的换行和伪回执不产生标记。
            if mark := self.buffer.get_mark(event):
                self.buffer.move_mark(mark, end)
            else:
                self.buffer.create_mark(event, end, True)
            heading = {"reply": "助手回复", "error": "错误详情"}[event]
            self.buffer.insert_with_tags(end, heading + "\n", self.event_heading)
            tag = self.event_body
        line = (text if display is None else display) + "\n"
        if tag is None:
            self.buffer.insert(end, line)
        else:
            self.buffer.insert_with_tags(end, line, tag)

    def session_log(self, job, text):
        # 仅折叠已知的纯技术行；披露、拒绝、未知事件和失败原因始终保留。
        if text.startswith("say: "):
            reply = text[5:]
            job.replies.append(reply)
            self.saw_reply = True
            self.speak_reply(reply)
            self.log(text, display=reply, event="reply")
        elif text in PHASES:
            self.state.set_text(PHASES[text])
            self.log(text, self.detail_tag)
        elif re.fullmatch(r"session s_[0-9a-f]+ with \S+", text):
            self.log(text, self.detail_tag)
        elif re.fullmatch(r"c_[0-9]+ ok=true *", text):
            job.ok_count += 1
            self.log(text, self.detail_tag)
        elif re.match(r"c_[0-9]+ ok=false(?: |$)", text):
            job.failed_count += 1
            self.log(text, display="操作失败：" + text, event="error")
        elif text in SESSION_MESSAGES:
            self.log(text, self.context_tag, display=SESSION_MESSAGES[text])
        else:
            self.log(text)

    def input_changed(self, entry, text):
        if entry is self.invalid_entry and text.strip():
            self.set_input_error(None)

    def set_input_error(self, field):
        if previous := self.invalid_entry:
            if previous is self.target:
                self.target.set_icon_from_icon_name(Gtk.EntryIconPosition.SECONDARY, None)
            previous.reset_state(Gtk.AccessibleState.INVALID)
            previous.reset_property(Gtk.AccessibleProperty.DESCRIPTION)
        self.invalid_entry = field
        self.input_error.set_visible(field is not None)
        self.task_warning.set_visible(field is self.task_entry)
        if field is None:
            return
        message = "请先填写任务。" if field is self.task_entry else "后台操作需要指定应用名或 pid:N。"
        self.input_error.set_text(message)
        if field is self.target:
            self.target.set_icon_from_icon_name(Gtk.EntryIconPosition.SECONDARY, "dialog-warning-symbolic")
        field.update_state([Gtk.AccessibleState.INVALID], [Gtk.AccessibleInvalidState.TRUE])
        field.update_property([Gtk.AccessibleProperty.DESCRIPTION], [message])
        field.grab_focus()

    def begin(self, _):
        mode = MODES[self.mode.get_selected()]
        draft = self.task_buffer.props.text
        task = draft.strip()
        target = None if mode == "demo" else self.target.get_text().strip() or None
        if not task or (mode == "background" and not target):
            self.set_input_error(self.target if task else self.task_entry)
            return
        self.prepared_task = draft
        scope = target or ("模拟画面" if mode == "demo" else "屏幕")
        self.log(f"{MODE_LABELS[self.mode.get_selected()]} · {scope}　{task}")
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
        # 禁用输入框会折叠选区，先保留光标与选区另一端的字符位置。
        buf = self.task_buffer
        anchor = buf.get_iter_at_mark(buf.get_selection_bound()).get_offset()
        self.log("本地听写：录音 8 秒，识别结果仅填入任务框。")
        self.launch(
            {"argv": [*PY, "dictate", SPEECH[self.speech.get_selected()]], "kind": "voice"},
            meta={"dictation": (buf.props.cursor_position, anchor)},
        )

    def finish_dictation(self, position, text):
        buf = self.task_buffer
        cursor, anchor = (buf.get_iter_at_offset(offset) for offset in position)
        if text:
            # GTK 会合并相邻的纯插入，即使分属不同 user action。无选区时原样
            # 带回前一个完整字素，让这次替换可以独立撤销，不连带撤销手打的字。
            if cursor.equal(anchor) and not cursor.is_start():
                cursor.backward_cursor_position()
                text = cursor.get_text(anchor) + text
            buf.begin_user_action()
            buf.delete(cursor, anchor)
            buf.insert(cursor, text)
            buf.end_user_action()
        else:
            buf.select_range(cursor, anchor)
            self.log("未识别到语音，任务内容未更改。请靠近麦克风重试。")
        self.stack.set_visible_child_name("task")
        self.task_entry.grab_focus()
        self.task_entry.scroll_mark_onscreen(buf.get_insert())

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
        self.stop.set_visible(True)
        self.state.set_text("运行中")
        self.state.remove_css_class("failed")
        self.state.add_css_class("busy")
        threading.Thread(target=self.job.run, args=(request,), daemon=True).start()

    def controls_sensitive(self, on):
        # 从输入框用快捷键启动时，先移交焦点再禁用编辑，避免 GtkText 丢失焦点退出事件。
        if not on and self.stack.get_visible_child_name() == "task":
            self.logview.grab_focus()
        for control in (self.start, self.mode, self.mic, self.demo, self.resolution, self.task_entry,
                        self.history_box, self.history_actions, self.voice_controls, self.reset, self.check):
            control.set_sensitive(on)
        self.target.set_sensitive(on and MODES[self.mode.get_selected()] != "demo")

    # ------------------------------------------------------------------ events

    def receive(self, job, kind, text):
        if job is not self.job:
            return
        if kind == "end":
            if self.dialog:
                self.dialog.destroy()
                self.dialog = None
            has_receipts = job.ok_count or job.failed_count
            if has_receipts:
                self.log("命令回执：" + receipt_summary(job.ok_count, job.failed_count))
            if text == "已结束" and job.failed_count:
                text = "有操作失败"
            if meta := job.meta:
                if "task" in meta and not self.test:
                    entry = dict(
                        time=datetime.datetime.now().isoformat(timespec="seconds"),
                        task=meta["task"],
                        mode=meta["mode"],
                        target=meta["target"],
                        status=text,
                        reply=job.replies[-5:],
                    )
                    if has_receipts:
                        entry.update(ok_count=job.ok_count, failed_count=job.failed_count)
                    self.persist_history([entry, *self.history[:HISTORY_LIMIT - 1]])
            refresh = (job.meta or {}).get("refresh")
            self.job = None
            if refresh == "speech":
                GLib.idle_add(self.speech_status)
            self.controls_sensitive(True)
            if meta and "dictation" in meta and text == "已结束" and not job.cancelled.is_set():
                self.finish_dictation(meta["dictation"], meta["transcript"])
            self.stop.set_visible(False)
            self.state.set_text(text)
            self.state.remove_css_class("busy")
            if text in FAILURE_STATES:
                self.state.add_css_class("failed")
                self.stack.set_visible_child_name("task")
            self.stop_hint.set_text("")
            self.shortcut_label.set_text(STOP_INFO)
            self.log(text)
            if self.test:
                app = self.get_application()
                app.passed = text == "已结束" and self.verified and self.saw_reply
                app.quit()
        elif job.cancelled.is_set():
            return
        elif kind in ("share", "confirm"):
            self.ask(job, kind, text)
        elif kind == "voice" and job.meta and "dictation" in job.meta:
            job.meta["transcript"] = text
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
            self.shortcut_label.set_text(text + "（由桌面环境绑定；窗口内 Esc 也可停止会话）")
            self.log(text)
        elif kind == "error" or text.startswith("error"):
            job.replies.append(text)
            self.log(text, event="error")
        elif kind == "log" and "task" in (job.meta or {}):
            if text.startswith("brain verified:"):
                self.verified = True
            self.session_log(job, text)
        else:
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
        if (self.stack.get_visible_child_name() == "history" and self.history_search.get_sensitive()
                and keyval == Gdk.KEY_f and state & Gdk.ModifierType.CONTROL_MASK):
            self.history_search.grab_focus()
            return True
        if (self.stack.get_visible_child_name() == "task" and not self.job and not self.dialog
                and keyval in (Gdk.KEY_Return, Gdk.KEY_KP_Enter) and state & Gdk.ModifierType.CONTROL_MASK):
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
        self.changed()
        if self.unsaved_settings or self.unsaved_history:
            self.confirm("仍有内容未保存", "直接退出将丢失未保存的更改。取消后可重试保存。", self.destroy, "放弃并退出")
            return True
        return False


if __name__ == "__main__":
    test = sys.argv[1:] == ["--self-test"]
    app = Gtk.Application(application_id=APP_ID, flags=Gio.ApplicationFlags.NON_UNIQUE if test else 0)
    app.connect("startup", lambda _: install_theme())
    app.passed = False

    def activate(application):
        if window := application.get_active_window():
            window.present()
        else:
            Window(application, test)

    app.connect("activate", activate)
    result = app.run([sys.argv[0]])
    sys.exit(1 if test and not app.passed else result)
