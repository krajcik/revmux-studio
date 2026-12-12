#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."

app="target/release/RevMux Studio.app"
version=$(plutil -extract CFBundleShortVersionString raw assets/Info.plist)
test "$version" = "$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml)"
test "$(uname -m)" = arm64
archive="RevMux-Studio-$version-macos-arm64.zip"

# Rust includes source paths in panic messages, including paths to Cargo's registry.
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=/build --remap-path-prefix=$PWD=/src"
./build-app.sh
codesign --verify --strict "$app"
if LC_ALL=C grep -aFq "$HOME/" "$app/Contents/MacOS/revmux-ui"; then
    echo "The release still contains the builder's home directory." >&2
    exit 1
fi

mkdir -p target/dist
ditto -c -k --keepParent --norsrc --noextattr "$app" "target/dist/$archive"
cd target/dist
shasum -a 256 "$archive" > SHA256SUMS
shasum -a 256 --check SHA256SUMS
