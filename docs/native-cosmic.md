# Private native COSMIC sessions

The COSMIC backend runs `cosmic-comp` as a native Wayland compositor. Its
parent is a separate Weston headless compositor using Mesa's software GL
renderer and kiosk shell. The parent has no X11 display, host Wayland socket, input device,
DRM device, session bus, or system bus. Applications connect to COSMIC, not to
Weston. X11 applications use COSMIC's authenticated child XWayland.

This chain is required by current COSMIC. Upstream commit
`8cb1802caada438bb5cc7670dfabdaca5fad0502` provides KMS, X11 and winit backends,
but no direct headless backend. Its winit backend can use a Wayland parent.
Weston's kiosk shell supplies the requested physical output dimensions. Output
scale is applied and read back through COSMIC's output-management protocol.

```
agent-workspace-linux workspace start --ack-hidden-workspace \
  --session cosmic --width 1200 --height 900 --scale 1.5
```

Install COSMIC 1.0 with the EI text input protocol, Weston with its headless
backend and kiosk shell, XWayland, xrdb, xauth, D-Bus, wl-clipboard, bubblewrap and coreutils.
`doctor` reports missing COSMIC dependencies separately. A workspace is not
ready until COSMIC publishes its client environment and the native geometry,
output scale and EI input checks succeed.

## More than one output

`--output WIDTHxHEIGHT[@SCALE]` adds an output beside the first one. Repeat it
for up to three more. `--width`, `--height` and `--scale` describe the first.

```
agent-workspace-linux workspace start --ack-hidden-workspace --session cosmic \
  --width 3840 --height 2160 --scale 2 --output 1280x1920@1.5
```

MCP callers pass `"outputs":[{"width":1280,"height":1920,"scale":1.5}]` to
`workspace_start`. Without `--output` nothing changes: one output, the
installed compositor.

Stock cosmic-comp cannot do this. Its winit and X11 backends create exactly
one output, Weston's headless backend cannot be loaded twice, and KMS needs a
DRM device. More than one output needs a cosmic-comp build with offscreen
winit outputs. This repository does not contain, distribute or point to one:
which build to run, and where it comes from, is your choice. You supply the
compositor binary, or a source directory to build.

What a session with `--output` needs from that compositor: it reads
`COSMIC_WINIT_VIRTUAL_OUTPUTS`, a comma-separated list of `WIDTHxHEIGHT`, and
creates one offscreen output per entry next to the window output `WINIT-0`.
`COSMIC_WINIT_VIRTUAL_OUTPUTS=1280x1920` creates `WINIT-1`. Clients, output
management, capture and EI input must see it as a real output.

The session takes the first of these that reads the variable:

1. `~/.local/opt/agent-workspace-linux-cosmic/bin/cosmic-comp`
   (`AGENT_WORKSPACE_COSMIC_PREFIX` moves the prefix). Put your binary there.
2. The installed `cosmic-comp`.

It runs in the same sandbox as the installed compositor. `doctor` reports
`ready_for_cosmic_outputs` and `cosmic_output_blockers`.

To build a source directory of your own, without root:

```
COSMIC_COMP_SRC=/path/to/compositor/source scripts/cosmic_extras.sh comp
```

The script builds that directory as it finds it and installs the result into
the prefix. It downloads nothing, checks nothing out and applies no patch: it
runs `cargo build --locked` in the directory, and cargo gets the crates that
the directory's `Cargo.lock` names unless you vendor them or set
`CARGO_NET_OFFLINE=true`. The compositor links libdisplay-info. Where
`pkg-config` does not find its development package, install it, or unpack it
yourself and name the directory:

```
COSMIC_LIBDISPLAY_INFO_DEV=/path/to/unpacked/libdisplay-info-dev \
  COSMIC_COMP_SRC=/path/to/compositor/source scripts/cosmic_extras.sh comp
```

The directory holds the package's files under `usr/`, as `dpkg -x` leaves
them. The script copies it into its build directory and stops with a message
when neither is there.

It writes nothing into a directory you supply: cargo's target directory is under
`~/.cache/agent-workspace-linux/cosmic-extras` (`COSMIC_EXTRAS_WORK_DIR` moves
it), one per source directory. `COSMIC_EXTRAS_CARGO` picks the cargo command,
for example `"cargo +1.93.1"`; by default the source's own toolchain file
decides. `bin/cosmic-comp.source` in the prefix records the directory and, for
a git checkout, its HEAD. The script fails with a message when
`COSMIC_COMP_SRC` is unset or is not a source directory.

