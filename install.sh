#!/bin/sh
# openbutler (CLI) installer for Linux.
#
#   curl -fsSL https://raw.githubusercontent.com/m4rs1l/openbutler-cli/main/install.sh | sh -s -- [options]
#
# Options:
#   --version <x.y.z>   install a specific release (default: the latest)
#   --prefix <dir>      install under this directory (default: ~/.openbutler)
#   --no-modify-path    leave the shell profiles alone
#   --quiet             no progress bar, no decoration
#
# The client needs a host; install openbutlerd from m4rs1l/openbutler-daemon
# into the same prefix, and the client finds it beside itself. The
# executor binary bundled in this archive lands in the same bin
# directory (never downgrading a newer installed copy).

set -eu

APP="openbutler"
EXECUTOR="openbutler-executor"
REPO="${OPENBUTLER_CLI_REPO:-m4rs1l/openbutler-cli}"
ROOT="${OPENBUTLER_INSTALL_DIR:-$HOME/.openbutler}"
BIN="$ROOT/bin"
MARKER="$ROOT/.installed-openbutler"

quiet=""
modify_path="yes"
requested_version=""

say() { [ -n "$quiet" ] || printf '%s\n' "$*"; }
die() { printf 'Error: %s\n' "$*" >&2; exit 1; }

while [ $# -gt 0 ]; do
  case "$1" in
    --version)
      [ $# -ge 2 ] || die "--version needs a value, e.g. --version 0.0.1."
      requested_version="$2"
      shift 2
      ;;
    --prefix)
      [ $# -ge 2 ] || die "--prefix needs a directory."
      ROOT="$2"
      BIN="$ROOT/bin"
      MARKER="$ROOT/.installed-openbutler"
      shift 2
      ;;
    --no-modify-path)
      modify_path="no"
      shift
      ;;
    --quiet)
      quiet="yes"
      shift
      ;;
    -h|--help)
      printf 'Usage: install.sh [--version <x.y.z>] [--prefix <dir>] [--no-modify-path] [--quiet]\n'
      exit 0
      ;;
    *)
      die "unknown option: $1 (see --help)."
      ;;
  esac
done

[ "$(uname -s)" = "Linux" ] || die "this installer builds Linux archives; macOS arrives with the stable release."

case "$(uname -m)" in
  x86_64|amd64) asset_arch="linux-amd64" ;;
  aarch64|arm64) asset_arch="linux-arm64" ;;
  *) die "unsupported architecture: $(uname -m)." ;;
esac

command -v curl >/dev/null 2>&1 || die "curl is required."
command -v tar >/dev/null 2>&1 || die "tar is required."

api="https://api.github.com/repos/$REPO"
if [ -n "$requested_version" ]; then
  version="${requested_version#v}"
