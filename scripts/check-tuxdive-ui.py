#!/usr/bin/python3 -I
"""Exercise real GTK controls in isolated XDG directories without calling models, recording audio, or sharing the screen."""

import argparse
import os
from pathlib import Path
import runpy
import tempfile
from unittest.mock import Mock


def await_paint(GLib, window, name, content, ready=lambda: True, seconds=5):
    clock = window.get_frame_clock()
    loop = GLib.MainLoop()
    frame = clock.get_frame_counter()
    painted = False

    def after_paint(current):
        nonlocal painted
        if current.get_frame_counter() <= frame or not ready():
            return
        if content.get_mapped() and content.get_width() and content.get_height():
            painted = True
            loop.quit()

    # Wayland 下被遮挡的窗口可能停止获得帧。定时器只用于报错，不作为绘制成功的依据。
    signal = clock.connect_after("after-paint", after_paint)
    timeout = GLib.timeout_add_seconds(seconds, loop.quit)
    window.queue_draw()
    loop.run()
    clock.disconnect(signal)
    if not painted:
        raise TimeoutError(
            f"{name} did not finish painting: frame {frame} → {clock.get_frame_counter()}, "
            f"widget {content.get_width()}×{content.get_height()}. Keep the test window visible."
        )
    GLib.source_remove(timeout)


def preview(ui, window, directory):
    """Render only the isolated window; do not read the display or other windows."""
    Gtk, GLib = ui["Gtk"], ui["GLib"]
    directory.mkdir()

    def capture(name, content, ready=lambda: True, seconds=5):
        await_paint(GLib, window, name, content, ready, seconds)
        shot = Gtk.Snapshot.new()
        image = Gtk.WidgetPaintable.new(window)
        image.snapshot(shot, window.get_width(), window.get_height())
        node = shot.to_node()
        if node is None:
            raise RuntimeError(f"{name} has an allocated size, but GTK returned no render node")
        path = directory / f"{name}.png"
        if not window.get_renderer().render_texture(node, None).save_to_png(str(path)):
            raise OSError(f"Could not write {path}")
        print(path)

    capture("task", window.task_entry)
    assert window.demo.get_mapped() and not window.stop.get_visible()
    window.demo.emit("clicked")
    if window.current_settings()["mode"] != "demo" or window.job:
        raise RuntimeError("Offline demo did not start; preview cancelled")
    task = window.task_buffer.props.text
    assert task == "Preview a desktop action\nDo not post anything."
    window.task_entry.reset_im_context()
    window.start.emit("clicked")
    assert window.stop.get_visible()
    capture("result", window.logview, lambda: window.job is None, seconds=30)
    assert not window.stop.get_visible()
    if not window.verified or not window.saw_reply or window.state.get_text() != "Finished":
        raise RuntimeError("Offline session validation failed. Check the activity in result.png.")
    window.nav["history"].emit("clicked")
    expander = window.history_box.get_row_at_index(0).get_child().get_first_child()
    expander.set_expanded(True)
    result = expander.get_child().get_last_child()
    saved = ui["load_history"]()[0]
    assert result.get_text() == "\n\n".join(saved["reply"])
    assert ui["history_counts"](saved) == (5, 0) and not ui["had_failures"](saved)
    assert saved["task"] == task and saved["mode"] == "demo" and not saved["target"]
    capture("history", result)
    window.task_buffer.set_text("")
    expander.get_next_sibling().emit("clicked")
    assert window.task_buffer.props.text == task and window.job is None
    for name, content in (("voice", window.speech), ("settings", window.reset), ("diag", window.check)):
        window.nav[name].emit("clicked")
        capture(name, content)
    window.nav["task"].emit("clicked")
    await_paint(GLib, window, "Return to Workbench", window.logview)
    window.set_default_size(650, 610)
    capture("compact", window.logview, lambda: window.compact and window.sidebar.get_width() < 100)


