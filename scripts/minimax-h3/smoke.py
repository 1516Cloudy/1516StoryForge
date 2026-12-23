import json
from pathlib import Path
import subprocess
import sys
import time
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen


VIDEOS_URL = "http://127.0.0.1:30000/v1/videos"


def read_json(url, payload=None):
    request = url
    if payload is not None:
        request = Request(
            url,
            data=json.dumps(payload).encode(),
            headers={"Content-Type": "application/json"},
        )
    with urlopen(request, timeout=30) as response:
        return json.load(response)


def main(output_dir):
    job = read_json(
        VIDEOS_URL,
        {
            "prompt": "A small sailboat crosses a still lake at dawn. Water laps against the hull.",
            "task": "t2va",
            "seconds": 4,
            "target": {"short_edge": 512, "aspect_ratio": "1:1", "duration_seconds": 4.0},
            "num_inference_steps": 20,
            "seed": 1024,
        },
    )
    print(f"Submitted {job['id']}", flush=True)
    job_url = f"{VIDEOS_URL}/{job['id']}"
    deadline = time.monotonic() + 45 * 60
    while job["status"] != "completed":
        if job["status"] not in {"queued", "in_progress"}:
            raise RuntimeError(f"Generation ended with {job['status']}: {job.get('error')}")
        if time.monotonic() >= deadline:
            raise TimeoutError(f"Timed out waiting for {job['id']}")
        time.sleep(5)
        job = read_json(job_url)

    # Validate delivery via the same content endpoint used by the 1516StoryForge adapter.
    output = output_dir / f"smoke-{job['id']}.mp4"
    pending = output.with_suffix(".mp4.partial")
    try:
        with urlopen(f"{job_url}/content", timeout=120) as response:
            pending.write_bytes(response.read())
        probe = subprocess.run(
            [
                "ffprobe",
                "-v", "error",
                "-show_entries", "stream=codec_type,codec_name,width,height:format=duration",
                "-of", "json",
                str(pending),
            ],
            check=True,
            capture_output=True,
            text=True,
        )
        media = json.loads(probe.stdout)
        codecs = {stream["codec_type"]: stream["codec_name"] for stream in media["streams"]}
        video = next(stream for stream in media["streams"] if stream["codec_type"] == "video")
        if codecs.get("video") != "h264" or codecs.get("audio") != "aac":
            raise RuntimeError(f"Expected H.264 video and AAC audio, got {codecs}")
        if (video["width"], video["height"]) != (512, 512):
            raise RuntimeError(f"Unexpected video size {video['width']}x{video['height']}")
        subprocess.run(
            ["ffmpeg", "-nostdin", "-v", "error", "-xerror", "-i", str(pending), "-f", "null", "-"],
            check=True,
        )
        pending.replace(output)
    finally:
        pending.unlink(missing_ok=True)
    print(f"{output} ({float(media['format']['duration']):.2f}s, 512x512, H.264/AAC)")


if __name__ == "__main__":
    try:
        main(Path(sys.argv[1]))
    except HTTPError as error:
        sys.exit(f"H3 API returned HTTP {error.code}: {error.read().decode(errors='replace')}")
    except (URLError, RuntimeError, subprocess.CalledProcessError) as error:
        sys.exit(f"H3 smoke test failed: {error}")
