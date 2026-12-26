use std::ffi::OsString;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use enzui_iced_core::cancellation::{CancelCause, CancelToken};
use enzui_services::process_transport::{ProcessRequest, StdinPolicy};
use iced::widget::image::Handle;
use image::{AnimationDecoder, ImageDecoder, ImageFormat, Limits, RgbaImage};
use photos_library::{raster, scan};

const MOTION_WIDTH: u32 = 480;
const MOTION_HEIGHT: u32 = 360;
pub(crate) const MOTION_FPS: f32 = 15.0;
const MAX_FRAMES: usize = 90;
const MAX_SOURCE_FRAMES: usize = 300;
const MAX_FRAME_DELAY_SECS: f64 = 2.0;
const DEFAULT_FRAME_DELAY_SECS: f64 = 0.1;

#[derive(Debug)]
pub(crate) struct Motion {
    pub path: PathBuf,
    pub frames: Vec<Handle>,
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

pub(crate) fn rendered_copy(path: &Path) -> bool {
    scan::is_camera_raw(path) || matches!(extension(path).as_str(), "psd" | "psb")
}

fn codec_dir() -> Result<PathBuf> {
    dirs::home_dir()
        .map(|home| home.join(".local/lib/enzim-photos/codecs"))
        .context("cannot locate the optional camera RAW decoder")
}

fn run_process(request: ProcessRequest, cancelled: &(impl Fn() -> bool + Sync)) -> Result<Vec<u8>> {
    anyhow::ensure!(!cancelled(), "decode cancelled");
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
        let output = enzui_services::process_transport::run(request, &cancel);
        finished.store(true, Ordering::Release);
        output
    })?;
    if !output.status.success() {
        eprintln!(
            "Photos: image decoder failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        anyhow::bail!("This file is damaged or isn't supported");
    }
    anyhow::ensure!(!cancelled(), "decode cancelled");
    Ok(output.stdout)
}

fn run_prlimit(
    program: &str,
    args: Vec<OsString>,
    output_limit: usize,
    cancelled: &(impl Fn() -> bool + Sync),
) -> Result<Vec<u8>> {
    let request = if Path::new("/usr/bin/prlimit").is_file() {
        ProcessRequest::new(
            "/usr/bin/prlimit",
            StdinPolicy::Null,
            output_limit,
            32 * 1024,
            Duration::from_secs(40),
        )
        .args(["--as=1073741824", "--cpu=35", "--", program])
        .args(args)
        .env("OMP_NUM_THREADS", "1")
    } else {
        ProcessRequest::new(
            program,
            StdinPolicy::Null,
            output_limit,
            32 * 1024,
            Duration::from_secs(40),
        )
        .args(args)
        .env("OMP_NUM_THREADS", "1")
    };
    run_process(request, cancelled)
}

