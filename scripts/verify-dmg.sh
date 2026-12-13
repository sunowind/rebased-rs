#!/usr/bin/env bash
set -euo pipefail
version="${1:?expected a version}"
python3 scripts/check-version.py "v$version"
cd target/aarch64-apple-darwin/release/bundle/dmg
dmg="Rebased_${version}_aarch64.dmg"
hdiutil verify "$dmg"
install=$(mktemp -d)
trap 'rm -rf -- "$install"' EXIT
mount="$install/mount"
mkdir "$mount"
hdiutil attach -readonly -nobrowse -mountpoint "$mount" "$dmg"
trap 'hdiutil detach "$mount" && rm -rf -- "$install"' EXIT
# Install a temporary copy without touching Applications or the user's profile.
ditto "$mount/Rebased.app" "$install/Rebased.app"
codesign --verify --deep --strict --verbose=2 "$install/Rebased.app"
app="$install/Rebased.app/Contents"
test "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$app/Info.plist")" = "$version"
test "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$app/Info.plist")" = dev.sunowind.rebased-rs
exe="$app/MacOS/rebased-rs"
test -x "$exe"
test "$(lipo -archs "$exe")" = arm64
for file in LICENSE NOTICE THIRD-PARTY.txt; do
  test -s "$app/Resources/$file"
done
cmp "$app/Resources/LICENSE" ../../../../../LICENSE
cmp "$app/Resources/NOTICE" ../../../../../NOTICE
# Exercise the packaged sequence editor before any GUI or single-instance setup.
printf '%s\n' '{"mode":"replace","todo":"pick aaaa sample\n"}' > "$install/spec.json"
echo 'pick bbbb original' > "$install/todo"
"$exe" --rebase-editor "$install/spec.json" "$install/todo"
test "$(cat "$install/todo")" = "pick aaaa sample"
shasum -a 256 "$dmg" > "$dmg.sha256"
shasum -a 256 -c "$dmg.sha256"