def history_safety(ui, window):
    Gtk, GLib = ui["Gtk"], ui["GLib"]

    def dialog():
        (current,) = [w for w in Gtk.Window.get_toplevels() if w.get_transient_for() == window and w.get_visible()]
        await_paint(GLib, current, "History confirmation", current)
        return current

    draft = "未提交的草稿\n\n  保留缩进和 <b>原文</b>"
    window.task_buffer.set_text(draft)
    settings = window.current_settings()
    load = window.history_box.get_row_at_index(0).get_child().get_first_child().get_next_sibling()
    load.emit("clicked")
    dialog().get_default_widget().emit("clicked")
    assert window.task_buffer.props.text == draft and window.current_settings() == settings
    assert window.nav["history"].get_active()
    # 隔离目录中用真实写入错误验证删除不会先从列表消失。
    history = window.history.copy()
    path = ui["data_dir"]() / "history.json.tmp"
    path.mkdir()
    first = window.history_box.get_row_at_index(0)
    delete = first.get_child().get_last_child()
    delete.emit("clicked")
    dialog().get_default_widget().emit("clicked")
    assert window.history == history == ui["load_history"]()
    delete.emit("clicked")
    dialog().emit("response", Gtk.ResponseType.YES)
    failure = dialog()
    assert failure.props.text == "Could not delete history"
    failure.close()
    assert first == window.history_box.get_row_at_index(0)
    assert window.history == history == ui["load_history"]()
    job = ui["Job"](window)
    job.meta = {"task": "待保存任务", "mode": "demo", "target": ""}
    window.job = job
    window.receive(job, "end", "Finished")
    assert window.unsaved_history and not window.refresh.get_sensitive()
    assert ui["load_history"]() == history and window.history[0]["task"] == "待保存任务"
    # 两种文件同时写入失败，先恢复配置，历史仍须保留提示和待保存内容。
    config_tmp = ui["config_dir"]() / "settings.json.tmp"
    config_tmp.mkdir()
    window.width.set_value(1120)
    await_paint(GLib, window, "Save notice", window.save_notice)
    assert window.save_message.get_text().startswith("Settings and History not saved")
    assert ui["load_settings"]()["width"] != 1120
    window.stop_speaking = Mock()
    window.close()
    dialog().get_default_widget().emit("clicked")
    assert window.get_visible() and window.save_notice.get_visible()
    config_tmp.rmdir()
    window.retry_save.emit("clicked")
    assert ui["load_settings"]()["width"] == 1120
    assert window.save_message.get_text().startswith("History not saved")
    assert not window.refresh.get_sensitive()
    path.rmdir()
    window.retry_save.emit("clicked")
    assert not window.save_notice.get_visible() and window.refresh.get_sensitive()
    assert ui["load_history"]() == window.history
    # 新任务不匹配失败筛选，点击首个可见结果只能删除其自身。
    assert not window.history_box.get_row_at_index(0).get_child_visible()
    second = window.history_box.get_row_at_index(1)
    assert second.get_child_visible()
    second.get_child().get_last_child().emit("clicked")
    dialog().emit("response", Gtk.ResponseType.YES)
    assert window.history == ui["load_history"]() and window.history[0]["task"] == "待保存任务"
    assert history[0] not in window.history and window.history[1:] == history[1:-1]
    window.failures_only.set_active(False)
    window.clear_all.emit("clicked")
    dialog().get_default_widget().emit("clicked")
    assert window.history and window.history == ui["load_history"]()
    window.history_box.get_row_at_index(0).get_child().get_first_child().get_next_sibling().emit("clicked")
    dialog().emit("response", Gtk.ResponseType.YES)
    assert window.task_buffer.props.text == "待保存任务" and window.demo_scope.get_visible()
    assert "target" not in window.current_settings() and not window.scope.get_visible()
    window.launch.assert_not_called()


def dictation_safety(ui, window):
    # 仅模拟本机识别结果，不打开麦克风、下载模型或运行桌面任务。
    buf = window.task_buffer
    draft = "开头📝\n替换这里\n末尾"
    original_history = window.history.copy()

    def dictate(start, end, transcript, cancel=False, initial=draft):
        buf.set_text("")
        window.task_entry.emit("insert-at-cursor", initial)
        buf.select_range(buf.get_iter_at_offset(start), buf.get_iter_at_offset(end))
        window.mic.emit("clicked")
        window.launch.assert_called_once()
        assert window.launch.call_args.args[0]["kind"] == "voice"
        job = window.job = ui["Job"](window)
        job.meta = window.launch.call_args.kwargs["meta"]
        window.launch.reset_mock()
        window.controls_sensitive(False)
        window.receive(job, "voice", transcript)
        assert buf.props.text == initial
        if cancel:
            job.cancel()
        window.receive(job, "end", "Stopped" if cancel else "Finished")
        window.launch.assert_not_called()
        assert window.history == original_history and window.job is None

    for prefix in ("", "桌面", "e\u0301"):
        dictate(len(prefix), len(prefix), "操作", initial=prefix)
        assert buf.props.text == prefix + "操作"
        buf.undo()
        assert buf.props.text == prefix
        buf.redo()
        assert buf.props.text == prefix + "操作"
    dictate(4, 4, "插入\n")
    assert buf.props.text == "开头📝\n插入\n替换这里\n末尾" and buf.props.cursor_position == 7
    assert window.get_focus() is window.task_entry
    dictate(8, 4, "<b>新内容</b>")
    assert buf.props.text == "开头📝\n<b>新内容</b>\n末尾"
    buf.undo()
    assert buf.props.text == draft
    dictate(4, 8, "")
    assert buf.props.text == draft and buf.get_has_selection()
    dictate(4, 8, "取消后不要写入", cancel=True)
    assert buf.props.text == draft


