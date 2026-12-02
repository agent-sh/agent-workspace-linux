#!/usr/bin/env python3
"""Exercise collection and live work through the workspace CLI on private X11."""

import ctypes
import concurrent.futures
from contextlib import contextmanager, suppress
import json
import os
from pathlib import Path
import select
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time

from kwin_mcp import Mcp


def open_window(unmanaged):
    x = ctypes.CDLL("libX11.so.6")
    pointer, window_id = ctypes.c_void_p, ctypes.c_ulong
    for name, arguments, result in [
        ("XOpenDisplay", [ctypes.c_char_p], pointer),
        ("XDefaultRootWindow", [pointer], window_id),
        ("XCreateSimpleWindow", [pointer, window_id, ctypes.c_int, ctypes.c_int,
                                 ctypes.c_uint, ctypes.c_uint, ctypes.c_uint,
                                 window_id, window_id], window_id),
        ("XChangeWindowAttributes", [pointer, window_id, ctypes.c_ulong, pointer], ctypes.c_int),
        ("XMapWindow", [pointer, window_id], ctypes.c_int),
        ("XSync", [pointer, ctypes.c_int], ctypes.c_int),
    ]:
        function = getattr(x, name)
        function.argtypes, function.restype = arguments, result
    display = x.XOpenDisplay(None)
    if not display:
        raise RuntimeError("cannot open the test display")
    window = x.XCreateSimpleWindow(display, x.XDefaultRootWindow(display), 4, 4, 80, 50, 0, 0, 0)
    if unmanaged:
        # XSetWindowAttributes through override_redirect, followed by unused fields.
        class Attributes(ctypes.Structure):
            _fields_ = [
                ("background_pixmap", window_id), ("background_pixel", window_id),
                ("border_pixmap", window_id), ("border_pixel", window_id),
                ("bit_gravity", ctypes.c_int), ("win_gravity", ctypes.c_int),
                ("backing_store", ctypes.c_int), ("backing_planes", window_id),
                ("backing_pixel", window_id), ("save_under", ctypes.c_int),
                ("event_mask", ctypes.c_long), ("do_not_propagate_mask", ctypes.c_long),
                ("override_redirect", ctypes.c_int), ("colormap", window_id), ("cursor", window_id),
            ]
        x.XChangeWindowAttributes(display, window, 1 << 9,
                                  ctypes.byref(Attributes(override_redirect=1)))
    x.XMapWindow(display, window)
    x.XSync(display, False)
    print(window, flush=True)
    sys.stdin.read()


