#!/bin/bash
# Builds the voice input helper (native/dictation) for macOS 26 and later.
# Usage: build-dictation.sh <absolute-output-executable> <arch>...   (arm64, x86_64)
# Needs the macOS 26 SDK: the active developer directory's, else an installed Xcode 26 or later.
set -euo pipefail

if [[ $# -lt 2 || "$1" != /* || "$1" == "/" ]]; then
    echo "Usage: $0 <absolute-output-executable> <arch>..." >&2
    exit 2
fi
output="$1"
shift

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source_file="$script_dir/../native/dictation/SopranoDictation.swift"

has_sdk_26() {
    local version
    version="$(xcrun --sdk macosx --show-sdk-version 2>/dev/null)" && [[ "${version%%.*}" -ge 26 ]]
}

if ! has_sdk_26; then
    for xcode in /Applications/Xcode*.app; do
        [[ -d "$xcode/Contents/Developer" ]] || continue
        export DEVELOPER_DIR="$xcode/Contents/Developer"
        if has_sdk_26; then
            break
        fi
    done
    if ! has_sdk_26; then
        echo "The voice input helper needs the macOS 26 SDK (Xcode 26 or its command line tools)." >&2
        exit 1
    fi
fi

work_dir="$(mktemp -d "${TMPDIR:-/tmp}/soprano-dictation-build.XXXXXX")"
trap 'rm -rf "$work_dir"' EXIT

flags=(-O -swift-version 5 -parse-as-library)
# Command line tools updated over an old version keep its module.modulemap, which defines the
# same module as today's bridging.modulemap and fails every build. Hide the old one.
swift_headers=/Library/Developer/CommandLineTools/usr/include/swift
if [[ "$(xcrun --find swiftc)" == /Library/Developer/CommandLineTools/* &&
    -f "$swift_headers/module.modulemap" && -f "$swift_headers/bridging.modulemap" ]]; then
    : > "$work_dir/empty.modulemap"
    cat > "$work_dir/overlay.yaml" <<YAML
{"version": 0, "case-sensitive": "false", "roots": [{"type": "directory", "name": "$swift_headers",
 "contents": [{"type": "file", "name": "module.modulemap", "external-contents": "$work_dir/empty.modulemap"}]}]}
YAML
    flags+=(-vfsoverlay "$work_dir/overlay.yaml")
fi

slices=()
for arch in "$@"; do
    slice="$work_dir/$arch"
    xcrun --sdk macosx swiftc "${flags[@]}" -target "$arch-apple-macos26.0" "$source_file" -o "$slice"
    slices+=("$slice")
done
mkdir -p "$(dirname "$output")"
lipo -create "${slices[@]}" -output "$work_dir/helper"
mv "$work_dir/helper" "$output"
