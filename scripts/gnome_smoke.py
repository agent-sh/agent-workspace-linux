#!/usr/bin/env python3
"""Native GNOME acceptance. Run in gnome_probe's disposable container."""
import json
import os
from pathlib import Path
import shutil
import signal
import socket
import struct
import subprocess
import time
from kwin_mcp import Mcp
from PIL import Image

BIN = '/opt/agent-workspace-linux'
ARTIFACTS = Path('/artifacts')
os.environ.update(XDG_RUNTIME_DIR='/tmp/awl-runtime', XDG_CONFIG_HOME='/tmp/awl-config', HOME='/tmp/awl-home', LANG='C.UTF-8')
for key in ('XDG_RUNTIME_DIR', 'XDG_CONFIG_HOME', 'HOME'):
    Path(os.environ[key]).mkdir(mode=0o700, exist_ok=True)
sequence = 0


def command(*args, expected=True, failure=None):
    global sequence
    sequence += 1
    result = subprocess.run([BIN, *map(str, args)], capture_output=True, text=True, timeout=60)
    (ARTIFACTS / f'{sequence:03d}.json').write_text(result.stdout)
    (ARTIFACTS / f'{sequence:03d}.stderr').write_text(result.stderr)
    if not expected:
        # Denials are either a nonzero exit or a JSON {ok:false}; both must
        # carry the expected reason so an unrelated error cannot pass.
        assert result.returncode != 0 or not json.loads(result.stdout).get('ok', True), (args, result.stdout)
        assert failure and failure in result.stdout + result.stderr, (args, failure, result.stdout, result.stderr)
        return
    assert result.returncode == 0, (args, result.stderr)
    value = json.loads(result.stdout)
    assert value.get('ok', True), (args, value)
    return value


def ws(id, *args):
    return command('workspace', args[0], '--id', id, *args[1:])


def wait(probe, label, timeout=10):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if probe():
            return
        time.sleep(.1)
    raise AssertionError(f'timeout: {label}')


def process_stopped(pid):
    try:
        return Path(f'/proc/{pid}/stat').read_text().rsplit(') ', 1)[1].split()[0] in ('Z', 'X')
    except FileNotFoundError:
        return True


def png_size(path):
    data = Path(path).read_bytes()
    assert data[:8] == b'\x89PNG\r\n\x1a\n' and len(data) > 1000
    return struct.unpack('>II', data[16:24])


def save_logs(runtime, id):
    for path in [*runtime.glob('*.log'), *runtime.glob('apps/*.stderr.log'), *runtime.glob('*-bus.conf'), runtime / 'output-config.json']:
        if path.is_file():
            (ARTIFACTS / f'{id}-{path.name}').write_bytes(path.read_bytes())


assert 'DISPLAY' not in os.environ and 'WAYLAND_DISPLAY' not in os.environ
assert not Path('/dev/input').exists()
render_node = os.environ.get('GNOME_PROBE_RENDER_NODE')
if render_node:
    assert list(Path('/dev/dri').iterdir()) == [Path(render_node)]
    assert os.access(render_node, os.R_OK | os.W_OK)
else:
    assert not Path('/dev/dri').exists()
shell_version = subprocess.check_output(['gnome-shell', '--version'], text=True).strip().split()[-1]
x11_socket_dir = Path('/tmp') / '.X11-unix'
x11_socket_dir.mkdir(exist_ok=True)
x11_socket_dir.chmod(0o1777)
assert command('doctor')['ready_for_gnome_workspace']
try:
    command('workspace', 'start', '--id', 'gnome-invalid-scale', '--ack-hidden-workspace',
        '--session', 'gnome', '--scale', 1.5, '--width', 960, '--height', 720, expected=False,
        failure='GNOME monitor does not support scale 1.5')
finally:
    save_logs(Path(os.environ['XDG_RUNTIME_DIR']) / 'agent-workspace-linux' / 'gnome-invalid-scale', 'gnome-invalid-scale')
wait(lambda: 'gnome-shell' not in subprocess.check_output(['ps', '-eo', 'comm='], text=True).splitlines(),
    'failed startup compositor cleanup')
