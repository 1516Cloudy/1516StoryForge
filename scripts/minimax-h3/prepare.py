from importlib import metadata
import json
from pathlib import Path
import sys


def check_rocm():
    if sys.version_info[:2] != (3, 12):
        sys.exit("Choose the ROCm notebook's Python 3.12 using H3_PYTHON.")

    import torch

    if not torch.version.hip or not torch.cuda.is_available():
        sys.exit("The selected Python does not have a working ROCm PyTorch GPU.")
    device = torch.cuda.get_device_properties(0)
    if not device.gcnArchName.startswith("gfx942") or device.total_memory < 180 * 2**30:
        sys.exit(f"This recipe requires a 192 GB gfx942 GPU, found {device.name}.")
    print(f"{device.name}: ROCm {torch.version.hip}, PyTorch {torch.__version__}")


def print_constraints():
    for package in ("torch", "torchaudio", "torchvision", "triton", "pytorch-triton-rocm"):
        try:
            print(f"{package}=={metadata.version(package)}")
        except metadata.PackageNotFoundError:
            pass


def download_weights(root):
    from modelscope import snapshot_download

    snapshot_download(
        "MiniMax/MiniMax-H3",
        local_dir=str(root),
        allow_patterns=["FL2VA/**", "LICENSE"],
    )
    partition = root / "FL2VA"
    for component in ("text_encoder", "transformer"):
        folder = partition / component
        index = json.loads((folder / "model.safetensors.index.json").read_text())
        shards = set(index["weight_map"].values())
        missing = sorted(name for name in shards if not (folder / name).is_file())
        if missing:
            sys.exit(f"Incomplete download under {folder}: {', '.join(missing)}")
    print(f"FL2VA weights ready at {partition}")


if __name__ == "__main__":
    if sys.argv[1] == "check-rocm":
        check_rocm()
    elif sys.argv[1] == "constraints":
        print_constraints()
    elif sys.argv[1] == "download":
        download_weights(Path(sys.argv[2]))
