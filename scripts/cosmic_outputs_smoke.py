#!/usr/bin/env python3
"""COSMIC workspace with two differently scaled outputs, and its private portal.

Runs on the host against a built binary: scripts/cosmic_outputs_smoke.py [BIN].
It needs what `doctor` lists under cosmic_output_blockers: a cosmic-comp build
with offscreen winit outputs, which this repository does not contain or
distribute and the user supplies (docs/native-cosmic.md). It also needs
python3-gi with GTK 4. The portal part runs when `doctor` reports
ready_for_cosmic_portal and is skipped otherwise. Everything stays inside the
workspace: its own buses, runtime directory and PipeWire.
"""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parent.parent
BIN = sys.argv[1] if len(sys.argv) > 1 else str(ROOT / "target/debug/agent-workspace-linux")
ID = f"cosmic-outputs-smoke-{os.getpid()}"
FIXTURE = Path(__file__).with_name("cosmic_outputs_fixture.py")
# 1920x1080 at scale 2 beside 1280x1920 at scale 1.5, the layout of
# computer-use-linux issue 545 at half the first output's size.
EXPECTED = [
    {"name": "WINIT-0", "x": 0, "y": 0, "width": 1920, "height": 1080, "scale": 2.0, "logical_x": 0, "logical_y": 0},
    {"name": "WINIT-1", "x": 1920, "y": 0, "width": 1280, "height": 1920, "scale": 1.5, "logical_x": 960, "logical_y": 0},
]


def command(*args, expected=True):
    result = subprocess.run([BIN, *map(str, args)], capture_output=True, text=True, timeout=60)
    if not expected:
        refused = result.returncode != 0 or json.loads(result.stdout).get("ok") is False
        assert refused, (args, result.stdout)
        return None
    assert result.returncode == 0, (args, result.stderr)
    value = json.loads(result.stdout)
    assert value.get("ok", True), (args, value)
    return value


def workspace(*args, expected=True):
    return command("workspace", args[0], "--id", ID, *args[1:], expected=expected)


def wait_for(probe, label, timeout=10):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = probe()
        if value:
            return value
        time.sleep(0.1)
    raise AssertionError(f"timed out: {label}")


def portal(environment):
    """ScreenCast of both outputs through the workspace's own portal."""
    import gi
    from gi.repository import Gio, GLib

    flags = Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION
    bus = Gio.DBusConnection.new_for_address_sync(environment["DBUS_SESSION_BUS_ADDRESS"], flags, None, None)
    name, path = "org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop"
    cast = "org.freedesktop.portal.ScreenCast"
    sender = bus.get_unique_name()[1:].replace(".", "_")
    loop = GLib.MainLoop()
    count = [0]

    def request(method, arguments):
        count[0] += 1
        token = f"smoke{count[0]}"
        handle = f"{path}/request/{sender}/{token}"
        out = {}

        def response(_bus, _sender, _path, _interface, _signal, parameters):
            out["code"], out["results"] = parameters.unpack()
            loop.quit()

        subscription = bus.signal_subscribe(name, "org.freedesktop.portal.Request", "Response", handle, None, 0, response)
        bus.call_sync(name, path, cast, method, arguments(token), GLib.VariantType("(o)"), 0, -1, None)
        timer = GLib.timeout_add_seconds(20, loop.quit)
        loop.run()
        bus.signal_unsubscribe(subscription)
        assert out.get("code") == 0, (method, out)
        GLib.source_remove(timer)
        return out["results"]

    # A grant in the workspace's own permission store answers the share
    # dialog, as clicking it in the workspace would. The restore data names
    # the outputs to share.
    grant = "00000000-0000-4000-8000-000000000545"
    data = GLib.Variant("(suv)", ("COSMIC", 1, GLib.Variant("(asas)", (["WINIT-0", "WINIT-1"], []))))
    bus.call_sync(
        "org.freedesktop.impl.portal.PermissionStore", "/org/freedesktop/impl/portal/PermissionStore",
        "org.freedesktop.impl.portal.PermissionStore", "Set",
        GLib.Variant("(sbsa{sas}v)", ("screencast", True, grant, {"": ["yes"]}, data)), None, 0, -1, None,
    )
    session = request("CreateSession", lambda token: GLib.Variant("(a{sv})", ({
        "handle_token": GLib.Variant("s", token), "session_handle_token": GLib.Variant("s", "smoke"),
    },)))["session_handle"]
    request("SelectSources", lambda token: GLib.Variant("(oa{sv})", (session, {
        "handle_token": GLib.Variant("s", token), "types": GLib.Variant("u", 1), "multiple": GLib.Variant("b", True),
        "persist_mode": GLib.Variant("u", 2), "restore_token": GLib.Variant("s", grant),
    })))
    streams = request("Start", lambda token: GLib.Variant("(osa{sv})", (session, "", {
        "handle_token": GLib.Variant("s", token),
    })))["streams"]
    # Each stream has its output's logical position and its own pixel size.
    seen = sorted((s[1]["mapping_id"], tuple(s[1]["position"]), tuple(s[1]["size"])) for s in streams)
    assert seen == [("WINIT-0", (0, 0), (1920, 1080)), ("WINIT-1", (960, 0), (1280, 1920))], seen
    _, descriptors = bus.call_with_unix_fd_list_sync(
        name, path, cast, "OpenPipeWireRemote", GLib.Variant("(oa{sv})", (session, {})),
        GLib.VariantType("(h)"), 0, -1, None, None,
    )
    assert descriptors.get_length() == 1
    bus.call_sync(name, session, "org.freedesktop.portal.Session", "Close", None, None, 0, -1, None)
    return seen