def check(directory=None):
    script = Path(__file__).resolve()
    entry = script.parents[1] / ".venv/bin/tuxdive" if directory else script.with_name("tuxdive.py")
    if not entry.is_file():
        raise FileNotFoundError(f"Could not find {entry}; run make linux-app first")
    ui = runpy.run_path(str(entry), run_name="tuxdive_check")
    Gtk, Gdk, GLib = ui["Gtk"], ui["Gdk"], ui["GLib"]
    app = Gtk.Application()
    app.register()
    ui["install_theme"]()
    if directory:
        # 只在导图进程内关闭动画，避免截到按钮状态切换的中间帧。
        Gtk.Settings.get_default().props.gtk_enable_animations = False
    window = ui["Window"](app, False)
    if directory:
        try:
            preview(ui, window, directory)
        finally:
            if window.job:
                window.job.cancel()
            window.destroy()
        return
    window.launch = Mock()

    try:
        await_paint(GLib, window, "Workbench", window.task_entry)
        window.nav["history"].emit("clicked")
        assert window.history_empty.get_visible() and not window.clear_log.get_sensitive()
        assert window.current_settings() == ui["DEFAULT_SETTINGS"]
        assert "charges" in window.hint.get_text()
        for name, item in window.nav.items():
            item.emit("clicked")
            assert window.stack.get_visible_child_name() == name and item.get_active()
        assert not window.on_key(None, Gdk.KEY_Return, 0, Gdk.ModifierType.CONTROL_MASK)
        window.nav["task"].emit("clicked")
        window.set_default_size(650, 610)
        await_paint(GLib, window, "Narrow window", window.sidebar, lambda: window.sidebar.get_width() < 100)
        assert window.compact and window.sidebar.get_width() < 100
        view = window.stack.get_visible_child()
        assert view.get_hadjustment().get_upper() <= view.get_hadjustment().get_page_size()
        assert not hasattr(window, "target") and not window.mode.get_mapped()
        assert not window.resolution.get_mapped() and window.scope.get_mapped()
        window.nav["settings"].emit("clicked")
        await_paint(GLib, window, "Task defaults", window.mode)
        window.resolution.popup()
        await_paint(GLib, window, "Width popover", window.width)
        window.width.set_value(960)
        window.resolution.popdown()
        assert window.resolution.get_label() == "960 px" and ui["load_settings"]()["width"] == 960
        window.nav["task"].emit("clicked")
        await_paint(GLib, window, "Task only", window.task_entry)
        editor = window.task_entry
        editor.grab_focus()
        assert not editor.get_accepts_tab() and not window.on_key(None, Gdk.KEY_Return, 0, 0)
        initial = editor.get_height()
        editor.emit("insert-at-cursor", "第一行\n第二行\n第三行")
        await_paint(GLib, window, "Multiline input", editor, lambda: editor.get_height() > initial)
        assert window.task_buffer.get_line_count() == 3 and not window.demo.get_mapped()
        window.task_buffer.set_text("长句" * 240)
        vertical = editor.get_vadjustment()
        await_paint(GLib, window, "Long text wrapping", editor, lambda: vertical.get_upper() > vertical.get_page_size())
        assert window.task_scroll.get_height() <= window.task_scroll.get_max_content_height()
        for widget in (editor, view):
            horizontal = widget.get_hadjustment()
            assert horizontal.get_upper() <= horizontal.get_page_size()
        assert window.start.get_mapped() and window.hint.get_mapped()
        window.task_buffer.set_text("  \n ")
        assert window.on_key(None, Gdk.KEY_Return, 0, Gdk.ModifierType.CONTROL_MASK)
        await_paint(GLib, window, "Task input error", window.input_error)
        assert window.invalid_entry is editor and window.get_focus() is editor and window.task_warning.get_visible()
        editor.emit("insert-at-cursor", "  ")
        assert window.input_error.get_visible() and window.demo.get_mapped()
        assert not window.buffer.get_char_count()
        assert "target" not in ui["load_settings"]()
        window.demo.emit("clicked")
        window.launch.assert_not_called()
        assert not window.input_error.get_visible() and window.invalid_entry is None
        assert window.demo_scope.get_visible() and not window.scope.get_visible()
        assert window.exit_demo.get_visible() and "does not call a model" in window.hint.get_text()
        text = window.task_buffer.props.text + "\n\n  <b>原文</b>\nyes\nc_123 ok=false"
        window.task_buffer.set_text(text)
        assert window.on_key(None, Gdk.KEY_Return, 0, Gdk.ModifierType.CONTROL_MASK)
        window.launch.assert_called_once()
        request = window.launch.call_args.args[0]
        assert request["text"] == window.launch.call_args.kwargs["meta"]["task"] == text
        assert request["demo"] and "target" not in request and "private" not in request and request["mode"] == "dry-run"
        window.launch.reset_mock()
        window.exit_demo.emit("clicked")
        assert window.current_settings()["mode"] == "dry-run"
        window.select_mode("background")
        assert not window.demo_scope.get_visible() and window.scope.get_visible()
        assert "Background" in window.scope.get_text()
        window.task_buffer.set_text("帮我整理下载目录里的文件")
        window.start.emit("clicked")
        window.launch.assert_called_once()
        request = window.launch.call_args.args[0]
        assert request == {"mode": "background", "demo": False, "width": 960, "text": "帮我整理下载目录里的文件"}
        window.launch.reset_mock()
        window.select_mode("guide")
        assert not window.input_error.get_visible() and window.invalid_entry is None
        window.launch.assert_not_called()
        assert window.clear_log.get_sensitive()
        window.clear_log.emit("clicked")
        assert not window.buffer.get_char_count()
        sample = {"task": "示例任务", "target": "示例应用", "mode": "guide", "reply": ["<b>原文</b>", "第二条"]}
        window.history = [sample] + [{"task": f"旧任务 {i}"} for i in range(1, ui["HISTORY_LIMIT"])]
        window.history[1].update(status="失败")  # Legacy Chinese status must still match Failed only.
        window.history[2].update(status="已停止", ok_count=2, failed_count=1)
        window.history[3].update(status="已结束", ok_count=0, failed_count=True)
        assert ui["history_status"](window.history[2]) == "Stopped"
        assert ui["history_status"](window.history[3]) == "Finished"
        assert ui["had_failures"]({"status": "有操作失败"})
        assert ui["history_counts"](window.history[1]) is None and ui["had_failures"](window.history[1])
        assert ui["history_counts"](window.history[3]) is None
        window.render_history()
        assert window.history_box.get_row_at_index(0) is None
        window.nav["history"].emit("clicked")
        assert window.on_key(None, Gdk.KEY_f, 0, Gdk.ModifierType.CONTROL_MASK)
        first = window.history_box.get_row_at_index(0)
        second = window.history_box.get_row_at_index(1)
        legacy_status = second.get_child().get_first_child().get_label_widget().get_last_child().get_last_child()
        assert legacy_status.get_text() == "Failed"
        line = first.get_child()
        expander = line.get_first_child()
        assert expander.get_child() is None
        expander.set_expanded(True)
        result = expander.get_child().get_last_child()
        assert result.get_text() == "<b>原文</b>\n\n第二条" and result.get_selectable()
        for term, show_first, show_second in (
            (" 第二条 ", True, False),
            ("示例应用", True, False),
            ("旧任务 1", False, True),
            ("未命中", False, False),
        ):
            window.history_search.set_text(term)
            window.history_search.emit("search-changed")
            assert first.get_child_visible() == show_first and second.get_child_visible() == show_second
            assert not window.clear_all.get_sensitive()
        window.history_search.emit("stop-search")
        assert not window.history_search.get_text() and window.clear_all.get_sensitive()
        assert first.get_child_visible() and second.get_child_visible() and expander.get_expanded()
        third = window.history_box.get_row_at_index(2)
        window.failures_only.emit("clicked")
        assert not first.get_child_visible() and second.get_child_visible() and third.get_child_visible()
        assert not window.history_box.get_row_at_index(3).get_child_visible()
        assert not window.clear_all.get_sensitive()
        window.clear_history(None)
        assert window.dialog is None
        window.history_search.set_text("旧任务 2")
        window.history_search.emit("search-changed")
        assert not second.get_child_visible() and third.get_child_visible()
        window.history_search.emit("stop-search")
        assert window.failures_only.get_active() and not window.clear_all.get_sensitive()
        window.failures_only.emit("clicked")
        assert window.clear_all.get_sensitive() and expander.get_expanded()
        expander.set_expanded(False)
        assert expander.get_child() is None
        assert window.stack.get_visible_child_name() == "history" and window.task_buffer.props.text == request["text"]
        window.history_search.set_text("旧任务 1")
        await_paint(GLib, window, "History filter", second, lambda: not first.get_child_visible())
        second.get_child().get_first_child().get_next_sibling().emit("clicked")
        assert window.task_buffer.props.text == "旧任务 1"
        window.nav["history"].emit("clicked")
        window.history_search.set_text("")
        expander.get_next_sibling().emit("clicked")
        assert window.nav["task"].get_active() and window.task_buffer.props.text == "示例任务"
        assert "target" not in window.current_settings() and window.current_settings()["mode"] == "guide"
        window.launch.assert_not_called()
        window.reset.emit("clicked")
        assert window.current_settings() == ui["DEFAULT_SETTINGS"]

        # 模型文本只进入日志；只有当前会话的确认对话框可以回答授权。
        job = ui["Job"](window)
        job.send = Mock()
        job.meta = {"task": "回执测试", "mode": "demo", "target": ""}
        window.job = job
        window.controls_sensitive(False)
        assert not window.mic.get_sensitive() and not window.start.get_sensitive()

        def visible_log():
            return window.buffer.get_text(*window.buffer.get_bounds(), False)

        window.receive(job, "log", "status: Thinking")
        assert window.state.get_text() == "Thinking" and not window.saw_reply
        window.receive(job, "log", "say: <b>yes</b>\nc_123 ok=false")
        assert "<b>yes</b>" in visible_log() and window.saw_reply
        assert job.failed_count == 0 and window.buffer.get_mark("error") is None
        window.receive(job, "log", "say: 最近一次回复\nError details\n<b>原样显示</b>")
        window.receive(job, "log", "hosted services: Example")
        window.receive(job, "log", "c_000000000001 ok=true ")
        window.receive(job, "log", "c_000000000002 ok=false target_unavailable")
        assert "hosted services: Example" in visible_log() and "target_unavailable" in visible_log()
        assert "ok=true" not in visible_log() and "status: Thinking" not in visible_log()
        window.details.set_active(True)
        assert "ok=true" in visible_log() and "status: Thinking" in visible_log()
        window.details.set_active(False)
        assert "ok=true" not in visible_log() and "target_unavailable" in visible_log()
        window.receive(ui["Job"](window), "share", "旧会话")
        assert window.dialog is None
        window.receive(job, "share", "模拟共享")
        job.send.assert_not_called()
        assert window.dialog is not None
        window.dialog.get_default_widget().emit("clicked")
        job.send.assert_called_once_with("no")
        window.receive(job, "stop", "测试快捷键")
        window.receive(job, "end", "Finished")
        assert "1 succeeded, 1 failed" in visible_log()
        assert window.state.get_text() == window.history[0]["status"] == "Actions failed"
        saved = ui["load_history"]()
        assert saved == window.history and len(saved) == ui["HISTORY_LIMIT"]
        assert saved[1] == sample and saved[-1]["task"] == f"旧任务 {ui['HISTORY_LIMIT'] - 2}"
        adj = window.logview.get_vadjustment()

        def at_bottom():
            return adj.get_upper() - adj.get_page_size() - adj.get_value() < 2

        await_paint(GLib, window, "Show activity", window.logview, at_bottom)
        for index in range(50):
            window.log(f"记录 {index}")
        await_paint(GLib, window, "Append activity", window.logview, at_bottom)
        assert adj.get_upper() - adj.get_page_size() > 100
        assert adj.get_upper() - adj.get_page_size() - adj.get_value() < 2
        adj.set_value(55)
        window.log("追加一行")
        await_paint(GLib, window, "Keep reading position", window.logview)
        assert abs(adj.get_value() - 55) < 2

        def jump(kind, prefix):
            link = window.log_links[kind]
            assert link.get_mapped()
            start = window.buffer.get_iter_at_mark(window.buffer.get_mark(kind))
            assert window.buffer.get_text(start, window.buffer.get_end_iter(), False).startswith(prefix)
            y = window.logview.get_iter_location(start).y
            link.emit("clicked")
            await_paint(GLib, window, kind, link, lambda: abs(window.logview.get_visible_rect().y - y) < 2)

        jump("error", "Error details\nAction failed: c_000000000002")
        jump("reply", "Assistant reply\n最近一次回复\nError details\n<b>原样显示</b>")
        assert window.on_key(None, Gdk.KEY_f, 0, Gdk.ModifierType.CONTROL_MASK)
        assert window.log_find.get_active()

        def match_offset():
            return window.buffer.get_selection_bounds()[0].get_offset()

        def selected_text():
            bounds = window.buffer.get_selection_bounds()
            return window.buffer.get_text(*bounds, False) if bounds else ""

        def match_visible():
            start = window.buffer.get_selection_bounds()[0]
            rect = window.logview.get_iter_location(start)
            view = window.logview.get_visible_rect()
            return view.y <= rect.y and rect.y + rect.height <= view.y + view.height

        def search(term, match):
            window.log_search.set_text(term)
            await_paint(GLib, window, "Activity search", window.log_search, lambda: selected_text() == match)
            if match:
                assert match_visible(), term

        search("error", "Error")
        first_match = match_offset()
        window.log_search.emit("activate")
        assert selected_text() == "Error" and match_offset() > first_match
        window.log_search.emit("previous-match")
        assert match_offset() == first_match
        assert window.on_key(None, Gdk.KEY_Return, 0, Gdk.ModifierType.SHIFT_MASK)
        assert selected_text() == "Error" and match_offset() > first_match
        assert window.on_key(None, Gdk.KEY_Return, 0, Gdk.ModifierType.CONTROL_MASK)
        assert match_offset() == first_match and not window.job
        window.launch.assert_not_called()
        search("记录 38", "记录 38")
        search("最近一次回复", "最近一次回复")
        chinese_match = match_offset()
        window.log("say: 最近一次回复")
        await_paint(GLib, window, "Append matching activity", window.log_search)
        assert match_offset() == chinese_match
        search("incoming", "")
        assert window.log_miss.get_visible()
        window.log("incoming reply", window.detail_tag)
        assert not selected_text()
        window.log("incoming reply")
        assert selected_text() == "incoming" and not window.log_miss.get_visible()
        await_paint(GLib, window, "Locate new match", window.logview, match_visible)
        search("ok=true", "")
        window.details.set_active(True)
        assert selected_text() == "ok=true"
        window.details.set_active(False)
        assert not selected_text() and window.log_miss.get_visible()
        window.job = Mock()
        window.stop_speaking = Mock()
        assert window.on_key(None, Gdk.KEY_Escape, 0, 0)
        window.job.cancel.assert_called_once_with()
        assert window.log_find.get_active()
        window.job = None
        assert window.on_key(None, Gdk.KEY_Escape, 0, 0)
        assert not window.log_find.get_active() and not window.log_search.get_text()
        window.log_find.emit("clicked")
        search("Error", "Error")
        window.clear_log.emit("clicked")
        assert not window.log_find.get_active() and not window.log_search.get_text()
        assert not window.details.get_visible() and not visible_log()
        for kind, link in window.log_links.items():
            assert window.buffer.get_mark(kind) is None and not link.get_visible()
        assert not window.stop_hint.get_text() and window.start.get_sensitive()
        assert window.job is None and window.dialog is None
        assert window.history_box.get_row_at_index(0).get_child() == line
        window.nav["history"].emit("clicked")
        latest = window.history_box.get_row_at_index(0).get_child().get_first_child()
        latest.set_expanded(True)
        assert "<b>yes</b>" in latest.get_child().get_last_child().get_text()
        assert ui["history_counts"](saved[0]) == (1, 1) and "target_unavailable" not in str(saved[0])
        assert any(child.get_text() == "1 succeeded, 1 failed." for child in latest.get_child())
        window.failures_only.emit("clicked")
        await_paint(GLib, window, "Narrow failed-only filter", latest)
        view = window.stack.get_visible_child()
        assert view.get_hadjustment().get_upper() <= view.get_hadjustment().get_page_size()
        history_safety(ui, window)
        dictation_safety(ui, window)
    finally:
        window.destroy()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--preview",
        type=Path,
        metavar="DIRECTORY",
        help="Run the installed offline demo and export the Workbench, result, and History pages",
    )
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        os.environ.update(XDG_CONFIG_HOME=temp + "/config", XDG_DATA_HOME=temp + "/data")
        check(args.preview)
    if not args.preview:
        print("GTK Workbench, navigation, offline demo, history, settings, and permission checks passed.")
