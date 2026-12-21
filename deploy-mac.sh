#!/bin/bash
# Builds AccessTerm for the Mac and puts it together as an app.
# Usage: ./deploy-mac.sh                  build, then make "target/AccessTerm Rust.app"
#        ./deploy-mac.sh --no-build       make it from what was last built
#        ./deploy-mac.sh --debug          a debug build, for trying a change
#        ./deploy-mac.sh --to <folder>    put it in this folder
set -euo pipefail
root="$(cd "$(dirname "$0")" && pwd)"
target="${CARGO_TARGET_DIR:-$root/target}"
profile=release
build=yes
destination="$target"
while [ $# -gt 0 ]; do
    case "$1" in
        --no-build) build=no ;;
        --debug) profile=debug ;;
        --to) destination="${2:?--to needs a folder}"; shift ;;
        *) echo "Unknown option $1" >&2; exit 2 ;;
    esac
    shift
done

if [ "$build" = yes ]; then
    if [ "$profile" = release ]; then
        (cd "$root" && cargo build --release)
    else
        (cd "$root" && cargo build)
    fi
fi

name="AccessTerm Rust"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)"
app="$destination/$name.app"
# Put together beside the old one, and swapped in once it is whole.
new="$destination/.$name.new"
rm -rf "$new"
mkdir -p "$new/Contents/MacOS" "$new/Contents/Resources"
cp "$target/$profile/accessterm" "$new/Contents/MacOS/accessterm"
cp -R "$root/sounds" "$new/Contents/Resources/sounds"
cp "$root/README.md" "$root/LICENSE" "$new/Contents/Resources/"
cat > "$new/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>$name</string>
    <key>CFBundleDisplayName</key><string>$name</string>
    <key>CFBundleIdentifier</key><string>org.accessterm.rust</string>
    <key>CFBundleExecutable</key><string>accessterm</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSPrincipalClass</key><string>NSApplication</string>
</dict>
</plist>
PLIST
# Signed for this Mac only: enough to run here, not to give to others.
codesign --force --sign - "$new"
rm -rf "$app"
mv "$new" "$app"
echo "Made $app"
