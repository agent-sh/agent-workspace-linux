#!/usr/bin/env bash
# Builds, into a user prefix and without root, what a distribution may not
# ship for COSMIC workspaces with more than one output or a desktop portal.
# It builds source directories that you supply, as it finds them. It
# downloads no source, applies no patch and checks out nothing: which source
# to build, and where it comes from, is your choice.
#
#   comp    the compositor source in COSMIC_COMP_SRC=DIR, for
#           `workspace start --output`. It must be a cosmic-comp tree that
#           creates one more offscreen output per COSMIC_WINIT_VIRTUAL_OUTPUTS
#           entry; a stock tree builds, but a session with --output refuses it
#   portal  the COSMIC portal backend source in COSMIC_PORTAL_SRC=DIR, for
#           `workspace start --portal`; skip it when your distribution
#           installs xdg-desktop-portal-cosmic
#   all     both
#
# The script itself fetches nothing: it runs cargo with --locked on your
# directory, and cargo gets the crates that the directory's Cargo.lock names
# unless you vendor them or set CARGO_NET_OFFLINE=true. The compositor links
# libdisplay-info; where pkg-config does not find its development package,
# COSMIC_LIBDISPLAY_INFO_DEV=DIR names a directory that holds the package's
# files (usr/...), which you supply.
#
# COSMIC_EXTRAS_CARGO picks the cargo command, e.g. "cargo +1.93.1"; by
# default each source tree's own rust-toolchain file decides.
# AGENT_WORKSPACE_COSMIC_PREFIX moves the install prefix and
# COSMIC_EXTRAS_WORK_DIR the build directory. Nothing is written into a
# directory you supply: cargo's target directory is in the build directory,
# one per source directory, so a build of one tree is never taken for another.
# `agent-workspace-linux doctor` reports whether a workspace finds the result.
set -euo pipefail
PREFIX="${AGENT_WORKSPACE_COSMIC_PREFIX:-$HOME/.local/opt/agent-workspace-linux-cosmic}"
WORK="${COSMIC_EXTRAS_WORK_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/agent-workspace-linux/cosmic-extras}"
read -r -a CARGO <<<"${COSMIC_EXTRAS_CARGO:-cargo}"

usage() {
  sed -n '2,30p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//' >&2
  exit 2
}

# The absolute path of the source directory named by variable $1.
source_dir() {
  local variable="$1" what="$2" value dir
  value="${!variable:-}"
  if [[ -z "$value" ]]; then
    echo "$variable is not set. Set it to the directory of the $what source you" \
      "want built. This script does not download or choose a source." >&2
    exit 1
  fi
  if [[ ! -d "$value" ]]; then
    echo "$variable=$value is not a directory." >&2
    exit 1
  fi
  dir="$(cd -- "$value" && pwd -P)"
  if [[ ! -f "$dir/Cargo.toml" ]]; then
    echo "$variable=$value has no Cargo.toml: it is not the $what source." >&2
    exit 1
  fi
  printf '%s\n' "$dir"
}

# What was built: the directory and, for a git checkout, its commit.
stamp() {
  local src="$1" head
  printf 'source directory: %s\n' "$src"
  if head="$(git -C "$src" rev-parse HEAD 2>/dev/null)"; then
    # --no-optional-locks: reading the status must not rewrite the index.
    if [[ -n "$(git --no-optional-locks -C "$src" status --porcelain 2>/dev/null)" ]]; then
      head="$head with local changes"
    fi
    printf 'git HEAD: %s\n' "$head"
  fi
}

# Cargo's target directory for a source directory.
target_dir() {
  local kind="$1" src="$2"
  printf '%s/target-%s-%s\n' "$WORK" "$kind" "$(printf '%s' "$src" | cksum | cut -d' ' -f1)"
}

