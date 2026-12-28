#!/bin/sh
# Preserve the local wx-bot output path used by existing launch scripts.
set -eu
cd "$(dirname "$0")/.."
cargo build --locked --release -p dee-wechat
mkdir -p deploy/wechat/bin
install -m 755 "${CARGO_TARGET_DIR:-target}/release/wx-bot" deploy/wechat/bin/wx-bot
echo "built deploy/wechat/bin/wx-bot"
