//! Render a bounded, declarative storyboard without executing model-supplied code.
use crate::{gmail_send, native_carousel};
use image::{Rgb, RgbImage};
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const WIDTH: u32 = 1080;
const HEIGHT: u32 = 608;
const NIGHT: Rgb<u8> = Rgb([24, 52, 47]);
const PAPER: Rgb<u8> = Rgb([248, 246, 235]);
const ACCENT: Rgb<u8> = Rgb([206, 228, 166]);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Storyboard {
    title: String,
    scenes: Vec<Scene>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scene {
    title: String,
    caption: String,
    movement: Option<Movement>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Movement {
    from: String,
    to: String,
}

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, reason)
}

fn text(value: &str, limit: usize) -> bool {
    !value.trim().is_empty()
        && value.chars().count() <= limit
        && !value.chars().any(|ch| {
            ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

impl Storyboard {
    pub(super) fn parse(args: &Value) -> io::Result<Self> {
        let story: Self = serde_json::from_value(args.clone())
            .map_err(|_| invalid("Supply a title and two to five storyboard scenes."))?;
        if !text(&story.title, 70)
            || !(2..=5).contains(&story.scenes.len())
            || !story.scenes.iter().all(|scene| {
                text(&scene.title, 72)
                    && text(&scene.caption, 180)
                    && scene
                        .movement
                        .as_ref()
                        .is_none_or(|movement| text(&movement.from, 24) && text(&movement.to, 24))
            })
        {
            return Err(invalid("Use two to five scenes, short titles, captions up to 180 characters, and movement labels up to 24 characters."));
        }
        Ok(story)
    }
}

fn card(story: &Storyboard, scene: &Scene, index: usize) -> io::Result<RgbImage> {
    let [serif, sans] = native_carousel::fonts()?;
    let mut image = RgbImage::from_pixel(WIDTH, HEIGHT, NIGHT);
    native_carousel::block(&mut image, sans, &story.title, 49, ACCENT, 25..=29, 1)?;
    for x in 80..1000 {
        image.put_pixel(x, 110, ACCENT);
        image.put_pixel(x, 111, ACCENT);
    }
    let bottom = native_carousel::block(&mut image, serif, &scene.title, 143, PAPER, 42..=58, 2)?;
    native_carousel::block(
        &mut image,
        sans,
        &scene.caption,
        bottom + 19,
        PAPER,
        27..=34,
        4,
    )?;
    if let Some(movement) = &scene.movement {
        let labels = format!("Illustration   ·   {} to {}", movement.from, movement.to);
        native_carousel::block(&mut image, sans, &labels, 442, ACCENT, 21..=25, 1)?;
    }
    for x in 80..1000 {
        for y in 526..531 {
            image.put_pixel(
                x,
                y,
                if scene.movement.is_none()
                    && x < 80 + 920 * (index + 1) as u32 / story.scenes.len() as u32
                {
                    ACCENT
                } else {
                    Rgb([87, 123, 111])
                },
            );
        }
    }
    Ok(image)
}

fn executable() -> io::Result<PathBuf> {
    let found = if let Some(path) = std::env::var_os("KAGEHA_REPORT_FFMPEG") {
        Some(PathBuf::from(path)).filter(|path| path.is_absolute() && path.is_file())
    } else {
        std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .filter(|path| path.is_absolute())
                .map(|path| path.join("ffmpeg"))
                .find(|path| path.is_file())
        })
    };
    found.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "FFmpeg is unavailable on the render worker.",
        )
    })
}

fn run(executable: &Path, cwd: &Path, args: &[&str], deadline: Instant) -> io::Result<()> {
    let mut command = Command::new(executable);
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command
        .env_clear()
        .current_dir(cwd)
        .args(["-nostdin", "-loglevel", "error", "-y"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(io::Error::other("FFmpeg could not encode the video."))
            };
        }
        if Instant::now() >= deadline {
            #[cfg(unix)]
            // The renderer leads its own process group.
            unsafe {
                libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Video rendering timed out.",
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub(super) fn encode(source: &str) -> io::Result<Vec<u8>> {
    let story: Storyboard = serde_json::from_str(source)?;
    let ffmpeg = executable()?;
    let folder = tempfile::tempdir()?;
    let cwd = folder.path();
    let deadline = Instant::now() + Duration::from_secs(95);
    let mut manifest = String::new();
    for (index, scene) in story.scenes.iter().enumerate() {
        let still = format!("{index}.png");
        let clip = format!("{index}.mp4");
        card(&story, scene, index)?
            .save(cwd.join(&still))
            .map_err(io::Error::other)?;
        let mut args = vec![
            "-filter_complex_threads",
            "1",
            "-filter_threads",
            "1",
            "-loop",
            "1",
            "-framerate",
            "15",
            "-i",
            &still,
        ];
        if scene.movement.is_some() {
            args.extend([
                "-f",
                "lavfi",
                "-i",
                "color=c=0xCEE4A6:s=34x20:r=15:d=4",
                "-filter_complex",
                "[0:v][1:v]overlay=x=80+min(t/3.7\\,1)*886:y=518",
            ]);
        }
        args.extend([
            "-t", "4", "-an", "-threads", "1", "-c:v", "libx264", "-preset", "veryfast", "-crf",
            "24", "-pix_fmt", "yuv420p", &clip,
        ]);
        run(&ffmpeg, cwd, &args, deadline)?;
        use std::fmt::Write;
        let _ = writeln!(manifest, "file '{clip}'");
    }
    fs::write(cwd.join("clips.txt"), manifest)?;
    run(
        &ffmpeg,
        cwd,
        &[
            "-f",
            "concat",
            "-safe",
            "1",
            "-protocol_whitelist",
            "file",
            "-i",
            "clips.txt",
            "-c",
            "copy",
            "-movflags",
            "+faststart",
            "brief-explainer.mp4",
        ],
        deadline,
    )?;
    let output = cwd.join("brief-explainer.mp4");
    if fs::metadata(&output)?.len() > gmail_send::MAX_ATTACHMENT_BYTES {
        return Err(invalid("The clip exceeds the Gmail attachment limit."));
    }
    let bytes = fs::read(output)?;
    if bytes.get(4..8) != Some(b"ftyp") {
        return Err(io::Error::other("The renderer did not produce an MP4."));
    }
    Ok(bytes)
}