# cosmic-comp links libdisplay-info. Where pkg-config does not find its
# development package, build against the copy you supply in
# COSMIC_LIBDISPLAY_INFO_DEV: the package's files in a directory, as
# `dpkg -x FILE.deb DIR` or your distribution's equivalent leaves them.
display_info() {
  pkg-config --exists libdisplay-info 2>/dev/null && return
  local given="${COSMIC_LIBDISPLAY_INFO_DEV:-}" dir="$WORK/libdisplay-info-dev"
  local root runtime="" pc pc_dir
  if [[ -z "$given" ]]; then
    echo "pkg-config does not find libdisplay-info. Install its development package, or set" \
      "COSMIC_LIBDISPLAY_INFO_DEV to a directory that holds the package's files." \
      "This script does not download it." >&2
    exit 1
  fi
  if [[ ! -d "$given" ]]; then
    echo "COSMIC_LIBDISPLAY_INFO_DEV=$given is not a directory." >&2
    exit 1
  fi
  given="$(cd -- "$given" && pwd -P)"
  pc="$(find "$given/usr" -name libdisplay-info.pc 2>/dev/null | sort | head -n 1 || true)"
  if [[ -z "$pc" ]]; then
    echo "COSMIC_LIBDISPLAY_INFO_DEV=$given has no libdisplay-info.pc under usr/: it is not" \
      "the unpacked libdisplay-info development package." >&2
    exit 1
  fi
  for root in "$given/usr" /usr/lib /usr/lib64; do
    [[ -d "$root" ]] || continue
    runtime="$(find "$root" -name 'libdisplay-info.so.*' 2>/dev/null | sort | head -n 1 || true)"
    [[ -z "$runtime" ]] || break
  done
  if [[ -z "$runtime" ]]; then
    echo "No libdisplay-info.so.* in COSMIC_LIBDISPLAY_INFO_DEV or under /usr/lib: install the" \
      "libdisplay-info library." >&2
    exit 1
  fi
  # The built compositor has no rpath, so it loads the library from the
  # system at run time, not from the given directory.
  if ! /sbin/ldconfig -p 2>/dev/null | grep -q 'libdisplay-info\.so\.'; then
    echo "The system has no libdisplay-info library to load at run time: install the" \
      "libdisplay-info runtime package. COSMIC_LIBDISPLAY_INFO_DEV is used only to build." >&2
    exit 1
  fi
  # Work on a copy: the .pc file is pointed at it and nothing is written
  # into your directory.
  rm -rf "$dir"
  mkdir -p "$dir"
  cp -R "$given/usr" "$dir/usr"
  pc="$dir${pc#"$given"}"
  runtime="${runtime/#"$given"/"$dir"}"
  pc_dir="$(dirname "$pc")"
  sed -i "s|^prefix=.*|prefix=$dir/usr|" "$pc"
  ln -sf "$runtime" "$(dirname "$pc_dir")/libdisplay-info.so"
  export PKG_CONFIG_PATH="$pc_dir${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
}

build_comp() {
  local src target
  src="$(source_dir COSMIC_COMP_SRC compositor)"
  target="$(target_dir comp "$src")"
  mkdir -p "$WORK"
  display_info
  (cd "$src" && CARGO_TARGET_DIR="$target" "${CARGO[@]}" build --release --locked \
    --config profile.release.lto=false --config profile.release.debug=false)
  install -Dm0755 "$target/release/cosmic-comp" "$PREFIX/bin/cosmic-comp"
  stamp "$src" > "$PREFIX/bin/cosmic-comp.source"
  echo "installed $PREFIX/bin/cosmic-comp"
  if ! grep -q COSMIC_WINIT_VIRTUAL_OUTPUTS "$PREFIX/bin/cosmic-comp"; then
    echo "note: this build does not read COSMIC_WINIT_VIRTUAL_OUTPUTS;" \
      "workspace start --output will not use it." >&2
  fi
}

build_portal() {
  local src target
  src="$(source_dir COSMIC_PORTAL_SRC "portal backend")"
  target="$(target_dir portal "$src")"
  if [[ ! -f "$src/data/cosmic.portal" ]]; then
    echo "COSMIC_PORTAL_SRC=$src has no data/cosmic.portal: it is not the portal backend source." >&2
    exit 1
  fi
  mkdir -p "$WORK"
  (cd "$src" && CARGO_TARGET_DIR="$target" "${CARGO[@]}" build --release --locked)
  install -Dm0755 "$target/release/xdg-desktop-portal-cosmic" \
    "$PREFIX/libexec/xdg-desktop-portal-cosmic"
  install -Dm0644 "$src/data/cosmic.portal" "$PREFIX/share/xdg-desktop-portal/portals/cosmic.portal"
  stamp "$src" > "$PREFIX/libexec/xdg-desktop-portal-cosmic.source"
  echo "installed $PREFIX/libexec/xdg-desktop-portal-cosmic"
}

case "${1:-}" in
  comp) build_comp ;;
  portal) build_portal ;;
  all)
    # Check both directories before the first long build.
    source_dir COSMIC_COMP_SRC compositor >/dev/null
    source_dir COSMIC_PORTAL_SRC "portal backend" >/dev/null
    build_comp
    build_portal
    ;;
  *) usage ;;
esac