Outputs are laid out left to right in logical space with no gap: the layout
above gives `WINIT-0` at logical 0,0 (1920x1080) and `WINIT-1` at 1920,0
(853x1280). Start fails unless every output exists at the requested size and
scale. `status.outputs` lists them.

Workspace coordinates stay physical pixels. Outputs sit side by side at their
own pixel size, in output order, so the example is 5120x2160 and `WINIT-1`
starts at x=3840. Screenshots have that size; the area below a shorter output
is black and belongs to no output, and input there is refused. Each point is
converted with the scale of the output it is on.

COSMIC keeps a window on one output and draws it only there. Window geometry
is in that output's pixels and reports the output index as `screen`. A part
that reaches past the output's edge is not drawn on the next output, as at the
edge of the workspace. `move-window X Y` puts the window on the output that
holds pixel X,Y, with its corner on that pixel; the window keeps its logical
size, so its pixel size changes with the scale. `resize-window` takes the size
in the pixels of the window's output. Both drag in logical units, so the
pointer may start on one output and end on another. The pointer reports its
output index as `screen` too.

Screenshots, window geometry, the pointer and input all use the outputs the
compositor has at that moment, and `status` reads them again each time it is
asked. A scale changed inside the session changes all of them together.

Starting an id that is already running with other outputs or another portal
setting is refused; it does not return the running workspace.
`status.requested_outputs` keeps the outputs the session was started with.

Limits:

- Output sizes are fixed for the session.
- On the last pixel column or row of an output the pointer stops up to half a
  logical unit short of the pixel asked for: COSMIC reports a pointer nearer
  the edge on the next output, or on none. This holds with one output too.
- COSMIC tiles a window that is dropped with the pointer within 32 logical
  units of an output's right or bottom edge. `move-window` holds the window
  where the drop is outside that strip. A position that leaves less than 32
  logical units of the window on its output, to the right or downwards, is
  refused, and the window stays where it was. This holds with one output too.
- `resize-window` drags the window's bottom-right quarter, so that quarter
  must be on the window's output before and after: a window whose
  bottom-right quarter is past the output's edge is refused until it is moved
  back, and a window cannot be grown from a corner that is not drawn. The
  error says so.
- An output disabled inside the session leaves the layout and the others
  close up: `status`, screenshots and input follow, and COSMIC moves its
  windows to an output that is left.
- The compositor must not render a disabled output. One that does logs a
  render failure in a tight loop once `WINIT-0` is disabled.
- The GPUI viewer was not exercised with more than one output.

## Desktop portal

`--portal` (MCP: `"portal":true`) runs a private PipeWire, WirePlumber,
xdg-permission-store, xdg-desktop-portal-cosmic and xdg-desktop-portal in the
workspace. Apps in the workspace then get `org.freedesktop.portal.Desktop`
with Screenshot, ScreenCast and RemoteDesktop, and `pipewire-0` in the
workspace runtime directory. Without `--portal` none of these run. `--portal`
with one output runs the installed compositor; only `--output` needs the
build described above.

```
agent-workspace-linux workspace start --ack-hidden-workspace --session cosmic \
  --width 1920 --height 1080 --scale 2 --output 1280x1920@1.5 --portal
```

Install pipewire, wireplumber and xdg-desktop-portal. The COSMIC backend is
found in `/usr/libexec` or `/usr/lib` with its `cosmic.portal`. Where the
distribution does not ship it, put a build of your choice in the same user
prefix (`libexec/xdg-desktop-portal-cosmic` and
`share/xdg-desktop-portal/portals/cosmic.portal`), or build a source directory
of your own into it:

```
COSMIC_PORTAL_SRC=/path/to/portal/source scripts/cosmic_extras.sh portal
```

`doctor` reports `ready_for_cosmic_portal` and names each missing part in
`cosmic_portal_blockers`.

