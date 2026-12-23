#!/usr/bin/env bash
set -euo pipefail

case "${1:-}" in
  install|serve|smoke|bridge) action=$1 ;;
  -h|--help|"")
    cat <<'USAGE'
Usage: deploy.sh {install|serve|smoke|bridge}

Set H3_DATA_DIR to a directory on the ROCm notebook's large local disk.
Use the notebook's ROCm-enabled Python 3.12, or set H3_PYTHON to its path.

install  Install SGLang and fetch the FL2VA BF16 weights (~134 GiB).
serve    Run H3 at http://127.0.0.1:30000.
smoke    Generate and validate a short MP4 against the running server.
bridge   Start the password-protected 1516StoryForge adapter on an eligible host.
         Set H3_GRADIO_PASSWORD. The user defaults to storyforge, port to 7860.
USAGE
    exit 0 ;;
  *) printf 'Unknown command: %s\n' "$1" >&2; exit 2 ;;
esac

die() {
  printf '%s\n' "$*" >&2
  exit 1
}

: "${H3_DATA_DIR:?Set H3_DATA_DIR to a directory on the large notebook disk}"
mkdir -p "$H3_DATA_DIR"
data_dir=$(cd "$H3_DATA_DIR" && pwd)
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
python="${H3_PYTHON:-python3}"
venv="$data_dir/runtime"
model_root="$data_dir/weights/MiniMax-H3"
output_dir="$data_dir/outputs"
mkdir -p "$output_dir"

install_runtime() {
    command -v ffmpeg >/dev/null && command -v ffprobe >/dev/null \
      || die "Install FFmpeg (including ffprobe) in the notebook first."
    "$python" "$script_dir/prepare.py" check-rocm
    # Count a partial download toward the weight budget so the SDK can resume it.
    available_kib=$(df -Pk "$data_dir" | awk 'END {print $4}')
    existing_kib=0
    if [[ -d "$model_root" ]]; then
      existing_kib=$(du -sk "$model_root" | awk '{print $1}')
    fi
    (( available_kib + existing_kib >= 150 * 1024 * 1024 )) \
      || die "Choose a local disk with at least 150 GiB for these weights and the runtime."

    "$python" -m venv --system-site-packages "$venv"
    runtime_python="$venv/bin/python"
    # Keep the GPU-enabled packages supplied by the notebook image.
    "$runtime_python" "$script_dir/prepare.py" constraints >"$data_dir/rocm-constraints.txt"
    export PIP_CONSTRAINT="$data_dir/rocm-constraints.txt"
    export TMPDIR="$data_dir/tmp"
    mkdir -p "$TMPDIR"
    "$runtime_python" -m pip install --no-cache-dir setuptools wheel ninja cmake psutil packaging

    sglang="$data_dir/sglang-v1.0.0"
    if [[ ! -d "$sglang/.git" ]]; then
      git clone --depth 1 --branch v1.0.0 https://github.com/sgl-project/sglang.git "$sglang"
    fi
    cp "$sglang/python/pyproject_other.toml" "$sglang/python/pyproject.toml"
    "$runtime_python" -m pip install --no-cache-dir -e "$sglang/python[all_hip]" modelscope
    (
      cd "$sglang/python/sglang/kernels/aot"
      AMDGPU_TARGET=gfx942 "$runtime_python" setup_rocm.py install
    )

    aiter="$data_dir/aiter"
    aiter_commit=581579ab51ca26ddd4a08a6aa6aa983a78aaf276
    if [[ ! -d "$aiter/.git" ]]; then
      git init -q "$aiter"
      git -C "$aiter" remote add origin https://github.com/ROCm/aiter.git
    fi
    if ! git -C "$aiter" cat-file -e "$aiter_commit^{commit}" 2>/dev/null; then
      git -C "$aiter" fetch --depth 1 origin "$aiter_commit"
    fi
    git -C "$aiter" checkout --detach "$aiter_commit"
    git -C "$aiter" submodule update --init --recursive --depth 1
    AITER_USE_SYSTEM_TRITON=1 GPU_ARCHS=gfx942 "$runtime_python" -m pip install \
      --no-cache-dir --no-build-isolation "$aiter"
    "$runtime_python" -c 'import aiter, sglang, torch; assert torch.version.hip and torch.cuda.is_available()'

    MODELSCOPE_CACHE="$data_dir/weights" \
      "$runtime_python" "$script_dir/prepare.py" download "$model_root"
}

case "$action" in
  install)
    install_runtime
    ;;
  serve)
    [[ -x "$venv/bin/sglang" && -f "$model_root/FL2VA/model_index.json" ]] \
      || die "Run deploy.sh install before serving."
    export SGLANG_USE_AITER=1
    export SGLANG_DIFFUSION_CACHE_ROOT="$data_dir/cache"
    exec "$venv/bin/sglang" serve \
      --model-path "$model_root" --model-variant fl2va \
      --host 127.0.0.1 --port 30000 --num-gpus 1 --ulysses-degree 1 \
      --attention-backend aiter --performance-mode speed --output-path "$output_dir"
    ;;
  smoke)
    "$python" "$script_dir/smoke.py" "$output_dir"
    ;;
  bridge)
    : "${H3_GRADIO_PASSWORD:?Set H3_GRADIO_PASSWORD for the 1516StoryForge adapter}"
    bridge_venv="$data_dir/bridge"
    if [[ ! -x "$bridge_venv/bin/python" ]]; then
      "$python" -m venv "$bridge_venv"
    fi
    "$bridge_venv/bin/python" -m pip install --no-cache-dir 'gradio==5.49.1'
    exec "$bridge_venv/bin/python" "$script_dir/storyforge_gradio.py"
    ;;
esac
