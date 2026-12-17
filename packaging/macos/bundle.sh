#!/bin/sh
set -e
root=$(cd "$(dirname "$0")/../.." && pwd)
app=$root/dist/Peerless.app

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$@" "$app/Contents/MacOS/"
cp "$root/packaging/macos/Info.plist" "$app/Contents/Info.plist"

icons=$(mktemp -d)/peerless.iconset
mkdir "$icons"
for size in 16 32 128 256; do
    sips -z $size $size "$root/packaging/icon.png" --out "$icons/icon_${size}x${size}.png" > /dev/null
done

iconutil -c icns "$icons" -o "$app/Contents/Resources/peerless.icns"

for bin in "$app/Contents/MacOS/"*; do
    codesign --force --sign - "$bin"
done

codesign --force --sign - "$app"