for scale in (1, 1.5):
    id = f'gnome-{int(scale * 100)}'
    runtime = Path(os.environ['XDG_RUNTIME_DIR']) / 'agent-workspace-linux' / id
    status = None
    mcp = None
    terminal_pids = []
    # Stale service activation must not escape app namespaces after a restart.
    stale = runtime / 'session-services'
    stale.mkdir(parents=True, exist_ok=True)
    marker = Path(f'/tmp/forbidden-{id}')
    (stale / 'org.agent_sh.Forbidden.service').write_text(
        f'[D-BUS Service]\nName=org.agent_sh.Forbidden\nExec=/usr/bin/touch {marker}\n')
    try:
        if scale == 1.5:
            mcp = Mcp(BIN, ARTIFACTS / f'{id}-mcp.log', headless=True)
            start = mcp.tool('workspace_start', {'id': id, 'session': {'backend': 'gnome', 'scale': scale},
                'width': 1200, 'height': 900, 'acknowledge_hidden_workspace': True, 'open_viewer': False})
            assert start['ok'], start
        else:
            ws(id, 'start', '--ack-hidden-workspace', '--session', 'gnome', '--scale', scale, '--width', 1200, '--height', 900)
        status = ws(id, 'status')
        assert status['display'].startswith(':') and status['x_server_pid'] == 0, status
        assert status['session']['backend'] == 'gnome' and status['session'].get('scale', 1) == scale
        config = json.loads((runtime / 'output-config.json').read_text())
        assert config['scale'] == scale and config['width'] == 1200 and config['height'] == 900
        assert config['shell_version'] == shell_version and config['hardware_accelerated'] == bool(render_node), config
        assert not config['has_run_dialog'] and not config['has_overview']
        env = {v['name']: v['value'] for v in ws(id, 'env')['environment']['variables']}
        bus_env = dict(os.environ, **env)
        control_env = dict(bus_env, DBUS_SESSION_BUS_ADDRESS=f'unix:path={runtime}/session-bus')
        assert env['DBUS_SYSTEM_BUS_ADDRESS'].endswith(f'/{id}/system-bus')
        assert env['GDK_BACKEND'] == 'wayland'
        # An application on this private bus cannot impersonate its daemon.
        unauth = subprocess.run(['gdbus', 'call', '--session', '--dest', 'org.agent_sh.Workspace.Gnome',
            '--object-path', '/org/agent_sh/Workspace/Gnome', '--method', 'org.agent_sh.Workspace.Gnome.Command',
            '{"op":"probe"}'], env=control_env, capture_output=True, text=True, timeout=5)
        assert 'Only the workspace daemon' in unauth.stdout, unauth
        for interface, method in [('org.gnome.Shell', 'Eval'), ('org.gnome.Shell.Extensions', 'InstallRemoteExtension'),
                ('org.gnome.Mutter.RemoteDesktop', 'CreateSession'), ('org.gnome.Mutter.ScreenCast', 'CreateSession'),
                ('org.gnome.Mutter.InputCapture', 'CreateSession'), ('org.gnome.Shell.Introspect', 'GetWindows'),
                ('org.gnome.Mutter.ServiceChannel', 'OpenWaylandServiceConnection')]:
            denied = subprocess.run(['dbus-send', '--session', '--print-reply', '--reply-timeout=1000',
                '--dest=org.gnome.Shell', '/org/gnome/Shell', f'{interface}.{method}', 'string:blocked'],
                env=control_env, capture_output=True, text=True, timeout=5)
            assert denied.returncode != 0 and 'AccessDenied' in denied.stderr, denied
        for address in {env['DBUS_SESSION_BUS_ADDRESS'], control_env['DBUS_SESSION_BUS_ADDRESS'], env['DBUS_SYSTEM_BUS_ADDRESS'], env['AT_SPI_BUS_ADDRESS']}:
            denied = subprocess.run(['dbus-send', f'--bus={address}', '--print-reply', '--reply-timeout=1000',
                '--dest=org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus.ReloadConfig'],
                env=bus_env, capture_output=True, text=True, timeout=5)
            assert denied.returncode != 0 and 'AccessDenied' in denied.stderr, denied
            forbidden = subprocess.run(['dbus-send', f'--bus={address}', '--print-reply', '--reply-timeout=1000',
                '--dest=org.agent_sh.Forbidden', '/org/agent_sh/Forbidden', 'org.agent_sh.Forbidden.Ping'],
                env=bus_env, capture_output=True, text=True, timeout=5)
            assert forbidden.returncode != 0 and 'ServiceUnknown' in forbidden.stderr, forbidden
        assert not marker.exists()
        evidence = Path(f'/tmp/fixture-{scale}.json')
        ws(id, 'launch', '--wait-window', '--window-timeout-ms', 10000, '--', 'python3', '/opt/gnome-probe/gnome_fixture.py', evidence)
        wait(lambda: evidence.exists() and len(ws(id, 'windows')['windows']) == 1, 'native fixture ready')
        wid = ws(id, 'windows')['windows'][0]['id']
        assert wid.startswith('gnome:')
        ws(id, 'focus-window', wid)
        text = f'Native {scale} café שלום 日本語'
        ws(id, 'type', text)
        wait(lambda: json.loads(evidence.read_text())['text'] == text, 'native Unicode delivery')
        ws(id, 'type', '\r\n')
        wait(lambda: json.loads(evidence.read_text())['activations'] >= 1, 'native Return delivery')
        time.sleep(0.5)
        assert json.loads(evidence.read_text())['activations'] == 1, 'CRLF must be one Return'
        assert ws(id, 'active-window')['active_window']['id'] == wid
        ws(id, 'key', 'ctrl+a')
        ws(id, 'clipboard-set', 'clipboard café שלום')
        assert ws(id, 'clipboard-get')['clipboard']['content'] == 'clipboard café שלום'
        ws(id, 'key', 'ctrl+v')
        wait(lambda: json.loads(evidence.read_text())['text'] == 'clipboard café שלום', 'native clipboard paste')
        ws(id, 'move-window', wid, 30, 45)
        ws(id, 'resize-window', wid, 600, 450)
        window = ws(id, 'windows')['windows'][0]
        g = window['geometry']
        assert (g['x'], g['y'], g['width'], g['height']) == (30, 45, 600, 450), window
        wait(lambda: abs(json.loads(evidence.read_text())['width'] * scale - 600) <= 1, 'client allocation')
        fixture = json.loads(evidence.read_text())
        bx, by, bw, bh = fixture['button_rect']
        x, y = round(g['x'] + (bx + bw / 2) * scale), round(g['y'] + (by + bh / 2) * scale)
        ws(id, 'move-pointer', x, y)
        pointer = ws(id, 'pointer')['pointer']
        assert abs(pointer['x'] - x) <= 1 and abs(pointer['y'] - y) <= 1, pointer
        ws(id, 'click', x, y)
        wait(lambda: json.loads(evidence.read_text())['clicks'] == 1, 'native button delivery at physical coordinates')
        # The button now has focus and no text-input field is focused. Return
        # would click it, so a half-delivered request is visible here.
        before = json.loads(evidence.read_text())
        command('workspace', 'type', '--id', id, 'abc\néx', expected=False, failure='nothing was typed')
        time.sleep(0.5)
        after = json.loads(evidence.read_text())
        assert (after['clicks'], after['text']) == (before['clicks'], before['text']), (before, after)
        ws(id, 'scroll', x, y, 'down')
        wait(lambda: bool(json.loads(evidence.read_text())['scrolls']), 'native scroll delivery')
        ws(id, 'drag', x, y, x + 20, y)
        ws(id, 'raise-window', wid)
        ws(id, 'minimize-window', wid)
        assert not next(w for w in ws(id, 'windows', '--all')['windows'] if w['id'] == wid)['visible']
        ws(id, 'show-window', wid)
        ws(id, 'focus-window', wid)
        shot = ws(id, 'screenshot')['screenshot']
        assert png_size(shot['path']) == (1200, 900), shot
        shutil.copy2(shot['path'], ARTIFACTS / f'{id}-desktop.png')
        shot = ws(id, 'screenshot-window', '--window', wid)['screenshot']
        assert png_size(shot['path']) == (600, 450), shot
        shutil.copy2(shot['path'], ARTIFACTS / f'{id}-window.png')
        # The host viewer uses this exact control IPC contract.
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(10)
            client.connect(status['socket_path'])
            client.sendall((json.dumps({'method': 'screenshot', 'output_path': 'viewer-frame.png', 'source': 'viewer_stream'}) + '\n').encode())
            frame = json.loads(client.makefile().readline())
            assert frame['ok'] and frame['screenshot']['source'] == 'viewer_stream', frame
            assert png_size(frame['screenshot']['path']) == (1200, 900)
        # Run-dialog shortcut must remain inert under the restricted Shell mode.
        ws(id, 'key', 'alt+F2')
        assert len(ws(id, 'windows')['windows']) == 1
        ws(id, 'key', 'Escape')
        (ARTIFACTS / f'{id}-fixture.json').write_text(evidence.read_text())
        ws(id, 'close-window', wid)
        if mcp:
            terminal = mcp.tool('workspace_run_in_terminal', {'id': id, 'terminal_id': 'cleanup',
                'command': ['sleep', '600'], 'window_timeout_ms': 15000, 'timeout_ms': 10000})
            assert terminal['ok'], terminal
            terminal = terminal['terminal']
            terminal_pids = [int(pid) for pid in subprocess.check_output(['tmux', '-S', terminal['tmux_socket_path'],
                'display-message', '-p', '#{pid} #{pane_pid}'], env=bus_env, text=True, timeout=5).split()]
            assert mcp.tool('workspace_kill_app', {'id': id, 'app_id': terminal['app_id']})['ok']
        print(f'GNOME {scale}: native client input, clipboard, windows, scale, capture and viewer IPC passed', flush=True)
    finally:
        if mcp:
            mcp.close()
        save_logs(runtime, id)
        fixture_file=Path(f'/tmp/fixture-{scale}.json')
        if fixture_file.exists(): (ARTIFACTS/f'{id}-fixture.json').write_text(fixture_file.read_text())
        if status:
            ws(id, 'stop')
            wait(lambda: process_stopped(status['window_manager_pid']), 'compositor shutdown')
            wait(lambda: all(process_stopped(pid) for pid in terminal_pids), 'managed terminal cleanup')
            assert not (runtime / 'workspace-wayland').exists(), 'stale Wayland socket'
            for name in ('session-bus','system-bus','at-spi/bus'):
                assert not (runtime / name).exists(), f'stale private bus {name}'
            assert not Path('/tmp/.X11-unix/X' + status['display'][1:]).exists(), 'stale XWayland socket'
        else:
            subprocess.run([BIN, 'workspace', 'cleanup', '--id', id], capture_output=True, timeout=10)

