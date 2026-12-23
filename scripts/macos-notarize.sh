#!/usr/bin/env bash
# The release workflow's apple job (docs/plans/updater.md §2): the macOS app the build job made, signed with the
# Developer ID, notarized by Apple and stapled; then the update archive and the disk image made again around it, the
# image signed, notarized and stapled too. It builds nothing: it takes the build job's two files and writes two files
# with the same names.
#   scripts/macos-notarize.sh <app.tar.gz> <dmg> <out folder>
# Environment: APPLE_SIGNING_IDENTITY (a Developer ID Application identity in a keychain codesign can reach),
# APPLE_API_KEY (the key's ID), APPLE_API_ISSUER and APPLE_API_KEY_PATH (the .p8 file) for notarytool.
set -Eeuo pipefail
# No step fails in silence: the 0.5.0 stopped at a detach with an exit code and nothing else.
trap 'echo "[notarize] failed: $BASH_COMMAND" >&2' ERR

archive=$1 dmg=$2 out=$3
: "${APPLE_SIGNING_IDENTITY:?}" "${APPLE_API_KEY:?}" "${APPLE_API_ISSUER:?}" "${APPLE_API_KEY_PATH:?}"
root=$(cd "$(dirname "$0")/.." && pwd)
entitlements="$root/src-tauri/Entitlements.plist"
work=$(mktemp -d)
device=
trap '[ -z "$device" ] || hdiutil detach "$device" -force || true; rm -rf "$work"' EXIT
mkdir -p "$out"

sign() { codesign --force --sign "$APPLE_SIGNING_IDENTITY" --options runtime --timestamp "$@"; }

# hdiutil, tried again: on GitHub's Macs the detach waits for the app just copied (450 MB) to be written out and gives up
# after 120 seconds («timeout for DiskArbitration expired»), six times out of ten when it was tried on 23 December 2026;
# and a disk can be busy. Its messages are kept: with -quiet it hides its errors too.
disk() {
  local try
  for try in 1 2 3 4 5; do
    if hdiutil "$@"; then return 0; fi
    echo "[notarize] hdiutil $1: attempt $try of 5 failed" >&2
    sleep "${DISK_WAIT:-5}"
  done
  return 1
}

# An image mounted at $work/mnt, and its disk in $device.
attach() {
  local attached
  attached=$(disk attach "$@" -nobrowse -noverify -noautoopen -mountpoint "$work/mnt")
  device=$(awk '/^\/dev\// && !found { print $1; found = 1 }' <<< "$attached")
  [ -n "$device" ] || { echo "[notarize] hdiutil attach named no disk: $attached" >&2; exit 1; }
}

# The disk let go, by force after the attempts, with what was copied written out first. One that went away on its own
# after a refusal is let go too.
detach() {
  sync
  disk detach "$device" || hdiutil detach "$device" -force || gone
  device=
}
gone() {
  local disks
  disks=$(hdiutil info) || return 1
  ! grep -qE "^$device([[:space:]]|\$)" <<< "$disks"
}

# Apple's verdict, not notarytool's exit code: it exits 0 for an Invalid submission too. Its answer is printed when it
# fails, and Apple's log always: on a refusal it names the file to fix.
notarize() {
  local result id status code=0
  result=$(xcrun notarytool submit "$1" --key "$APPLE_API_KEY_PATH" --key-id "$APPLE_API_KEY" \
    --issuer "$APPLE_API_ISSUER" --wait --timeout 2h --output-format json) || code=$?
  field() { node -e 'try { console.log(JSON.parse(process.argv[1])[process.argv[2]] ?? "") } catch { console.log("") }' "$result" "$1"; }
  id=$(field id)
  status=$(field status)
  echo "[notarize] $(basename "$1"): ${status:-no verdict} (${id:-no id})"
  if [ -n "$id" ]; then
    xcrun notarytool log "$id" --key "$APPLE_API_KEY_PATH" --key-id "$APPLE_API_KEY" --issuer "$APPLE_API_ISSUER" || true
  fi
  if [ "$code" -ne 0 ] || [ "$status" != Accepted ]; then
    echo "[notarize] notarytool ended with $code and answered: $result" >&2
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
disk convert "$dmg" -format UDRW -ov -o "$work/rw.dmg"
disk resize -size 2g "$work/rw.dmg"
attach "$work/rw.dmg"
rm -rf "$work/mnt/LexCraft.app"
ditto "$app" "$work/mnt/LexCraft.app"
detach
image="$out/$(basename "$dmg")"
disk convert "$work/rw.dmg" -format UDZO -imagekey zlib-level=9 -ov -o "$image"
# The app as the lawyer will find it in the image: whole, with its signature and Apple's ticket.
attach "$image" -readonly
codesign --verify --deep --strict "$work/mnt/LexCraft.app"
xcrun stapler validate "$work/mnt/LexCraft.app"
detach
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
