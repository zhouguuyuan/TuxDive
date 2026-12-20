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
    secret = Gtk.Entry()
    secret.set_visibility(False)
    secret.set_text("bench-secret")
    grid.attach(secret, 1, a.rows, 1, 1)
    scroll.add(grid)
    win.add(scroll)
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
        if os.path.exists(trigger):
            # 改名通知可能早于布局。只给基准提供同一版本的绘制边界，不延迟生产端的事件。
            def painted(clock):
                clock.disconnect(handler)
                with open(trigger + ".painted", "x"):
                    pass

            handler = win.get_frame_clock().connect("after-paint", painted)
            grid.get_child_at(2, 0).set_label("Updated" + suffix)
            revision += 1
        return True

    GLib.timeout_add(300, ready)
    GLib.timeout_add(20, change)
    Gtk.main()


if __name__ == "__main__":
    main()