# Native and legacy XWayland clients on one workspace: input, PRIMARY,
# capture without focus changes, and the workspace session bus.
project = Path('/tmp/gnome-project')
project.mkdir()
id = 'gnome-apps'
try:
    ws(id, 'start', '--session', 'gnome', '--ack-hidden-workspace')
    native = ws(id, 'launch', '--wait-window', '--window-timeout-ms', 10000, '--', 'python3', '/opt/gnome-probe/gnome_fixture.py', str(project / 'native.json'))
    wait(lambda: (project / 'native.json').exists(), 'native client')
    legacy_fixture = ws(id, 'launch', '--wait-window', '--window-timeout-ms', 10000, '--',
        'env', 'GDK_BACKEND=x11', 'GTK_IM_MODULE=simple', 'GNOME_FIXTURE_APP_ID=org.agent_sh.GnomeLegacyFixture',
        'python3', '/opt/gnome-probe/gnome_fixture.py', str(project/'x11.json'))
    legacy_id = legacy_fixture['windows'][0]['id']
    ws(id, 'focus-window', legacy_id)
    ws(id, 'type', 'Legacy café שלום 日本語')
    wait(lambda: (project/'x11.json').exists() and json.loads((project/'x11.json').read_text())['text']=='Legacy café שלום 日本語', 'XWayland Unicode delivery')
    (ARTIFACTS/'legacy-fixture.json').write_text((project/'x11.json').read_text())
    ws(id,'key','ctrl+a')
    ws(id,'type','Replacement 😀')
    wait(lambda: json.loads((project/'x11.json').read_text())['text']=='Replacement 😀','GTK selection replacement')
    ws(id,'key','Home')
    ws(id,'key','Right')
    ws(id,'type','א')
    wait(lambda: json.loads((project/'x11.json').read_text())['text']=='Rאeplacement 😀','GTK caret insertion')
    qt=ws(id,'launch','--wait-window','--window-timeout-ms',10000,'--','env','QT_QPA_PLATFORM=xcb','QT_IM_MODULE=compose',
        'python3','/opt/gnome-probe/gnome_qt_fixture.py',str(project/'qt.json'))
    ws(id,'focus-window',qt['windows'][0]['id'])
    ws(id,'type','Qt café שלום 日本語')
    wait(lambda:(project/'qt.json').exists() and json.loads((project/'qt.json').read_text())['text']=='Qt café שלום 日本語','cold Qt Unicode insertion')
    ws(id,'key','ctrl+a')
    ws(id,'type','Replacement 😀')
    wait(lambda:json.loads((project/'qt.json').read_text())['text']=='Replacement 😀','Qt selection replacement')
    ws(id,'key','Home')
    ws(id,'key','Right')
    ws(id,'type','א')
    wait(lambda:json.loads((project/'qt.json').read_text())['text']=='Rאeplacement 😀','Qt caret insertion')
    entry=ws(id,'launch','--wait-window','--window-timeout-ms',10000,'--','env','GDK_BACKEND=x11','GTK_IM_MODULE=simple',
        'GNOME_FIXTURE_ENTRY_ROLE=search-box','GNOME_FIXTURE_APP_ID=org.agent_sh.GnomeEntryFixture',
        'python3','/opt/gnome-probe/gnome_fixture.py',str(project/'entry.json'))
    ws(id,'focus-window',entry['windows'][0]['id'])
    wait(lambda:(project/'entry.json').exists() and json.loads((project/'entry.json').read_text())['role']=='search-box','entry-role fixture')
    ws(id,'type','Entry café שלום 😀')
    wait(lambda:json.loads((project/'entry.json').read_text())['text']=='Entry café שלום 😀','AT-SPI entry role insertion')
    ws(id, 'type', '!')
    ws(id, 'key', 'ctrl+Home')
    ws(id, 'key', 'Right')
    ws(id, 'type', 'é')
    ws(id, 'type', '?')
    wait(lambda: json.loads((project / 'entry.json').read_text())['text'] == 'Eé?ntry café שלום 😀!',
         'consecutive XWayland edits at the beginning and middle of a GTK field')
    ws(id, 'key', 'ctrl+a')
    ws(id, 'type', 'E' + 's' * 1800)
    ws(id, 'key', 'ctrl+Home')
    ws(id, 'key', 'Right')
    ws(id, 'type', 'a' * 1200)
    wait(lambda: json.loads((project / 'entry.json').read_text())['caret'] == 1201,
         'GTK caret after a long insertion inside an existing field')
    ws(id, 'type', '!')
    wait(lambda: json.loads((project / 'entry.json').read_text())['text'] == 'E' + 'a' * 1200 + '!' + 's' * 1800,
         'caret after bulk insertion inside a GTK field')
    ws(id, 'key', 'ctrl+a')
    ws(id, 'type', '\u0301z')
    ws(id, 'key', 'ctrl+Home')
    ws(id, 'type', 'e')
    wait(lambda: json.loads((project / 'entry.json').read_text())['caret'] == 1,
         'GTK insertion point between a base character and an existing combining mark')
    ws(id, 'type', 'x')
    wait(lambda: json.loads((project / 'entry.json').read_text())['text'] == 'ex\u0301z',
         'follow-up edit at the verified combining-character insertion point')
    ws(id, 'key', 'ctrl+Home')
    ws(id, 'key', 'Insert')
    ws(id, 'type', 'w')
    wait(lambda: json.loads((project / 'entry.json').read_text())['text'] == 'wex\u0301z',
         'workspace insertion preserves the suffix in GTK overwrite mode')
    ws(id, 'key', 'Insert')
    if not json.loads((project / 'entry.json').read_text())['accessible_caret_setter']:
        limited_file = project / 'limited.json'
        limited = ws(id, 'launch', '--wait-window', '--window-timeout-ms', 10000, '--',
            'env', 'GDK_BACKEND=x11', 'GTK_IM_MODULE=simple', 'GNOME_FIXTURE_ENTRY_ROLE=search-box',
            'GNOME_FIXTURE_MAX_LENGTH=6', 'GNOME_FIXTURE_REJECT_TEXT=#',
            'GNOME_FIXTURE_APP_ID=org.agent_sh.GnomeLimitedFixture',
            'python3', '/opt/gnome-probe/gnome_fixture.py', str(limited_file))
        ws(id, 'focus-window', limited['windows'][0]['id'])
        ws(id, 'type', 'Qzz')
        for keys, first, retry in [
            (['ctrl+Home', 'Right'], 'original text, caret and selection were restored', 'were restored'),
            (['ctrl+a'], 'original text, caret and selection were restored', 'were restored'),
            (['ctrl+End', 'ctrl+shift+Home'], 'original text, caret and selection were restored', 'were restored'),
            (['ctrl+Home', 'shift+Right'], 'Restore the original selection', 'already changed this GTK field'),
        ]:
            for key in keys:
                ws(id, 'key', key)
            command('workspace', 'type', '--id', id, 'abcdefg', expected=False, failure=first)
            command('workspace', 'type', '--id', id, 'abcdefg', expected=False, failure=retry)
            wait(lambda: json.loads(limited_file.read_text())['text'] == 'Qzz', 'rejected GTK insertion preserves original contents on retry')

        def limited_state():
            state = json.loads(limited_file.read_text())
            return state['text'], state['caret']

        ws(id, 'key', 'ctrl+a')
        for _ in range(2):
            command('workspace', 'type', '--id', id, '#', expected=False, failure='were restored')
            wait(lambda: limited_state() == ('Qzz', 3), 'GTK restores selected text after filtering the native character')
        for original, typed, fits in [
            ('QxyzUV', 'w', False),
            ('QxyzUV', 'x', False),
            ('QxyzU', 'w', True),
            ('QxyzU', 'abc', False),
            ('Qe\u0301zUV', 'w', False),
            ('Qe\u0301zU', 'w', True),
            ('Q👩\u200d🚀UV', 'w', False),
            ('QxyzUV', '#', False),
        ]:
            ws(id, 'key', 'ctrl+a')
            ws(id, 'type', original)
            ws(id, 'key', 'ctrl+Home')
            ws(id, 'key', 'Right')
            ws(id, 'key', 'Insert')
            wait(lambda: limited_state() == (original, 1), 'GTK overwrite fixture before insertion')
            if fits:
                ws(id, 'type', typed)
                wait(lambda: limited_state() == (original[:1] + typed + original[1:], 1 + len(typed)),
                     'GTK overwrite insertion preserves the original grapheme at the field limit')
            else:
                for _ in range(2):
                    command('workspace', 'type', '--id', id, typed, expected=False, failure='were restored')
                    wait(lambda: limited_state() == (original, 1), 'rejected GTK overwrite restores text and caret')
            ws(id, 'key', 'Insert')
    legacy = ws(id, 'launch', '--wait-window', '--window-timeout-ms', 10000, '--', 'xterm', '-e', 'sh', '-c', 'printf %s "$DBUS_SESSION_BUS_ADDRESS" > "$1/legacy"; exec tail -f /dev/null', 'sh', str(project))
    assert legacy['windows'], legacy
    wait(lambda: (project / 'legacy').exists() and (project / 'legacy').read_text(), 'XWayland client')
    assert (project / 'legacy').read_text().endswith(f'/{id}/session-bus'), (project / 'legacy').read_text()
    terminal=ws(id,'launch','--wait-window','--window-timeout-ms',10000,'--','xterm','-e','python3','-c',
        "import pathlib,sys,time; pathlib.Path(sys.argv[1]).write_text(input()); time.sleep(60)",str(project/'terminal.txt'))
    terminal_id = terminal['windows'][0]['id']
    ws(id,'focus-window',terminal_id)
    ws(id,'clipboard-set','CLIPBOARD SENTINEL')
    ws(id,'type','Terminal café שלום 日本語\n')
    wait(lambda:(project/'terminal.txt').exists() and (project/'terminal.txt').read_text()=='Terminal café שלום 日本語','xterm PRIMARY Unicode paste')
    assert ws(id,'clipboard-get')['clipboard']['content']=='CLIPBOARD SENTINEL'
    # Typed text must not stay readable in PRIMARY by other clients.
    ws(id,'launch','--','env','GDK_BACKEND=x11','python3','/opt/gnome-probe/gnome_primary_reader.py',str(project/'primary.json'))
    wait(lambda:(project/'primary.json').exists(),'PRIMARY reader')
    primary = json.loads((project/'primary.json').read_text())
    (ARTIFACTS/'apps-primary.json').write_text(json.dumps(primary))
    assert not primary['text'], primary
    # Window capture must not change focus or stacking, minimized or not.
    order = [w['id'] for w in ws(id,'windows','--all')['windows']]
    assert ws(id,'active-window')['active_window']['id'] == terminal_id
    shot = ws(id,'screenshot-window','--window',qt['windows'][0]['id'])['screenshot']
    shutil.copy2(shot['path'], ARTIFACTS/'apps-qt-window.png')
    assert Image.open(shot['path']).convert('RGB').getcolors(1) is None, 'blank window capture'
    assert ws(id,'active-window')['active_window']['id'] == terminal_id
    assert [w['id'] for w in ws(id,'windows','--all')['windows']] == order
    ws(id,'minimize-window',legacy_id)
    order = [w['id'] for w in ws(id,'windows','--all')['windows']]
    ws(id,'screenshot-window','--window',legacy_id)
    assert not next(w for w in ws(id,'windows','--all')['windows'] if w['id'] == legacy_id)['visible']
    assert ws(id,'active-window')['active_window']['id'] == terminal_id
    assert [w['id'] for w in ws(id,'windows','--all')['windows']] == order
    # Xwayland-session.d (ibus-x11) and other X11 session helpers never run.
    assert Path('/etc/xdg/Xwayland-session.d/10-ibus-x11').exists()
    helpers = {'ibus-x11', 'ibus-daemon', 'gsd-xsettings'} & set(subprocess.check_output(['ps','-eo','comm='],text=True).split())
    assert not helpers, helpers