fn helper(
    bytes: &[u8],
    args: Vec<OsString>,
    output_limit: usize,
    cancelled: &(impl Fn() -> bool + Sync),
    raw: bool,
) -> Result<Vec<u8>> {
    anyhow::ensure!(!cancelled(), "decode cancelled");
    let temporary = tempfile::tempdir()?;
    let input = temporary.path().join("input");
    std::fs::write(&input, bytes)?;
    let policy = temporary.path().join("policy");
    std::fs::create_dir(&policy)?;
    std::fs::write(
        policy.join("policy.xml"),
        r#"<policymap>
<policy domain="delegate" rights="none" pattern="*"/>
<policy domain="filter" rights="none" pattern="*"/>
<policy domain="coder" rights="none" pattern="*"/>
<policy domain="coder" rights="read|write" pattern="{PNG,JPEG,WEBP,BMP,GIF,TIFF,ICO,TGA,PNM,QOI,HDR,EXR,HEIC,AVIF,JXL,PSD,PSB}"/>
<policy domain="resource" name="memory" value="256MiB"/>
<policy domain="resource" name="map" value="0"/>
<policy domain="resource" name="disk" value="0"/>
<policy domain="resource" name="thread" value="1"/>
<policy domain="resource" name="width" value="32768"/>
<policy domain="resource" name="height" value="32768"/>
<policy domain="resource" name="list-length" value="128"/>
</policymap>"#,
    )?;
    let mut request = ProcessRequest::new(
        "/usr/bin/prlimit",
        StdinPolicy::Null,
        output_limit,
        32 * 1024,
        Duration::from_secs(40),
    )
    .args(["--as=1073741824", "--cpu=35", "--"]);
    if !super::sandbox::available() {
        request = request
            .arg(super::sandbox::launcher())
            .arg(&input)
            .arg("-")
            .arg(if args[0] == "/usr/bin/magick" {
                policy.as_path()
            } else {
                Path::new("-")
            })
            .args(args.iter().map(|a| super::sandbox::real_path(a, &input)));
    } else {
    request = request.args([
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
    .arg(input)
    .arg("/input")
    .arg("--ro-bind")
    .arg(policy)
    .arg("/policy")
    .env("MAGICK_CONFIGURE_PATH", "/policy")
    .env("OMP_NUM_THREADS", "1");
    if raw {
        let codecs = codec_dir()?;
        anyhow::ensure!(
            codecs.join("usr/bin/dcraw_emu").is_file(),
            "camera RAW viewing requires LibRaw (dcraw_emu)"
        );
        request = request
            .args(["--ro-bind"])
            .arg(codecs)
            .arg("/codecs")
            .env("LD_LIBRARY_PATH", "/codecs/usr/lib");
    }
    request = request.args(args);
    }
    run_process(request, cancelled)
}

fn is_avif(bytes: &[u8]) -> bool {
    if bytes.get(4..8) != Some(b"ftyp") {
        return false;
    }
    let length = bytes
        .get(..4)
        .and_then(|v| v.try_into().ok())
        .map(u32::from_be_bytes)
        .unwrap_or(0) as usize;
    let end = if length == 0 {
        bytes.len()
    } else {
        length.min(bytes.len())
    }
    .min(256);
    if end < 12 {
        return false;
    }
    if matches!(&bytes[8..12], b"avif" | b"avis") {
        return true;
    }
    bytes.get(16..end).is_some_and(|compat| {
        compat
            .as_chunks::<4>()
            .0
            .iter()
            .any(|b| matches!(b, b"avif" | b"avis"))
    })
}

fn probe_dimensions(input: &Path, cancelled: &(impl Fn() -> bool + Sync)) -> Result<(u32, u32)> {
    let mut args: Vec<OsString> = [
        "-v",
        "error",
        "-protocol_whitelist",
        "file,pipe",
        "-select_streams",
        "v:0",
        "-show_entries",
        "stream=width,height",
        "-of",
        "json",
    ]
    .map(OsString::from)
    .into();
    args.push(input.as_os_str().to_owned());
    let output = run_prlimit("/usr/bin/ffprobe", args, 16 * 1024, cancelled)?;
    let probe: serde_json::Value = serde_json::from_slice(&output)?;
    let stream = &probe["streams"][0];
    let width = stream["width"].as_u64().context("missing frame width")?;
    let height = stream["height"].as_u64().context("missing frame height")?;
    anyhow::ensure!(
        width > 0
            && height > 0
            && width <= 32_768
            && height <= 32_768
            && width.saturating_mul(height) <= raster::MAX_PIXELS,
        "This photo is larger than 64 megapixels"
    );
    Ok((u32::try_from(width)?, u32::try_from(height)?))
}

fn decode_with_ffmpeg(
    bytes: &[u8],
    extension: &str,
    limit: Option<u32>,
    cancelled: &(impl Fn() -> bool + Sync),
) -> Result<RgbaImage> {
    anyhow::ensure!(!cancelled(), "decode cancelled");
    anyhow::ensure!(
        bytes.len() as u64 <= raster::MAX_ENCODED_BYTES,
        "This photo is larger than 64 megapixels or 128 MB"
    );
    let temporary = tempfile::tempdir()?;
    let input = temporary.path().join(format!("input.{extension}"));
    std::fs::write(&input, bytes)?;
    probe_dimensions(&input, cancelled)?;
    let mut args: Vec<OsString> = [
        "-nostdin",
        "-v",
        "error",
        "-threads",
        "1",
        "-protocol_whitelist",
        "file,pipe",
        "-i",
    ]
    .map(OsString::from)
    .into();
    args.push(input.into_os_string());
    args.extend(["-an", "-sn", "-frames:v", "1"].map(OsString::from));
    if let Some(limit) = limit {
        let limit = limit.max(1);
        args.extend([
            OsString::from("-vf"),
            format!(
                "scale=w=max(1\\,min(iw\\,{limit})):h=max(1\\,min(ih\\,{limit})):force_original_aspect_ratio=decrease"
            )
            .into(),
        ]);
    }
    args.extend(["-threads", "1", "-f", "image2pipe", "-c:v", "png", "pipe:1"].map(OsString::from));
    let output = run_prlimit(
        "/usr/bin/ffmpeg",
        args,
        raster::MAX_ENCODED_BYTES as usize,
        cancelled,
    )?;
    raster::decode(&output, cancelled).map_err(Into::into)
}

// Use a reduced inverse DCT for large sequential RGB JPEGs. Leave
// progressive, profiled and unusual images to the color-managed decoder, except
// for a photo with more pixels than that one admits: only the reduced pixels
// are allocated here, so it can still be shown.
pub(super) fn scaled_jpeg(
    bytes: &[u8],
    limit: u32,
    cancelled: &impl Fn() -> bool,
) -> Option<(RgbaImage, (u32, u32))> {
    use jpeg_decoder::{CodingProcess, Decoder, PixelFormat};
    let side = u16::try_from(limit).ok()?.max(1);
    let mut decoder = Decoder::new(bytes);
    decoder.read_info().ok()?;
    let info = decoder.info()?;
    if info.pixel_format != PixelFormat::RGB24
        || info.coding_process != CodingProcess::DctSequential
        || info.width.max(info.height) > 32768
        || info.width.max(info.height) / 2 < side
        || cancelled()
    {
        return None;
    }
    let oversized = u64::from(info.width) * u64::from(info.height) > raster::MAX_PIXELS;
    let (w, h) = decoder.scale(side, side).ok()?;
    if u64::from(w) * u64::from(h) > raster::MAX_PIXELS {
        return None;
    }
    decoder.set_max_decoding_buffer_size(usize::from(w) * usize::from(h) * 3);
    let rgb = decoder.decode().ok()?;
    let profile = decoder.icc_profile();
    if cancelled() || (profile.is_some() && !oversized) {
        return None;
    }
    let mut image =
        image::DynamicImage::ImageRgb8(image::RgbImage::from_raw(w.into(), h.into(), rgb)?);
    let mut dimensions = (u32::from(info.width), u32::from(info.height));
    if let Some(orientation) = decoder
        .exif_data()
        .and_then(image::metadata::Orientation::from_exif_chunk)
    {
        use image::metadata::Orientation::{Rotate90, Rotate90FlipH, Rotate270, Rotate270FlipH};
        if matches!(
            orientation,
            Rotate90 | Rotate270 | Rotate90FlipH | Rotate270FlipH
        ) {
            dimensions = (dimensions.1, dimensions.0);
        }
        image.apply_orientation(orientation);
    }
    let mut pixels = image.into_rgba8();
    if let Some(profile) = profile {
        raster::normalize_rgb(&mut pixels, &profile, cancelled).ok()?;
    }
    Some((pixels, dimensions))
}

pub(crate) fn decode(
    path: &Path,
    bytes: &[u8],
    limit: Option<u32>,
    cancelled: &(impl Fn() -> bool + Sync),
) -> Result<RgbaImage> {
    if scan::is_camera_raw(path) {
        let mut args: Vec<OsString> = ["-w", "-q", "0", "-T", "-Z", "-"]
            .map(OsString::from)
            .into();
        if limit.is_some() {
            args.push("-h".into());
        }
        let output_limit = raster::MAX_ENCODED_BYTES as usize;
        // The Flatpak brings its own decoder and cannot nest the helper's sandbox.
        let output = if super::video::in_flatpak() && !super::video::uses_launcher() {
            let temporary = tempfile::tempdir()?;
            let input = temporary.path().join("input");
            std::fs::write(&input, bytes)?;
            args.push(input.into());
            run_prlimit("/app/bin/dcraw_emu", args, output_limit, cancelled)?
        } else {
            args.insert(0, "/codecs/usr/bin/dcraw_emu".into());
            args.push("/input".into());
            helper(bytes, args, output_limit, cancelled, true)?
        };
        return raster::decode(&output, cancelled).map_err(Into::into);
    }
    if let Some(side) = limit
        && bytes.len() as u64 <= raster::MAX_ENCODED_BYTES
        && bytes.starts_with(&[0xff, 0xd8])
        && let Some((pixels, _)) = scaled_jpeg(bytes, side, cancelled)
    {
        return Ok(pixels);
    }
    anyhow::ensure!(!cancelled(), "decode cancelled");
    let limits = enzui_iced_core::decode_limits::DecodeLimits {
        max_encoded_bytes: raster::MAX_ENCODED_BYTES,
        max_width: 32768,
        max_height: 32768,
        max_pixels: raster::MAX_PIXELS,
        max_rgba_bytes: raster::MAX_PIXELS * 4,
    };
    let asset = if let Some(side) = limit {
        enzui_iced_resources::decode_static_resized(bytes, &limits, side, side, cancelled)
    } else {
        enzui_iced_resources::decode_static(bytes, &limits, cancelled)
    };
    if let Ok(asset) = asset {
        return super::pixels_from_handle(asset.handle);
    }
    anyhow::ensure!(!cancelled(), "decode cancelled");
    match raster::decode(bytes, cancelled) {
        Ok(pixels) => return Ok(pixels),
        Err(error @ raster::RasterError::TooLarge) => return Err(error.into()),
        Err(_) => {}
    }
    if is_avif(bytes) || extension(path) == "avif" {
        return decode_with_ffmpeg(bytes, "avif", limit, cancelled);
    }
    let extension = extension(path);
    // The Flatpak runtime has FFmpeg but not ImageMagick.
    if matches!(extension.as_str(), "jxl" | "tga" | "psd")
        && !Path::new("/usr/bin/magick").is_file()
    {
        return decode_with_ffmpeg(bytes, &extension, limit, cancelled);
    }
    let format = match extension.as_str() {
        "psd" => "PSD",
        "psb" => "PSB",
        "heic" | "heif" | "heics" | "heifs" => "HEIC",
        "jxl" => "JXL",
        "tga" => "TGA",
        _ => anyhow::bail!("no decoder is available for this image"),
    };
    let input = format!("{format}:/input[0]");
    let dimensions = helper(
        bytes,
        [
            "/usr/bin/magick",
            "identify",
            "-ping",
            "-format",
            "%w %h",
            &input,
        ]
        .map(OsString::from)
        .into(),
        1024,
        cancelled,
        false,
    )?;
    let dimensions = String::from_utf8(dimensions)?;
    let mut values = dimensions
        .split_whitespace()
        .filter_map(|v| v.parse::<u32>().ok());
    let (w, h) = (
        values.next().context("missing image width")?,
        values.next().context("missing image height")?,
    );
    anyhow::ensure!(
        w > 0
            && h > 0
            && w <= 32768
            && h <= 32768
            && u64::from(w) * u64::from(h) <= raster::MAX_PIXELS,
        "This photo is larger than 64 megapixels"
    );
    let mut args: Vec<OsString> = [
        "/usr/bin/magick",
        &input,
        "-auto-orient",
        "-colorspace",
        "sRGB",
        "-depth",
        "8",
    ]
    .map(OsString::from)
    .into();
    if let Some(limit) = limit {
        args.extend([
            OsString::from("-thumbnail"),
            format!("{limit}x{limit}>").into(),
        ]);
    }
    args.push("png:-".into());
    let output = helper(
        bytes,
        args,
        raster::MAX_ENCODED_BYTES as usize,
        cancelled,
        false,
    )?;
    raster::decode(&output, cancelled).map_err(Into::into)
}

fn check_decoder_limits<D: ImageDecoder>(decoder: &mut D) -> Result<()> {
    let (w, h) = decoder.dimensions();
    anyhow::ensure!(
        w > 0
            && h > 0
            && w <= 32_768
            && h <= 32_768
            && u64::from(w) * u64::from(h) <= raster::MAX_PIXELS,
        "This photo is larger than 64 megapixels"
    );
    let mut limits = Limits::default();
    limits.max_image_width = Some(32_768);
    limits.max_image_height = Some(32_768);
    limits.max_alloc = Some(raster::MAX_PIXELS * 4);
    decoder.set_limits(limits)?;
    Ok(())
}

fn frame_delay_secs(delay: image::Delay) -> f64 {
    let (num, den) = delay.numer_denom_ms();
    let raw_ms = if den == 0 {
        0.0
    } else {
        f64::from(num) / f64::from(den)
    };
    if raw_ms < 20.0 {
        DEFAULT_FRAME_DELAY_SECS
    } else {
        (raw_ms / 1000.0).min(MAX_FRAME_DELAY_SECS)
    }
}

fn motion_handle(pixels: &RgbaImage) -> Handle {
    let resized = if pixels.width() > MOTION_WIDTH || pixels.height() > MOTION_HEIGHT {
        let ratio = (f64::from(MOTION_WIDTH) / f64::from(pixels.width()))
            .min(f64::from(MOTION_HEIGHT) / f64::from(pixels.height()));
        let w = (f64::from(pixels.width()) * ratio).round().max(1.0) as u32;
        let h = (f64::from(pixels.height()) * ratio).round().max(1.0) as u32;
        image::imageops::resize(pixels, w, h, image::imageops::FilterType::Triangle)
    } else {
        pixels.clone()
    };
    Handle::from_rgba(resized.width(), resized.height(), resized.into_raw())
}

fn collect_motion_frames(
    frames: image::Frames<'_>,
    cancelled: &(impl Fn() -> bool + Sync),
) -> Result<Vec<Handle>> {
    let step = 1.0 / f64::from(MOTION_FPS);
    let mut output = Vec::new();
    let mut elapsed = 0.0_f64;
    let mut distinct = 0usize;
    for (source_count, frame) in frames.enumerate() {
        anyhow::ensure!(!cancelled(), "decode cancelled");
        if output.len() >= MAX_FRAMES || source_count >= MAX_SOURCE_FRAMES {
            break;
        }
        let frame = frame?;
        distinct += 1;
        let end = elapsed + frame_delay_secs(frame.delay());
        let mut handle: Option<Handle> = None;
        while output.len() < MAX_FRAMES && (output.len() as f64 * step) < end {
            output.push(
                handle
                    .get_or_insert_with(|| motion_handle(frame.buffer()))
                    .clone(),
            );
        }
        // Keep short multi-frame clips animated even when frame 2 finishes within the first tick.
        if distinct == 2 && output.len() < 2 {
            output.push(
                handle
                    .get_or_insert_with(|| motion_handle(frame.buffer()))
                    .clone(),
            );
        }
        elapsed = end;
    }
    if distinct <= 1 {
        return Ok(Vec::new());
    }
    Ok(output)
}

fn native_motion(
    bytes: &[u8],
    cancelled: &(impl Fn() -> bool + Sync),
) -> Result<Option<Vec<Handle>>> {
    anyhow::ensure!(!cancelled(), "decode cancelled");
    match image::guess_format(bytes).ok() {
        Some(ImageFormat::Gif) => {
            let mut decoder = image::codecs::gif::GifDecoder::new(Cursor::new(bytes))?;
            check_decoder_limits(&mut decoder)?;
            Ok(Some(collect_motion_frames(
                decoder.into_frames(),
                cancelled,
            )?))
        }
        Some(ImageFormat::WebP) => {
            let mut decoder = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes))?;
            if !decoder.has_animation() {
                return Ok(Some(Vec::new()));
            }
            check_decoder_limits(&mut decoder)?;
            Ok(Some(collect_motion_frames(
                decoder.into_frames(),
                cancelled,
            )?))
        }
        Some(ImageFormat::Png) => {
            let mut decoder = image::codecs::png::PngDecoder::new(Cursor::new(bytes))?;
            if !decoder.is_apng()? {
                return Ok(Some(Vec::new()));
            }
            check_decoder_limits(&mut decoder)?;
            Ok(Some(collect_motion_frames(
                decoder.apng()?.into_frames(),
                cancelled,
            )?))
        }
        _ => Ok(None),
    }
}

