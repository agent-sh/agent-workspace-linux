#!/usr/bin/env python3
"""workspace_batch ui_changes against a real GTK 3 app in an X11 workspace."""
import os
import sys
import tempfile
from pathlib import Path

if sys.argv[1:] == ["--fixture"]:
    import gi

    gi.require_version("Gtk", "3.0")
    from gi.repository import Gtk

    window = Gtk.Window(title="Changes fixture")
    window.connect("destroy", Gtk.main_quit)
    box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
    window.add(box)
    status = Gtk.Label(label="Idle")
    entry = Gtk.Entry()
    connect, ask = Gtk.Button(label="Connected", sensitive=False), Gtk.Button(label="Ask")
    entry.connect("changed", lambda _: connect.set_sensitive(True))
    connect.connect("clicked", lambda _: status.set_label("Connected"))
    dialog = Gtk.Window(title="Really?")
    dialog.add(Gtk.Button(label="Yes"))
    ask.connect("clicked", lambda _: dialog.show_all())
    for widget in (entry, connect, ask, status):
        box.add(widget)
    window.show_all()
    Gtk.main()
    sys.exit()

from kwin_mcp import Mcp

BINARY = os.environ.get("AGENT_WORKSPACE_BIN") or str(
    Path(__file__).resolve().parent.parent / "target/debug/agent-workspace-linux")
WORKSPACE = "ui-changes"
FIXTURE = {"title_contains": "Changes fixture"}

with tempfile.TemporaryDirectory(prefix="awl.") as directory:
    mcp = Mcp(BINARY, f"{directory}/mcp.log", {**os.environ, "XDG_RUNTIME_DIR": directory}, headless=True)

    def batch(*steps, **options):
        report = mcp.tool("workspace_batch", {"id": WORKSPACE, "steps": steps, "screenshot": False, **options})
        assert report["ok"], report
        return report

    def changes(*steps):
        return batch(*steps, ui_changes=True)["ui_changes"]

    try:
        mcp.tool("workspace_start", {"id": WORKSPACE, "acknowledge_hidden_workspace": True})
        opened, = changes(
            {"action": "launch", "command": sys.executable, "args": [__file__, "--fixture"], "wait_window": True},
            {"action": "ui_wait", "name": "Ask", "window": FIXTURE})
        assert opened["window"] == "Changes fixture" and opened["opened"], opened
        assert {"role": "label", "name": "Idle"}.items() <= opened["appeared"][-1].items(), opened

        assert changes({"action": "wait", "ms": 1}) == []
        assert "ui_changes" not in batch({"action": "wait", "ms": 1})

        typed, = changes({"action": "ui_set_value", "role": "text", "value": "hello", "window": FIXTURE})
        assert typed["changed"] == [
            {"role": "text", "name": "", "text": ["", "hello"]},
            {"role": "push button", "name": "Connected", "enabled": [False, True]},
        ], typed

        # The label now reads the same as the button above it.
        pressed, = changes({"action": "ui_invoke", "name": "Connected", "window": FIXTURE})
        assert pressed["changed"] == [{"role": "label", "name": ["Idle", "Connected"]}], pressed

        asked, = changes({"action": "ui_invoke", "name": "Ask", "window": FIXTURE})
        assert asked["window"] == "Really?" and asked["opened"], asked
        assert [element["name"] for element in asked["appeared"]] == ["Really?", "Yes"], asked
        closed, = changes({"action": "close_window", "window": {"title_contains": "Really?"}},
                          {"action": "wait_window_gone", "title_contains": "Really?"})
        assert closed == {"window": "Really?", "closed": True}, closed
    finally:
        mcp.tool("workspace_stop", {"id": WORKSPACE})
        mcp.close()
print("ui changes smoke passed")