The workspace session bus activates nothing, so the daemon starts each service
and stops them with the workspace. A killed daemon takes them along, and
`workspace cleanup` stops any that are left, from the record in
`portal-children.json`. Their logs are `portal-*.log` in the runtime
directory. All of them use the workspace's buses, runtime directory and private
XDG directories. PipeWire, WirePlumber, the permission store and the backend
also get a private `/dev` like the compositor's, and WirePlumber's audio,
Bluetooth and camera monitors are disabled: PipeWire lists no devices. The
frontend runs as a plain process because it identifies callers through
`/proc/PID/root`, which a user namespace may not open. Only `cosmic.portal` is
offered to it. Portal screenshots are written under `session-cache`.

The share and access dialogs are windows in the workspace. Answer them with
`workspace click`, or grant beforehand in the workspace's own permission
store, which the real one never sees:

```
eval "$(agent-workspace-linux workspace env --id ID --shell)"
store=org.freedesktop.impl.portal.PermissionStore
busctl --user call $store /org/freedesktop/impl/portal/PermissionStore $store \
  SetPermission sbssas screenshot true screenshot "" 1 yes
busctl --user call $store /org/freedesktop/impl/portal/PermissionStore $store \
  Set "sbsa{sas}v" screencast true "$(uuidgen)" 1 "" 1 yes \
  "(suv)" COSMIC 1 "(asas)" 2 WINIT-0 WINIT-1 0
```

The UUID is the restore token a client passes to `SelectSources`; the output
names in it are what gets shared. A token naming a missing output falls back
to the dialog.

Each ScreenCast stream has its output's logical position and its own pixel
size: `WINIT-0` at 0,0 with 1920x1080 and `WINIT-1` at 960,0 with 1280x1920
for the command above. RemoteDesktop absolute pointer coordinates are stream
pixels. The backend drops pointer events sent before its EI devices resume,
so a client should repeat the first motion briefly. Frames of `WINIT-0` carry
the winit flip only as PipeWire video-transform metadata.

`scripts/cosmic_outputs_smoke.py` checks two outputs on the host: layout,
screenshot size, a window moved down past the shorter output, resized over the
boundary, moved to the first output's edge, as near its right and bottom
edges as COSMIC places a window, and across, each compared with the
screenshot, a refused move nearer the edge that leaves the window alone, clicks and the pointer on both outputs including their last pixel
column and row, a refused start with other outputs, and, when the portal is
available, a ScreenCast of both outputs. It leaves no runtime directory, lock
or scratch file.

## Controls and coordinates

The backend uses COSMIC toplevel information and management, ext image-copy
capture, wlr output management, and COSMIC's private D-Bus EI input socket.
Capture uses shared memory and does not require a GPU. The compositor, its Weston parent and XWayland
load only Mesa's EGL vendor, so an installed NVIDIA driver is never used. Window identifiers are
COSMIC's stable foreign-toplevel identifiers. PID is unavailable from this
protocol and remains unset.

All public coordinates and screenshot dimensions are physical pixels.
EI pointer regions use logical coordinates. The adapter reads the compositor's
scale and converts input once. COSMIC's winit output uses a flipped capture
transform; screenshots and cursor observations are transformed back to the
same pixel grid. A client's buffer scale can be an integer even when COSMIC's
output scale is fractional. The client buffer scale is not used as the output
scale.

COSMIC has no direct window-position or window-size request. Move and resize
use the compositor's native Super plus left/right pointer gestures, then wait
for the requested geometry to be observed. Refused geometry returns an error.
Focus, minimize, show and close also wait for the resulting native state.
Raising a window uses COSMIC activation and also gives it keyboard focus.

## Compositor launch

Only `cosmic-comp` runs, not `cosmic-session`, panels or a settings daemon,
and no desktop portal unless `--portal` asks for one. COSMIC is started in its supported kiosk mode with an owned
workspace guard child. Kiosk mode disables configured shortcuts and their
configuration watcher. It does not turn every workspace application into a
fullscreen window.

The compositor's private mount namespace has a read-only PATH containing only an XWayland launcher and `xrdb`. Bubblewrap copies the workspace executable into a private read-only mount; changing the host file or its permissions cannot change that copy. This is an executable, not a shell script, so a noexec runtime mount cannot make COSMIC fall back to an unauthenticated server.
Smithay clears the XWayland environment except `PATH` and `XDG_RUNTIME_DIR`, so the launcher takes its configuration from a read-only descriptor reserved before Bubblewrap starts, not from the environment. The configuration must name the COSMIC backend. The launcher rejects `-ac` and `-auth` arguments, refuses an Xauthority file that is missing, empty, not owned by the workspace user or readable by others, and execs the resolved XWayland binary with `-auth` set to the workspace's private Xauthority file. Any failure stops XWayland; workspace start then fails because COSMIC publishes no display. There is no unauthenticated fallback. Both parent and child compositors receive a
private `/dev` with no input or DRM devices. There is no host PATH fallback. The private session bus has no
application activation services; the accessibility bus has only its registry.
The system bus is private and contains no activation services.

