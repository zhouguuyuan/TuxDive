#!/usr/bin/python3 -I
"""Synthetic CDP and AT-SPI peers owned by one real GTK window on a private Xvfb."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def run(root):
    import dbus
    import dbus.service
    from dbus.mainloop.glib import DBusGMainLoop
    import gi

    gi.require_version("Gtk", "3.0")
    gi.require_version("Soup", "3.0")
    gi.require_version("GdkPixbuf", "2.0")
    from gi.repository import GdkPixbuf, GLib, Gtk, Soup

    DBusGMainLoop(set_as_default=True)
    address = dbus.SessionBus().get_object("org.a11y.Bus", "/org/a11y/bus").GetAddress(dbus_interface="org.a11y.Bus")
    bus = dbus.bus.BusConnection(str(address))
    app = bus.get_unique_name()
    base = "/org/a11y/atspi/accessible/"
    accessible = "org.a11y.atspi.Accessible"
    url = "https://fixture.invalid/selected"

    class Node(dbus.service.Object):
        def __init__(self, name, role):
            super().__init__(bus, base + name)
            self.role = role

        @dbus.service.method(accessible, out_signature="a(so)")
        def GetChildren(self):
            return [(app, base + "frame")] if self.role == 75 else []

        @dbus.service.method(accessible, out_signature="u")
        def GetRole(self):
            return self.role

        @dbus.service.method(accessible, out_signature="s")
        def GetRoleName(self):
            return {23: "frame", 95: "document web", 75: "application"}[self.role]

        @dbus.service.method(accessible, out_signature="au")
        def GetState(self):
            return [(1 << 1) | (1 << 25) | (1 << 30), 0]

        @dbus.service.method(accessible, out_signature="a(ua(so))")
        def GetRelationSet(self):
            return [(13, [(app, base + "doc")])]

        @dbus.service.method("org.a11y.atspi.Component", in_signature="u", out_signature="(iiii)")
        def GetExtents(self, coord):
            return (100, 100, 640, 480) if self.role == 23 else (100, 180, 640, 400)

        @dbus.service.method("org.a11y.atspi.Document", in_signature="s", out_signature="s")
        def GetAttributeValue(self, key):
            # Chromium's AXPlatformNodeAuraLinux exposes URI, not DocURL.
            return url if key == "URI" else ""

    nodes = [Node("root", 75), Node("frame", 23), Node("doc", 95)]
    registry = bus.get_object("org.a11y.atspi.Registry", base + "root", introspect=False)
    registry.Embed((app, dbus.ObjectPath(base + "root")), dbus_interface="org.a11y.atspi.Socket", signature="(so)")
    win = Gtk.Window(title="Synthetic Canvas")
    win.set_default_size(640, 480)
    win.move(100, 100)
    layout = Gtk.Fixed()
    paint = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, False, 8, 200, 80)
    paint.fill(0xFF0000FF)
    layout.put(Gtk.Image.new_from_pixbuf(paint), 40, 100)  # 80 px of chrome + 20 px of page
    win.add(layout)
    win.show_all()
    win.get_window().focus(0)
    GLib.timeout_add(40, lambda: win.queue_draw() or True)
    count = 0

    def message(ws, kind, data):
        nonlocal count
        req = json.loads(data.get_data())
        if req["method"] == "Accessibility.getRootAXNode":
            count += 1
        methods = {
            "Accessibility.enable": {},
            "Accessibility.getRootAXNode": {
                "node": {
                    "frameId": "ABC",
                    "backendDOMNodeId": 1,
                    "role": {"value": "RootWebArea"},
                    "ignored": False,
                    "properties": [
                        {"name": "url", "value": {"value": url if count != 6 else url + "?other"}},
                        {"name": "focused", "value": {"value": count != 3}},
                    ],
                }
            },
            "Browser.getWindowForTarget": {
                "windowId": 9,
                "bounds": {"windowState": "normal", "left": 100, "top": 100, "width": 640, "height": 480},
            },
            "DOMSnapshot.captureSnapshot": {
                "strings": ["ABC", "CANVAS"],
                "documents": [
                    {
                        "frameId": 0,
                        "nodes": {"backendNodeId": [1, 7], "nodeName": [0, 1]},
                        "layout": {"nodeIndex": [1], "bounds": [[40, 20, 200, 80]]},
                    }
                ],
            },
            "Page.getLayoutMetrics": {
                "cssVisualViewport": {
                    "pageX": 0,
                    "pageY": int(count == 5),
                    "clientWidth": 640,
                    "clientHeight": 400,
                    "scale": 1,
                    "zoom": 1,
                }
            },
            "DOM.getBoxModel": {"model": {"content": [40, 20, 240, 20, 240, 100, 40, 100]}},
        }
        ws.send_text(json.dumps({"id": req["id"], "result": methods[req["method"]]}))

    sockets = []

    def connected(server, msg, path, ws):
        sockets.append(ws)
        ws.connect("message", message)

    server = Soup.Server()
    server.add_websocket_handler("/devtools/page/ABC", None, None, connected)
    server.listen_local(0, Soup.ServerListenOptions.IPV4_ONLY)
    port = server.get_uris()[0].get_port()
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "endpoint"
        path.touch(mode=0o600)
        path.write_text(f"ws://127.0.0.1:{port}/devtools/page/ABC\n")
        env = dict(
            os.environ,
            FREEFALL_LINUX_E2E="1",
            TUXDIVE_CANVAS_ENDPOINT_FILE=str(path),
            CANVAS_FIXTURE_PID=str(os.getpid()),
        )
        with subprocess.Popen(
            [
                "cargo",
                "test",
                "--locked",
                "-j1",
                "--manifest-path",
                str(root / "clients/Cargo.toml"),
                "-p",
                "freefall-linux",
                "--test",
                "xvfb_e2e",
                "--",
                "--ignored",
                "--exact",
                "canvas_window_binding",
                "--nocapture",
            ],
            env=env,
        ) as proc:
            GLib.timeout_add(100, lambda: True if proc.poll() is None else Gtk.main_quit())
            Gtk.main()
        assert nodes and proc.returncode == 0 and len(sockets) == 1 and count == 8, (
            proc.returncode,
            len(sockets),
            count,
        )


if __name__ == "__main__":
    if len(sys.argv) == 1:
        sys.exit(
            subprocess.call(
                [
                    "dbus-run-session",
                    "--",
                    "xvfb-run",
                    "-a",
                    "-s",
                    "-screen 0 1280x800x24 -nolisten tcp",
                    sys.executable,
                    "-I",
                    __file__,
                    "--isolated",
                ],
                env={
                    **os.environ,
                    "GDK_BACKEND": "x11",
                    "GIO_USE_VFS": "local",
                    "GSETTINGS_BACKEND": "memory",
                    "NO_AT_BRIDGE": "1",
                    "XDG_SESSION_TYPE": "x11",
                    "WAYLAND_DISPLAY": "",
                },
            )
        )
    run(Path(__file__).resolve().parents[3])