else
  version="$(curl -fsSL "$api/releases/latest" | sed -n 's/.*"tag_name": *"v\([^"]*\)".*/\1/p' | head -1)"
  [ -n "$version" ] || die "could not read the latest release of $REPO."
fi

asset="$APP-$version-$asset_arch.tar.gz"

if [ -f "$MARKER" ] && [ -x "$BIN/$APP" ] && [ -x "$BIN/$EXECUTOR" ]; then
  installed="$(sed -n 's/^version=//p' "$MARKER" | head -1)"
  if [ "$installed" = "$version" ]; then
    say "$APP $version is already installed at $BIN/$APP; nothing to do."
    exit 0
  fi
fi

bar() {
  filled=$(( $1 * 20 / 100 ))
  i=0
  while [ "$i" -lt "$filled" ]; do printf '='; i=$((i + 1)); done
  while [ "$i" -lt 20 ]; do printf '-'; i=$((i + 1)); done
}

progress() {
  [ -n "$quiet" ] && return 0
  [ -t 1 ] || return 0
  printf '\r[%s] %3d%% %s' "$(bar "$1")" "$1" "$2"
}

download() { # url, output
  if [ -n "$quiet" ] || [ ! -t 1 ]; then
    curl -fsSL -o "$2" "$1" || die "download failed: $1"
    return 0
  fi
  total="$(curl -fsSIL "$1" 2>/dev/null | tr -d '\r' | awk 'tolower($1) == "content-length:" { value = $2 } END { print value }')"
  curl -fsSL -o "$2" "$1" &
  pid=$!
  while kill -0 "$pid" 2>/dev/null; do
    # The file appears only once curl opens it; reading before that is a
    # shell redirection error (`cannot open`), not wc's, so the guard has
    # to run first. The fallback still covers a wc failure on a real file.
    size=0
    [ -f "$2" ] && size="$(wc -c < "$2" 2>/dev/null || printf '0')"
    percent=0
    if [ -n "$total" ] && [ "$total" -gt 0 ] 2>/dev/null; then
      percent=$((size * 100 / total))
      [ "$percent" -gt 99 ] && percent=99
    fi
    progress "$percent" "downloading $(basename "$1")"
    sleep 0.2
  done
  wait "$pid" || die "download failed: $1"
  progress 100 "downloading $(basename "$1")"
  [ -n "$quiet" ] || [ ! -t 1 ] || printf '\n'
}

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT INT TERM

if command -v pgrep >/dev/null 2>&1 && pgrep -f "^$BIN/$APP( |$)" >/dev/null 2>&1; then
  die "$APP is running from this prefix; stop it first, then run this installer again."
fi
if command -v pgrep >/dev/null 2>&1 && pgrep -f "^$BIN/$EXECUTOR( |$)" >/dev/null 2>&1; then
  die "$EXECUTOR is running from this prefix; stop it first (openbutler executor stop), then run this installer again."
fi

base="https://github.com/$REPO/releases/download/v$version"
download "$base/$asset" "$tmp/$asset"
download "$base/SHA256SUMS" "$tmp/SHA256SUMS"

expected="$(awk -v name="$asset" '$2 == name { print $1 }' "$tmp/SHA256SUMS")"
[ -n "$expected" ] || die "SHA256SUMS does not list $asset."
if command -v sha256sum >/dev/null 2>&1; then
  actual="$(sha256sum "$tmp/$asset" | awk '{print $1}')"
else
  actual="$(shasum -a 256 "$tmp/$asset" | awk '{print $1}')"
fi
[ "$actual" = "$expected" ] || die "checksum mismatch for $asset (expected $expected, got $actual)."

progress 100 "installing"
[ -n "$quiet" ] || [ ! -t 1 ] || printf '\n'

mkdir -p "$BIN"
stage="$tmp/$APP-$version-$asset_arch"
tar -xzf "$tmp/$asset" -C "$tmp"
[ -d "$stage" ] || die "the archive did not contain $APP-$version-$asset_arch."

install -m 0755 "$stage/$APP" "$BIN/$APP"
# Executor provisioning (packaging spec section 3): install when
# absent or older than the bundle, keep when equal or newer — an
# installer never downgrades the machine's executor.
staged_executor_version="$("$stage/$EXECUTOR" --version 2>/dev/null | awk '{print $NF}')"
install_executor=yes
if [ -x "$BIN/$EXECUTOR" ]; then
  installed_executor_version="$("$BIN/$EXECUTOR" --version 2>/dev/null | awk '{print $NF}')"
  if [ -n "$installed_executor_version" ] && [ -n "$staged_executor_version" ]; then
    installed_num="$(printf '%s' "$installed_executor_version" | awk -F. '{printf "%03d%03d%03d", $1, $2, $3}')"
    staged_num="$(printf '%s' "$staged_executor_version" | awk -F. '{printf "%03d%03d%03d", $1, $2, $3}')"
    if [ "$installed_num" -ge "$staged_num" ]; then
      install_executor=no
      say "keeping installed executor $installed_executor_version (bundle has $staged_executor_version)"
    fi
  fi
fi
if [ "$install_executor" = yes ]; then
  install -m 0755 "$stage/$EXECUTOR" "$BIN/$EXECUTOR"
fi

reported="$("$BIN/$APP" --version 2>/dev/null || true)"
case "$reported" in
  *" $version "*) ;;
  *) die "the installed binary does not report $version (it said: ${reported:-nothing})." ;;
esac
reported_executor="$("$BIN/$EXECUTOR" --version 2>/dev/null || true)"
case "$reported_executor" in
  *"$EXECUTOR"*) ;;
  *) die "the installed executor does not run (it said: ${reported_executor:-nothing})." ;;
esac

{
  printf 'version=%s\n' "$version"
  printf 'asset=%s\n' "$asset_arch"
  printf 'installed_at=%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
} > "$MARKER"

if [ "$modify_path" = "yes" ]; then
  line="export PATH=\"$BIN:\$PATH\"  # openbutler"
  found=""
  for profile in "$HOME/.profile" "$HOME/.bashrc" "$HOME/.zshrc"; do
    [ -f "$profile" ] || continue
    found="yes"
    grep -Fq "# openbutler" "$profile" 2>/dev/null && continue
    printf '\n%s\n' "$line" >> "$profile"
    say "PATH updated in $profile."
  done
  if [ -z "$found" ]; then
    printf '%s\n' "$line" > "$HOME/.profile"
    say "PATH written to $HOME/.profile (no shell profile existed)."
  fi
fi

say "openbutler $version installed at $BIN/$APP"
say "Use it right now with: $BIN/openbutler"
if [ "$modify_path" = "yes" ]; then
  say "Open a new terminal (or source your profile) so openbutler is on PATH."
fi
if [ -x "$BIN/openbutlerd" ]; then
  say "Next: the daemon is on this machine - create its account with: openbutler user add <username>"
  say "No connect is needed here: local commands reach the daemon over its pipe."
else
  say "Next: point at a host on another machine: openbutler connect <host>:<port> <username>"
  say "To make THIS machine the host instead, install openbutlerd from m4rs1l/openbutler-daemon first."
fi
