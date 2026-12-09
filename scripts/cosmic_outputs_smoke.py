#!/usr/bin/env python3
"""COSMIC workspace with two differently scaled outputs, and its private portal.

Runs on the host against a built binary: scripts/cosmic_outputs_smoke.py [BIN].
It needs what `doctor` lists under cosmic_output_blockers: a cosmic-comp build
with offscreen winit outputs. This repository does not contain, distribute or
point to one; which build to use is the user's choice (docs/native-cosmic.md).
It also needs python3-gi with GTK 4 and GdkPixbuf. The portal part runs when
`doctor` reports ready_for_cosmic_portal and is skipped otherwise. Everything
stays inside the workspace: its own buses, runtime directory and PipeWire.
Nothing is left behind: the runtime directory, its lock and the scratch
directory are gone when it ends.
"""
import json
import os
from pathlib import Path
import shutil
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


def window_pixels(path):
    """Where the fixture's flat colour is in a screenshot: a predicate."""
    import gi

    gi.require_version("GdkPixbuf", "2.0")
    from gi.repository import GdkPixbuf

    image = GdkPixbuf.Pixbuf.new_from_file(path)
    pixels, stride, channels = image.get_pixels(), image.get_rowstride(), image.get_n_channels()

    def is_window(x, y):
        red, green, blue = pixels[y * stride + x * channels:y * stride + x * channels + 3]
        return red > 200 and green < 60 and blue > 200

    return is_window


def shown(geometry, output):
    """Assert the screenshot shows the window where `geometry` says, on `output` only."""
    is_window = window_pixels(workspace("screenshot")["screenshot"]["path"])
    left, right = output["x"], output["x"] + output["width"]
    bottom = output["y"] + output["height"]
    # The row and column through the middle of the part this output shows.
    x0, y0 = max(geometry["x"], left), max(geometry["y"], output["y"])
    x1, y1 = min(geometry["x"] + geometry["width"], right), min(geometry["y"] + geometry["height"], bottom)
    assert x0 < x1 and y0 < y1, (geometry, output)
    row, column = (y0 + y1) // 2, (x0 + x1) // 2
    across = [x for x in range(left, right) if is_window(x, row)]
    down = [y for y in range(output["y"], bottom) if is_window(column, y)]
    assert across and down, ("the window is not drawn on its output", geometry, output["name"])
    # COSMIC draws a border of one logical unit inside the geometry.
    slack = 2 * output["scale"] + 1
    found = {"x": across[0], "y": down[0], "right": across[-1] + 1, "bottom": down[-1] + 1}
    assert abs(found["x"] - x0) <= slack and abs(found["y"] - y0) <= slack, (found, geometry)
    assert abs(found["right"] - x1) <= slack and abs(found["bottom"] - y1) <= slack, (found, geometry)
    # A window is drawn on one output only, even where it reaches past its edge.
    for other in EXPECTED:
        if other["name"] != output["name"]:
            stray = [x for x in range(other["x"], other["x"] + other["width"], 3)
                     if row < other["height"] and is_window(x, row)]
            assert not stray, ("the window is also drawn on", other["name"], geometry)