fn select_native_frame(
    frames: image::Frames<'_>,
    frame_index: usize,
    cancelled: &(impl Fn() -> bool + Sync),
) -> Result<RgbaImage> {
    let target = frame_index as f64 / f64::from(MOTION_FPS);
    let mut elapsed = 0.0_f64;
    let mut selected = None;
    for (source_count, frame) in frames.enumerate() {
        anyhow::ensure!(!cancelled(), "decode cancelled");
        if source_count >= MAX_SOURCE_FRAMES {
            break;
        }
        let frame = frame?;
        elapsed += frame_delay_secs(frame.delay());
        selected = Some(frame.into_buffer());
        if elapsed > target {
            break;
        }
    }
    selected.context("animation contains no frames")
}

fn native_extract_frame(
    bytes: &[u8],
    frame_index: usize,
    cancelled: &(impl Fn() -> bool + Sync),
) -> Result<Option<RgbaImage>> {
    anyhow::ensure!(!cancelled(), "decode cancelled");
    match image::guess_format(bytes).ok() {
        Some(ImageFormat::Gif) => {
            let mut decoder = image::codecs::gif::GifDecoder::new(Cursor::new(bytes))?;
            check_decoder_limits(&mut decoder)?;
            Ok(Some(select_native_frame(
                decoder.into_frames(),
                frame_index,
                cancelled,
            )?))
        }
        Some(ImageFormat::WebP) => {
            let mut decoder = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes))?;
            if !decoder.has_animation() {
                return Ok(None);
            }
            check_decoder_limits(&mut decoder)?;
            Ok(Some(select_native_frame(
                decoder.into_frames(),
                frame_index,
                cancelled,
            )?))
        }
        Some(ImageFormat::Png) => {
            let mut decoder = image::codecs::png::PngDecoder::new(Cursor::new(bytes))?;
            if !decoder.is_apng()? {
                return Ok(None);
            }
            check_decoder_limits(&mut decoder)?;
            Ok(Some(select_native_frame(
                decoder.apng()?.into_frames(),
                frame_index,
                cancelled,
            )?))
        }
        _ => Ok(None),
    }
}

