#!/usr/bin/python3 -I
"""在独立的 XDG 目录中操作真实 GTK 控件，不调用模型、录音或屏幕共享。"""

import os
from pathlib import Path
import runpy
import tempfile
from unittest.mock import Mock


def check():
    ui = runpy.run_path(str(Path(__file__).with_name("tuxdive.py")), run_name="tuxdive_check")
    Gtk, Gdk, GLib = ui["Gtk"], ui["Gdk"], ui["GLib"]
    app = Gtk.Application()
    app.register()
    ui["install_theme"]()
    window = ui["Window"](app, False)
    window.launch = Mock()

    def settle():
        loop = GLib.MainLoop()
        GLib.timeout_add(200, loop.quit)
        loop.run()

    try:
        settle()
        window.nav["history"].emit("clicked")
        assert window.history_empty.get_visible() and not window.clear_log.get_sensitive()
        assert window.current_settings() == ui["DEFAULT_SETTINGS"]
        assert "费用" in window.hint.get_text()
        for name, item in window.nav.items():
            item.emit("clicked")
            assert window.stack.get_visible_child_name() == name and item.get_active()
        assert not window.on_key(None, Gdk.KEY_Return, 0, Gdk.ModifierType.CONTROL_MASK)
        window.nav["task"].emit("clicked")
        window.set_default_size(650, 610)
        settle()
        assert window.compact and window.sidebar.get_width() < 100
        view = window.stack.get_visible_child()
        assert view.get_hadjustment().get_upper() <= view.get_hadjustment().get_page_size()
        window.resolution.popup()
        settle()
        window.width.set_value(960)
        window.resolution.popdown()
        assert window.resolution.get_label() == "960 px" and ui["load_settings"]()["width"] == 960
        window.demo.emit("clicked")
        window.launch.assert_not_called()
        assert not window.target.get_sensitive() and "不调用模型" in window.hint.get_text()
        assert window.on_key(None, Gdk.KEY_Return, 0, Gdk.ModifierType.CONTROL_MASK)
        window.launch.assert_called_once()
        request = window.launch.call_args.args[0]
        assert request["demo"] and request["private"] is None and request["mode"] == "dry-run"
        window.launch.reset_mock()
        window.select_mode("background")
        window.start.emit("clicked")
        window.launch.assert_not_called()
        assert window.clear_log.get_sensitive()
        window.clear_log.emit("clicked")
        assert not window.buffer.get_char_count()
        sample = {"task": "示例任务", "target": "示例应用", "mode": "guide", "reply": ["<b>原文</b>", "第二条"]}
        window.history = [sample] + [{"task": f"旧任务 {i}"} for i in range(1, ui["HISTORY_LIMIT"])]
        window.render_history()
        assert window.history_box.get_first_child() is None
        window.nav["history"].emit("clicked")
        line = window.history_box.get_row_at_index(0).get_child()
        expander = line.get_first_child()
        assert expander.get_child() is None
        expander.set_expanded(True)
        result = expander.get_child().get_last_child()
        assert result.get_text() == "<b>原文</b>\n\n第二条" and result.get_selectable()
        expander.set_expanded(False)
        assert expander.get_child() is None
        assert window.stack.get_visible_child_name() == "history" and window.task_entry.get_text() == request["text"]
        expander.get_next_sibling().emit("clicked")
        assert window.nav["task"].get_active() and window.task_entry.get_text() == "示例任务"
        assert window.target.get_text() == "示例应用" and window.current_settings()["mode"] == "guide"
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
        assert window.state.get_text() == "思考中" and not window.saw_reply
        window.receive(job, "log", "say: <b>yes</b>\nc_123 ok=false")
        assert "<b>yes</b>" in visible_log() and window.saw_reply
        assert job.failed_count == 0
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
        window.receive(job, "end", "已结束")
        assert "1 项成功，1 项失败" in visible_log()
        assert window.state.get_text() == window.history[0]["status"] == "有操作失败"
        saved = ui["load_history"]()
        assert saved == window.history and len(saved) == ui["HISTORY_LIMIT"]
        assert saved[1] == sample and saved[-1]["task"] == f"旧任务 {ui['HISTORY_LIMIT'] - 2}"
        settle()
        adj = window.logview.get_vadjustment()
        for index in range(50):
            window.log(f"记录 {index}")
        settle()
        assert adj.get_upper() - adj.get_page_size() > 100
        assert adj.get_upper() - adj.get_page_size() - adj.get_value() < 2
        adj.set_value(55)
        window.log("追加一行")
        settle()
        assert abs(adj.get_value() - 55) < 2
        window.clear_log.emit("clicked")
        assert not window.details.get_visible() and not visible_log()
        assert not window.stop_hint.get_text() and window.start.get_sensitive()
        assert window.job is None and window.dialog is None
        assert window.history_box.get_row_at_index(0).get_child() == line
        window.nav["history"].emit("clicked")
        latest = window.history_box.get_row_at_index(0).get_child().get_first_child()
        latest.set_expanded(True)
        assert "<b>yes</b>" in latest.get_child().get_last_child().get_text()
    finally:
        window.destroy()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as temp:
        os.environ.update(XDG_CONFIG_HOME=temp + "/config", XDG_DATA_HOME=temp + "/data")
        check()
    print("GTK 工作台、导航、离线示例、历史、设置与授权检查通过。")
