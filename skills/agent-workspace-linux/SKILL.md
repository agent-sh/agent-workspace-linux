---
name: agent-workspace-linux
description: "Use when a task needs a hidden Linux desktop running in the background or a workspace-owned browser: GUI app QA, web/browser/shopping automation, app observation, or stale workspace cleanup. Routes agent-workspace-linux MCP tools on demand. Does NOT apply to host desktop/Chrome control, generic MCP setup, or pure code/file edits."
---

# agent-workspace-linux

Drive an agent-owned Linux desktop and workspace-owned browser in the
background through the `agent-workspace-linux` MCP server. The workspace runs
apps, browser automation, screenshots, clipboard, and input inside its own
hidden display, never the user's real desktop, focus, or host Chrome.

It is not a sandbox. Apps you launch there run as the user, with the user's
files and network. Host runtimes also relay the keyring and SSH agent; prepared
GNOME 46 does not relay host session services. A `git push`, a sent message or a file
deleted from a workspace terminal is real. Act as carefully as on the user's
own machine. Launch Chrome through `workspace_open_browser` or with `--user-data-dir`: a plain launch would hand off to the user's running browser and is refused.

This skill is the lightweight entry point. The MCP exposes many tools; do not
load, list, or paste them all up front. Route by phase and ask the host to load
only the tool schemas needed for the next action.

## Critical Boundaries

### Use the dedicated Codex for Linux feature page for setup
Codex for Linux owns Agent Workspace setup through the **Agent Workspaces** page:
binary path, page-authored permission rules, permission file mutation,
Reconnect/Smoke test, profile creation, workspace start/stop, and viewer launch.
Do not send users to generic MCP settings, general configuration pages, or
`~/.codex/config.toml` for normal Codex for Linux setup.

Skip unless: the host is Codex for Linux and the task is setup, permission
changes, reconnect/restart, or the workspace tools are unavailable.

### Keep tools progressive
The bundled installer is skill-first. `./install.sh` installs this skill under
`~/.codex/skills` by default and leaves generic Codex MCP config untouched
unless the user explicitly chooses `--codex-configure` or `--permissions`.
For migration only, `./install.sh --clean-codex-config` removes stale generic
Codex MCP entries left by older installs; restart or reconnect Codex afterward.

Skip unless: the user asks how to install/register the backend or why the tool
family should not be loaded at startup.

### Never target the host desktop
Use this skill only for the hidden workspace. For the user's real Linux desktop,
real Chrome profile, existing tabs, or host focus/mouse/keyboard, use the
appropriate host-desktop or browser tool instead.

Skip unless: the requested action can run inside the workspace display
or workspace-owned browser.

## When To Use

- GUI app QA in a throwaway desktop.
- Browser/web/shopping automation that must not hijack host Chrome.
- Observation of workspace windows, logs, events, screenshots, or artifacts.
- Cleanup of stale or orphaned agent workspaces.

Skip unless: the user task requires running or driving a real GUI app/browser
off the user's screen. For pure code, shell, or file edits, do not start a workspace.

## Permission Model

- **Default**: no MCP ceiling is configured; the host/client owns approvals.
  Call `mcp_permissions` once before mutating to confirm `configured=false`.
- **App allowlist**: `--permissions PATH` or `AGENT_WORKSPACE_PERMISSIONS`
  limits which programs agents may launch, for the life of that MCP process. It can only be broadened by changing the config and
  restarting/reconnecting the backend from the owning setup surface.
- **Action marks**: `mcp_action_catalog` marks each tool read-only, write,
  destructive or open-world. Ask the user before destructive or open-world
  actions they did not request.
- **Live control**: `mcp_control_state` read-only/paused/active is a
  best-effort runtime control, not the authoritative boundary.
- **Real-world actions**: checkout, purchases, account changes, and messages
  require explicit user approval. Keep drafting separate from final action.

Skip unless: you are about to start a workspace, open a profile, launch/run an
app, send input, or act on an external account/site.

## Phase Router

Always orient before mutating.

| Phase | Load only these tools |
| --- | --- |
| Orient | `mcp_agent_context`, `mcp_session_brief`, `mcp_task_plan`, `mcp_permissions`, `mcp_action_catalog`, `workspace_doctor`, `workspace_list`, `workspace_status` |
| Profiles | `profile_list`, `profile_get`, `profile_template`, `profile_put`, `profile_check` |
| Start | `workspace_start`, `workspace_open_profile` |
| Observe | `workspace_observe`, `workspace_screenshot`, `workspace_list_windows`, `workspace_active_window`, `workspace_read_app_log`, `workspace_events` |
| Act | `workspace_batch`, `workspace_launch_app`, `workspace_run_app`, `workspace_click`, `workspace_type_text`, `workspace_key`, `workspace_paste_text`, `workspace_focus_window`, `workspace_close_window` |
| Accessibility | `workspace_ui_tree`, `workspace_ui_find`, `workspace_ui_read`, `workspace_ui_invoke`, `workspace_ui_set_value` |
| Recipes | `recipe_list`, `recipe_get`, `recipe_run`, `recipe_save`, `recipe_delete` |
| Browser | `workspace_open_browser`, `workspace_browser_targets`, `workspace_browser_snapshot`, `workspace_browser_navigate`, `workspace_browser_search_results`, `workspace_browser_click`, `workspace_browser_type`, `workspace_browser_screenshot` |
| Viewer/control | `mcp_control_state`, `mcp_control_update`, `workspace_open_viewer`, `workspace_list_viewers`, `workspace_close_viewer` |
| Teardown | `workspace_stop`, `workspace_kill_app`, `workspace_cleanup_stale` |

