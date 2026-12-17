"""Display enumeration and cursor position: Quartz on macOS, Win32 on Windows,
X11 on Linux. Wayland grants a single stream, not global display access."""

from __future__ import annotations

import os
import sys
from collections.abc import Mapping

from ..types import DisplayGeometry

WAYLAND_CAPTURE_HINT = (
    "Wayland does not expose global displays or cursor position. Use --capture-backend auto "
    "with --display 0 to choose a monitor in the portal, or use the freefall-linux client."
)


def _quartz():
    import Quartz  # noqa: N813

    return Quartz


def linux_display_server(env: Mapping[str, str] | None = None) -> str:
    """The session type on Linux: wayland, x11 or none.

    Wayland wins when both WAYLAND_DISPLAY and DISPLAY are set (XWayland):
    mss would read the X11 root window, which is black on a Wayland desktop."""
    env = os.environ if env is None else env
    kind = env.get("XDG_SESSION_TYPE", "").strip().lower()
    if kind == "wayland" or env.get("WAYLAND_DISPLAY"):
        return "wayland"
    if kind == "x11" or env.get("DISPLAY"):
        return "x11"
    return "none"


def _linux_monitors_to_displays(monitors: list[dict]) -> list[DisplayGeometry]:
    """Turn mss monitors (the aggregate at index 0 is not passed) into
    physical-pixel displays, main display first."""
    rows: list[tuple[int, int, int, int, bool]] = []
    for m in monitors:
        try:
            left, top = int(m["left"]), int(m["top"])
            width, height = int(m["width"]), int(m["height"])
        except (KeyError, TypeError, ValueError):
            continue
        if width <= 0 or height <= 0:
            continue
        rows.append((left, top, width, height, bool(m.get("is_primary", False))))
    if not rows:
        raise RuntimeError("no active X11 display found")
    if not any(row[4] for row in rows):
        rows[0] = (*rows[0][:4], True)
    # Only one display is reported as main; keep the first if a backend repeats it.
    seen_main = False
    unique: list[tuple[int, int, int, int, bool]] = []
    for left, top, width, height, is_main in rows:
        if is_main and seen_main:
            is_main = False
        seen_main = seen_main or is_main
        unique.append((left, top, width, height, is_main))
    unique.sort(key=lambda row: (not row[4], row[0], row[1]))
    return [
        DisplayGeometry(
            display_id=i,
            x=float(left),
            y=float(top),
            width_pt=float(width),
            height_pt=float(height),
            scale=1.0,
            is_main=is_main,
        )
        for i, (left, top, width, height, is_main) in enumerate(unique, 1)
    ]


def _list_displays_linux() -> list[DisplayGeometry]:
    if linux_display_server() == "wayland":
        raise RuntimeError(WAYLAND_CAPTURE_HINT)
    try:
        import mss
    except Exception as exc:
        raise RuntimeError(f"mss is unavailable for X11 display enumeration: {exc}") from exc
    with mss.MSS() as sct:
        monitors = list(sct.monitors[1:])
    return _linux_monitors_to_displays(monitors)


