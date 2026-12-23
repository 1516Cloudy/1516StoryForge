#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
python3 -m pip install --target .tools/ffmpeg 'imageio-ffmpeg==0.6.0'
printf '%s\n' 'FFmpeg 已安装到项目 .tools 目录，工作台会自动发现它。'