Apps connect to the compositor's own socket and run as the user, like apps in a
regular COSMIC session.

The current upstream spawn inventory is:

| Source | Spawn | Restriction |
| --- | --- | --- |
| `src/lib.rs` | Kiosk child | Exact workspace executable and internal guard entrypoint |
| `src/xwayland.rs` | XWayland and xrdb | Exact private PATH entries; Xauthority enforced by wrapper |
| `src/systemd.rs` | systemctl | Absent from private PATH; no host bus |
| `src/input/actions.rs` | `/bin/sh -c` for configured actions | Kiosk mode removes actions and disables their watcher |
| `src/shell/zoom.rs` | `cosmic-settings accessibility-magnifier` | Hardcoded name absent from private PATH |

## Renderer errors during screen capture

`cosmic.log` records EGL errors for each screen capture. They come from the
upstream winit backend and recover within the same frame. Acceptance checks
their exact signature and count, and fails on any other compositor error.

For an output capture, COSMIC binds the window surface, renders, then copies
the frame into the capture buffer from inside `render_output`. That copy binds
an offscreen texture, which makes the EGL context current without a surface.
The following swap then fails with `EGL_BAD_SURFACE`, because Mesa requires
the surface to be the current draw surface (`eglapi.c`). Smithay swaps with
`eglSwapBuffersWithDamageKHR` when the frame has damage and with
`eglSwapBuffers` otherwise, so the log names either call. Smithay
answers `EGL_BAD_SURFACE` by creating a new window surface before destroying
the old one. Mesa refuses a second surface on the same `wl_egl_window` with
`EGL_BAD_ALLOC` (`platform_wayland.c`), so the old surface stays in place.
COSMIC logs `Failed to render frame` and immediately renders again. The retry's
buffer-age query fails with `EGL_BAD_SURFACE` for the same reason (`eglsurface.c`),
which only forces a full repaint. Its bind restores the surface and the swap succeeds.
Window captures render offscreen between frames, so they cause only that
buffer-age error on the next frame. The `Erroneous EGL call didn't set EGLError`
warning at startup and at each capture is the probe for a DRM device, which
software rendering does not have.

Evidence from Mesa 26.0.8, Weston 14.0.2 and cosmic-comp 8cb1802:

- Errors appear only during captures. Idle time, typing, pointer input, moves
  and resizes log none. Each output capture logs one failed swap, and each window capture logs one buffer-age error.
- With Wayland client tracing, the parent received the retried frame 4 to 20 ms
  after each failed swap. Frame intervals stayed between 22.9 and 28.4 ms around
  failures, against a 25.4 ms median, so no frame was skipped.
- Captured pixels come from the rendered frame before the swap. Acceptance
  locates the native widgets from those captures and verifies their effects.

The upstream fix is to make the window surface current again before `submit`
in `src/backend/winit.rs`, and to query buffer age after `bind`.

Upstream sources:
[backend selection](https://github.com/pop-os/cosmic-comp/blob/8cb1802caada438bb5cc7670dfabdaca5fad0502/src/backend/mod.rs),
[winit output](https://github.com/pop-os/cosmic-comp/blob/8cb1802caada438bb5cc7670dfabdaca5fad0502/src/backend/winit.rs),
[kiosk shortcut handling](https://github.com/pop-os/cosmic-comp/blob/8cb1802caada438bb5cc7670dfabdaca5fad0502/src/config/mod.rs),
[EI API](https://github.com/pop-os/cosmic-comp/blob/8cb1802caada438bb5cc7670dfabdaca5fad0502/src/dbus/ei.rs).

## Container testing

`scripts/cosmic_probe.sh` runs acceptance in a container as an unprivileged user
with no capabilities, devices, network or host display. Docker masks parts of
`/proc`, which stops Bubblewrap from mounting the fresh procfs of the
compositor's private namespace. The probe sets `--security-opt systempaths=unconfined` for that reason.
It does not grant the container any capability.