def smoke(binary, backend, cases):
    with tempfile.TemporaryDirectory(prefix="awl.") as root:
        root = Path(root)
        runtime = root / "r"
        runtime.mkdir(mode=0o700)
        environment = dict(os.environ, XDG_RUNTIME_DIR=str(runtime), XDG_CONFIG_HOME=str(root / "cfg"))
        failures = []
        clock_library, clock_offset = root / "clock.so", root / "offset"

        def cli(command, name, *args, timeout_seconds=1, check=True):
            env = dict(environment, AGENT_WORKSPACE_EMPTY_TIMEOUT_SECONDS=str(timeout_seconds))
            if name.startswith("clock-"):
                env.update(LD_PRELOAD=str(clock_library), AWL_TEST_REALTIME_OFFSET=str(clock_offset))
            result = subprocess.run(
                [binary, "workspace", command, "--id", name, *args], capture_output=True,
                text=True, timeout=60 if command == "start" else 12,
                env=env)
            if not check:
                return result.returncode == 0
            if result.returncode:
                raise RuntimeError(result.stderr or result.stdout)
            return json.loads(result.stdout)

        def check_state(name, expected_live, duration):
            # Poll throughout the deadline, just as a viewer does.
            end = time.monotonic() + duration
            while time.monotonic() < end:
                live = cli("status", name, check=False)
                if not live:
                    if expected_live:
                        raise AssertionError("workspace expired with live work")
                    events = cli("events", name)["events"]
                    assert any(event["kind"] == "workspace_empty_timeout" for event in events), "missing timeout event"
                    assert not cli("manifest", name)["manifest"]["ready"], "stopped manifest still ready"
                    return
                time.sleep(0.12)
            if not expected_live:
                raise AssertionError("workspace survived the empty deadline")

        def check_case(name, action, timeout_seconds=1):
            if cases and name not in cases:
                return
            try:
                if name.startswith("clock-"):
                    clock_offset.write_text("0")
                status = cli("start", name, "--ack-hidden-workspace", "--session", backend,
                             "--purpose", "Empty workspace test",
                             timeout_seconds=timeout_seconds)["status"]
                action(name, status)
                print(f"PASS {name}", flush=True)
            except Exception as error:
                failures.append(name)
                print(f"FAIL {name}: {error}", flush=True)
            finally:
                cli("stop", name, check=False)

        def window_case(name, status):
            managed = name == "untitled"
            env = dict(environment, DISPLAY=status["display"], XAUTHORITY=status["xauthority_path"])
            client = subprocess.Popen([sys.executable, __file__, "--window", "managed" if managed else "unmanaged"],
                                      env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
            try:
                assert select.select([client.stdout], [], [], 4)[0], "test window did not map"
                window = int(client.stdout.readline())
                assert window > 0
                if managed:
                    subprocess.run(["xdotool", "windowminimize", "--sync", str(window)],
                                   env=env, check=True, timeout=5, capture_output=True)
                check_state(name, True, 3)
            finally:
                client.stdin.close()
                client.wait(timeout=4)
            check_state(name, False, 5)

        def descendant_case(name, status):
            ready = root / name
            # The descendant deliberately clears its environment, can create a
            # new session, and has no windows or terminal to protect it.
            code = (
                "import ctypes, os, sys, time; "
                # PR_SET_DUMPABLE also makes this child's environment unreadable.
                + ("os.setsid(); assert ctypes.CDLL(None).prctl(4, 0, 0, 0, 0) == 0; " if name == "new-session" else "")
                + "open(sys.argv[1], 'w').write(str(os.getpid())); time.sleep(4)"
            )
            cli("launch", name, "--", "sh", "-c", 'env -i "$@" &', "_", sys.executable, "-c", code, str(ready))
            check_state(name, True, 3)
            assert ready.exists(), "background child did not start"
            stat = Path("/proc", ready.read_text(), "stat")
            birth = stat.read_bytes().rsplit(b") ", 1)[1].split()[19]
            check_state(name, False, 7)
            if stat.exists():
                assert stat.read_bytes().rsplit(b") ", 1)[1].split()[19] != birth, "adopted child was not reaped"

        def clipboard_case(name, _):
            cli("clipboard-set", name, "workspace-owned clipboard")
            assert cli("clipboard-get", name)["clipboard"]["content"] == "workspace-owned clipboard"
            check_state(name, False, 5)

        def terminal_case(name, _):
            client = Mcp(binary, root / "mcp.log", environment, headless=True)
            try:
                terminal = client.tool("workspace_run_in_terminal", {
                    "id": name, "terminal_id": "job", "command": ["sleep", "30"],
                }, timeout=10)["terminal"]
                cli("kill-app", name, terminal["app_id"])
                check_state(name, True, 3)
                client.tool("workspace_terminal_read", {"id": name, "terminal_id": "job"}, timeout=5)
                subprocess.run(["tmux", "-S", terminal["tmux_socket_path"], "kill-session", "-t", "job"],
                               check=True, timeout=4, capture_output=True)
                check_state(name, False, 8)
            finally:
                client.close()

        def clock_forward(name, _):
            check_state(name, True, 1)
            cli("run", name, "--", "/bin/true")
            clock_offset.write_text("3600")
            check_state(name, True, 4)
            check_state(name, False, 7)

        def clock_backward(name, _):
            clock_offset.write_text("-3600")
            check_state(name, False, 5)

        def split_status(name, status):
            # Two normal callers. The first sends its request in two pieces.
            with socket.socket(socket.AF_UNIX) as first:
                first.settimeout(3)
                first.connect(status["socket_path"])
                first.sendall(b'{"method":')
                finish = threading.Timer(1.5, first.sendall, args=(b'"status"}\n',))
                finish.start()
                try:
                    assert cli("status", name)["ready"]
                    assert finish.is_alive(), "a complete status request waited for another caller's frame"
                finally:
                    finish.join(3)
                with first.makefile("rb") as replies:
                    assert json.loads(replies.readline())["ok"], "split status request was lost"

        def backend_exit(name, status):
            # Shut down only this fixture's session bus. Its backend retains the
            # Child handle until the workspace stops and must still own the wait.
            daemon_pid = status["daemon_pid"]
            children = Path(f"/proc/{daemon_pid}/task/{daemon_pid}/children").read_text().split()
            config = os.fsencode(Path(status["runtime_dir"]) / "session-bus.conf")
            buses = [pid for pid in children if config in Path("/proc", pid, "cmdline").read_bytes().split(b"\0")]
            assert len(buses) == 1
            descriptor = os.pidfd_open(int(buses[0]))
            try:
                signal.pidfd_send_signal(descriptor, signal.SIGTERM)
                assert select.select([descriptor], [], [], 3)[0], "fixture bus did not exit"
                cli("launch", name, "--", "sh", "-c", "sleep 4 &")
                check_state(name, True, 3)
                assert Path("/proc", buses[0], "stat").read_bytes().rsplit(b") ", 1)[1].startswith(b"Z "), \
                    "collection consumed the backend's wait status"
                check_state(name, False, 10)
            finally:
                os.close(descriptor)

        @contextmanager
        def report_socket(name, status):
            app = cli("run", name, "--tail-bytes", "8", "--", sys.executable,
                      "-c", "print('A' * 1048576)")["app_id"]
            request = {"method": "read_app_log", "app_id": app, "stream": "stdout", "tail_bytes": 1048577}
            with socket.socket(socket.AF_UNIX) as peer:
                peer.settimeout(5)
                peer.connect(status["socket_path"])
                peer.sendall(json.dumps(request).encode() + b"\n")
                assert select.select([peer], [], [], 3)[0], "report did not begin delivery"
                yield peer

        def slow_reader(name, status):
            with report_socket(name, status) as peer:
                def delayed_read():
                    time.sleep(1.5)
                    with peer.makefile("rb") as reader:
                        return json.loads(reader.readline())
                with concurrent.futures.ThreadPoolExecutor(max_workers=1) as executor:
                    reply = executor.submit(delayed_read)
                    start = time.monotonic()
                    assert cli("status", name)["ready"]
                    elapsed = time.monotonic() - start
                    assert len(reply.result(timeout=5)["app_log"]["content"]) == 1048577
                    assert elapsed < 1.5, "status waited for the other caller to read its report"

        def slow_reader_stop(name, status):
            with report_socket(name, status) as peer:
                # Even if this caller cannot consume its complete report, a
                # second, ordinary CLI caller receives its stop acknowledgment.
                finish = threading.Timer(2, peer.close)
                finish.start()
                try:
                    assert cli("stop", name)["ok"]
                    assert finish.is_alive(), "stop waited for the other caller's report"
                    assert not cli("manifest", name)["manifest"]["ready"]
                finally:
                    finish.cancel()
                    finish.join()

        def active_reader(name, status):
            # Keep the workspace running so the progressing-reader case tests
            # the I/O timer independently of the one-second collection timer.
            cli("launch", name, "--", "sleep", "30")
            with report_socket(name, status) as peer:
                started = threading.Event()
                # In the non-stop case the ordinary transfer spans more than
                # one entire five-second reply inactivity budget.
                read_delay = 0.045 if name == "active-reader" else 0.012

                def read_report():
                    body = bytearray()
                    while not body.endswith(b"\n"):
                        chunk = peer.recv(8192)
                        if not chunk:
                            raise AssertionError(f"active report truncated at {len(body)} bytes")
                        body.extend(chunk)
                        started.set()
                        time.sleep(read_delay)
                    return json.loads(body)

                with concurrent.futures.ThreadPoolExecutor(max_workers=1) as executor:
                    report = executor.submit(read_report)
                    assert started.wait(3), "report reader did not start"
                    if name == "active-stop":
                        assert cli("stop", name)["ok"]
                        still_reading = not report.done()
                    reply = report.result(timeout=10)
                    assert reply["ok"] and not reply["app_log"]["truncated"]
                    assert reply["app_log"]["content"] == "A" * 1048576 + "\n"
                    if name == "active-stop":
                        assert still_reading, "stop waited for the active report to finish"
                        assert not cli("manifest", name)["manifest"]["ready"]

        def paused_reader(name, status):
            # An abandoned ordinary report releases its socket even while an
            # app still keeps the workspace running. HUP can be observed
            # without reading the bytes already buffered in the peer.
            cli("launch", name, "--", "sleep", "30")
            with report_socket(name, status) as peer:
                poll = select.poll()
                poll.register(peer, select.POLLHUP)
                assert not poll.poll(2000), "paused report inherited the one-second workspace timeout"
                assert poll.poll(5000), "paused report survived its five-second inactivity budget"
                assert cli("status", name)["ready"]

        def unread_report_deadline(name, status):
            daemon = os.pidfd_open(status["daemon_pid"])
            try:
                with report_socket(name, status):
                    # Hold the reply open. Explicit stop takes effect even if
                    # the socket remains backpressured for its entire budget.
                    assert cli("stop", name)["ok"]
                    assert not cli("manifest", name)["manifest"]["ready"]
                    assert select.select([daemon], [], [], 7)[0], "unread report held daemon past shutdown grace"
            finally:
                os.close(daemon)

        def slow_reader_expiry(name, status):
            with report_socket(name, status):
                manifest = Path(status["runtime_dir"]) / "workspace.json"
                deadline = time.monotonic() + 4
                while time.monotonic() < deadline and json.loads(manifest.read_text())["ready"]:
                    time.sleep(0.1)
                assert not json.loads(manifest.read_text())["ready"], "idle shutdown waited for report delivery"
                check_state(name, False, 3)

        def queued_frame(name, status):
            app = cli("launch", name, "--", "sleep", "3")["apps"][0]["id"]
            with socket.socket(socket.AF_UNIX) as peer:
                peer.settimeout(5)
                peer.connect(status["socket_path"])
                peer.sendall(b'{"method":')
                assert cli("status", name)["ready"]
                with concurrent.futures.ThreadPoolExecutor(max_workers=1) as executor:
                    waiter = executor.submit(cli, "wait-app", name, "--timeout-ms", "5000", app)
                    time.sleep(0.15)
                    peer.sendall(b'"status"}\n')
                    assert waiter.result(timeout=6)["ok"]
                    with peer.makefile("rb") as reader:
                        assert json.loads(reader.readline())["ok"], "timely frame was discarded during wait-app"

        def display_pause(name, status):
            # This private Xvfb is created by check_case. Always resume it.
            pid = status["x_server_pid"]
            command = Path("/proc", str(pid), "cmdline").read_bytes().split(b"\0")
            assert os.fsencode(status["xauthority_path"]) in command and Path(os.fsdecode(command[0])).name == "Xvfb"
            descriptor = os.pidfd_open(pid)
            def resume_display():
                with suppress(ProcessLookupError):
                    signal.pidfd_send_signal(descriptor, signal.SIGCONT)

            resume = threading.Timer(5, resume_display)
            probe = None
            try:
                signal.pidfd_send_signal(descriptor, signal.SIGSTOP)
                resume.start()
                daemon = status["daemon_pid"]
                children = Path(f"/proc/{daemon}/task/{daemon}/children")
                end = time.monotonic() + 2.5
                while probe is None and time.monotonic() < end:
                    for child in children.read_text().split():
                        with suppress(FileNotFoundError, ProcessLookupError):
                            arguments = Path("/proc", child, "cmdline").read_bytes().split(b"\0")
                            if arguments[1:3] == [b"__xtest", b"has-clients"]:
                                probe = os.pidfd_open(int(child))
                                probe_stat = Path("/proc", child, "stat")
                                break
                    if probe is None:
                        time.sleep(0.05)
                assert probe is not None, "daemon did not start its X11 liveness helper"
                assert select.select([probe], [], [], 2)[0], "X11 liveness helper outlived its deadline"
                assert cli("status", name)["ready"]
                assert not probe_stat.exists(), "timed-out helper was not reaped"
                assert resume.is_alive(), "status was blocked until the display recovered"
            finally:
                resume.cancel()
                resume.join()
                resume_display()
                if probe is not None:
                    os.close(probe)
                os.close(descriptor)
            check_state(name, False, 5)

        def invalid_timeout(name, _):
            key = "AGENT_WORKSPACE_EMPTY_TIMEOUT_SECONDS"
            accepted = []
            for index, value in enumerate(("off", "2h", "-1", "")):
                candidate = f"{name}-{index}"
                result = subprocess.run(
                    [binary, "workspace", "start", "--id", candidate, "--session", backend,
                     "--ack-hidden-workspace", "--purpose", "Invalid timeout test"],
                    capture_output=True, text=True, timeout=12, env=dict(environment, **{key: value}))
                if result.returncode == 0:
                    accepted.append(value)
                    cli("stop", candidate)
                else:
                    assert key in result.stderr and "nonnegative integer" in result.stderr, result.stderr
            assert not accepted, f"workspace started with invalid timeout values {accepted}"

        check_case("poll", lambda name, _: check_state(name, False, 5))
        check_case("disabled", lambda name, _: check_state(name, True, 3), timeout_seconds=0)
        check_case("child", descendant_case)
        check_case("new-session", descendant_case)
        check_case("untitled", window_case)
        if backend in ("x11", "i3"):
            check_case("unmanaged", window_case)
        check_case("clipboard", clipboard_case)
        if shutil.which("tmux") and shutil.which("xterm"):
            check_case("terminal", terminal_case, timeout_seconds=2)
        else:
            print("SKIP terminal (requires tmux and xterm)", flush=True)
        if backend == "x11":
            check_case("split-status", split_status, timeout_seconds=0)
            check_case("backend-exit", backend_exit, timeout_seconds=2)
            check_case("slow-reader", slow_reader, timeout_seconds=0)
            check_case("slow-stop", slow_reader_stop, timeout_seconds=0)
            check_case("active-stop", active_reader, timeout_seconds=0)
            check_case("active-reader", active_reader)
            check_case("paused-reader", paused_reader)
            check_case("unread-stop", unread_report_deadline)
            check_case("report-expiry", slow_reader_expiry)
            check_case("queued-frame", queued_frame)
            check_case("display-pause", display_pause)
            check_case("invalid-timeout", invalid_timeout, timeout_seconds=0)
            fixture = Path(__file__).parent / "fixtures" / "shift_realtime.c"
            subprocess.run(["cc", "-shared", "-fPIC", "-Wall", "-Wextra", "-Werror",
                            str(fixture), "-o", str(clock_library)], timeout=15, check=True)
            check_case("clock-forward", clock_forward, timeout_seconds=4)
            check_case("clock-backward", clock_backward, timeout_seconds=2)
        if failures:
            raise SystemExit(f"failed cases: {', '.join(failures)}")


if __name__ == "__main__":
    if sys.argv[1:2] == ["--window"]:
        open_window(sys.argv[2] == "unmanaged")
    else:
        smoke(os.environ.get("AGENT_WORKSPACE_BIN", "agent-workspace-linux"),
              sys.argv[1] if len(sys.argv) > 1 else "x11", sys.argv[2:])