fn sequence_brand(bytes: &[u8]) -> bool {
    if bytes.get(4..8) != Some(b"ftyp") {
        return false;
    }
    let length = bytes
        .get(..4)
        .and_then(|v| v.try_into().ok())
        .map(u32::from_be_bytes)
        .unwrap_or(0) as usize;
    bytes
        .get(8..length.min(bytes.len()).min(256))
        .is_some_and(|brands| {
            brands
                .as_chunks::<4>()
                .0
                .iter()
                .any(|brand| matches!(brand, b"msf1" | b"hevc" | b"hevx" | b"avis"))
        })
}

pub(crate) use photos_library::scan::motion_companion;

pub(crate) fn motion(
    path: &Path,
    cancelled: &(impl Fn() -> bool + Sync),
) -> Result<Option<Motion>> {
    let ext = extension(path);
    let companion = motion_companion(path);
    let (path, bytes) = if let Some(companion) = companion {
        let bytes = raster::read_bounded(&companion)?;
        (companion, bytes)
    } else {
        let maybe_animated = matches!(
            ext.as_str(),
            "gif" | "webp" | "png" | "apng" | "avif" | "heic" | "heif" | "heics" | "heifs"
        );
        let bytes = raster::read_bounded(path)?;
        if let Some(frames) = native_motion(&bytes, cancelled)? {
            return Ok((frames.len() > 1).then(|| Motion {
                path: path.to_owned(),
                frames,
            }));
        }
        let heif_or_avif_sequence = sequence_brand(&bytes);
        if !maybe_animated && !heif_or_avif_sequence {
            return Ok(None);
        }
        if matches!(ext.as_str(), "heic" | "heif" | "avif") && !heif_or_avif_sequence {
            return Ok(None);
        }
        (path.to_owned(), bytes)
    };
    let temporary = tempfile::tempdir()?;
    let input = temporary.path().join("input");
    std::fs::write(&input, &bytes)?;
    probe_dimensions(&input, cancelled)?;
    let mut args: Vec<OsString> = [
        "-nostdin",
        "-v",
        "error",
        "-threads",
        "1",
        "-protocol_whitelist",
        "file,pipe",
        "-i",
    ]
    .map(OsString::from)
    .into();
    args.push(input.into_os_string());
    args.extend(
        [
            "-an",
            "-sn",
            "-vf",
            "fps=15,scale=480:360:force_original_aspect_ratio=decrease,pad=480:360:(ow-iw)/2:(oh-ih)/2:color=black@0,format=rgba",
            "-frames:v",
            "90",
            "-threads",
            "1",
            "-f",
            "rawvideo",
            "pipe:1",
        ]
        .map(OsString::from),
    );
    let frame_bytes = (MOTION_WIDTH * MOTION_HEIGHT * 4) as usize;
    let output = run_prlimit("/usr/bin/ffmpeg", args, MAX_FRAMES * frame_bytes, cancelled)?;
    anyhow::ensure!(
        output.len() % frame_bytes == 0,
        "motion decoder returned an incomplete frame"
    );
    let frames: Vec<_> = output
        .chunks_exact(frame_bytes)
        .map(|pixels| Handle::from_rgba(MOTION_WIDTH, MOTION_HEIGHT, pixels.to_vec()))
        .collect();
    Ok((frames.len() > 1).then(|| Motion { path, frames }))
}

