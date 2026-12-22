use std::ffi::OsString;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use enzui_iced_core::cancellation::{CancelCause, CancelToken};
use enzui_iced_core::user_file::SaveError;
use enzui_services::process_transport::{ProcessRequest, StdinPolicy};
use image::RgbaImage;
use photos_library::raster;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct VideoEdit {
    pub start: f32,
    pub end: f32,
    pub rotation: u8,
    pub flip: bool,
    pub mute: bool,
    pub speed: f32,
}

impl Default for VideoEdit {
    fn default() -> Self {
        Self {
            start: 0.0,
            end: 0.0,
            rotation: 0,
            flip: false,
            mute: false,
            speed: 1.0,
        }
    }
}

#[derive(Debug)]
pub(crate) struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub duration: f32,
}

fn run(
    path: &Path,
    args: Vec<OsString>,
    output_limit: usize,
    output_dir: Option<&Path>,
    cancelled: &(impl Fn() -> bool + Sync),
) -> Result<Vec<u8>> {
    anyhow::ensure!(!cancelled(), "video operation cancelled");
    let input = raster::open_media(path)?;
    let identity = input.metadata()?;
    let inherited = std::fs::read_to_string("/proc/self/limits")?;
    let file_limit = inherited
        .lines()
        .find(|line| line.starts_with("Max file size"))
        .and_then(|line| line.split_whitespace().nth(4))
        .and_then(|value| value.parse::<u64>().ok())
        .map_or(4 * 1024 * 1024 * 1024, |hard| {
            hard.min(4 * 1024 * 1024 * 1024)
        });
    let timeout = if output_dir.is_some() { 900 } else { 40 };
    let mut request = ProcessRequest::new(
        "/usr/bin/prlimit",
        StdinPolicy::Null,
        output_limit,
        32 * 1024,
        Duration::from_secs(timeout),
    )
    .arg("--as=1073741824")
    .arg(format!("--fsize={file_limit}"))
    .arg(format!("--cpu={timeout}"))
    .arg("--")
    .env("OMP_NUM_THREADS", "1");
    // Bubblewrap cannot start inside a Flatpak, which already confines the tool. It then sees
    // the real paths instead of the bound ones.
    let nested = !in_flatpak();
    let args: Vec<OsString> = if nested {
        request = request
            .args([
                "/usr/bin/bwrap",
                "--unshare-all",
                "--die-with-parent",
                "--new-session",
                "--ro-bind",
                "/usr",
                "/usr",
                "--symlink",
                "usr/lib",
                "/lib",
                "--symlink",
                "usr/lib",
                "/lib64",
                "--proc",
                "/proc",
                "--dev",
                "/dev",
                "--tmpfs",
                "/tmp",
                "--ro-bind",
            ])
            .arg(path)
            .arg("/input");
        if let Some(output) = output_dir {
            request = request.arg("--bind").arg(output).arg("/output");
        }
        args
    } else {
        args.into_iter()
            .map(|arg| real_path(arg, path, output_dir))
            .collect()
    };
    let cancel = CancelToken::new();
    let finished = AtomicBool::new(false);
    let output = std::thread::scope(|scope| {
        scope.spawn(|| {
            while !finished.load(Ordering::Acquire) {
                if cancelled() {
                    cancel.cancel(CancelCause::Cancelled);
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        // The held descriptor prevents inode reuse; the in-namespace check rejects a swapped bind source.
        let request = request.args(["/usr/bin/sh", "-c", "test \"$(/usr/bin/stat -Lc '%d:%i' \"$1\")\" = \"$2\" || exit 66; shift 2; exec \"$@\"", "photos-decoder"])
            .arg(if nested { Path::new("/input") } else { path })
            .arg(format!("{}:{}", identity.dev(), identity.ino())).args(args);
        let result = enzui_services::process_transport::run(request, &cancel);
        finished.store(true, Ordering::Release);
        result
    })?;
    anyhow::ensure!(!cancelled(), "video operation cancelled");
    anyhow::ensure!(
        output.status.success(),
        "video decoder: {}",
        String::from_utf8_lossy(&output.stderr)
            .chars()
            .take(240)
            .collect::<String>()
    );
    Ok(output.stdout)
}

pub(super) fn in_flatpak() -> bool {
    Path::new("/.flatpak-info").exists()
}

/// Turns the paths a confined tool sees into the real ones.
fn real_path(arg: OsString, input: &Path, output: Option<&Path>) -> OsString {
    if arg == "/input" {
        return input.into();
    }
    match (Path::new(&arg).strip_prefix("/output"), output) {
        (Ok(name), Some(output)) => output.join(name).into(),
        _ => arg,
    }
}

/// Whether the bubblewrap-confined FFmpeg tools can run; a Flatpak cannot nest that sandbox.
fn confined_tools_available() -> bool {
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        !in_flatpak()
            && [
                "/usr/bin/prlimit",
                "/usr/bin/bwrap",
                "/usr/bin/ffmpeg",
                "/usr/bin/ffprobe",
            ]
            .iter()
            .all(|tool| Path::new(tool).is_file())
    })
}

pub(crate) fn probe(path: &Path, cancelled: &(impl Fn() -> bool + Sync)) -> Result<VideoInfo> {
    if !confined_tools_available() {
        return gst_still(path, 0.0, cancelled).map(|(_, info)| info);
    }
    let args = [
        "/usr/bin/ffprobe",
        "-v",
        "error",
        "-protocol_whitelist",
        "file,pipe",
        "-select_streams",
        "v:0",
        "-show_entries",
        "stream=width,height:format=duration",
        "-of",
        "json",
        "/input",
    ]
    .map(OsString::from)
    .into();
    let bytes = run(path, args, 32 * 1024, None, cancelled)?;
    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
    let width = value["streams"][0]["width"]
        .as_u64()
        .context("missing video width")?;
    let height = value["streams"][0]["height"]
        .as_u64()
        .context("missing video height")?;
    anyhow::ensure!(
        width > 0
            && height > 0
            && width <= 32768
            && height <= 32768
            && width * height <= raster::MAX_PIXELS,
        "video exceeds the 64 megapixel frame limit"
    );
    let duration = value["format"]["duration"]
        .as_str()
        .and_then(|s| s.parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(0.0);
    Ok(VideoInfo {
        width: width as u32,
        height: height as u32,
        duration,
    })
}

pub(crate) fn frame(
    path: &Path,
    seconds: f32,
    limit: Option<u32>,
    cancelled: &(impl Fn() -> bool + Sync),
) -> Result<RgbaImage> {
    if !confined_tools_available() {
        let (pixels, _) = gst_still(path, seconds, cancelled)?;
        return Ok(match limit {
            Some(limit) if pixels.width().max(pixels.height()) > limit => {
                let scale = f64::from(limit) / f64::from(pixels.width().max(pixels.height()));
                image::imageops::thumbnail(
                    &pixels,
                    ((f64::from(pixels.width()) * scale).round() as u32).max(1),
                    ((f64::from(pixels.height()) * scale).round() as u32).max(1),
                )
            }
            _ => pixels,
        });
    }
    probe(path, cancelled)?;
    let mut args: Vec<OsString> = [
        "/usr/bin/ffmpeg",
        "-nostdin",
        "-v",
        "error",
        "-threads",
        "1",
        "-protocol_whitelist",
        "file,pipe",
        "-ss",
    ]
    .map(OsString::from)
    .into();
    args.push(format!("{:.6}", seconds.max(0.0)).into());
    args.extend(["-i", "/input", "-an", "-sn", "-frames:v", "1"].map(OsString::from));
    if let Some(limit) = limit {
        args.extend([
            OsString::from("-vf"),
            format!("scale={limit}:{limit}:force_original_aspect_ratio=decrease").into(),
        ]);
    }
    args.extend(["-threads", "1", "-f", "image2pipe", "-c:v", "png", "pipe:1"].map(OsString::from));
    let bytes = run(
        path,
        args,
        raster::MAX_ENCODED_BYTES as usize,
        None,
        cancelled,
    )?;
    Ok(raster::decode(&bytes, cancelled)?)
}

/// Decodes one frame and the stream facts in-process with GStreamer.
///
/// This path serves sandboxes where the confined FFmpeg helper cannot start; the Flatpak sandbox
/// is then the decoder's confinement.
fn gst_still(
    path: &Path,
    seconds: f32,
    cancelled: &(impl Fn() -> bool + Sync),
) -> Result<(RgbaImage, VideoInfo)> {
    use gstreamer as gst;
    use gstreamer::prelude::*;

    anyhow::ensure!(!cancelled(), "video operation cancelled");
    gst::init()?;
    let uri = url::Url::from_file_path(path)
        .map_err(|()| anyhow::anyhow!("video path is not absolute"))?;
    let playbin = gst::ElementFactory::make("playbin")
        .property("uri", uri.as_str())
        .property(
            "video-sink",
            // A hardware decoder keeps frames in graphics memory, which the sample conversion
            // below cannot read, unless the sink asks for system memory.
            gst::ElementFactory::make("appsink")
                .property("caps", gst::Caps::new_empty_simple("video/x-raw"))
                .property("sync", false)
                .build()?,
        )
        .build()?;
    playbin.set_property_from_str("flags", "video");
    struct Teardown(gst::Element);
    impl Drop for Teardown {
        fn drop(&mut self) {
            let _ = self.0.set_state(gst::State::Null);
        }
    }
    let playbin = Teardown(playbin);
    let bus = playbin.0.bus().context("video pipeline has no bus")?;
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let settle = || -> Result<()> {
        loop {
            anyhow::ensure!(!cancelled(), "video operation cancelled");
            anyhow::ensure!(
                std::time::Instant::now() < deadline,
                "video decoder timed out"
            );
            let Some(message) = bus.timed_pop_filtered(
                gst::ClockTime::from_mseconds(100),
                &[
                    gst::MessageType::AsyncDone,
                    gst::MessageType::Error,
                    gst::MessageType::Eos,
                ],
            ) else {
                continue;
            };
            match message.view() {
                gst::MessageView::AsyncDone(_) => return Ok(()),
                gst::MessageView::Error(error) => {
                    anyhow::bail!("video decoder: {}", error.error())
                }
                _ => anyhow::bail!("video ended before a frame was decoded"),
            }
        }
    };
    playbin.0.set_state(gst::State::Paused)?;
    settle()?;
    let duration = playbin
        .0
        .query_duration::<gst::ClockTime>()
        .map_or(0.0, |duration| duration.nseconds() as f32 / 1e9);
    if seconds > 0.0 {
        let target = if duration > 0.0 {
            seconds.min(duration)
        } else {
            seconds
        };
        playbin.0.seek_simple(
            gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
            gst::ClockTime::from_nseconds((f64::from(target) * 1e9) as u64),
        )?;
        settle()?;
    }
    let caps = gst::Caps::builder("video/x-raw")
        .field("format", "RGBA")
        .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
        .build();
    let sample = playbin
        .0
        .emit_by_name::<Option<gst::Sample>>("convert-sample", &[&caps])
        .context("the video has no decodable picture")?;
    let structure = sample
        .caps()
        .and_then(|caps| caps.structure(0))
        .context("decoded frame has no format")?;
    let width = u32::try_from(structure.get::<i32>("width")?)?;
    let height = u32::try_from(structure.get::<i32>("height")?)?;
    anyhow::ensure!(
        width > 0 && height > 0 && u64::from(width) * u64::from(height) <= raster::MAX_PIXELS,
        "video exceeds the 64 megapixel frame limit"
    );
    let buffer = sample.buffer().context("decoded frame has no pixels")?;
    let map = buffer.map_readable()?;
    let row = width as usize * 4;
    let stride = map.len() / height as usize;
    anyhow::ensure!(stride >= row, "decoded frame is truncated");
    let mut pixels = Vec::with_capacity(row * height as usize);
    for line in map.chunks(stride).take(height as usize) {
        pixels.extend_from_slice(&line[..row]);
    }
    let image = RgbaImage::from_raw(width, height, pixels).context("decoded frame is truncated")?;
    Ok((
        image,
        VideoInfo {
            width,
            height,
            duration,
        },
    ))
}

pub(crate) fn extract_edited_frame(
    path: &Path,
    seconds: f32,
    edit: VideoEdit,
    cancelled: &(impl Fn() -> bool + Sync),
) -> Result<PathBuf> {
    let pixels = frame(path, seconds, None, cancelled)?;
    let mut pixels = match edit.rotation % 4 {
        1 => image::imageops::rotate90(&pixels),
        2 => image::imageops::rotate180(&pixels),
        3 => image::imageops::rotate270(&pixels),
        _ => pixels,
    };
    if edit.flip {
        image::imageops::flip_horizontal_in_place(&mut pixels);
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    for suffix in 1..=1000 {
        let output = path.with_file_name(format!(
            "{stem}-frame-{:.0}ms-{suffix}.png",
            seconds.max(0.0) * 1000.0
        ));
        match super::export_encoded(
            &pixels,
            &Default::default(),
            &output,
            Default::default(),
            None,
            super::Existing::Keep,
            cancelled,
        ) {
            Ok(path) => return Ok(path),
            Err(_) if output.try_exists()? => continue,
            Err(error) => return Err(error),
        }
    }
    anyhow::bail!("no unused frame filename is available")
}

pub(crate) fn copy_atomic(
    source: &Path,
    destination: &Path,
    cancelled: &impl Fn() -> bool,
) -> Result<()> {
    copy_atomic_over(source, destination, super::Existing::Keep, cancelled)
}

fn copy_atomic_over(
    source: &Path,
    destination: &Path,
    existing: super::Existing<'_>,
    cancelled: &impl Fn() -> bool,
) -> Result<()> {
    let input = raster::open_media(source)?;
    let mut input = input.take(raster::MAX_MEDIA_BYTES + 1);
    let result = super::save_copy(destination, existing, |output| {
        let mut buffer = [0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            if cancelled() {
                return Err(std::io::Error::other("media copy cancelled"));
            }
            let length = input.read(&mut buffer)?;
            if length == 0 {
                return Ok(());
            }
            total += length as u64;
            if total > raster::MAX_MEDIA_BYTES {
                return Err(std::io::Error::other("media exceeds 64 GiB"));
            }
            output.write_all(&buffer[..length])?;
        }
    });
    match result {
        Ok(()) => Ok(()),
        Err(error)
            if error
                .downcast_ref::<SaveError>()
                .is_some_and(SaveError::was_published) =>
        {
            Err(error.context("media copy was published but its durability could not be confirmed"))
        }
        Err(error) => Err(error),
    }
}

pub(crate) fn export(
    path: &Path,
    destination: &Path,
    edit: VideoEdit,
    existing: super::Existing<'_>,
    cancelled: &(impl Fn() -> bool + Sync),
) -> Result<PathBuf> {
    anyhow::ensure!(
        destination
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("mp4")),
        "video copies use the MP4 extension"
    );
    super::ensure_not_original(destination, existing)?;
    anyhow::ensure!(
        matches!(existing, super::Existing::Replace { .. }) || !destination.try_exists()?,
        "“{}” already exists. Choose another name.",
        destination
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
    );
    let info = probe(path, cancelled)?;
    let end = if edit.end > 0.0 {
        edit.end.min(info.duration)
    } else {
        info.duration
    };
    anyhow::ensure!(
        edit.start.is_finite() && end.is_finite() && edit.start >= 0.0 && end - edit.start >= 0.05,
        "select a valid trim range"
    );
    anyhow::ensure!(
        edit.speed.is_finite() && (0.5..=2.0).contains(&edit.speed),
        "choose a speed between 0.5× and 2×"
    );
    let temporary = tempfile::tempdir()?;
    let mut args: Vec<OsString> = [
        "/usr/bin/ffmpeg",
        "-nostdin",
        "-v",
        "error",
        "-threads",
        "1",
        "-protocol_whitelist",
        "file,pipe",
        "-ss",
    ]
    .map(OsString::from)
    .into();
    args.push(edit.start.to_string().into());
    args.push("-t".into());
    args.push((end - edit.start).to_string().into());
    args.extend(["-i", "/input"].map(OsString::from));
    args.extend(["-map", "0:v:0"].map(OsString::from));
    if edit.mute {
        args.push("-an".into());
    } else {
        args.extend(["-map", "0:a?", "-c:a", "aac"].map(OsString::from));
        if edit.speed != 1.0 {
            args.extend([
                OsString::from("-af"),
                format!("atempo={}", edit.speed).into(),
            ]);
        }
    }
    let mut filters = Vec::new();
    match edit.rotation % 4 {
        1 => filters.push("transpose=1"),
        2 => filters.extend(["hflip", "vflip"]),
        3 => filters.push("transpose=2"),
        _ => {}
    }
    if edit.flip {
        filters.push("hflip");
    }
    filters.push("scale=trunc(iw/2)*2:trunc(ih/2)*2");
    let mut filters = filters.join(",");
    if edit.speed != 1.0 {
        filters.push_str(&format!(",setpts=(PTS-STARTPTS)/{}", edit.speed));
    }
    args.extend([OsString::from("-vf"), filters.into()]);
    args.extend(
        [
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "20",
            "-pix_fmt",
            "yuv420p",
            "-threads",
            "1",
            "-map_metadata",
            "-1",
            "-map_metadata:s",
            "-1",
            "-map_chapters",
            "-1",
            "-movflags",
            "+faststart",
            "/output/result.mp4",
        ]
        .map(OsString::from),
    );
    run(path, args, 1024, Some(temporary.path()), cancelled)?;
    copy_atomic_over(
        &temporary.path().join("result.mp4"),
        destination,
        existing,
        cancelled,
    )
    .map_err(|error| super::explain_save_failure(error, destination))?;
    Ok(destination.to_owned())
}

pub(crate) fn filmstrip(
    path: &Path,
    duration: f32,
    cancelled: &(impl Fn() -> bool + Sync),
) -> Result<Vec<iced::widget::image::Handle>> {
    (0..10)
        .map(|index| {
            let pixels = frame(path, duration * index as f32 / 10.0, Some(160), cancelled)?;
            Ok(iced::widget::image::Handle::from_rgba(
                pixels.width(),
                pixels.height(),
                pixels.into_raw(),
            ))
        })
        .collect()
}

pub(crate) fn transform_frame(
    source: &enzui_services::media::Rgba8Frame,
    edit: VideoEdit,
) -> Result<enzui_services::media::Rgba8Frame> {
    let pixels = RgbaImage::from_raw(source.width(), source.height(), source.pixels().to_vec())
        .context("invalid video frame")?;
    let mut pixels = match edit.rotation % 4 {
        1 => image::imageops::rotate90(&pixels),
        2 => image::imageops::rotate180(&pixels),
        3 => image::imageops::rotate270(&pixels),
        _ => pixels,
    };
    if edit.flip {
        image::imageops::flip_horizontal_in_place(&mut pixels);
    }
    Ok(enzui_services::media::Rgba8Frame::new(
        source.generation(),
        source.seq(),
        pixels.width(),
        pixels.height(),
        pixels.into_raw(),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_atomic_copy_streams_beyond_photo_limit_and_cancellation_leaves_no_file() {
        let sandbox = tempfile::tempdir().expect("sandbox");
        let source = sandbox.path().join("large.mov");
        std::fs::File::create(&source)
            .expect("source")
            .set_len(raster::MAX_ENCODED_BYTES + 100)
            .expect("sparse");
        let destination = sandbox.path().join("copy.mov");
        let count = std::cell::Cell::new(0);
        assert!(
            copy_atomic(&source, &destination, &|| {
                count.set(count.get() + 1);
                count.get() > 3
            })
            .is_err()
        );
        assert!(!destination.exists());
        copy_atomic(&source, &destination, &|| false).expect("streamed copy");
        assert_eq!(
            std::fs::metadata(&destination).expect("copy length").len(),
            raster::MAX_ENCODED_BYTES + 100
        );
        assert!(copy_atomic(&source, &destination, &|| false).is_err());
    }

    #[test]
    fn video_gstreamer_still_matches_the_confined_decoder_frame() {
        let sandbox = tempfile::tempdir().expect("sandbox");
        let clip = sandbox.path().join("clip.mp4");
        assert!(
            std::process::Command::new("ffmpeg")
                .args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=c=red:size=320x180:rate=10:duration=1,drawbox=x=0:y=0:w=160:h=180:color=blue:t=fill",
                    "-c:v",
                    "libx264",
                    "-pix_fmt",
                    "yuv420p",
                ])
                .arg(&clip)
                .status()
                .expect("ffmpeg")
                .success()
        );
        let (still, info) = gst_still(&clip, 0.5, &|| false).expect("gstreamer still");
        assert_eq!((info.width, info.height), (320, 180));
        assert!((info.duration - 1.0).abs() < 0.2, "{}", info.duration);
        let left = still.get_pixel(40, 90);
        let right = still.get_pixel(280, 90);
        assert!(left[2] > 200 && left[0] < 60, "{left:?}");
        assert!(right[0] > 200 && right[2] < 60, "{right:?}");
        if confined_tools_available() {
            let confined = frame(&clip, 0.5, None, &|| false).expect("confined frame");
            assert_eq!(confined.dimensions(), still.dimensions());
        }
        assert!(gst_still(&clip, 0.0, &|| true).is_err());
        let text = sandbox.path().join("not-video.mp4");
        std::fs::write(&text, b"plain text").expect("text");
        assert!(gst_still(&text, 0.0, &|| false).is_err());
    }
}
