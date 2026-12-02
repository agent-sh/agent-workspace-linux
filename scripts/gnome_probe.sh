#!/usr/bin/env bash
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="${GNOME_PROBE_BIN:-$ROOT_DIR/target/debug/agent-workspace-linux}"
BASE_IMAGE="${GNOME_PROBE_BASE_IMAGE:-ubuntu:26.04}"
base_tag="${BASE_IMAGE##*/}"
IMAGE="${GNOME_PROBE_IMAGE:-agent-workspace-linux-gnome-probe:${base_tag//[^a-zA-Z0-9_.-]/-}}"
RENDER_NODE="${GNOME_PROBE_RENDER_NODE:-}"
ARTIFACT_DIR="${GNOME_PROBE_ARTIFACT_DIR:-$(mktemp -d "${XDG_CACHE_HOME:-$HOME/.cache}/gnome-probe.XXXXXXXX")}"
[[ -x "$BIN" ]] || { echo 'Build the workspace binary first' >&2; exit 1; }
BIN="$(realpath "$BIN")"
mkdir -p "$ARTIFACT_DIR"
chmod 0777 "$ARTIFACT_DIR"
ARTIFACT_DIR="$(realpath "$ARTIFACT_DIR")"
docker build --build-arg "BASE_IMAGE=$BASE_IMAGE" --file "$ROOT_DIR/scripts/gnome_probe.Dockerfile" --tag "$IMAGE" "$ROOT_DIR/scripts"
device_args=()
if [[ -n "$RENDER_NODE" ]]; then
    RENDER_NODE="$(realpath "$RENDER_NODE")"
    if [[ ! "$RENDER_NODE" =~ ^/dev/dri/renderD[0-9]+$ || ! -c "$RENDER_NODE" || ! -r "$RENDER_NODE" || ! -w "$RENDER_NODE" ]]; then
        echo 'GNOME_PROBE_RENDER_NODE must identify an accessible DRM render node' >&2
        exit 1
    fi
    device_args+=(--device "$RENDER_NODE" --group-add "$(stat -c %g "$RENDER_NODE")" --env "GNOME_PROBE_RENDER_NODE=$RENDER_NODE")
fi
# Both modes use a private display and bus. Software mode has no GPU device.
docker run --rm --network none --ipc private --read-only --cap-drop ALL \
    --security-opt no-new-privileges --security-opt seccomp=unconfined \
    --security-opt apparmor=unconfined --security-opt systempaths=unconfined --user 65534:65534 --pids-limit 256 \
    --env LP_NUM_THREADS=2 --stop-timeout 5 --tmpfs /tmp:rw,nosuid,nodev,size=1g \
    --mount "type=bind,src=$ARTIFACT_DIR,dst=/artifacts" \
    --mount "type=bind,src=$BIN,dst=/opt/agent-workspace-linux,readonly" \
    "${device_args[@]}" \
    "$IMAGE" "$@" 2>&1 | tee "$ARTIFACT_DIR/console.log"