fn save_extracted_frame(
    path: &Path,
    frame: usize,
    pixels: &RgbaImage,
    cancelled: &(impl Fn() -> bool + Sync),
) -> Result<PathBuf> {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    for suffix in 1..=1000 {
        let target = path.with_file_name(format!("{stem}-frame-{}-{suffix}.png", frame + 1));
        match super::export_encoded(
            pixels,
            &Default::default(),
            &target,
            super::ExportOptions::default(),
            None,
            super::Existing::Keep,
            cancelled,
        ) {
            Ok(path) => return Ok(path),
            Err(_) if target.exists() => continue,
            Err(error) => return Err(error),
        }
    }
    anyhow::bail!("no unused frame filename is available")
}

pub(crate) fn extract_frame(
    path: &Path,
    frame: usize,
    cancelled: &(impl Fn() -> bool + Sync),
) -> Result<PathBuf> {
    let bytes = raster::read_bounded(path)?;
    if let Some(pixels) = native_extract_frame(&bytes, frame, cancelled)? {
        return save_extracted_frame(path, frame, &pixels, cancelled);
    }
    let temporary = tempfile::tempdir()?;
    let input = temporary.path().join("input");
    std::fs::write(&input, &bytes)?;
    probe_dimensions(&input, cancelled)?;
    let seconds = format!("{:.6}", frame as f32 / MOTION_FPS);
    let mut args: Vec<OsString> = [
        "-nostdin",
        "-v",
        "error",
        "-threads",
        "1",
        "-protocol_whitelist",
        "file,pipe",
        "-i",
    ]
    .map(OsString::from)
    .into();
    args.push(input.into_os_string());
    args.extend(
        [
            "-ss",
            &seconds,
            "-frames:v",
            "1",
            "-threads",
            "1",
            "-f",
            "image2pipe",
            "-c:v",
            "png",
            "pipe:1",
        ]
        .map(OsString::from),
    );
    let output = run_prlimit(
        "/usr/bin/ffmpeg",
        args,
        raster::MAX_ENCODED_BYTES as usize,
        cancelled,
    )?;
    let pixels = raster::decode(&output, cancelled)?;
    save_extracted_frame(path, frame, &pixels, cancelled)
}

pub(crate) fn may_animate(path: &Path, bytes: &[u8]) -> bool {
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return true;
    }
    match extension(path).as_str() {
        "gif" | "heics" | "heifs" => true,
        "heic" | "heif" | "avif" => sequence_brand(bytes),
        "png" | "apng" => bytes.windows(4).any(|v| v == b"acTL"),
        "webp" => bytes.windows(4).any(|v| v == b"ANIM"),
        _ => is_avif(bytes) && sequence_brand(bytes),
    }
}
