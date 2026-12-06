#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
cargo build --release
echo
echo "Installed binary: $(pwd)/target/release/kunten"
echo "Or use launcher:   $(pwd)/kunten"
echo
echo "YouTube Music 機能には ffmpeg と、yt-dlp が動く Python 環境が必要です。"
echo "YUME_PYTHON で yt-dlp 用 Python を指定できます。"
