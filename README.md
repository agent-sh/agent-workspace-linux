<h1 align="center">agent-workspace-linux</h1>

<p align="center">
  <a href="https://github.com/agent-sh/agent-workspace-linux/actions/workflows/ci.yml"><img src="https://github.com/agent-sh/agent-workspace-linux/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/agent-sh/agent-workspace-linux/releases/latest"><img src="https://img.shields.io/github/v/release/agent-sh/agent-workspace-linux?label=release&color=blue" alt="Release"></a>
  <a href="https://www.npmjs.com/package/@avifen/agent-workspace-linux"><img src="https://img.shields.io/npm/v/@avifen/agent-workspace-linux?label=npm&color=blue" alt="npm"></a>
  <img src="https://img.shields.io/badge/platform-Linux-informational" alt="Platform: Linux">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="License: MIT"></a>
</p>

<p align="center"><b>A hidden Linux desktop that an AI agent controls over MCP.</b><br>Your mouse, keyboard, focus and browser stay yours.</p>

<p align="center">
  <img src="assets/backends.png" width="900" alt="Six hidden workspaces side by side: X11, i3, KWin, GNOME, Hyprland and COSMIC, each running a text editor that the agent typed into.">
</p>
<p align="center"><sub>One agent, six hidden desktops. Each tile is a real workspace on one machine, captured by the agent itself.</sub></p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#desktop-backends">Backends</a> ·
  <a href="#browser-automation">Browser</a> ·
  <a href="#batches-recipes-and-accessibility">Recipes</a> ·
  <a href="#security-model">Security</a> ·
  <a href="#limitations">Limitations</a> ·
  <a href="#docs">Docs</a>
</p>

