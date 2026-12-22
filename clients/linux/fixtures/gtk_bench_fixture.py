"""AT-SPI 只读基准使用的合成 GTK 3 表单。窗口显示后写入就绪文件。"""

import argparse
import os
import time

import gi
from gi.repository import Gio, GLib  # type: ignore[reportAttributeAccessIssue]


def main():
    p = argparse.ArgumentParser()
    p.add_argument("ready")
    p.add_argument("--rows", type=int, default=13)
    p.add_argument("--slow-peer", action="store_true")
    a = p.parse_args()
    # GTK 初始化前指定私有总线，避免 X11 从根窗口取到桌面的无障碍总线。
    bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    address = bus.call_sync(
        "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus", "GetAddress", None, None, Gio.DBusCallFlags.NONE, 3000, None
    )
    os.environ["AT_SPI_BUS_ADDRESS"] = address.unpack()[0]
    GLib.set_prgname("tuxdive-bench-fixture")
    gi.require_version("Gtk", "3.0")
    from gi.repository import Gtk  # type: ignore[reportAttributeAccessIssue]

    win = Gtk.Window(title="TuxDive bench fixture")
    # 基准只观察，避免弹窗抢走正在使用的应用的键盘焦点。
    win.set_accept_focus(False)
    win.set_focus_on_map(False)
    win.set_default_size(520, 640)
    scroll = Gtk.ScrolledWindow()
    grid = Gtk.Grid(column_spacing=6, row_spacing=4)
    for i in range(a.rows):
        grid.attach(Gtk.Label(label=f"Field {i}"), 0, i, 1, 1)
        entry = Gtk.Entry()
        entry.set_text(f"value {i}")
        grid.attach(entry, 1, i, 1, 1)
        grid.attach(Gtk.Button(label=f"Action {i}"), 2, i, 1, 1)
    update = os.environ.get("TUXDIVE_BENCH_UPDATE", "label")
    extra = Gtk.Box()
    toggle = Gtk.Button(label="Extra")
    if update in ("children", "reflow"):
        extra.set_size_request(120, 48)
        if update == "reflow":
            grid.attach(extra, 2, a.rows, 1, 1)
    secret = Gtk.Entry()
    secret.set_visibility(False)
    secret.set_text("bench-secret")
    grid.attach(secret, 1, a.rows, 1, 1)
    scroll.add(grid)
    if update == "children":
        # 固定高度的工具栏，与触发表单重排的 reflow 场景分开测量。
        layout = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
        layout.pack_start(extra, False, False, 0)
        layout.pack_start(scroll, True, True, 0)
    else:
        layout = scroll
    # 保持表单内容不变，单独测量深层容器的串行等待。
    if os.environ.get("TUXDIVE_BENCH_NESTED") == "1":
        for _ in range(14):
            parent = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
            parent.pack_start(layout, True, True, 0)
            layout = parent
    win.add(layout)
    win.connect("destroy", Gtk.main_quit)
    win.show_all()

    def ready():
        tmp = a.ready + ".tmp"
        with open(tmp, "w") as f:
            f.write(str(os.getpid()))
        os.replace(tmp, a.ready)
        if a.slow_peer:
            # 只让第二个合成窗口暂停处理请求，模拟无响应的无关应用。
            time.sleep(5)
        return False

    revision = 0

    def change():
        nonlocal revision
        suffix = str(revision) if revision else ""
        trigger = a.ready + ".change" + suffix
        editing = revision > 0
        if os.path.exists(trigger):
            # 改名通知可能早于布局。只给基准提供同一版本的绘制边界，不延迟生产端的事件。
            def painted(clock):
                clock.disconnect(handler)
                with open(trigger + ".painted", "x"):
                    pass

            handler = win.get_frame_clock().connect("after-paint", painted)
            if update == "text" and editing:
                grid.get_child_at(1, 0).set_text("Updated" + suffix)
            elif update == "state" and editing:
                button = grid.get_child_at(2, 0)
                button.set_sensitive(not button.get_sensitive())
            elif update in ("children", "reflow") and editing:
                if toggle.get_parent() is None:
                    extra.add(toggle)
                    toggle.show()
                else:
                    extra.remove(toggle)
            else:
                button = grid.get_child_at(2, 0)
                button.set_label("Updated" + suffix)
                if update == "label" and os.environ.get("TUXDIVE_BENCH_RESIZE") == "1":
                    # 同一列的按钮随首行一起变宽或收窄，触发一组真实的布局通知。
                    button.set_size_request(172 if revision % 2 else 128, -1)
            # 状态或正文改变不一定自动安排新帧，显式请求用于配对比较的绘制边界。
            win.queue_draw()
            revision += 1
        return True

    GLib.timeout_add(300, ready)
    GLib.timeout_add(20, change)
    Gtk.main()


if __name__ == "__main__":
    main()