Skip unless: the current phase needs one of the listed capabilities. Do not load
schemas for later phases until the plan reaches them.

## Safe Workflow

1. Orient: call `mcp_agent_context` or `mcp_session_brief`, then use
   `mcp_task_plan` for app-QA, browser, observe, or cleanup intent.
2. Check permissions: call `mcp_permissions` before mutating.
3. Start: use `workspace_start` with `ack_hidden_workspace=true` and a clear
   `purpose`, or `workspace_open_profile` for a saved profile.
4. Observe: use `workspace_observe` or focused screenshot/window/log/event
   tools before sending input.
5. Act: launch apps, run commands, click/type/paste/key only inside the
   workspace.
6. Stop: use `workspace_stop` when finished; use `workspace_cleanup_stale` for
   orphaned runtimes.

Session selection supports X11 (`Xvfb` + Openbox), i3 on private Xvfb, and
native Wayland sessions on KWin, GNOME, Hyprland and COSMIC. MCP callers pass
`session: {"backend":"<name>"}` with one of `x11`, `kwin`, `gnome`, `i3`,
`hyprland` or `cosmic`, and may add `"scale":1.5` on the native Wayland
backends for 150% output scaling. CLI start/open-profile accepts the same
names with `--session NAME --scale 1.5`. Explicit MCP input overrides the
profile session; omitting both keeps the pinned X11 default.
KWin needs version 6.6 or newer, kwin-common, kscreen-doctor, wl-clipboard,
and an accessible DRM render node. It runs directly, without a parent Xvfb, and
is not a full Plasma shell. Host GNOME Shell 48 through 51 runs on a private
headless output and can use an accessible DRM render node. Without a render node
it uses software rendering. Prepared GNOME 46 uses software. Mutter accepts only scales the chosen
output mode supports. Hyprland uses a private KWin renderer and supports
fractional output scales; see [the Hyprland backend guide](../../docs/hyprland.md).
COSMIC runs `cosmic-comp` under a software-only private Weston parent; see
[the COSMIC guide](../../docs/native-cosmic.md) for its compositor and
XWayland dependencies.
COSMIC alone takes `outputs` (CLI `--output WIDTHxHEIGHT@SCALE`, repeatable)
for more outputs with their own size and scale, and `portal: true` (CLI
`--portal`) for a private PipeWire and xdg-desktop-portal; `workspace_doctor`
lists what either lacks under `cosmic_output_blockers` and
`cosmic_portal_blockers`. More than one output needs a cosmic-comp build with
offscreen winit outputs, which this repository does not contain, distribute
or point to: the user chooses and supplies a compositor binary or its source
directory (see the COSMIC guide). `portal` with one output runs the installed
compositor. A window is drawn on one output only; `move-window X Y` puts it on
the output holding that pixel. Starting a running id with other outputs or
another portal setting is refused.
Select i3 with `session: {"backend":"i3"}` or `--session i3`. It uses scale 1,
needs `i3-wm` and the X11 dependencies including ImageMagick `import`, and has
no launcher bindings or startup commands. Move and resize float the target window.
Minimize uses the scratchpad; show restores the window to the current workspace.
Pointer and window coordinates use screenshot pixels on every backend.
Unsupported session names are rejected.

For a prepared GNOME 46 userspace, pass
`session: {"backend":"gnome","version":"46","scale":1.25}` or
`--session gnome --session-version 46 --scale 1.25`. Check the doctor's
`session_runtimes` field or `agent-workspace-linux runtime list` first.
Prepare a missing runtime with
`agent-workspace-linux runtime prepare --backend gnome --version 46`.
Preparation requires Docker and writes a versioned cache; startup requires
bubblewrap with overlay support. It never replaces host packages or falls
back to a different version. Omit `version` to keep using host packages.
GNOME 46 is the only prepared entry. Its system programs and libraries come
from Ubuntu 24.04; user files in HOME remain accessible, and display/bus
sockets and temporary files remain private.

Skip unless: each step's precondition is visible in the previous tool result
(workspace id, app id, target window, browser target, or explicit user approval).

## Work In Batches And Keep Recipes

Check `recipe_list` once at the start of a task. A recipe whose `use_when`
matches the request turns the job into one `recipe_run` with its params; check
the result against its `check`.

