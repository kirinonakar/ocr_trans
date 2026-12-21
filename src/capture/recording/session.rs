//! Pause at file boundaries so FFmpeg-owned desktop capture and WASAPI both stop.
use super::{ffmpeg_command, CaptureRect, Segment};
use anyhow::{ensure, Context, Result};
use std::fs;
use std::path::PathBuf;
use uuid::Uuid;

pub struct ScreenRecorder {
    rect: CaptureRect,
    fps: u32,
    hardware: bool,
    has_audio: bool,
    active: Option<Segment>,
    parts: Vec<PathBuf>,
    failure: Option<String>,
}

impl ScreenRecorder {
    pub fn start(rect: CaptureRect, path: PathBuf, fps: u32) -> Result<Self> {
        let active = Segment::start(rect, path.clone(), fps)?;
        Ok(Self {
            rect,
            fps,
            hardware: active.control_stdin.is_some(),
            has_audio: active.has_audio,
            active: Some(active),
            parts: vec![path],
            failure: None,
        })
    }

    #[cfg(test)]
    pub(super) fn hardware(&self) -> bool {
        self.hardware
    }

    pub fn set_paused(&mut self, paused: bool) -> Result<()> {
        if let Some(error) = &self.failure {
            anyhow::bail!("{error}");
        }
        if paused {
            if let Some(segment) = self.active.take() {
                if let Err(error) = segment.stop() {
                    self.failure = Some(format!("{error:#}"));
                    return Err(error);
                }
            }
        } else if self.active.is_none() {
            let path = self.parts[0].with_file_name(format!("ocr-{}.mp4", Uuid::new_v4()));
            // Keep the same encoder, dimensions and stream layout so the video can be copied unchanged.
            let result =
                Segment::start_with_backend(self.rect, path.clone(), self.fps, self.hardware);
            let segment = result.inspect_err(|_| {
                let _ = fs::remove_file(&path);
            })?;
            if segment.has_audio != self.has_audio
                || segment.control_stdin.is_some() != self.hardware
            {
                let _ = segment.stop();
                let _ = fs::remove_file(&path);
                anyhow::bail!("Recording device changed. Restore the device before resuming.");
            }
            self.parts.push(path);
            self.active = Some(segment);
        }
        Ok(())
    }

    pub fn stop(mut self) -> Result<()> {
        self.set_paused(true)?;
        if self.parts.len() > 1 {
            join_parts(&self.parts, self.has_audio)
                .context("Could not merge recording. Original clips were kept")?;
        }
        Ok(())
    }
}

