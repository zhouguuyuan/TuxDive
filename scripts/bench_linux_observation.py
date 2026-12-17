#!/usr/bin/python3 -I
"""Measure Linux semantic UI observation through AT-SPI2.

Observation-only: it never sends input, captures pixels, or contacts a model.
Pass the PID of the application whose accessibility tree is being measured;
output contains only node counts and timings, never labels or values.
"""

from __future__ import annotations

import argparse
import json
import statistics
import time

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi  # noqa: E402  # type: ignore[reportAttributeAccessIssue]


def find_process(pid: int):
    desktop = Atspi.get_desktop(0)
    for index in range(desktop.get_child_count()):
        app = desktop.get_child_at_index(index)
        if app is not None and app.get_process_id() == pid:
            return app
    return None


def walk(node, budget: int = 3000) -> tuple[int, int]:
    """Return (nodes, actionable nodes), without retaining UI text."""
    count = 0
    actionable = 0
    stack = [node]
    while stack and count < budget:
        current = stack.pop()
        count += 1
        role = str(current.get_role_name() or "").lower()
        if role in {"button", "entry", "text", "link", "menu item", "check box", "combo box"}:
            actionable += 1
        try:
            children = current.get_child_count()
        except Exception:
            continue
        for index in range(children - 1, -1, -1):
            try:
                child = current.get_child_at_index(index)
                if child is not None:
                    stack.append(child)
            except Exception:
                continue
    return count, actionable


def measure(target, repeats: int) -> dict:
    samples = []
    nodes = []
    actionable = []
    for _ in range(repeats):
        start = time.perf_counter_ns()
        n, a = walk(target)
        samples.append((time.perf_counter_ns() - start) / 1_000_000)
        nodes.append(n)
        actionable.append(a)
    ordered = sorted(samples)
    p95_index = min(len(ordered) - 1, max(0, round(len(ordered) * 0.95) - 1))
    return {
        "method": "atspi2-tree-snapshot",
        "pid": target.get_process_id(),
        "repeats": repeats,
        "nodes": int(statistics.median(nodes)),
        "actionable_nodes": int(statistics.median(actionable)),
        "median_ms": round(statistics.median(samples), 3),
        "p95_ms": round(ordered[p95_index], 3),
        "min_ms": round(min(samples), 3),
        "max_ms": round(max(samples), 3),
        "pixels_sent": False,
        "input_sent": False,
        "model_called": False,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pid", type=int, required=True, help="target application's PID")
    parser.add_argument("-n", "--repeats", type=int, default=30)
    args = parser.parse_args()
    if args.repeats < 1 or args.repeats > 1000:
        parser.error("--repeats must be between 1 and 1000")
    target = find_process(args.pid)
    if target is None:
        print(json.dumps({"error": f"AT-SPI process {args.pid} was not found"}))
        return 2
    try:
        print(json.dumps(measure(target, args.repeats), ensure_ascii=False))
    except Exception as exc:
        print(json.dumps({"error": f"AT-SPI snapshot failed: {type(exc).__name__}: {exc}"}))
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
