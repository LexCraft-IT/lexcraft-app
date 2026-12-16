#!/usr/bin/env bash
# The release workflow's apple job (docs/plans/updater.md §2): the macOS app the build job made, signed with the
# Developer ID, notarized by Apple and stapled; then the update archive and the disk image made again around it, the
# image signed, notarized and stapled too. It builds nothing: it takes the build job's two files and writes two files
# with the same names.
#   scripts/macos-notarize.sh <app.tar.gz> <dmg> <out folder>
# Environment: APPLE_SIGNING_IDENTITY (a Developer ID Application identity in a keychain codesign can reach),
# APPLE_API_KEY (the key's ID), APPLE_API_ISSUER and APPLE_API_KEY_PATH (the .p8 file) for notarytool.
set -euo pipefail

archive=$1 dmg=$2 out=$3
: "${APPLE_SIGNING_IDENTITY:?}" "${APPLE_API_KEY:?}" "${APPLE_API_ISSUER:?}" "${APPLE_API_KEY_PATH:?}"
root=$(cd "$(dirname "$0")/.." && pwd)
entitlements="$root/src-tauri/Entitlements.plist"
work=$(mktemp -d)
trap 'hdiutil detach "$work/mnt" -quiet 2>/dev/null || true; rm -rf "$work"' EXIT
mkdir -p "$out"

sign() { codesign --force --sign "$APPLE_SIGNING_IDENTITY" --options runtime --timestamp "$@"; }

# Apple's verdict, not notarytool's exit code: it exits 0 for an Invalid submission too. On a refusal, the log names
# the file to fix.
notarize() {
  local result id status
  result=$(xcrun notarytool submit "$1" --key "$APPLE_API_KEY_PATH" --key-id "$APPLE_API_KEY" \
    --issuer "$APPLE_API_ISSUER" --wait --timeout 2h --output-format json)
  id=$(node -e 'console.log(JSON.parse(process.argv[1]).id)' "$result")
  status=$(node -e 'console.log(JSON.parse(process.argv[1]).status)' "$result")
  echo "[notarize] $(basename "$1"): $status ($id)"
  if [ "$status" != Accepted ]; then
    xcrun notarytool log "$id" --key "$APPLE_API_KEY_PATH" --key-id "$APPLE_API_KEY" --issuer "$APPLE_API_ISSUER"
    exit 1
  fi
}

# 1. The app, from the inside out: the resources' executables, the bundled Node, then the bundle (which signs the
#    shell's own executable), each with the entitlements V8 and the native modules need.
tar -xzf "$archive" -C "$work"
app="$work/LexCraft.app"
node "$root/scripts/sign-macos-resources.mjs" "$app/Contents/Resources"
sign --entitlements "$entitlements" "$app/Contents/MacOS/node"
sign --entitlements "$entitlements" "$app"
codesign --verify --deep --strict "$app"

# 2. Notarized and stapled, so Gatekeeper accepts it offline too.
ditto -c -k --keepParent "$app" "$work/LexCraft.zip"
notarize "$work/LexCraft.zip"
xcrun stapler staple "$app"

# 3. The update archive, only now: automatic updates bring the notarized app (the build job's own command).
COPYFILE_DISABLE=1 tar --no-mac-metadata -czf "$out/$(basename "$archive")" -C "$work" LexCraft.app

# 4. The disk image the build job made (its window, background and Applications link kept), with the stapled app in
#    place of the unsigned one; then signed, notarized and stapled itself.
hdiutil convert "$dmg" -format UDRW -o "$work/rw.dmg" -quiet
hdiutil resize -size 2g "$work/rw.dmg"
hdiutil attach "$work/rw.dmg" -nobrowse -noverify -noautoopen -mountpoint "$work/mnt" -quiet
rm -rf "$work/mnt/LexCraft.app"
ditto "$app" "$work/mnt/LexCraft.app"
hdiutil detach "$work/mnt" -quiet
image="$out/$(basename "$dmg")"
hdiutil convert "$work/rw.dmg" -format UDZO -imagekey zlib-level=9 -o "$image" -quiet
sign "$image"
notarize "$image"
xcrun stapler staple "$image"

# 5. Checks that stop the release: signature, ticket and Gatekeeper's verdict for both, and Node's JIT entitlement.
codesign --verify --deep --strict "$app"
codesign -d --entitlements - --xml "$app/Contents/MacOS/node" | grep com.apple.security.cs.allow-jit > /dev/null
xcrun stapler validate "$app"
xcrun stapler validate "$image"
spctl --assess --type execute --verbose "$app"
spctl --assess --type open --context context:primary-signature --verbose "$image"
echo "[notarize] done: $(ls "$out")"