fn join_parts(parts: &[PathBuf], has_audio: bool) -> Result<()> {
    let output = &parts[0];
    let id = Uuid::new_v4();
    let list = output.with_file_name(format!("ocr-{id}.ffconcat"));
    let merged = output.with_file_name(format!("ocr-{id}.mp4"));
    let mut manifest = String::from("ffconcat version 1.0\n");
    for part in parts {
        // All clips are siblings with application-generated ASCII names. Relative
        // paths keep the concat demuxer's safe mode enabled even in Unicode folders.
        let name = part
            .file_name()
            .and_then(|n| n.to_str())
            .context("Invalid clip name")?;
        ensure!(
            name.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
            "Invalid clip name"
        );
        manifest.push_str(&format!("file {name}\n"));
    }
    fs::write(&list, manifest)?;
    let mut cmd = ffmpeg_command();
    cmd.args([
        "-nostdin",
        "-n",
        "-loglevel",
        "error",
        "-xerror",
        "-copyts",
        "-f",
        "concat",
        "-i",
    ])
    .arg(&list)
    .args(["-map", "0", "-c:v", "copy"]);
    if has_audio {
        // Each AAC encoder adds priming and final padding. Packet copying can
        // produce overlapping DTS at a cut. Use the concat timestamps to trim
        // overlaps and fill gaps, then encode a single continuous audio track.
        cmd.args([
            "-af",
            "aresample=async=1:min_hard_comp=0.005:first_pts=0",
            "-c:a",
            "aac",
            "-ac",
            "2",
            "-b:a",
            "192k",
        ]);
    }
    let result = cmd.args(["-movflags", "+faststart"]).arg(&merged).output();
    let _ = fs::remove_file(list);
    let result = result?;
    if !result.status.success() {
        let _ = fs::remove_file(merged);
        anyhow::bail!(
            "FFmpeg merge failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    // Only replace the first clip after FFmpeg has successfully closed the new MP4.
    fs::rename(&merged, output)?;
    for part in &parts[1..] {
        if let Err(error) = fs::remove_file(part) {
            log::warn!("Could not remove merged clip {}: {error}", part.display());
        }
    }
    Ok(())
}

#[cfg(all(test, windows))]
#[test]
#[ignore = "requires an interactive Windows desktop, FFmpeg and ffprobe"]
fn recording_pause_resume() -> Result<()> {
    use std::time::Duration;
    fn duration(path: &std::path::Path, has_audio: bool) -> Result<f64> {
        let output = std::process::Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_type,start_time,duration",
                "-of",
                "json",
            ])
            .arg(path)
            .output()?;
        ensure!(output.status.success(), "stream probe failed");
        let data: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        let streams = data["streams"].as_array().context("missing streams")?;
        let end = |kind: &str| -> Result<f64> {
            let stream = streams
                .iter()
                .find(|s| s["codec_type"] == kind)
                .context("missing stream")?;
            let start = stream["start_time"]
                .as_str()
                .context("missing start")?
                .parse::<f64>()?;
            let length = stream["duration"]
                .as_str()
                .context("missing duration")?
                .parse::<f64>()?;
            ensure!(
                start.abs() < 0.034 && length > 0.0,
                "invalid {kind} timestamps"
            );
            Ok(start + length)
        };
        let video = end("video")?;
        if has_audio {
            let audio = end("audio")?;
            eprintln!("video={video:.4}s audio={audio:.4}s");
            ensure!(
                (video - audio).abs() < 0.055,
                "A/V gap exceeds one video frame plus one AAC packet"
            );
            Ok(video.max(audio))
        } else {
            Ok(video)
        }
    }
    for (width, height) in [(320, 240), (32, 32)] {
        let path = std::env::temp_dir().join(format!("ocr-{}.mp4", Uuid::new_v4()));
        let mut recorder = ScreenRecorder::start(
            CaptureRect {
                x: 0,
                y: 0,
                width,
                height,
            },
            path.clone(),
            30,
        )?;
        std::thread::sleep(Duration::from_millis(650));
        recorder.set_paused(true)?;
        let audio = recorder.has_audio;
        let first = duration(&path, audio)?;
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(first, duration(&path, audio)?);
        let mut expected = first;
        for ms in [650, 820, 1050] {
            recorder.set_paused(false)?;
            std::thread::sleep(Duration::from_millis(ms));
            recorder.set_paused(true)?;
            expected += duration(recorder.parts.last().unwrap(), audio)?;
        }
        let parts = recorder.parts.clone();
        eprintln!(
            "NVENC={}, audio={audio}, expected={expected}",
            recorder.hardware
        );
        recorder.stop()?;
        let total = duration(&path, audio)?;
        assert!((total - expected).abs() < 0.055);
        assert!(parts[1..].iter().all(|p| !p.exists()));
        fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(test)]
#[test]
#[ignore = "requires FFmpeg with libx264 and AAC"]
fn recording_sync_markers() -> Result<()> {
    // Each 700 ms clip has a flash and a tone at 300 ms. The cut is deliberately
    // between AAC packet boundaries. Decode the combined file to check actual content.
    let dir = std::env::temp_dir().join(format!("ocr-sync-{}", Uuid::new_v4()));
    fs::create_dir(&dir)?;
    let parts: Vec<_> = (0..6).map(|i| dir.join(format!("{i}.mp4"))).collect();
    let output = &parts[0];
    let status = ffmpeg_command()
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=black:s=64x64:r=30:d=0.7,drawbox=c=white:t=fill:enable='between(n,9,11)'",
            "-f",
            "lavfi",
            "-i",
            "aevalsrc='if(between(t,0.3,0.4),0.5*sin(2*PI*1000*t),0)':s=48000:d=0.7",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-c:a",
            "aac",
        ])
        .arg(output)
        .status()?;
    ensure!(status.success(), "cannot create sync markers");
    for path in &parts[1..] {
        fs::copy(output, path)?;
    }
    join_parts(&parts, true)?;
    let decode = |args: &[&str]| -> Result<Vec<u8>> {
        let result = ffmpeg_command()
            .args(["-v", "error", "-i"])
            .arg(output)
            .args(args)
            .arg("pipe:1")
            .output()?;
        ensure!(result.status.success(), "marker decode failed");
        Ok(result.stdout)
    };
    let video = decode(&[
        "-vf",
        "scale=1:1",
        "-pix_fmt",
        "gray",
        "-r",
        "30",
        "-f",
        "rawvideo",
    ])?;
    let audio = decode(&["-ac", "1", "-ar", "48000", "-f", "s16le"])?;
    fs::remove_file(output)?;
    fs::remove_dir(dir)?;
    for i in 0..parts.len() {
        let frame = video
            .iter()
            .skip(i * 21)
            .position(|v| *v > 128)
            .context("missing flash")?;
        let sample = audio
            .chunks_exact(2)
            .skip(i * 33600)
            .position(|v| i16::from_le_bytes([v[0], v[1]]).unsigned_abs() > 4000)
            .context("missing tone")?;
        let delta = sample as f64 / 48000.0 - frame as f64 / 30.0;
        eprintln!("segment {i}: audio minus video = {:.2} ms", delta * 1000.0);
        assert_eq!(frame, 9);
        assert!(delta.abs() < 1.0 / 30.0);
    }
    Ok(())
}
