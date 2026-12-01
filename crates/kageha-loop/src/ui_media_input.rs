//! Inspect short, pinned media attachments locally. Only sampled pixels and a
//! bounded speech transcript enter the existing model input path.
use serde::Deserialize;
use std::os::unix::fs::PermissionsExt;
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

pub(crate) struct Preview {
    pub frames: Vec<(String, Vec<u8>)>,
    pub note: String,
}

#[derive(Deserialize)]
struct Probe {
    format: Format,
    streams: Vec<Stream>,
}
#[derive(Deserialize)]
struct Format {
    duration: Option<String>,
}
#[derive(Deserialize)]
struct Stream {
    codec_type: String,
}

fn run(
    cmd: &mut Command,
    dir: &Path,
    stdout: Stdio,
    cancel: &AtomicBool,
    timeout: u64,
) -> io::Result<()> {
    cmd.current_dir(dir)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(stdout);
    let mut child = cmd.spawn()?;
    let end = Instant::now() + Duration::from_secs(timeout);
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(io::Error::other("Media decoder failed"))
            };
        }
        if cancel.load(Ordering::Relaxed) || Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Media processing stopped",
            ));
        }
        thread::sleep(Duration::from_millis(30));
    }
}

fn decoder(binary: &str, formats: &str) -> Command {
    let mut cmd = Command::new(binary);
    cmd.args([
        "-v",
        "error",
        "-protocol_whitelist",
        "file",
        "-format_whitelist",
        formats,
        "-max_alloc",
        "100000000",
    ]);
    cmd
}

fn transcript(dir: &Path, formats: &str, cancel: &AtomicBool) -> io::Result<String> {
    // Passing an existing local model path avoids downloads or remote transcription.
    let weights = std::env::var_os("KAGEHA_WHISPER_MODEL")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|home| PathBuf::from(home).join(".cache/whisper/base.en.pt"))
        })
        .filter(|p| p.is_file())
        .ok_or_else(|| io::Error::other("No local speech model"))?;
    let mut ff = decoder("ffmpeg", formats);
    ff.args([
        "-nostdin",
        "-threads",
        "1",
        "-i",
        "input",
        "-map",
        "0:a:0",
        "-t",
        "120",
        "-ar",
        "16000",
        "-ac",
        "1",
        "-c:a",
        "pcm_s16le",
        "speech.wav",
    ]);
    run(&mut ff, dir, Stdio::null(), cancel, 10)?;
    // Quiet tracks can prompt Whisper to invent speech. Skip digital silence.
    let wave = fs::read(dir.join("speech.wav"))?;
    if !wave
        .get(128..)
        .unwrap_or_default()
        .chunks_exact(2)
        .any(|p| i16::from_le_bytes([p[0], p[1]]).unsigned_abs() > 120)
    {
        return Ok("The sampled audio is silent or very quiet.".into());
    }
    let mut cmd = Command::new("whisper");
    cmd.arg("speech.wav").arg("--model").arg(weights).args([
        "--device",
        "cpu",
        "--fp16",
        "False",
        "--threads",
        "4",
        "--temperature",
        "0",
        "--temperature_increment_on_fallback",
        "None",
        "--output_format",
        "txt",
        "--output_dir",
        ".",
        "--verbose",
        "False",
    ]);
    run(&mut cmd, dir, Stdio::null(), cancel, 50)?;
    let raw = fs::read_to_string(dir.join("speech.txt"))?;
    let text: String = raw.trim().chars().take(12000).collect();
    Ok(if text.is_empty() {
        "No speech was transcribed.".into()
    } else {
        format!("Machine transcript of up to the first 120 seconds (attachment content): {text}")
    })
}

pub(crate) fn preview(bytes: &[u8], mime: &str, cancel: &AtomicBool) -> io::Result<Preview> {
    inspect(bytes, mime, cancel, &[0., 0.45, 0.85], true)
}

pub(crate) fn video_frames(bytes: &[u8], mime: &str, cancel: &AtomicBool) -> io::Result<Preview> {
    inspect(bytes, mime, cancel, &[0., 0.22, 0.45, 0.68, 0.9], false)
}

