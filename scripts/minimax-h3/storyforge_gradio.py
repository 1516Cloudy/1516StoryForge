"""Expose the 1516StoryForge H3 Gradio contract over a local SGLang Diffusion worker."""

import json
import logging
import os
import re
import time
import warnings
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.parse import urlsplit
from urllib.request import ProxyHandler, Request, build_opener

import gradio as gr
import uvicorn
from fastapi import FastAPI
from gradio.processing_utils import save_file_to_cache
from gradio.utils import get_upload_folder
from PIL import Image, ImageOps

BASE_URL = os.environ.get("H3_SGLANG_URL", "http://127.0.0.1:30000").rstrip("/")
MAX_VIDEO_SIZE = 200 * 1024 * 1024
MAX_IMAGE_PIXELS = 16_000_000
OPENER = build_opener(ProxyHandler({}))
LOGGER = logging.getLogger(__name__)


def open_worker(path, *, method="GET", payload=None):
    headers = {"Content-Type": "application/json"} if payload is not None else {}
    data = json.dumps(payload).encode() if payload is not None else None
    return OPENER.open(
        Request(BASE_URL + path, data=data, headers=headers, method=method), timeout=30
    )


def worker_json(path, **kwargs):
    with open_worker(path, **kwargs) as response:
        return json.load(response)


def generate(prompt, first_frame=None):
    if not prompt.strip() or len(prompt) > 30_000:
        raise gr.Error("视频提示词需要为 1 至 30000 字。")

    try:
        with TemporaryDirectory(prefix="storyforge-h3-") as temp:
            work_dir = Path(temp).resolve()
            payload = {
                "prompt": prompt,
                "task": "fl2va" if first_frame else "t2va",
                "target": {
                    "short_edge": 512,
                    "aspect_ratio": "auto" if first_frame else "1:1",
                    "duration_seconds": 5.0,
                },
                "seconds": 5,
                "num_inference_steps": 20,
                "output_path": str(work_dir),
            }
            if first_frame:
                image_path = work_dir / "first-frame.png"
                with Image.open(first_frame, formats=["PNG", "JPEG", "WEBP"]) as image:
                    canvas = ImageOps.fit(
                        ImageOps.exif_transpose(image).convert("RGB"), (512, 512)
                    )
                    canvas.save(image_path)
                payload["conditions"] = [
                    {
                        "type": "image",
                        "uri": image_path.as_uri(),
                        "role": "keyframe",
                        "frame_index": 0,
                    }
                ]

            job = worker_json("/v1/videos", method="POST", payload=payload)
            job_id = job.get("id", "")
            if not isinstance(job_id, str) or not re.fullmatch(
                r"[A-Za-z0-9_-]{1,200}", job_id
            ):
                raise ValueError("SGLang response has no valid video ID")
            path = f"/v1/videos/{job_id}"
            try:
                deadline = time.monotonic() + 1650
                while job["status"] in {"queued", "in_progress"}:
                    if time.monotonic() >= deadline:
                        raise TimeoutError(f"SGLang job {job_id} exceeded 1650 seconds")
                    time.sleep(2)
                    job = worker_json(path)

                if job["status"] != "completed":
                    raise RuntimeError(
                        f"SGLang job {job_id} ended with {job['status']}"
                    )

                video = work_dir / "video.mp4"
                with (
                    open_worker(path + "/content") as response,
                    video.open("wb") as output,
                ):
                    size = 0
                    while chunk := response.read(1024 * 1024):
                        size += len(chunk)
                        if size > MAX_VIDEO_SIZE:
                            raise ValueError("The completed video exceeds 200 MiB")
                        output.write(chunk)
                return save_file_to_cache(video, cache_dir=get_upload_folder())
            finally:
                try:
                    with open_worker(path, method="DELETE"):
                        pass
                except OSError:
                    LOGGER.warning("Could not clean up SGLang job %s", job_id)
    except (
        OSError,
        TypeError,
        ValueError,
        KeyError,
        RuntimeError,
        Image.DecompressionBombWarning,
        Image.DecompressionBombError,
    ) as error:
        LOGGER.exception("MiniMax-H3 request failed")
        raise gr.Error("MiniMax-H3 生成失败。请查看服务端日志。") from error


def generate_from_image(image, prompt):
    if not image:
        raise gr.Error("请上传首帧图。")
    return generate(prompt, image)


def main():
    worker = urlsplit(BASE_URL)
    if (
        worker.scheme != "http"
        or worker.hostname != "127.0.0.1"
        or worker.path
        or worker.query
        or worker.fragment
        or worker.username
        or worker.password
    ):
        raise SystemExit(
            "H3_SGLANG_URL must be a loopback origin such as http://127.0.0.1:30000"
        )

    username = os.environ.get("H3_GRADIO_USERNAME", "storyforge")
    password = os.environ.get("H3_GRADIO_PASSWORD")
    if not password or not username.strip():
        raise SystemExit("Set H3_GRADIO_PASSWORD and a nonempty H3_GRADIO_USERNAME.")

    Image.MAX_IMAGE_PIXELS = MAX_IMAGE_PIXELS
    warnings.simplefilter("error", Image.DecompressionBombWarning)

    with gr.Blocks(
        title="MiniMax-H3", analytics_enabled=False, delete_cache=(600, 7200)
    ) as demo:
        image = gr.Image(label="首帧", type="filepath", format="png")
        prompt = gr.Textbox(label="视频描述", lines=4)
        generate_button = gr.Button("文生视频")
        image_button = gr.Button("图生视频")
        output_video = gr.Video(label="生成视频", format="mp4")
        generate_button.click(
            generate,
            inputs=prompt,
            outputs=output_video,
            api_name="generate",
            concurrency_id="h3",
        )
        image_button.click(
            generate_from_image,
            inputs=[image, prompt],
            outputs=output_video,
            api_name="generate_from_image",
            concurrency_id="h3",
        )

    port = int(os.environ.get("H3_GRADIO_PORT", "7860"))
    app = gr.mount_gradio_app(
        FastAPI(docs_url=None, redoc_url=None, openapi_url=None),
        demo.queue(default_concurrency_limit=1),
        path="/",
        server_name="127.0.0.1",
        server_port=port,
        auth=(username, password),
        max_file_size="10mb",
        enable_monitoring=False,
        show_error=False,
    )
    # 1516StoryForge's first results poll occurs at the default five-second keep-alive boundary.
    uvicorn.run(
        app,
        host="127.0.0.1",
        port=port,
        timeout_keep_alive=30,
    )


if __name__ == "__main__":
    logging.basicConfig(level=logging.INFO)
    main()
