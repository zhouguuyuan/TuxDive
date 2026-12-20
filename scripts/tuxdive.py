#!/usr/bin/python3 -I
"""TuxDive GTK 4 desktop app.

System GTK is separate from the project virtual environment. This file runs with system Python and communicates through subprocess pipes
and JSON lines with Brain and tuxdive-session in .venv. Model text is display-only;
authorization responses come only from the user clicking a share or confirmation dialog.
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
STOP_INFO = "The desktop environment controls the emergency stop shortcut. It appears in the header when configured."
PHASES = {"status: Listening": "Waiting", "status: Thinking": "Thinking", "status: Working": "Working"}
SESSION_MESSAGES = {
    "brain verified: it is the brain this launch started": "Verified the Brain started for this session.",
    "hosted services: none, the brain's planner, safety check and speech-to-text stay on this computer": "No hosted services: Brain planning, safety checks, and speech recognition run locally.",
}
ART = BIN.parent / "share" / "tuxdive" if BIN.name == "bin" else BIN.parent / "clients/linux/packaging/tuxdive"
PY = [str(BIN / "python"), "-I", "-m", "freefall.desktop"]
FREEFALL = str(BIN / "freefall")
MODES = ["dry-run", "guide", "background", "demo"]
MODE_LABELS = ["Dry run", "Guide", "Background", "Offline demo"]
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
FAILURE_STATES = ("Failed", "Actions failed")
LEGACY_STATES = {"失败": "Failed", "有操作失败": "Actions failed", "已结束": "Finished", "已停止": "Stopped"}


def history_status(item):
    status = str(item.get("status", ""))
    return LEGACY_STATES.get(status, status)


def receipt_summary(ok, failed):
    return f"{ok} succeeded, {failed} failed."


def history_counts(item):
    # 旧记录没有回执计数，不能当作零失败。只接受完整的一对非负整数。
    ok, failed = item.get("ok_count"), item.get("failed_count")
    if type(ok) is int and type(failed) is int and ok >= 0 and failed >= 0 and ok + failed:
        return ok, failed
    return None


def had_failures(item):
    counts = history_counts(item)
    return history_status(item) in FAILURE_STATES or (counts is not None and counts[1] > 0)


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
        status = "Failed"
        try:
            if "argv" in request:
                self.command(request)
            else:
                self.session(request)
            status = "Finished"
        except (OSError, ValueError, KeyError, RuntimeError, subprocess.TimeoutExpired) as exc:
            tail = " | ".join(list(self.stderr_tail)[-3:])
            self.post("error", f"{exc} ({tail})" if tail else str(exc))
        finally:
            reap(self.client)
            reap(self.brain)
            self.post("end", "Stopped" if self.cancelled.is_set() else status)

    def command(self, request):
        self.client = spawn(request["argv"])
        if self.cancelled.is_set():
            return
        out, err = self.client.communicate(timeout=request.get("timeout", 90))
        if self.client.returncode:
            detail = (err or out).strip() or f"Exit code {self.client.returncode}"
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
            raise RuntimeError("Brain startup timed out. Check Orchestra and terminal errors.") from None
        if not line:
            raise RuntimeError("Brain did not start. Check the Orchestra URL and terminal errors.")
        threading.Thread(target=self._drain_stdout, args=(self.brain,), daemon=True).start()
        ready = json.loads(line)
        env["FREEFALL_OWNER_BRAIN"] = f"ws://127.0.0.1:{int(ready['port'])}/v1/session"
        self.post("log", f"Planner: {ready['planner']}   Decider: {ready['decider']}")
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
            raise RuntimeError("Session did not finish successfully")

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
        if (
            "highcontrast" in name
            or "high-contrast" in name
            or (contrast and settings.props.gtk_interface_contrast == Gtk.InterfaceContrast.MORE)
        ):
            provider.load_from_data(b"")
            return
        dark = "dark" in name or settings.props.gtk_application_prefer_dark_theme
        if "GTK_THEME" not in os.environ and settings.find_property("gtk-interface-color-scheme"):
            dark = dark or settings.props.gtk_interface_color_scheme == Gtk.InterfaceColorScheme.DARK
        colors = {
            "canvas": ("#fbfbfc", "#1b1b1e"),
            "rail": ("#f1f1f4", "#141416"),
            "surface": ("#ffffff", "#242428"),
            "field": ("#f3f3f6", "#303035"),
            "ink": ("#202025", "#f2f2f4"),
            "muted": ("#606069", "#aaaab4"),
            "edge": ("#e0e0e5", "#343439"),
            "rim": ("#cdccd4", "#49494f"),
            "accent": ("#6043bf", "#bcacff"),
            "action": ("#6849cc", "#b7a5ff"),
            "on_action": ("#ffffff", "#20193c"),
            "warning": ("#b72d34", "#ff9999"),
        }
        palette = "".join(f"@define-color {key} {values[dark]};\n" for key, values in colors.items())
        provider.load_from_data((palette + css).encode())

    settings = Gtk.Settings.get_default()
    update(settings)
    for prop in (
        "gtk-theme-name",
        "gtk-application-prefer-dark-theme",
        "gtk-interface-color-scheme",
        "gtk-interface-contrast",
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
        self.state = style(Gtk.Label(label="Ready", valign=Gtk.Align.CENTER), "status")
        self.stop = button("Stop", lambda _: self.cancel(), "media-playback-stop", "destructive-action")
        self.stop.set_tooltip_text("Stop the current task (Esc)")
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
        self.retry_save = button("Retry save", self.retry_writes, None, "flat")
        self.save_notice.append(self.retry_save)
        content.append(self.save_notice)
        self.stack = Gtk.Stack(hexpand=True, vexpand=True, hhomogeneous=False, vhomogeneous=False)
        content.append(self.stack)
        self.nav = {}
        self.wrap_rows = []
        for key, name, build in (
            ("task", "Workbench", self.task_tab),
            ("history", "History", self.history_tab),
            ("voice", "Voice & notes", self.voice_tab),
            ("diag", "Diagnostics", self.diagnostics_tab),
            ("settings", "Settings", self.settings_tab),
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
        title = label("New task", "heading")
        title.set_hexpand(True)
        header.append(title)
        box.append(header)
        composer = style(column(12), "input")
        prompt = row(12)
        self.prepared_task = ""
        self.task_entry = Gtk.TextView(wrap_mode=Gtk.WrapMode.WORD_CHAR, accepts_tab=False, right_margin=8)
        self.task_buffer = self.task_entry.get_buffer()
        example_text = "Describe a task, e.g. explain the options in the current window"
        self.task_entry.update_property(
            [Gtk.AccessibleProperty.LABEL, Gtk.AccessibleProperty.PLACEHOLDER], ["Task", example_text]
        )
        self.task_scroll = Gtk.ScrolledWindow(
            child=self.task_entry,
            hscrollbar_policy=Gtk.PolicyType.NEVER,
            propagate_natural_height=True,
            max_content_height=144,
        )
        editor = style(Gtk.Overlay(child=self.task_scroll, hexpand=True), "command")
        placeholder = Gtk.Label(
            label=example_text,
            xalign=0,
            valign=Gtk.Align.START,
            ellipsize=Pango.EllipsizeMode.END,
            can_target=False,
        )
        editor.add_overlay(placeholder)
        editor.set_measure_overlay(placeholder, True)
        prompt.append(editor)
        self.task_warning = style(icon("dialog-warning", 16), "input-error")
        self.task_warning.set_visible(False)
        prompt.append(self.task_warning)
        self.mic = button("", self.dictate, "audio-input-microphone", "flat", "mic")
        self.mic.set_tooltip_text(
            "Dictate locally for 8 seconds. Insert at the cursor or replace selected text; does not run the task."
        )
        self.mic.update_property([Gtk.AccessibleProperty.LABEL], ["Dictate locally for 8 seconds"])
        prompt.append(self.mic)
        composer.append(prompt)
        composer.append(Gtk.Separator())
        controls = row(10)
        self.wrap_rows.append(controls)
        self.mode = Gtk.DropDown.new_from_strings(MODE_LABELS)
        self.mode.update_property([Gtk.AccessibleProperty.LABEL], ["Run mode"])
        self.mode.connect("notify::selected", self.describe)
        self.target = Gtk.Entry(hexpand=True)
        self.target.update_property([Gtk.AccessibleProperty.LABEL], ["Share target"])
        self.target.set_icon_from_icon_name(Gtk.EntryIconPosition.PRIMARY, "computer-symbolic")
        target_focus = Gtk.EventControllerFocus()
        target_focus.connect("leave", self.changed)
        self.target.add_controller(target_focus)
        self.demo_scope = style(row(7), "demo-scope")
        self.demo_scope.set_hexpand(True)
        self.demo_scope.append(icon("video-display", 16))
        self.demo_scope.append(style(Gtk.Label(label="Simulated screen"), "caption"))
        self.start = button("Start task", self.begin, "media-playback-start", "primary")
        self.start.set_tooltip_text("Start task (Ctrl+Enter)")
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
        self.width.update_property([Gtk.AccessibleProperty.LABEL], ["Maximum screenshot width (pixels)"])
        width_box = column(8)
        width_box.append(label("Maximum screenshot width (pixels)", "section"))
        width_box.append(self.width)
        width_box.append(label("Set from 320 to 7680. Saved automatically.", "caption"))
        self.resolution = Gtk.MenuButton(popover=Gtk.Popover(child=width_box), valign=Gtk.Align.CENTER)
        self.resolution.set_tooltip_text("Adjust maximum screenshot width")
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
            "preedit-changed",
            lambda _, text: placeholder.set_visible(not text and not self.task_buffer.get_char_count()),
        )
        self.demo = button("Load example", self.prepare_demo, None, "secondary")
        self.demo.set_tooltip_text("Loads an example only. It runs only after you select Start task.")
        example.append(self.demo)
        example.append(label("Offline demo. No screen sharing or model calls.", "caption"))
        box.append(blank)

        logbar = style(row(9), "logbar")
        heading = label("Activity", "section")
        heading.set_hexpand(True)
        self.wrap_rows.append(logbar)
        links = row(4)
        links.append(heading)
        logbar.append(links)
        self.log_links = {}
        for kind, name in (("reply", "Latest reply"), ("error", "Latest error")):
            link = button(name, lambda _, key=kind: jump_to_event(key), None, "flat", "jump", kind)
            link.set_tooltip_text(f"Jump to {name} in activity")
            links.append(link)
            self.log_links[kind] = link
        self.log_find = style(
            Gtk.ToggleButton(icon_name="edit-find-symbolic", tooltip_text="Find in activity (Ctrl+F)"), "flat"
        )
        self.log_find.update_property([Gtk.AccessibleProperty.LABEL], ["Find in activity"])
        findbar = self.log_findbar = row(4)
        findbar.set_visible(False)
        self.log_search = Gtk.SearchEntry(hexpand=True, placeholder_text="Find in activity", width_chars=8)
        self.log_search.update_property([Gtk.AccessibleProperty.LABEL], ["Find in activity"])
        findbar.append(self.log_search)
        self.log_miss = style(Gtk.Label(label="No match"), "caption")
        self.log_miss.set_visible(False)
        findbar.append(self.log_miss)
        for step, symbol, hint in ((-1, "go-up", "Previous match (Shift+Enter)"), (1, "go-down", "Next match (Enter)")):
            arrow = button(None, lambda _, n=step: self.find_activity(n), symbol, "flat")
            arrow.set_tooltip_text(hint)
            arrow.update_property([Gtk.AccessibleProperty.LABEL], [hint])
            findbar.append(arrow)
        logbar.append(findbar)

        def toggle_find(toggle):
            active = toggle.get_active()
            links.set_visible(not active)
            findbar.set_visible(active)
            if active:
                self.log_search.grab_focus()
            else:
                self.log_search.set_text("")
                self.logview.grab_focus()

        self.log_find.connect("toggled", toggle_find)
        self.log_search.connect("changed", lambda _: self.find_activity())
        self.log_search.connect("stop-search", lambda _: self.log_find.set_active(False))
        self.log_search.connect("activate", lambda _: self.find_activity(1))
        self.log_search.connect("next-match", lambda _: self.find_activity(1))
        self.log_search.connect("previous-match", lambda _: self.find_activity(-1))
        self.details = Gtk.CheckButton(label="Technical details", valign=Gtk.Align.CENTER)
        self.details.set_tooltip_text(
            "Show session IDs, raw status, and receipts for successful commands. Errors are always shown."
        )
        tools = row(9)
        tools.append(self.log_find)
        tools.append(self.details)
        self.clear_log = button("Clear", lambda _: self.buffer.set_text(""), "edit-clear", "flat")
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
        self.pending_scroll = 0

        def jump_to_event(kind):
            self.position_activity(self.buffer.get_iter_at_mark(self.buffer.get_mark(kind)))

        def scroll_after_layout(adj):
            self.pending_scroll = 0
            if not (self.log_find.get_active() and self.buffer.get_has_selection()):
                adj.set_value(bottom)

        def follow_log(adj):
            # 首次显示时 GTK 会在同一轮排版中重置滚动位置。合并到排版后再跟随，不打断上翻阅读。
            nonlocal bottom
            if not adj.get_page_size():
                return
            new_bottom = max(0, adj.get_upper() - adj.get_page_size())
            for kind, link in self.log_links.items():
                link.set_visible(new_bottom > 0 and self.buffer.get_mark(kind) is not None)
            if new_bottom > bottom and not self.pending_scroll and adj.get_value() >= bottom - 2:
                self.pending_scroll = GLib.idle_add(scroll_after_layout, adj)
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
                self.log_find.set_active(False)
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
        for key, action in (("Enter", "New line"), ("Ctrl + Enter", "Start task"), ("Esc", "Stop")):
            self.shortcuts.append(label(key, "keycap"))
            self.shortcuts.append(label(action, "caption"))
        box.append(self.shortcuts)
        return box

    def prepare_demo(self, _):
        if self.job:
            return
        self.select_mode("demo")
        self.prepared_task = "Preview a desktop action\nDo not post anything."
        self.task_buffer.set_text(self.prepared_task)
        self.task_entry.grab_focus()

    def history_tab(self):
        box = page(
            "History",
            f"The latest {HISTORY_LIMIT} tasks stay on this device. Expand a task to view its results. Loading a task does not run it.",
        )
        bar = row()
        self.history_search = Gtk.SearchEntry(hexpand=True, placeholder_text="Search tasks, apps, or replies")
        self.history_search.set_tooltip_text("Search local history (Ctrl+F)")
        self.history_search.update_property([Gtk.AccessibleProperty.LABEL], ["Search local history"])
        self.history_search.connect("search-changed", self.filter_history)
        self.history_search.connect("stop-search", lambda entry: entry.set_text(""))
        bar.append(self.history_search)
        self.wrap_rows.append(bar)
        actions = self.history_actions = row(6)
        self.failures_only = style(Gtk.ToggleButton(label="Failed only"), "failure-filter")
        self.failures_only.set_tooltip_text("Show tasks that failed or received failed receipts")
        self.failures_only.connect("toggled", self.filter_history)
        actions.append(self.failures_only)
        self.refresh = button("Refresh", lambda _: self.refresh_history(), "view-refresh", "flat")
        actions.append(self.refresh)
        self.clear_all = button("Clear history", self.clear_history, "user-trash", "flat", "remove")
        actions.append(self.clear_all)
        bar.append(actions)
        box.append(bar)
        self.history_box = style(Gtk.ListBox(selection_mode=Gtk.SelectionMode.NONE), "entries")
        self.history_box.set_valign(Gtk.Align.START)
        self.history_box.set_placeholder(
            empty_state("system-search", "No matching records", "Try another search or clear the filter.")
        )
        self.history_empty = empty_state("document-open-recent", "No history yet", "Completed tasks will appear here.")
        box.append(self.history_empty)
        box.append(self.history_box)
        return box

    def voice_tab(self):
        box = page(
            "Voice & notes",
            "Audio is transcribed locally. Dictation is inserted at the task cursor or replaces selected text; it never runs automatically.",
        )
        self.voice_controls = box
        voice = style(column(12), "panel")
        voice.append(section("Local dictation", "audio-input-microphone"))
        speech_row = row()
        self.speech = Gtk.DropDown.new_from_strings(SPEECH)
        self.speech.connect("notify::selected", self.changed)
        speech_row.append(self.speech)
        speech_row.append(button("Dictate 8 sec", self.dictate, "audio-input-microphone", "primary"))
        speech_row.append(button("Check status", self.speech_status, "view-refresh", "flat"))
        voice.append(speech_row)
        model_row = row()
        model_row.append(button("Download model", self.install_speech, "folder-download"))
        model_row.append(button("Delete model", self.remove_speech, "user-trash", "flat", "remove"))
        voice.append(model_row)
        self.speech_label = label("Model status has not been checked. Model directory: ~/.freefall/models", "caption")
        voice.append(self.speech_label)
        voice.append(Gtk.Separator())
        self.speak = Gtk.Switch(valign=Gtk.Align.CENTER)
        self.speak.connect("notify::active", self.changed)
        speak_row = row()
        speak_text = label("Read assistant replies aloud (local spd-say; stops with the task)")
        speak_text.set_hexpand(True)
        speak_row.append(speak_text)
        self.speak.update_property([Gtk.AccessibleProperty.LABEL], ["Read assistant replies aloud"])
        speak_row.append(self.speak)
        voice.append(speak_row)
        box.append(voice)
        notes = style(column(12), "panel")
        notes.append(section("App notes", "document-edit"))
        notes_row = row()
        self.app_name = Gtk.Entry(placeholder_text="App name", width_chars=10)
        self.note = Gtk.Entry(placeholder_text="Instructions for this app", hexpand=True)
        notes_row.append(self.app_name)
        notes_row.append(self.note)
        notes_row.append(button("Add note", self.add_note, "list-add", "secondary"))
        notes.append(notes_row)
        buttons = row()
        buttons.append(button("View all", self.list_notes, "view-list", "flat"))
        buttons.append(button("Delete app notes", self.remove_note, None, "flat", "remove"))
        buttons.append(button("Clear all notes", self.clear_notes, None, "flat", "remove"))
        notes.append(buttons)
        self.wrap_rows.extend((speech_row, notes_row, buttons))
        self.notes_view = Gtk.TextView(editable=False, cursor_visible=False, wrap_mode=Gtk.WrapMode.WORD_CHAR)
        self.notes_buffer = self.notes_view.get_buffer()
        self.notes_buffer.set_text("Select View all to load saved notes.")
        notes.append(scrolled(self.notes_view))
        box.append(notes)
        return box

    def settings_tab(self):
        box = page(
            "Settings", "Mode, screenshot width, speech model, and read-aloud preference are saved on this device."
        )
        models = style(column(12), "panel")
        models.append(section("Models and decisions", "preferences-system"))
        for role, name in (
            ("Task planning", "orchestra:super → agentos-superior"),
            ("Fast decisions", "structured:orchestra:sub → agentos-subordinate"),
        ):
            line = row(18)
            line.append(Gtk.Label(label=role))
            line.append(label(name))
            models.append(line)
        models.append(
            label(
                "The Orchestra gateway only allows 127.0.0.1 and can be set with TUXDIVE_ORCHESTRA_URL."
                "The app does not store API keys or switch models automatically.",
                "caption",
            )
        )
        box.append(models)
        privacy = style(column(10), "panel")
        privacy.append(section("Data and permissions", "security-high"))
        for note in (
            "After a task starts, its text and shared screen may be forwarded through the local gateway to a remote model and incur charges.",
            "Dictation audio is not uploaded. Settings, history, and app notes are stored in your local user directory.",
            "Wayland screen sharing requires system permission. If denied or revoked, sharing stops; TuxDive will not switch capture methods.",
            "Dry run is the default. Background actions are limited to the selected app and require the system emergency stop. Drive takeover and key release are not yet validated and remain unavailable.",
        ):
            privacy.append(label(note))
        privacy.append(Gtk.Separator())
        privacy.append(section("Emergency stop and shortcuts", "preferences-desktop-keyboard"))
        self.shortcut_label = label(STOP_INFO)
        privacy.append(self.shortcut_label)
        privacy.append(
            label(
                "Press Enter for a new line or Ctrl + Enter to start a task. Press Esc in the window to stop the current session."
            )
        )
        box.append(privacy)
        self.reset = button("Reset settings", self.reset_settings, "edit-undo")
        self.reset.set_halign(Gtk.Align.START)
        box.append(self.reset)
        return box

    def diagnostics_tab(self):
        box = page(
            "Diagnostics",
            "Check local dependencies and the Orchestra connection. No screen or microphone data is collected.",
        )
        bar = section("Check results", "utilities-system-monitor")
        self.check = button("Run diagnostics", self.diagnose, "view-refresh", "primary")
        bar.append(self.check)
        box.append(bar)
        output = style(Gtk.Stack(vexpand=True, height_request=190), "panel")
        output.add_named(
            empty_state(
                "utilities-system-monitor",
                "Diagnostics have not run",
                "Run diagnostics to see the status of each dependency.",
            ),
            "empty",
        )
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
            pending.append("Settings")
        if self.unsaved_history:
            pending.append("History")
        self.save_notice.set_visible(bool(pending))
        if pending:
            self.save_message.set_text(
                " and ".join(pending)
                + " not saved. Check directory permissions and disk space, then retry before closing."
            )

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
            self.log("Settings reset to defaults.")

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
            status = history_status(item)
            if (counts := history_counts(item)) and counts[1]:
                failed = f"{counts[1]} failed"
                status = failed if status in ("", "Actions failed") else f"{status}; {failed}"
            state = label(status, "caption")
            if had_failures(item):
                state.add_css_class("failure")
            info.append(state)
            details.append(info)
            expander = Gtk.Expander(label_widget=details, hexpand=True)
            expander.connect("notify::expanded", self.history_details, item)
            line.append(expander)
            load = button("Load", lambda _b, i=index: self.load_history_item(i), "go-jump", "secondary")
            delete = button("Delete", lambda _b, i=index: self.delete_history_item(i), "user-trash", "flat", "remove")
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
        self.clear_all.set_tooltip_text(
            "Clear the search and filter before clearing all history" if filtered else "Clear all local history"
        )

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
            ("Task", item["task"]),
            ("Target app", item.get("target")),
            ("Command receipts", receipt_summary(*counts) if counts else None),
            ("Latest replies and errors", "\n\n".join(lines) or "No replies or errors were saved for this task."),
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
                transient_for=self,
                modal=True,
                buttons=Gtk.ButtonsType.CLOSE,
                text="Could not delete history",
                secondary_text="The record was kept. Check history directory permissions and available disk space, then try again.",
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
            self.confirm(
                "Replace the unsent task?",
                "Loading replaces the task in Workbench but does not run it.",
                load,
                "Replace and load",
            )
        else:
            load()

    def delete_history_item(self, index):
        item = self.history[index]

        def delete():
            if index < len(self.history) and self.history[index] is item:
                self.persist_history(self.history[:index] + self.history[index + 1 :], removing=True)

        task = " ".join(item["task"].split())
        preview = task if len(task) <= 70 else task[:70] + "…"
        self.confirm(
            "Delete this history record?",
            f"{preview}\n\nThe task and saved replies will be deleted. This cannot be undone.",
            delete,
            "Delete",
        )

    def confirm(self, title, text, action, accept="Confirm"):
        dialog = Gtk.MessageDialog(transient_for=self, modal=True, text=title, secondary_text=text)
        dialog.add_button("Cancel", Gtk.ResponseType.NO)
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
            "Clear all history?",
            "Only locally stored task records are deleted. This cannot be undone.",
            lambda: self.persist_history([], removing=True),
            "Clear all",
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
            "Required: app name or pid:N"
            if mode == "background"
            else "App name or pid:N; leave blank to share the screen"
        )
        if mode != "background" and self.invalid_entry is self.target:
            self.set_input_error(None)
        self.changed()
        note = {
            "dry-run": "No input will be sent.",
            "guide": "Guidance only. No input will be sent.",
            "background": "Acts in the selected app. Requires a system stop shortcut.",
        }.get(mode)
        self.hint.set_text(
            f"{note} Orchestra may send tasks and shared frames to a remote model and incur charges."
            if note
            else "This demo uses a simulated screen and does not call a model."
        )

    def position_activity(self, start, align=0):
        # 即时定位，避免滚动动画与紧接着的清空、隐藏日志发生冲突。
        if self.pending_scroll:
            GLib.source_remove(self.pending_scroll)
            self.pending_scroll = 0
        adj = self.logview.get_vadjustment()
        rect = self.logview.get_iter_location(start)
        adj.set_value(rect.y - align * (adj.get_page_size() - rect.height))

    def find_activity(self, step=0, *, appended_at=None):
        query = self.log_search.get_text()
        flags = Gtk.TextSearchFlags.VISIBLE_ONLY | Gtk.TextSearchFlags.CASE_INSENSITIVE
        first, last = self.buffer.get_bounds()
        selection = self.buffer.get_selection_bounds()
        match = None
        if query:
            if appended_at is not None:
                match = self.buffer.get_iter_at_offset(appended_at).forward_search(query, flags)
            elif step < 0:
                if selection:
                    match = selection[0].backward_search(query, flags)
                match = match or last.backward_search(query, flags)
            else:
                if step and selection:
                    match = selection[1].forward_search(query, flags)
                match = match or first.forward_search(query, flags)
        self.log_miss.set_visible(bool(query) and not match)
        if match:
            self.buffer.select_range(*match)
            self.position_activity(match[0], align=0.5)
        elif selection:
            self.buffer.place_cursor(selection[0])

    def toggle_details(self, button):
        self.detail_tag.props.invisible = not button.get_active()
        if self.log_search.get_text():
            self.find_activity()

    def log(self, text, tag=None, *, display=None, event=None):
        if self.test:
            print(text, flush=True)
        if tag is self.detail_tag:
            self.details.set_visible(True)
        end = self.buffer.get_end_iter()
        appended_at = end.get_offset()
        if event:
            # 只按协议事件定位，回复正文里的换行和伪回执不产生标记。
            if mark := self.buffer.get_mark(event):
                self.buffer.move_mark(mark, end)
            else:
                self.buffer.create_mark(event, end, True)
            heading = {"reply": "Assistant reply", "error": "Error details"}[event]
            self.buffer.insert_with_tags(end, heading + "\n", self.event_heading)
            tag = self.event_body
        line = (text if display is None else display) + "\n"
        if tag is None:
            self.buffer.insert(end, line)
        else:
            self.buffer.insert_with_tags(end, line, tag)
        # 等技术行的可见性标签生效后，只查找新增的完整行，不打断正在阅读的匹配项。
        if self.log_miss.get_visible():
            self.find_activity(appended_at=appended_at)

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
            self.log(text, display="Action failed: " + text, event="error")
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
        message = (
            "Enter a task first." if field is self.task_entry else "Background mode requires an app name or pid:N."
        )
        self.input_error.set_text(message)
        if field is self.target:
            self.target.set_icon_from_icon_name(Gtk.EntryIconPosition.SECONDARY, "dialog-warning-symbolic")
        field.update_state([Gtk.AccessibleState.INVALID], [int(Gtk.AccessibleInvalidState.TRUE)])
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
        scope = target or ("Simulated screen" if mode == "demo" else "Screen")
        self.log(f"{MODE_LABELS[self.mode.get_selected()]} · {scope}\n{task}")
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
        self.log("Local dictation: recording for 8 seconds. The transcript is added to the task field only.")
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
            self.log("No speech was recognized; the task was not changed. Move closer to the microphone and try again.")
        self.stack.set_visible_child_name("task")
        self.task_entry.grab_focus()
        self.task_entry.scroll_mark_onscreen(buf.get_insert())

    def speech_status(self, *_):
        self.launch({"argv": [FREEFALL, "speech-model", "status"], "kind": "speech"})

    def install_speech(self, _):
        spec = SPEECH[self.speech.get_selected()]
        self.log(
            f"Downloading speech model {spec} (downloaded only from official release URLs and verified with SHA-256)…"
        )
        self.launch(
            {"argv": [FREEFALL, "speech-model", "install", spec], "kind": "log", "timeout": 1800},
            meta={"refresh": "speech"},
        )

    def remove_speech(self, _):
        spec = SPEECH[self.speech.get_selected()]
        self.confirm(
            f"Delete speech model {spec}?",
            "The model files will be removed from this device. Download them again before dictating.",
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
        self.confirm(
            "Clear all app notes?", "All app notes will be deleted. This cannot be undone.", lambda: self.notes("clear")
        )

    def diagnose(self, _):
        self.launch({"argv": [*PY, "status"], "kind": "diag", "timeout": 20})

    def launch(self, request, meta=None):
        if self.job:
            return
        self.job = Job(self)
        self.job.meta = meta
        self.controls_sensitive(False)
        self.stop.set_visible(True)
        self.state.set_text("Running")
        self.state.remove_css_class("failed")
        self.state.add_css_class("busy")
        threading.Thread(target=self.job.run, args=(request,), daemon=True).start()

    def controls_sensitive(self, on):
        # 从输入框用快捷键启动时，先移交焦点再禁用编辑，避免 GtkText 丢失焦点退出事件。
        if not on and self.stack.get_visible_child_name() == "task":
            self.logview.grab_focus()
        for control in (
            self.start,
            self.mode,
            self.mic,
            self.demo,
            self.resolution,
            self.task_entry,
            self.history_box,
            self.history_actions,
            self.voice_controls,
            self.reset,
            self.check,
        ):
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
                self.log("Command receipts: " + receipt_summary(job.ok_count, job.failed_count))
            if text == "Finished" and job.failed_count:
                text = "Actions failed"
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
                    self.persist_history([entry, *self.history[: HISTORY_LIMIT - 1]])
            refresh = (job.meta or {}).get("refresh")
            self.job = None
            if refresh == "speech":
                GLib.idle_add(self.speech_status)
            self.controls_sensitive(True)
            if meta and "dictation" in meta and text == "Finished" and not job.cancelled.is_set():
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
                app.passed = text == "Finished" and self.verified and self.saw_reply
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
                    lines.append(line[: -len(" ready")] + ": installed and ready")
                elif line.endswith(" missing"):
                    lines.append(line[: -len(" missing")] + ": not installed")
                else:
                    lines.append(line)
            self.speech_label.set_text("Speech model status:\n" + "\n".join(lines))
        elif kind == "notes":
            self.show_notes(text)
        elif kind == "diag":
            self.show_diagnostics(text)
        elif kind == "stop":
            self.stop_hint.set_text(text)
            self.shortcut_label.set_text(
                text + " (set by the desktop environment; Esc also stops the session in this window)"
            )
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
        label = "Allow this share" if kind == "share" else "Approve this action only"
        prompt = (
            "Task text and the shared screen may be forwarded to an external model.\n" if kind == "share" else ""
        ) + text
        dialog = Gtk.MessageDialog(transient_for=self, modal=True, text=label + "?", secondary_text=prompt)
        dialog.add_button("Deny", Gtk.ResponseType.NO)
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
            lines.append(f"Error: {data.get('error') or 'Unknown error'}")
        apps = data.get("apps") or {}
        if not apps:
            lines.append("No app notes yet.")
        for app, notes in sorted(apps.items()):
            lines.append(f"{app}:")
            for note in notes:
                lines.append(f"  - {note}")
        if data.get("enabled") is False:
            lines.append(
                "Note: app_notes is disabled in the configuration, so these notes will not be sent to the model."
            )
        self.notes_buffer.set_text("\n".join(lines))

    def show_diagnostics(self, text):
        checks = []
        for name in ("tuxdive-session", "freefall-portal", "freefall", "orchestra"):
            path = shutil.which(name) if name == "orchestra" else (str(BIN / name) if (BIN / name).exists() else None)
            checks.append(f"{name}: {path or 'Not found'}")
        checks.append(f"spd-say: {shutil.which('spd-say') or 'Not found'}")
        checks.append(f"xdg-open: {shutil.which('xdg-open') or 'Not found'}")
        checks.append(f"gio: {shutil.which('gio') or 'Not found'}")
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
        page = self.stack.get_visible_child_name()
        ctrl = state & Gdk.ModifierType.CONTROL_MASK
        if keyval == Gdk.KEY_f and ctrl:
            if page == "history" and self.history_search.get_sensitive():
                self.history_search.grab_focus()
                return True
            if page == "task" and self.buffer.get_char_count():
                self.log_find.set_active(True)
                self.log_search.grab_focus()
                return True
        if page == "task" and self.log_find.get_active() and keyval == Gdk.KEY_Escape:
            self.log_find.set_active(False)
            return True
        if page == "task" and keyval in (Gdk.KEY_Return, Gdk.KEY_KP_Enter):
            if self.log_findbar.get_focus_child():
                shift = state & Gdk.ModifierType.SHIFT_MASK
                if self.log_search.get_focus_child() and (shift or ctrl):
                    self.find_activity(-1 if shift else 1)
                    return True
                return False
            if ctrl and not self.job and not self.dialog:
                self.begin(None)
                return True
        return False

    def cancel(self):
        self.stop_speaking()
        if self.job:
            self.job.cancel()
            self.state.set_text("Stopping")

    def expire(self):
        if self.job:
            self.cancel()
        return False

    def closing(self, *_):
        self.cancel()
        self.changed()
        if self.unsaved_settings or self.unsaved_history:
            self.confirm(
                "Unsaved changes",
                "Quitting now will lose unsaved changes. Cancel to retry saving.",
                self.destroy,
                "Discard and quit",
            )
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