> Running open models for your company? [**Tiyuvta**](https://tiyuvta.ai/services/) helps with model choice, deployment and optimization, and fine-tuning on your hardware or cloud account.

<p align="center">
  <a href="https://github.com/sponsors/avifenesh"><img src="https://img.shields.io/badge/Sponsor-%E2%9D%A4-db61a2?style=for-the-badge&logo=githubsponsors&logoColor=white" alt="Sponsor"></a>
</p>
<p align="center"><b>Built and maintained with a lot of agent tokens and hours. If it saves you time, <a href="https://github.com/sponsors/avifenesh">sponsoring</a> helps keep it going.</b></p>

Agents that "use a computer" usually take over *your* screen. They move your mouse, steal focus and drive your logged-in browser. `agent-workspace-linux` gives the agent its **own** desktop: a private X11 or native Wayland display with its own window manager or compositor, apps, clipboard and browser, on any of [six backends](#desktop-backends). The agent launches apps, types, clicks, takes screenshots and browses there. You watch, pause or stop it from a small floating viewer. It speaks [MCP](https://modelcontextprotocol.io) over stdio, so it works with Claude Code, Codex and other MCP hosts.

## Why this project

| Use case | When |
|---|---|
| **GUI and web QA** | An agent must test an app or website without hijacking your desktop or Chrome session. |
| **Background browsing** | Web or shopping tasks run in a browser you can watch and stop, on a throwaway profile or your own logins. |
| **Clean desktops** | You need a fresh Linux desktop to run, screenshot and inspect an app, then tear it down. |
| **Unattended agents** | A long-running or headless agent needs a desktop of its own. |

This is not a tool for driving your actual desktop. For that, use its sibling [computer-use-linux](https://github.com/agent-sh/computer-use-linux). The two complement each other.

## Install

**1. System packages.** These cover the default X11 backend:

```bash
sudo apt install xvfb openbox xdotool xauth x11-utils imagemagick xclip \
    dbus-daemon pkg-config libxkbcommon-x11-dev
```

Other backends need [their own packages](#backend-packages).

**2. The binary.** The npm package is `@avifen/agent-workspace-linux`; `@agent-sh/agent-workspace-linux` stays at 0.6.4 and gets no further releases for now. You can also use the prebuilt binary from [GitHub Releases](https://github.com/agent-sh/agent-workspace-linux/releases/latest) or build the tagged source, which needs Rust 1.100 or newer.

```bash
# Install the binary and bundled skill from the release source
git clone --branch v0.8.3 --depth 1 https://github.com/agent-sh/agent-workspace-linux
(cd agent-workspace-linux && ./install.sh)

# Or install just the binary with Cargo
cargo install --locked --root "$HOME/.local" --git https://github.com/agent-sh/agent-workspace-linux --tag v0.8.3 agent-workspace-linux

# Or npm: an install script downloads the prebuilt binary and checks its sha256.
# npm 12 blocks install scripts unless they are allowed; older versions accept the option too.
# If you have the old package, remove it first: npm uninstall -g @agent-sh/agent-workspace-linux
npm install -g --allow-scripts=@avifen/agent-workspace-linux @avifen/agent-workspace-linux
```

Prebuilt `x86_64` and `aarch64` binaries with `.sha256` sidecars are on [GitHub Releases](https://github.com/agent-sh/agent-workspace-linux/releases/latest). Verify with `sha256sum -c`, `chmod +x`, and put the binary on your `PATH`.
Starting with v0.6.5, both binaries are built on Ubuntu 24.04 (glibc 2.39) and tested on Debian 13.

**3. Register the MCP server.** Run `command -v agent-workspace-linux` and use its absolute path as `command` in your host’s `.mcp.json`. For example:

```json
{
  "mcpServers": {
    "agent-workspace-linux": {
      "command": "/home/YOU/.local/bin/agent-workspace-linux",
      "args": ["mcp"]
    }
  }
}
```

<details>
<summary><b>install.sh flags and Codex setup</b></summary>

<br>

`./install.sh` installs the skill to `~/.codex/skills/` by default. Codex MCP registration is opt-in: use `--codex-configure` only for generic MCP-host workflows. In Codex for Linux, use the dedicated **Agent Workspaces** feature page to configure the backend and permission ceiling, so the generic MCP settings pages stay clean. If an older install still appears there, run `./install.sh --clean-codex-config` to remove the stale server and tool tables.

Other flags: `--permissions`, `--skills-dir`, `--no-skill`, `--dry-run`. See [`install.sh --help`](install.sh).

With cargo or a prebuilt binary, copy `skills/agent-workspace-linux/` into your skills directory if you want the bundled skill.

</details>

## Quick start

```bash
# 1. What can this machine run? (dependencies, displays, backends)
agent-workspace-linux doctor

# 2. Preview a workspace without creating anything
agent-workspace-linux workspace start --dry-run

# 3. Create the hidden workspace (explicit acknowledgement required)
agent-workspace-linux workspace start --ack-hidden-workspace --purpose "QA run"

# 4. Watch it in the floating viewer
agent-workspace-linux viewer

# 5. Launch an app, look at it, stop the workspace
agent-workspace-linux workspace launch --name editor -- xterm
agent-workspace-linux workspace observe --screenshot --output /tmp/ws.png
agent-workspace-linux workspace stop
```

Through an MCP host you don't run these by hand. The agent calls the matching tools, routed by the [bundled skill](#the-skill).

Use `--id NAME` to name a workspace. The name `viewers` is reserved for the shared viewer registry and is excluded from workspace listing and stale cleanup.

## Desktop backends

Choose a backend with `--session` on `workspace start` and `workspace open-profile`, or with `"session": {"backend":"hyprland"}` in MCP calls and saved profiles. Explicit CLI or MCP input overrides the profile. With neither, the workspace uses X11.

Choose GNOME 46 independently of your host's GNOME version:

```bash
agent-workspace-linux runtime prepare --backend gnome --version 46
agent-workspace-linux workspace start --ack-hidden-workspace --id gnome46 \
  --session gnome --session-version 46 --scale 1.25 --width 1600 --height 1000
```

The prepared runtime uses Ubuntu 24.04's GNOME and Mutter packages. Preparing it requires Docker; starting it requires bubblewrap with overlay support. Preparation downloads the packages once. Startup uses the cached runtime and never downloads or substitutes another version. The host desktop and system packages stay unchanged.

Use `"session":{"backend":"gnome","version":"46","scale":1.25}` through MCP or in a saved profile. Omit `version`, or pass `--session-version host`, to use host packages. `runtime list` and the doctor's `session_runtimes` field show availability and the installed version. GNOME 46 is the only prepared entry; other versions can be added when needed.

The selected runtime supplies system programs and libraries. Your home directory and the workspace's private runtime remain accessible. Display sockets and session buses are private. This QA runtime does not relay the host session bus, keyring, SSH/GPG agents, dconf or sound. Use the host runtime for those services. The writable image layer and its temporary files are removed after shutdown. After an interrupted supervisor, stale cleanup removes abandoned layers once their processes have stopped. The prepared image stays cached for reuse.

| Backend | `--session` | What runs | Scale | GPU |
|---|---|---|---|---|
| **X11** (default) | `x11` | Xvfb + Openbox | 1 | none |
| **i3** | `i3` | Xvfb + i3 | 1 | none |
| **KWin** | `kwin` | KWin 6.6+ virtual Wayland compositor | fractional | render node |
| **GNOME** | `gnome` | GNOME 46 in a prepared runtime, or host Shell 48 through 51 with Mutter | fractional | optional render node on host, software in prepared runtime |
| **Hyprland** | `hyprland` | Hyprland 0.53 on a private KWin renderer | fractional | render node |
| **COSMIC** | `cosmic` | `cosmic-comp` under a headless Weston parent | fractional | none |

`doctor` reports `ready_for_<backend>_workspace` for each one and lists anything missing.

### Backend packages

Extra packages on top of the [X11 set](#install), for Ubuntu 26.04:

| Backend | Packages |
|---|---|
| i3 | `i3-wm` |
| KWin | `kwin-wayland kwin-common libkscreen-bin libkf6service-bin wl-clipboard xwayland` |
| GNOME | `gnome-shell xwayland libglib2.0-bin bubblewrap` |
| Hyprland | `hyprland kwin-wayland xwayland grim wtype wl-clipboard bubblewrap` |
| COSMIC | `weston xwayland x11-xserver-utils wl-clipboard bubblewrap`, plus `cosmic-comp` (below) |

"Render node" means your user can read and write a `/dev/dri/renderD*` device, usually through the `render` group. On a host with an NVIDIA GPU and another GPU, Hyprland renders on the other one.

<details>
<summary><b>Installing cosmic-comp on Ubuntu</b></summary>

<br>

Ubuntu does not package `cosmic-comp`. Install the Pop!_OS build that the COSMIC probe pins, with its `libdisplay-info1` dependency:

```bash
curl -fLO https://apt.pop-os.org/release/pool/noble/cosmic-comp/8cb1802caada438bb5cc7670dfabdaca5fad0502/cosmic-comp_0.1~1792508925~24.04~8cb1802_amd64.deb
curl -fLO https://archive.ubuntu.com/ubuntu/pool/universe/libd/libdisplay-info/libdisplay-info1_0.1.1-2build1_amd64.deb
cat > cosmic.sha256 <<'EOF'
f493771502e56245158906e92b4da0b5a7f0bc2fb1926f3feb81d6294541b427  cosmic-comp_0.1~1792508925~24.04~8cb1802_amd64.deb
a3bfce18d53aa9d635d899f1f555e84bbbf2c859d80cef3b4eb1c36b2c772026  libdisplay-info1_0.1.1-2build1_amd64.deb
EOF
# Installs only when both checksums match
sha256sum -c cosmic.sha256 && sudo apt install \
    ./cosmic-comp_0.1~1792508925~24.04~8cb1802_amd64.deb ./libdisplay-info1_0.1.1-2build1_amd64.deb
```

</details>

### Scale and coordinates

Use `--scale 1.5` (or `"scale":1.5` in a profile or MCP `session`) on KWin, GNOME, Hyprland or COSMIC for a 150% output. On every native Wayland backend, width, height, window geometry and pointer coordinates are screenshot pixels:

- **KWin** converts between those pixels and its logical coordinates. It aligns output sizes to logical pixels; status reports the effective size.
- **GNOME, Hyprland and COSMIC** use physical pixels throughout, including at fractional scales.

Apps use native Wayland by default. Rootless XWayland stays available for legacy clients. The viewer, IPC, permission ceiling and Chrome profile import rules are the same on every backend.

### Backend notes

<details>
<summary><b>KWin</b></summary>

<br>

KWin runs as a native Wayland virtual compositor, with no Xvfb underneath. Each workspace owns its Wayland socket, session D-Bus, settings, input and clipboard. This is KWin, not the full Plasma shell.

</details>

<details>
<summary><b>GNOME</b></summary>

<br>

GNOME Shell and Mutter run on a private headless output. Host Shell 48 through 51 can use an accessible DRM render node and use software rendering without one. The prepared GNOME 46 runtime uses software rendering. On distributions that use Glycin for PNG encoding, bubblewrap needs permission to create a user namespace for screenshots.

```bash
agent-workspace-linux workspace start --ack-hidden-workspace \
    --session gnome --scale 1.5 --width 1200 --height 900
```

- **Scale.** Mutter validates scale against the physical output mode: 1200x900 supports 150%, 960x720 does not. Unsupported combinations fail at startup. GTK clients may use a larger integer buffer scale on fractional outputs.
- **Text input.** Native Unicode text needs a focused Wayland text-input field. A request that cannot be typed in full is rejected before any key is sent. Legacy editable fields (GTK, Qt, Chromium, Firefox, Electron) use the private accessibility bus, with client PID, focus, caret, selection and text readback checks. Older GTK fields also use a native GTK character commit to place the caret. This keeps the workspace clipboard intact. Unsupported legacy fields report an error.
- **xterm.** Text goes through PRIMARY and xterm's Shift+Insert binding. A short-lived X client owns PRIMARY, serves the text once to that xterm only, then exits and leaves PRIMARY empty. CLIPBOARD is not touched.
- **Screenshots.** Window screenshots paint the window offscreen and do not change focus or stacking.
- **Locked-down shell.** The session has private session and accessibility buses and an empty system bus. A bundled Shell extension exposes fixed controls only to the workspace daemon. The overview, run dialog, settings launchers and unrelated extensions are disabled, and Shell Eval and extension installation are denied on its bus.

</details>

<details>
<summary><b>Hyprland</b></summary>

<br>

Hyprland runs on a private KWin renderer with a separate headless output, native toplevel capture and authenticated XWayland. See [the Hyprland guide](docs/hyprland.md).

</details>

<details>
<summary><b>COSMIC</b></summary>

<br>

`cosmic-comp` runs under a software-only Weston headless parent, with no host display, input device or GPU. It supports fractional scaling and authenticated XWayland clients. Two extras are opt-in. `--output WIDTHxHEIGHT@SCALE` adds outputs with their own size and scale; it needs a cosmic-comp build with offscreen winit outputs, which this repository does not contain, distribute or point to: you choose and supply the compositor binary, or a source directory for `scripts/cosmic_extras.sh` to build. `--portal` runs a private PipeWire and xdg-desktop-portal in the workspace with the installed compositor; where the distribution does not ship xdg-desktop-portal-cosmic, the same script builds a source directory you supply. `doctor` reports what either lacks. See [the COSMIC guide](docs/native-cosmic.md).

</details>

<details>
<summary><b>i3</b></summary>

<br>

A private Xvfb display with i3 at scale 1. The private i3 config has no launcher bindings, bar or startup commands. Moving or resizing a tiled window makes it floating. Minimize uses the i3 scratchpad; show returns the window to the current workspace. Window capture leaves focus unchanged.

</details>

## Browser automation

Browser commands need a workspace-owned Chrome with loopback DevTools. `open-browser` launches one with the right flags:

```bash
# Launch workspace-owned Chrome (--dry-run prints the argv first)
agent-workspace-linux workspace open-browser --dry-run
agent-workspace-linux workspace open-browser "http://127.0.0.1:8111"

# Drive it; the URL is positional
agent-workspace-linux workspace browser-navigate "http://127.0.0.1:8111/page" --wait-ms 1500
agent-workspace-linux workspace browser-snapshot --max-text-chars 2000
```

`browser-navigate` and `browser-click` re-read the page after acting, so `target.url` and `target.title` describe the page you landed on. If that refresh fails, the response carries a warning rather than stale metadata.

Over MCP, `workspace_browser_snapshot` also lists the page's fields and buttons, each with a CSS selector that matches it and only it. `workspace_browser_type` types into one of them, or into the focused field, with `clear` and `submit` (Enter, pressed once; `form_submit_fallback=true` submits the form itself only when Enter provably did nothing). `workspace_browser_screenshot` captures the page through DevTools as an MCP image and a PNG path; `full_page=true` captures the whole page and `max_width` scales it down. Browser tools without `target_id`, `title_contains` or `url_contains` act on the page the workspace used or opened last.

<details>
<summary><b>Attaching your own CDP client</b></summary>

<br>

DevTools binds to an ephemeral loopback port, and Chrome rejects WebSocket upgrades whose `Origin` is not allow-listed, port included. No static `--remote-allow-origins` value can match (`*` would, but it disables that CSRF protection). Omit the `Origin` header instead:

```python
ws = websocket.create_connection(ws_debugger_url, suppress_origin=True)
```

</details>

## Batches, recipes and accessibility

These tools are MCP-only and use the same step and recipe format as [agent-workspace-windows](https://github.com/agent-sh/agent-workspace-windows) and [agent-workspace-macos](https://github.com/agent-sh/agent-workspace-macos), so a recipe book moves between them.

- **`workspace_batch`** runs a list of steps in one call and returns one screenshot at the end, as an MCP image and as a PNG path. Steps are objects such as `{"action":"click","x":412,"y":96}`, `{"action":"key","key":"s","modifiers":"ctrl"}`, `{"action":"type","text":"..."}`, `{"action":"wait_window","title_contains":"Save"}`, `{"action":"launch","command":"galculator","name":"calc","wait_window":true}`, `{"action":"ui_invoke","name":"OK"}` or `{"action":"browser_type","selector":"#q","text":"...","submit":true}`. Browser steps are `open_browser`, `browser_navigate`, `browser_click`, `browser_type`, `browser_snapshot` and `browser_screenshot`. Each result has its own time in ms. With `ui_changes=true` the result also lists what the steps changed in the accessibility trees (see below). The batch stops at the first failing step unless `stop_on_error=false`, and before the next step when live control leaves active. Launch steps obey the app allowlist.
- **Recipes** are batches that worked, saved as JSON with `{{params}}`: `recipe_list`, `recipe_get`, `recipe_save`, `recipe_run` and `recipe_delete` (`confirm=true`). `recipe_save` takes `steps`, or `from_events_since` to keep every step that succeeded after an event sequence, such as the `events_since` a batch returns. Window ids, pids, generated app ids and page target ids are stripped on save. A step that named its window only by such ids is logged with the window's class, plus the stable part of its title (unsaved markers, counters, "(Draft)" and paths removed) when class and that part pick out one window, so two windows of one app stay apart; when the title has no part that does, the class alone is kept. `recipe_run` fills each `{{name}}` in one pass, counts runs, fails and fails in a row, and says how to repair a recipe that failed. The book is `~/.local/share/agent-workspace-linux/recipes`, or `AGENT_WORKSPACE_RECIPES`.
- **Accessibility**: `workspace_ui_tree`, `workspace_ui_find` (name, name_contains, role, automation_id, index), `workspace_ui_read`, `workspace_ui_invoke` (the default action) and `workspace_ui_set_value` (text or number, read back). They use AT-SPI on the workspace's own accessibility bus, never your desktop's. Every backend starts that bus, so GTK 3, GTK 4 and Qt apps launched into the workspace expose their trees. xterm and other plain X11 apps have none; use clicks and keys there.
  The bus needs the AT-SPI registry from `at-spi2-core`. Its service file is looked up as `dbus-1/accessibility-services/org.a11y.atspi.Registry.service` in `/usr/share`, then in each `XDG_DATA_DIRS` directory. Packagers for other layouts, such as NixOS, can set `AGENT_WORKSPACE_ATSPI_REGISTRY` to the full path of that file in the environment of the MCP server or the binary's wrapper. Without a registry the workspace still starts, `doctor` reports `runtime.accessibility`, and the workspace status carries an `accessibility_warning` that names the paths tried.
- **`ui_changes`** in a batch result comes from reading the same trees before the first step and 0.3 s after the last one, for example `[{"window":"galculator","changed":[{"role":"text","name":"","text":["0","12"]}]}]`. Each window has `opened` or `closed`, the elements that `appeared` or are `gone`, and those that `changed`, with each changed field as `[before, after]`. With `screenshot=false` this is often enough to plan the next batch. It does not show drawings, the order of rows, moved focus, apps without a tree, or anything that happens later: end the batch with `ui_wait` or `wait_window` for a slow result. A window with hundreds of rows takes seconds to read, and more than 4,000 elements or 1,000,000 characters of text give `ui_changes_error` instead. Password fields are left out, except GTK 4 fields that only hide their text, such as a `Gtk.Entry`: GTK reports them as plain text fields, so their text is listed when it changes.

Every batch and recipe step is logged as a `step` event. Its typed, pasted or set text is left out unless the batch has `recordable=true`. `recipe_save` turns text it did not log into required params (`text_1`, `text_2`, ...).

| | Linux | [Windows](https://github.com/agent-sh/agent-workspace-windows) | [macOS](https://github.com/agent-sh/agent-workspace-macos) |
|---|---|---|---|
| Hidden desktop | Xvfb or a private Wayland compositor, six backends | A second Windows desktop | A virtual display |
| Batches with one screenshot | `workspace_batch` | `workspace_batch` | `workspace_batch` |
| Recipe book (same JSON) | `recipe_*` | `recipe_*` | `recipe_*` |
| Accessibility | AT-SPI: `workspace_ui_*` | UI Automation: `workspace_ui_*` | AX: `workspace_ui_*` |
| Workspace-owned browser | Chrome/Chromium over DevTools: open, navigate, snapshot, click, type, screenshot, search results | Chrome or Edge over DevTools | Chrome over DevTools |
| Live viewer with pause and stop | GPUI viewer | Viewer window | Viewer window |
| App allowlist | `--permissions` | Permissions file | Allow list |
| Guides (skills served over MCP) | `guide_list`, `guide_read`; this skill built in | `guide_list`, `guide_read` | Bundled skill |

## Security model

The workspace is not a sandbox. Apps launched in it run as you, with your files and network. Host runtimes also relay your keyring and SSH agent; prepared GNOME 46 does not relay host session services. Only their windows stay in the workspace. An agent acting there acts for you, so the controls decide what it may do, not what it can reach.

### What decides what an agent does

| Control | Who sets it | What it does |
|---|---|---|
| **Your agent host** (Claude Code, Codex, ...) | You | Approves tool calls in its own flow. Every tool is marked read-only, write, destructive or open-world in its MCP annotations and in `mcp_action_catalog`, so the host can ask before the risky ones. Starting a hidden workspace needs one explicit acknowledgement. |
| **App allowlist** (`--permissions file.json` or `AGENT_WORKSPACE_PERMISSIONS`) | You or the operator who launched the MCP | Limits which programs agents may launch, enforced at the MCP front end and the daemon's socket for the life of the MCP process. |
| **Live viewer control** (pause, read-only, stop) | The human watching | Stops or freezes the agent at any time. If the daemon cannot read the shared control state, mutating calls fail closed. |
| **Workspace vs. desktop** | The runtime | Input, screenshots, windows, clipboard and browser control target the workspace only, never your desktop or your host Chrome. Leakage onto your desktop is a reportable bug. |

### What a workspace app gets

- **Your session (host runtimes).** Your home, config and data directories, network, SSH and GPG agents, sound, your settings (dconf) and your keyring: the workspace relays the Secret Service, KWallet and dconf from your session bus, so Chrome on your profile has your saved logins.
- **The workspace's display and bus.** A private display and its own session bus, so a single-instance app opens its window in the workspace, not on your desktop.

See [docs/permission-model.md](docs/permission-model.md) and [SECURITY.md](SECURITY.md).

### Cleanup

Managed terminal sessions end when their workspace stops, even after the terminal window has closed. Stale cleanup uses the saved launch and session identity. Verified terminal cleanup uses Linux pidfds; older kernels without `SO_PEERPIDFD` use `pidfd_open` with process, session and exact socket-argument checks. If ownership cannot be verified, stop and cleanup keep the runtime and report an error instead of signaling an unrelated process.

An empty workspace stops itself. When nothing has been running in it for 30 minutes, the daemon ends and takes its display, window manager and session bus with it, so an abandoned `workspace start` does not hold memory for the rest of the day. A workspace with an app still running is never stopped this way, however idle that app is. That includes background jobs whose launcher has exited, detached managed terminals and minimized application windows. Set `AGENT_WORKSPACE_EMPTY_TIMEOUT_SECONDS` to a whole number of seconds to change the timeout. `0` keeps empty workspaces alive. An invalid value stops startup with an error.

A stopped workspace keeps its runtime directory, so its logs, events and last screenshot stay readable afterwards, and the folder leaves on its own only when the runtime directory is cleaned on reboot. Pass `--clean-after SECONDS` to `workspace start` or `workspace open-profile` to remove that directory after the workspace stops, without pressing anything: `0` removes it as soon as the workspace stops, and `-1`, the default, keeps it. A workspace that was started again before the delay ends is left alone.

## Core concepts

| Concept | What it is |
|---|---|
| **Hidden workspace** | A private X11 or Wayland display, window manager or compositor, and control socket. Apps launched into it attach to that display, not your session. Creating one needs `--ack-hidden-workspace`, so it is never silent. |
| **Permission ceiling** | Optional JSON app allowlist (`apps.allow`), enforced for the life of the MCP process. |
| **Profiles** | Reusable workspace definitions: backend, size, working directory, environment, setup commands, startup apps. Start from `profile template project-dev`, `chrome` or `browser-session`. |
| **Viewer** | A small GPUI window with workspace state, a live screen view and pause, read-only and stop controls. Not always-on-top by default. |
| **Workspace browser** | Workspace-owned Chrome or Chromium over a loopback DevTools endpoint, so automation never attaches to your host Chrome. |

## The skill

The MCP exposes 97 tools. To keep them out of the agent's context, it ships a skill at [`skills/agent-workspace-linux/SKILL.md`](skills/agent-workspace-linux/SKILL.md). Only its short description stays loaded. When a task needs a background desktop or browser, the agent reads the skill, which routes it through the phases (orient, start, observe, act, stop) and loads tool schemas on demand.

`./install.sh` installs it to `~/.codex/skills/`. Use `--skills-dir ~/.claude/skills` for Claude. Hosts that cannot install skills can read it, and any guides you put in `~/.local/share/agent-workspace-linux/guides/<name>/SKILL.md` (or `AGENT_WORKSPACE_GUIDES`), with `guide_list` and `guide_read`.

## Features

- Hidden X11 or native Wayland workspaces on six backends, with window listing, screenshots, keyboard and mouse input, clipboard and per-app logs, all scoped to the workspace.
- Apps that act as you: your files, network, keyring and SSH agent, with windows kept in the workspace. Prepared GNOME 46 shares files and network but does not relay host session services.
- Read-only, write and destructive marks on every tool, and an optional daemon-enforced app allowlist.
- Workspace-owned browser control over loopback CDP: discover targets, read pages, navigate, extract results.
- Batches of steps with one screenshot, a recipe book of jobs that worked, and AT-SPI accessibility for GTK and Qt apps, all inside the workspace.
- A native floating viewer with live pause, read-only and stop.
- Saved profiles with setup and startup commands.
- A bundled skill for low-context, on-demand tool use.

## Limitations

- **Linux only.** The viewer is validated on X11 and XWayland; native Wayland support is still maturing.
- **Pre-1.0.** Interfaces and tool schemas can change between versions.
- **Not a sandbox.** Workspace apps run as you. Do not launch code you would not run yourself.
- **One instance per profile.** An app that keeps one process per profile hands a second launch to the one already running, and the window opens there. A Chromium browser launched without `--user-data-dir` while it runs on your desktop is refused for that reason. Electron apps such as Slack can do the same: start them in the workspace only when they are not open on your desktop.
- **Single-user trust model.** The control socket is a same-uid Unix socket (mode 0600), with no cross-user protection by design.
- **Live viewer control is not the hard boundary.** The app allowlist is. Unreadable live-control state fails closed for mutating daemon IPC.

## Validation

Each native backend has a disposable Ubuntu 26.04 acceptance probe. Build the binary, then run the script; each prints its artifact directory and returns nonzero on failure.

| Script | What it checks |
|---|---|
| `scripts/gnome_probe.sh` | Real GTK input at 100% and 150%, clipboard, window operations, physical screenshot sizes, MCP and viewer IPC, private-bus restrictions, managed terminal cleanup, native and XWayland apps. Verifies Mutter's renderer with software by default. Set `GNOME_PROBE_RENDER_NODE` to one device for hardware acceleration. `GNOME_PROBE_BASE_IMAGE` selects the distribution, and `GNOME_PROBE_BIN` and `GNOME_PROBE_ARTIFACT_DIR` select the binary and output directory. |
| `scripts/kwin_probe.sh` | Actual 100% and 150% scaling, native Qt input and capture, GTK/Qt button presses, releases and activation through CLI/MCP, drag and wheel delivery, MCP startup, viewer frames, denied desktop-service activation, a managed terminal. One DRM render node, no host display, input device or session runtime. |
| `scripts/kwin_cul_probe.sh` | computer-use-linux against the same KWin desktop: AT-SPI activation, global logical-coordinate clicks and client-local element fallback on a Qt window at 150%. Set `KWIN_PROBE_BIN` and `COMPUTER_USE_LINUX_BIN`. |
| `scripts/hyprland_probe.sh` | See [the Hyprland guide](docs/hyprland.md). |
| `scripts/cosmic_probe.sh` | See [the COSMIC guide](docs/native-cosmic.md). |
| `scripts/cosmic_outputs_smoke.py` | Two COSMIC outputs and the private portal, on the host. See [the COSMIC guide](docs/native-cosmic.md). |
| `scripts/i3_smoke.py` | The real private i3 session and its apps. Set `AGENT_WORKSPACE_BIN`. |

Portal consent in the computer-use-linux probe applies only to the disposable workspace.

<details>
<summary><b>Real-profile browser-session dogfood</b></summary>

<br>

For Slack or GitHub account-session validation, the only human step is approving the Chrome or Chromium user-data directory:

```sh
node scripts/mcp_real_profile_browser_session_dogfood.js \
  --approved-user-data-dir ~/.config/google-chrome \
  --site github
```

The helper refuses obvious active-profile hazards, copies the approved profile to a disposable directory, launches the `browser-session` template through the MCP and proves the logged-in page with workspace browser tools, not the host Chrome bridge. Use `--site slack` for Slack, set `BROWSER_BIN=chromium` when needed, and add `--expect-text` for account-specific page text.

</details>

## Docs

- [Permission boundary](docs/permission-model.md): the authority model.
- [Hyprland backend](docs/hyprland.md) and [COSMIC backend](docs/native-cosmic.md): dependencies, internals and probes.
- [GPUI viewer direction](docs/gpui-viewer-direction.md): the visible control surface.
- [SECURITY.md](SECURITY.md): trust model and vulnerability reports.

## Related

[computer-use-linux](https://github.com/agent-sh/computer-use-linux) drives the **user's real** Linux desktop. It is the inverse of this project: it automates the desktop you are on, while `agent-workspace-linux` gives the agent a separate one in the background. Use them together.

## Contributing

Build with `cargo build --locked`. Before pushing, run `cargo fmt --check`, `cargo clippy --locked -- -D warnings`, `cargo nextest run --locked`, `git diff --check` and, for runtime changes, `scripts/integration_smoke.sh`. `cargo test --locked` remains supported. See [CONTRIBUTING.md](CONTRIBUTING.md) and [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).

## License

[MIT](LICENSE) © Avi Fenesh
