#!/usr/bin/env bash
# Build "NexusAI Recordings.app" (2026-11-17).  Command Line Tools suffice:
# SwiftPM builds the binary, this script lays out the bundle and signs it
# ad hoc.  Ad hoc runs on this Mac only; see README.md for Developer ID
# signing + notarization before handing the app to anyone else.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
out="${MAC_APP_OUT:-$repo/dist}"
app="$out/NexusAI Recordings.app"

cd "$here"
# The default swiftbuild system fails to initialise without Xcode.
swift build --build-system native -c release
bin="$(swift build --build-system native -c release --show-bin-path)/NexusAIRecordings"

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$bin" "$app/Contents/MacOS/NexusAIRecordings"
cp "$here/Info.plist" "$app/Contents/Info.plist"
printf 'APPL????' > "$app/Contents/PkgInfo"
codesign --force --sign "${MAC_SIGN_IDENTITY:--}" --options runtime --timestamp=none "$app"
codesign --verify --strict "$app"
echo "built: $app"