def main():
    doctor = command("doctor")
    assert doctor["ready_for_cosmic_outputs"], doctor["cosmic_output_blockers"]
    with_portal = doctor["ready_for_cosmic_portal"]
    # Other backends have one output and no portal of their own.
    command("workspace", "start", "--ack-hidden-workspace", "--id", ID, "--output", "800x600", expected=False)
    command("workspace", "start", "--ack-hidden-workspace", "--id", ID, "--session", "kwin", "--portal", expected=False)
    start = ["start", "--ack-hidden-workspace", "--clean-after", 0, "--session", "cosmic", "--width", 1920, "--height", 1080,
             "--scale", 2, "--output", "1280x1920@1.5"]
    receipt = Path(tempfile.mkdtemp(prefix="cosmic-outputs-smoke-")) / "clicks.jsonl"
    try:
        status = workspace(*start, *(["--portal"] if with_portal else []))["status"]
        assert status["outputs"] == EXPECTED, status["outputs"]
        assert (status["width"], status["height"]) == (3200, 1920), status
        assert status.get("portal", False) == with_portal
        shot = workspace("screenshot")["screenshot"]
        assert (shot["width"], shot["height"]) == (3200, 1920), shot

        window = workspace("launch", "--wait-window", "--window-timeout-ms", 10000, "--",
                           "python3", FIXTURE, receipt)["windows"][0]
        assert window["geometry"]["screen"] == 0, window
        # Across to the second output: 300,150 pixels into it.
        moved = workspace("move-window", window["id"], 1920 + 300, 150)["windows"][0]["geometry"]
        assert moved["screen"] == 1 and abs(moved["x"] - 2220) <= 1 and abs(moved["y"] - 150) <= 1, moved
        # The same logical window is 1.5 pixels per unit there, not 2.
        assert abs(moved["width"] - window["geometry"]["width"] * 0.75) <= 2, (window, moved)

        workspace("click", 2220 + 180, 400)
        click = json.loads(wait_for(lambda: receipt.exists() and receipt.read_text(), "click on the second output")
                           .splitlines()[0])
        assert click["monitor"]["connector"] == "WINIT-1", click
        # 180 pixels into the window at scale 1.5 is 120 logical units.
        assert abs(click["x"] - 120) <= 1, click
        pointer = workspace("pointer")["pointer"]
        assert pointer["screen"] == 1 and abs(pointer["x"] - 2400) <= 2 and abs(pointer["y"] - 400) <= 2, pointer
        workspace("move-pointer", 100, 100)
        pointer = workspace("pointer")["pointer"]
        assert (pointer["x"], pointer["y"], pointer["screen"]) == (100, 100, 0), pointer
        # Below the shorter first output there is no screen.
        workspace("click", 500, 1500, expected=False)

        streams = None
        if with_portal:
            environment = {v["name"]: v["value"] for v in workspace("env")["environment"]["variables"]}
            streams = portal(environment)
            runtime = Path(status["runtime_dir"])
            for log in ("portal-pipewire.log", "portal-backend.log", "portal-frontend.log"):
                assert (runtime / log).exists(), log
        print(json.dumps({"ok": True, "outputs": status["outputs"], "portal": streams}))
    finally:
        subprocess.run([BIN, "workspace", "stop", "--id", ID], capture_output=True, timeout=60)


if __name__ == "__main__":
    main()