def pointer_at(x, y, screen):
    """Assert the pointer reads back at a pixel, within one logical unit."""
    pointer = workspace("pointer")["pointer"]
    slack = EXPECTED[screen]["scale"]
    assert pointer["screen"] == screen and abs(pointer["x"] - x) <= slack and abs(pointer["y"] - y) <= slack, \
        ((x, y, screen), pointer)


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
    scratch = Path(tempfile.mkdtemp(prefix="cosmic-outputs-smoke-"))
    receipt = scratch / "clicks.jsonl"
    status = None
    try:
        status = workspace(*start, *(["--portal"] if with_portal else []))["status"]
        assert status["outputs"] == EXPECTED, status["outputs"]
        assert (status["width"], status["height"]) == (3200, 1920), status
        assert status.get("portal", False) == with_portal
        shot = workspace("screenshot")["screenshot"]
        assert (shot["width"], shot["height"]) == (3200, 1920), shot
        # A running workspace is not handed back for a start that asks for
        # other outputs or another portal setting.
        workspace("start", "--ack-hidden-workspace", "--session", "cosmic", "--scale", 2, expected=False)
        workspace("start", "--ack-hidden-workspace", "--session", "cosmic", "--scale", 2, "--output", "800x600",
                  *(["--portal"] if with_portal else []), expected=False)

        window = workspace("launch", "--wait-window", "--window-timeout-ms", 10000, "--",
                           "python3", FIXTURE, receipt)["windows"][0]
        assert window["geometry"]["screen"] == 0, window
        first, second = EXPECTED

        def move(x, y):
            return workspace("move-window", window["id"], x, y)["windows"][0]["geometry"]

        def resize(width, height):
            return workspace("resize-window", window["id"], width, height)["windows"][0]["geometry"]

        def at(geometry, x, y, screen):
            assert geometry["screen"] == screen and abs(geometry["x"] - x) <= 1 and abs(geometry["y"] - y) <= 1, \
                ((x, y, screen), geometry)

        at(move(100, 100), 100, 100, 0)
        size = (720, 480)
        # Down the first output until most of the window is below it. The
        # second output is taller, but nothing is below the first.
        low = move(100, 900)
        at(low, 100, 900, 0)
        shown(low, first)
        # Resize with the bottom-right corner past the first output's edge,
        # over the second output's part of the layout, and back.
        at(move(1300, 100), 1300, 100, 0)
        grown = resize(900, 480)
        at(grown, 1300, 100, 0)
        assert abs(grown["width"] - 900) <= 1 and abs(grown["height"] - 480) <= 1, grown
        shrunk = resize(*size)
        assert abs(shrunk["width"] - size[0]) <= 1 and abs(shrunk["height"] - size[1]) <= 1, shrunk
        # The corner near the first output's right edge: the corner is on the
        # requested pixel in the screenshot and the window is on that output.
        straddling = move(1700, 150)
        at(straddling, 1700, 150, 0)
        shown(straddling, first)
        # As near the right and bottom edges as COSMIC places a window: the
        # pointer drops it outside the strip along the edge where a drop
        # tiles it. 32 logical units of the window stay on the output.
        for x, y in ((1800, 150), (1856, 150), (100, 1000), (100, 1016)):
            placed = move(x, y)
            at(placed, x, y, 0)
            assert (placed["width"], placed["height"]) == size, placed
            shown(placed, first)
        # Nearer than that is refused, and the window stays as it is.
        for x, y in ((1858, 150), (1900, 150), (100, 1018), (100, 1070)):
            workspace("move-window", window["id"], x, y, expected=False)
            kept = [w for w in workspace("windows")["windows"] if w["id"] == window["id"]][0]["geometry"]
            assert kept == placed, (x, y, kept, placed)

        # Across to the second output: 300,150 pixels into it.
        moved = move(1920 + 300, 150)
        at(moved, 2220, 150, 1)
        # The same logical window is 1.5 pixels per unit there, not 2.
        assert abs(moved["width"] - size[0] * 0.75) <= 2, (window, moved)
        shown(moved, second)

        workspace("click", 2220 + 180, 400)
        click = json.loads(wait_for(lambda: receipt.exists() and receipt.read_text(), "click on the second output")
                           .splitlines()[0])
        assert click["monitor"]["connector"] == "WINIT-1", click
        # 180 pixels into the window at scale 1.5 is 120 logical units.
        assert abs(click["x"] - 120) <= 1, click
        pointer_at(2400, 400, 1)
        workspace("move-pointer", 100, 100)
        pointer = workspace("pointer")["pointer"]
        assert (pointer["x"], pointer["y"], pointer["screen"]) == (100, 100, 0), pointer
        # The last column and row of each output, and the layout's last pixel.
        for x, y, screen in ((3199, 1919, 1), (1919, 1000, 0), (1919, 1079, 0), (1000, 1079, 0), (3199, 0, 1)):
            workspace("click" if (x, y) == (3199, 1919) else "move-pointer", x, y)
            pointer_at(x, y, screen)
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
        shutil.rmtree(scratch, ignore_errors=True)
    # --clean-after 0 removes the runtime directory and its lock after the stop.
    runtime = Path(status["runtime_dir"])
    lock = runtime.with_name(runtime.name + ".lock")
    wait_for(lambda: not runtime.exists() and not lock.exists(), f"{runtime} and {lock.name} removed")
    assert not scratch.exists(), scratch


if __name__ == "__main__":
    main()