finally:
    save_logs(Path(os.environ['XDG_RUNTIME_DIR']) / 'agent-workspace-linux' / id, id)
    for name in ('native','x11','qt','entry'):
        if (project/f'{name}.json').exists(): (ARTIFACTS/f'apps-{name}.json').write_text((project/f'{name}.json').read_text())
    ws(id, 'stop')

# Spawn-time app ceiling remains effective after the originating MCP exits.
permissions = Path('/tmp/gnome-permissions.json')
permissions.write_text(json.dumps({'apps': {'allow': ['/usr/bin/true']}}))
wrapper = ARTIFACTS / 'gnome-ceiling-bin'
wrapper.write_text('#!/bin/sh\nexec /opt/agent-workspace-linux "$@" --permissions /tmp/gnome-permissions.json\n')
wrapper.chmod(0o700)
mcp = Mcp(str(wrapper), ARTIFACTS / 'ceiling-mcp.log', headless=True)
id = 'gnome-ceiling'
try:
    start = mcp.tool('workspace_start', {'id': id, 'session': {'backend': 'gnome'},
        'acknowledge_hidden_workspace': True, 'open_viewer': False})
    assert start['ok'], start
    mcp.close()
    mcp = None
    command('workspace', 'launch', '--id', id, '--', '/usr/bin/sh', '-c', 'true', expected=False,
        failure='workspace launch exceeds the MCP permission ceiling')
    ws(id, 'launch', '--', '/usr/bin/true')
finally:
    if mcp:
        mcp.close()
    ws(id, 'stop')
# A daemon crash must not leave its private compositor or bus services alive.
id = 'gnome-crash'
ws(id, 'start', '--session', 'gnome', '--ack-hidden-workspace')
status = ws(id, 'status')
children = {status['daemon_pid']}
processes = [tuple(map(int, line.split())) for line in subprocess.check_output(['ps','-eo','pid=,ppid='],text=True).splitlines()]
while True:
    expanded = children | {pid for pid, parent in processes if parent in children}
    if expanded == children:
        break
    children = expanded
os.kill(status['daemon_pid'], signal.SIGKILL)
wait(lambda: all(process_stopped(pid) for pid in children), 'crash-owned process cleanup')
command('workspace', 'cleanup', '--id', id)
print('GNOME native acceptance passed', flush=True)
