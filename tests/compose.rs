//! Run explicitly with `cargo test --test compose -- --ignored` when FFmpeg is installed.
use std::{ffi::OsString, path::Path, time::Duration};

use axum::{body::Body, http::Request, Router};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use storyforge::{
    app, jobs,
    models::{Chapter, Job},
    AppState,
};
use tokio::process::Command;
use tower::ServiceExt;

fn ffmpeg_path() -> OsString {
    if let Some(path) = std::env::var_os("STORYFORGE_FFMPEG") {
        return path;
    }
    if let Ok(entries) = std::fs::read_dir(".tools/ffmpeg/imageio_ffmpeg/binaries") {
        if let Some(path) = entries.flatten().map(|e| e.path()).find(|p| {
            p.is_file()
                && p.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("ffmpeg-"))
        }) {
            return path.into_os_string();
        }
    }
    "ffmpeg".into()
}

async fn ffmpeg(args: &[&str]) -> std::process::Output {
    let output = tokio::time::timeout(
        Duration::from_secs(30),
        Command::new(ffmpeg_path())
            .args(args)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("FFmpeg timed out")
    .expect("FFmpeg could not be launched");
    assert!(
        output.status.success(),
        "FFmpeg failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

async fn request(router: &Router, method: &str, path: &str, body: Value) -> Value {
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(
        status.is_success(),
        "{method} {path} returned {status}: {value}"
    );
    value
}

async fn rms(path: &Path, start: &str) -> f64 {
    let output = ffmpeg(&[
        "-v",
        "error",
        "-i",
        path.to_str().unwrap(),
        "-ss",
        start,
        "-t",
        "0.5",
        "-vn",
        "-ac",
        "1",
        "-ar",
        "8000",
        "-f",
        "f32le",
        "pipe:1",
    ])
    .await;
    let samples: Vec<f64> = output
        .stdout
        .chunks_exact(4)
        .map(|bytes| f32::from_le_bytes(bytes.try_into().unwrap()) as f64)
        .collect();
    assert!(
        samples.len() > 3000,
        "audio did not decode to the expected sample count"
    );
    (samples.iter().map(|sample| sample * sample).sum::<f64>() / samples.len() as f64).sqrt()
}

#[tokio::test]
#[ignore = "requires FFmpeg"]
async fn composes_mixed_clips_with_one_audio_stream_and_preserves_later_sound() {
    assert!(
        jobs::ffmpeg_available().await,
        "install FFmpeg or set STORYFORGE_FFMPEG"
    );
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::open(directory.path()).unwrap();
    let router = app(state.clone());
    let media = directory.path().join("media");
    let silent = media.join("silent.mp4");
    let sounding = media.join("sounding.mp4");

    // The first clip intentionally has no audio stream. The second has a real tone.
    ffmpeg(&[
        "-y",
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        "color=c=red:s=320x180:r=12",
        "-t",
        "1",
        "-an",
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        silent.to_str().unwrap(),
    ])
    .await;
    ffmpeg(&[
        "-y",
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        "color=c=blue:s=480x640:r=30",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=1",
        "-t",
        "1",
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "aac",
        "-ac",
        "1",
        sounding.to_str().unwrap(),
    ])
    .await;

    let imported = request(
        &router,
        "POST",
        "/api/projects/import",
        json!({
            "title":"本地合成测试", "content":"第一章\n两个镜头。", "aspect_ratio":"9:16"
        }),
    )
    .await;
    let project_id = imported["project"]["id"].as_str().unwrap();
    let chapter_id = imported["chapters"][0]["id"].as_str().unwrap();
    request(&router,"PUT",&format!("/api/chapters/{chapter_id}"),json!({"script":{
        "title":"两段素材", "summary":"先无声，后有声。", "shots":[
            {"number":1,"description":"红色画面","camera":"固定","duration_seconds":3,"character_ids":[],"image_prompt":"red","video_prompt":"red hold"},
            {"number":2,"description":"蓝色画面","camera":"固定","duration_seconds":3,"character_ids":[],"image_prompt":"blue","video_prompt":"blue hold"}
        ]
    }})).await;
    // Seed trusted local model-output fixtures without allowing API clients to forge assets.
    let mut chapter: Chapter = state.db.get("chapters", chapter_id).unwrap();
    let shots = &mut chapter.script.as_mut().unwrap().shots;
    shots[0].video_url = Some("/media/silent.mp4".into());
    shots[1].video_url = Some("/media/sounding.mp4".into());
    chapter.status = "video_ready".into();
    state.db.put("chapters", chapter_id, &chapter).unwrap();

    jobs::start_worker(state.clone());
    let queued = request(
        &router,
        "POST",
        "/api/jobs",
        json!({"project_id":project_id,"chapter_id":chapter_id,"kind":"compose"}),
    )
    .await;
    let job_id = queued["id"].as_str().unwrap();
    let finished = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let job: Job = state.db.get("jobs", job_id).unwrap();
            if matches!(job.status.as_str(), "completed" | "failed") {
                break job;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("composition timed out");
    assert_eq!(
        finished.status, "completed",
        "composition failed: {finished:?}"
    );
    let chapter: Chapter = state.db.get("chapters", chapter_id).unwrap();
    assert_eq!(chapter.status, "completed");
    let url = chapter.video_url.unwrap();
    let output_path = media.join(url.strip_prefix("/media/").expect("output must be local"));
    assert!(output_path.is_file());

    // Inspect the input stream metadata, then decode a frame to prove the file is valid.
    let decoded = ffmpeg(&[
        "-hide_banner",
        "-i",
        output_path.to_str().unwrap(),
        "-map",
        "0:v:0",
        "-frames:v",
        "1",
        "-f",
        "null",
        "-",
    ])
    .await;
    let metadata = String::from_utf8_lossy(&decoded.stderr);
    assert!(
        metadata.lines().any(|line| line.contains("Stream #0:")
            && line.contains("Video:")
            && line.contains("720x1280")),
        "unexpected dimensions: {metadata}"
    );
    assert_eq!(
        metadata
            .lines()
            .filter(|line| line.contains("Stream #0:") && line.contains("Audio:"))
            .count(),
        1,
        "expected exactly one input audio stream: {metadata}"
    );
    let captures = regex::Regex::new(r"Duration: (\d+):(\d+):(\d+(?:\.\d+)?)")
        .unwrap()
        .captures(&metadata)
        .expect("missing duration metadata");
    let seconds = captures[1].parse::<f64>().unwrap() * 3600.0
        + captures[2].parse::<f64>().unwrap() * 60.0
        + captures[3].parse::<f64>().unwrap();
    assert!(
        (seconds - 6.0).abs() < 0.2,
        "expected approximately six seconds, got {seconds}"
    );
    let first_half = rms(&output_path, "0.25").await;
    let second_half = rms(&output_path, "3.25").await;
    assert!(
        first_half < 0.0001,
        "silent first clip acquired sound: RMS={first_half}"
    );
    assert!(
        second_half > 0.02,
        "later clip's original sound was lost: RMS={second_half}"
    );
    println!("Verified {}x{}, {:.3}s, one audio stream; RMS first={first_half:.6}, second={second_half:.6}",720,1280,seconds);
}
