#!/bin/sh
set -eu
cd "$(dirname "$0")/.."

test "$(uname -s)" = Darwin || { echo "Packaging Dee.app requires macOS" >&2; exit 1; }
release_dir=${CARGO_TARGET_DIR:-target}/release
for file in "$release_dir/dee-desktop" "$release_dir/dee-server" apps/web/dist/index.html; do
    test -f "$file" || { echo "Missing build output: $file" >&2; exit 1; }
done

out=dist/desktop/Dee.app
id=com.pi-durable.assistant.native
version=$(plutil -extract version raw -o - package.json)
mkdir -p dist/desktop
stage=$(mktemp -d dist/desktop/.native.XXXXXX)
cleanup() {
    if [ -d "$stage/previous.app" ] && [ ! -e "$out" ]; then
        mv "$stage/previous.app" "$out" || return 1
    fi
    rm -rf "$stage"
}
trap cleanup EXIT
app="$stage/Dee.app"
contents="$app/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources/web"
install -m 755 "$release_dir/dee-desktop" "$release_dir/dee-server" "$contents/MacOS/"
case "$(uname -m)" in
    arm64) arch=arm64 ;;
    x86_64) arch=x64 ;;
    *) echo "Unsupported macOS architecture" >&2; exit 1 ;;
esac
set -- node_modules/.pnpm/@openai+codex@*-darwin-"$arch"/node_modules/@openai/codex/vendor/*/bin/codex
test "$#" = 1 && test -x "$1" || { echo "Expected one native Codex SDK binary for $arch" >&2; exit 1; }
install -m 755 "$1" "$contents/MacOS/codex"
codesign --verify "$contents/MacOS/codex"
install -m 644 node_modules/@openai/codex-sdk/LICENSE "$contents/Resources/Codex-LICENSE"
install -m 644 crates/dee-desktop/assets/icon.icns "$contents/Resources/"
rsync -r --exclude='.*' --exclude='*.map' --exclude='*.ts' --exclude='*.tsbuildinfo' \
    apps/web/dist/ "$contents/Resources/web/"
cat > "$contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
    <key>CFBundleIdentifier</key><string>$id</string>
    <key>CFBundleName</key><string>Dee</string>
    <key>CFBundleExecutable</key><string>dee-desktop</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleIconFile</key><string>icon.icns</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>NSLocalNetworkUsageDescription</key><string>连接您配置的局域网 Dee 服务。</string>
</dict></plist>
EOF
plutil -lint "$contents/Info.plist"
codesign --force --sign - "$contents/MacOS/dee-server"
codesign --force --sign - "$app"
codesign --verify --deep --strict "$app"

if [ -e "$out" ]; then
    test "$(plutil -extract CFBundleIdentifier raw -o - "$out/Contents/Info.plist")" = "$id" ||
        { echo "Refusing to replace unrelated app: $out" >&2; exit 1; }
    mv "$out" "$stage/previous.app"
fi
mv "$app" "$out"
echo "$out"
