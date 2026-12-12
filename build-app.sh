#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"

mode=${1:-release}
case "$mode" in
  debug) cargo build --target-dir target --locked ;;
  release) cargo build --target-dir target --locked --release ;;
  *) echo "usage: $0 [debug|release]" >&2; exit 2 ;;
esac

app="target/$mode/RevMux Studio.app"
icons=target/RevMux.iconset
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$icons"
cp assets/Info.plist "$app/Contents/"
cp LICENSE THIRD_PARTY_NOTICES.txt "$app/Contents/Resources/"
install -m 755 "target/$mode/revmux-ui" "$app/Contents/MacOS/revmux-ui"
sips -s format png assets/RevMux.svg --out target/RevMux.png >/dev/null
for n in 16 32 128 256 512; do
    sips -z "$n" "$n" target/RevMux.png --out "$icons/icon_${n}x${n}.png" >/dev/null
    sips -z "$((n*2))" "$((n*2))" target/RevMux.png --out "$icons/icon_${n}x${n}@2x.png" >/dev/null
done
iconutil -c icns "$icons" -o "$app/Contents/Resources/RevMux.icns"
codesign --force --sign - "$app"
codesign --verify --strict "$app"
echo "$app"