Otherwise work in rounds: look once (`workspace_observe` or `workspace_ui_tree`),
plan the 3-15 steps you are sure of, run them with `workspace_batch`, and look
at the one screenshot it returns. Steps are objects with an `action`: click,
double_click, right_click, move, drag, scroll, key (with `modifiers`), keys,
type, paste, set_text, wait, wait_window, wait_window_gone, focus_window,
move_window, resize_window, maximize_window, close_window, launch, ui_find,
ui_invoke, ui_set_value, ui_read, ui_focus, ui_wait and screenshot. Target
windows by `title_contains`, `class_contains` or `app` (the launch name);
keyboard and ui steps without a target use the previous step's window.

Prefer accessibility for GTK and Qt apps: `workspace_ui_find` by name or role,
then `workspace_ui_invoke` to press and `workspace_ui_set_value` to fill a
field. It reads the text back and needs no coordinates. xterm and other plain X11
apps have no tree; use clicks and keys there.

With `ui_changes=true` a batch also returns what its steps changed in those
trees: new dialogs and menus, buttons that became enabled, new label and field
text. Add `screenshot=false` when that tells you enough for the next round. An
empty list means only that no accessible element changed within 0.3 s: end the
batch with `ui_wait` or `wait_window` when the result takes longer, and take a
screenshot when in doubt. The text of a field that changed is listed as it was and
as it is. Password fields are left out, but some GTK 4 apps don't mark theirs, so
leave `ui_changes` off while you fill in or clear a secret there.

After a job of two or more rounds that the user may ask for again, save it:
`recipe_save` with `from_events_since` set to the batch's `events_since`, a
`use_when` in the user's words and `{{params}}` for values that change. Typed
text is not logged unless the batch had `recordable=true`; `recipe_save` then
makes it params `text_1`, `text_2`, ... When a recipe fails, finish the job
step by step and repair it with `recipe_save` `replace=true`.

Skip unless: the task drives a GUI app in the workspace.

## Browser Tasks

Use the workspace-owned browser over its loopback DevTools endpoint. Start with
`workspace_open_browser`, discover pages with `workspace_browser_targets`, read
with `workspace_browser_snapshot` or `workspace_browser_search_results`, then
navigate or click with browser tools.

Browser tools require a Chrome launched with `--user-data-dir` and loopback
DevTools. Always get it from `workspace_open_browser` (MCP) or
`workspace open-browser` (CLI) rather than hand-rolling a `workspace_launch_app`
argv.

If you attach your own CDP/WebSocket client to that endpoint, omit the `Origin`
header (e.g. `websocket-client`'s `suppress_origin=True`). The DevTools port is
ephemeral, so Chrome's origin allow-list cannot be pre-seeded and an `Origin`-
bearing handshake is rejected with `403 Forbidden`.

`workspace_browser_snapshot` lists the page's fields and buttons with a unique
CSS selector each: type into one with `workspace_browser_type` (`clear`,
`submit`; submit presses Enter once and reports `submit_outcome`), click it with `workspace_browser_click`, and look at the page with
`workspace_browser_screenshot` (`full_page` for the whole page). Without
`target_id`, `title_contains` or `url_contains`, browser tools act on the page
used or opened last. Batches take the same as steps: open_browser,
browser_navigate, browser_click, browser_type, browser_snapshot and
browser_screenshot. Typed text stays out of the event log unless
`recordable=true`. Ask before submitting orders, messages or account changes.

After `workspace_browser_navigate` or `workspace_browser_click`, read
`page.url` / `page.title` for post-action state. `target.*` is refreshed to match,
but if the refresh fails the response carries a warning saying it may be stale —
check `warnings` before trusting `target` for verification.

Skip unless: the task is web/browser automation that can run in the
workspace. Do not attach to host Chrome, Playwright, or Computer Use as a
shortcut.

## Do NOT

- Do not dump all MCP tools into the agent context at startup.
- Do not send users to generic MCP/configuration pages for Codex for Linux
  Agent Workspace setup.
- Do not start a workspace without `ack_hidden_workspace=true` and a `purpose`.
- Do not send input to or screenshot the user's real desktop.
- Do not perform purchases, checkout, account changes, or sends without explicit
  user approval.
- Do not leave workspaces running after the task.

## Example Trajectory

Task: "QA the settings dialog of myapp."

1. `mcp_agent_context` and `mcp_task_plan` for app-QA.
2. `mcp_permissions` to confirm the active boundary.
3. `workspace_start` with `ack_hidden_workspace=true` and purpose
   `"QA myapp settings"`.
4. `workspace_launch_app` with the app command.
5. `workspace_observe` and `workspace_ui_tree` to find the window and its controls.
6. `workspace_batch` with ui_invoke / ui_set_value / click / type steps to exercise Settings.
7. `workspace_screenshot` and `workspace_read_app_log` for evidence.
8. `workspace_stop`.

## Constraints

- Keep activation low-noise: only use this skill for background GUI/browser work.
- Keep context small: frontmatter loads by default; body loads on activation;
  tool schemas load on demand.
- Omit `allowed-tools` intentionally: different hosts namespace MCP tools
  differently, and the skill routes the full family progressively.
- Validate with `agnix --target generic|claude-code|cursor|codex|kiro`
  when changing this file.
