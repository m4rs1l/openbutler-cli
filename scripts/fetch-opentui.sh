#!/bin/sh
# Downloads the native library the interactive surface links.
#
# Cargo does not build it, and it is too large to keep in git. The version here
# must match the `opentui` crate in Cargo.toml: the build checks the archive's
# opentui.h against the crates and fails when they differ.
#
# Usage: fetch-opentui.sh [os] [arch]
# Both default to the machine's own. A cross build passes them explicitly:
#   scripts/fetch-opentui.sh linux arm64
set -eu
version=0.9.9

os=${1:-}
if [ -z "$os" ]; then
    case "$(uname -s)" in
        Darwin) os=darwin ;;
        Linux) os=linux ;;
        *) echo "unsupported system: $(uname -s)" >&2; exit 1 ;;
    esac
fi

arch=${2:-}
if [ -z "$arch" ]; then
    case "$(uname -m)" in
        x86_64 | amd64) arch=x64 ;;
        arm64 | aarch64) arch=arm64 ;;
        *) echo "unsupported machine: $(uname -m)" >&2; exit 1 ;;
    esac
fi

root=$(cd "$(dirname "$0")/.." && pwd)
dest="$root/vendor/opentui-native"
zip="${TMPDIR:-/tmp}/opentui-native-$version-$arch.zip"
url="https://github.com/anomalyco/opentui/releases/download/v$version/opentui-native-v$version-$os-$arch.zip"

mkdir -p "$dest"
echo "downloading $url"
if command -v curl >/dev/null 2>&1; then
    curl -fsSL "$url" -o "$zip"
else
    wget -q "$url" -O "$zip"
fi
unzip -o -q "$zip" -d "$dest"

if [ ! -f "$dest/opentui.h" ]; then
    echo "the archive did not contain opentui.h" >&2
    exit 1
fi
echo "opentui $version native library for $os-$arch is in $dest"