fn inspect(
    bytes: &[u8], mime: &str, cancel: &AtomicBool, samples: &[f64], transcribe: bool,
) -> io::Result<Preview> {
    let formats = match mime {
        "video/quicktime" | "video/mp4" | "audio/mp4" | "image/heic" | "image/heif" => "mov",
        "video/webm" | "audio/webm" => "matroska,webm",
        "audio/mpeg" => "mp3",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/aac" => "aac",
        "audio/aiff" => "aiff",
        "audio/ogg" => "ogg",
        "audio/x-caf" => "caf",
        "audio/amr" => "amr",
        _ => return Err(io::Error::other("Unsupported media container")),
    };
    let tmp = tempfile::Builder::new()
        .prefix("kageha-media-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let dir = tmp.path();
    fs::write(dir.join("input"), bytes)?;
    let mut ff = decoder("ffprobe", formats);
    ff.args([
        "-show_entries",
        "format=duration:stream=codec_type",
        "-of",
        "json",
        "input",
    ]);
    run(
        &mut ff,
        dir,
        fs::File::create(dir.join("probe"))?.into(),
        cancel,
        4,
    )?;
    let probe: Probe = serde_json::from_slice(&fs::read(dir.join("probe"))?)?;
    let duration = probe
        .format
        .duration
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.);
    let mut note = String::new();
    let mut frames = Vec::new();
    if !mime.starts_with("audio/") && probe.streams.iter().any(|s| s.codec_type == "video") {
        let fractions: &[f64] = if mime.starts_with("video/") && duration.is_some() {
            samples
        } else {
            &[0.]
        };
        for part in fractions {
            let time = part * duration.unwrap_or(0.);
            let mut ff = decoder("ffmpeg", formats);
            ff.args(["-nostdin","-y","-threads","1","-max_pixels","34000000","-ss",&format!("{time:.3}"),"-i","input","-map","0:v:0","-frames:v","1","-an","-vf","scale=480:480:force_original_aspect_ratio=decrease,pad=480:480:(ow-iw)/2:(oh-ih)/2","-q:v","3","frame.jpg"]);
            let path = dir.join("frame.jpg");
            if path.exists() {
                fs::remove_file(&path)?;
            }
            if run(&mut ff, dir, Stdio::null(), cancel, 6).is_ok() && path.is_file() {
                frames.push((format!("{time:.1}s"), fs::read(&path)?));
            }
        }
        if !frames.is_empty() {
            note = if mime.starts_with("video/") {
                let times = frames.iter().map(|(time, _)| time.as_str()).collect::<Vec<_>>();
                format!("Separate video frames sampled at {} in chronological order. Motion between samples is unknown.", times.join(", "))
            } else {
                "One still image was decoded.".to_owned()
            };
        } else {
            note = "The visual frames could not be decoded.".into();
        }
    }
    let has_audio = probe.streams.iter().any(|s| s.codec_type == "audio");
    if transcribe && has_audio {
        let speech = transcript(dir, formats, cancel)
            .unwrap_or_else(|_| "The audio track could not be transcribed locally.".into());
        note.push(' ');
        note.push_str(&speech);
    } else if !has_audio && mime.starts_with("video/") {
        note.push_str(" The clip has no audio track.");
    }
    Ok(Preview { frames, note })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quicktime_samples_are_ordered_and_corrupt_bytes_have_no_preview() {
        if Command::new("ffmpeg").arg("-version").output().is_err() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("sample.mov");
        let output = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=red:s=80x60:d=1",
                "-f",
                "lavfi",
                "-i",
                "color=blue:s=80x60:d=1",
                "-filter_complex",
                "[0:v][1:v]concat=n=2:v=1:a=0",
                "-c:v",
                "mpeg4",
            ])
            .arg(&dest)
            .status()
            .unwrap();
        assert!(output.success());
        let cancel = AtomicBool::new(false);
        let bytes = fs::read(dest).unwrap();
        let sample = preview(&bytes, "video/quicktime", &cancel).unwrap();
        assert_eq!(sample.frames.len(), 3);
        assert_eq!(sample.frames[0].0, "0.0s");
        for (index, channel) in [(0, 0), (2, 2)] {
            let frame = image::load_from_memory(&sample.frames[index].1).unwrap().to_rgb8();
            assert_eq!(frame.dimensions(), (480, 480));
            assert!(frame.get_pixel(240, 240)[channel] > 200);
        }
        assert!(sample.note.contains("no audio track"));
        let video = video_frames(&bytes, "video/quicktime", &cancel).unwrap();
        let times: Vec<_> = video.frames.iter().map(|(time, _)| time.as_str()).collect();
        assert_eq!(times, ["0.0s", "0.4s", "0.9s", "1.4s", "1.8s"]);
        assert!(preview(b"invalid", "video/mp4", &cancel).is_err());
    }
}