def _cursor_position_x11() -> tuple[float, float]:
    if linux_display_server() == "wayland":
        raise RuntimeError(WAYLAND_CAPTURE_HINT)
    display = os.environ.get("DISPLAY")
    if not display:
        raise RuntimeError("no X11 DISPLAY set")
    try:
        import ctypes
        import ctypes.util

        lib = ctypes.CDLL(ctypes.util.find_library("X11") or "libX11.so.6")
    except Exception as exc:
        raise RuntimeError(f"cannot load libX11 to read the cursor: {exc}") from exc
    lib.XOpenDisplay.argtypes = [ctypes.c_char_p]
    lib.XOpenDisplay.restype = ctypes.c_void_p
    lib.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
    lib.XDefaultRootWindow.restype = ctypes.c_ulong
    lib.XQueryPointer.argtypes = [
        ctypes.c_void_p,
        ctypes.c_ulong,
        ctypes.POINTER(ctypes.c_ulong),
        ctypes.POINTER(ctypes.c_ulong),
        ctypes.POINTER(ctypes.c_int),
        ctypes.POINTER(ctypes.c_int),
        ctypes.POINTER(ctypes.c_int),
        ctypes.POINTER(ctypes.c_int),
        ctypes.POINTER(ctypes.c_uint),
    ]
    lib.XQueryPointer.restype = ctypes.c_int
    lib.XCloseDisplay.argtypes = [ctypes.c_void_p]
    lib.XCloseDisplay.restype = ctypes.c_int
    dpy = lib.XOpenDisplay(display.encode())
    if not dpy:
        raise RuntimeError(f"cannot open X11 display {display!r}")
    try:
        root = lib.XDefaultRootWindow(dpy)
        root_return, child_return = ctypes.c_ulong(), ctypes.c_ulong()
        root_x, root_y = ctypes.c_int(), ctypes.c_int()
        win_x, win_y = ctypes.c_int(), ctypes.c_int()
        mask = ctypes.c_uint()
        ok = lib.XQueryPointer(
            dpy,
            root,
            ctypes.byref(root_return),
            ctypes.byref(child_return),
            ctypes.byref(root_x),
            ctypes.byref(root_y),
            ctypes.byref(win_x),
            ctypes.byref(win_y),
            ctypes.byref(mask),
        )
        if not ok:
            raise RuntimeError("XQueryPointer failed to read the cursor")
        return float(root_x.value), float(root_y.value)
    finally:
        lib.XCloseDisplay(dpy)


def _list_displays_quartz() -> list[DisplayGeometry]:
    Q = _quartz()
    err, ids, count = Q.CGGetActiveDisplayList(16, None, None)
    if err:
        return []
    main = Q.CGMainDisplayID()
    out = []
    for did in list(ids)[:count]:
        b = Q.CGDisplayBounds(did)
        mode = Q.CGDisplayCopyDisplayMode(did)
        scale = 1.0
        if mode is not None and Q.CGDisplayModeGetWidth(mode):
            scale = Q.CGDisplayModeGetPixelWidth(mode) / Q.CGDisplayModeGetWidth(mode)
        out.append(
            DisplayGeometry(
                display_id=int(did),
                x=float(b.origin.x),
                y=float(b.origin.y),
                width_pt=float(b.size.width),
                height_pt=float(b.size.height),
                scale=float(scale),
                is_main=int(did) == int(main),
            )
        )
    out.sort(key=lambda d: (not d.is_main, d.x, d.y))
    return out


def _cursor_position_quartz() -> tuple[float, float]:
    Q = _quartz()
    p = Q.CGEventGetLocation(Q.CGEventCreate(None))
    return float(p.x), float(p.y)


def list_displays() -> list[DisplayGeometry]:
    if sys.platform == "win32":
        from .displays_win import list_displays as _win_list

        return _win_list()
    if sys.platform.startswith("linux"):
        return _list_displays_linux()
    return _list_displays_quartz()


def cursor_position() -> tuple[float, float]:
    if sys.platform == "win32":
        from .displays_win import cursor_position as _win_cursor

        return _win_cursor()
    if sys.platform.startswith("linux"):
        return _cursor_position_x11()
    return _cursor_position_quartz()


def display_at(x: float, y: float, displays: list[DisplayGeometry] | None = None) -> DisplayGeometry | None:
    for d in displays or list_displays():
        if d.x <= x < d.x + d.width_pt and d.y <= y < d.y + d.height_pt:
            return d
    return None


def pick_display(index: int = 0) -> DisplayGeometry:
    """index 0 = display under the cursor; 1..N = sorted list (main first)."""
    displays = list_displays()
    if not displays:
        raise RuntimeError("no active display: the screen is asleep or locked, wake it and retry")
    if index > 0:
        return displays[min(index, len(displays)) - 1]
    x, y = cursor_position()
    return display_at(x, y, displays) or displays[0]
