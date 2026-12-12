use std::collections::HashSet;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::catalog::{Photo, PhotoId};
use crate::metadata;
use crate::raster::MAX_ENCODED_BYTES;

/// Discovery caps prevent unexpected mount trees from monopolizing the process.
#[derive(Debug, Clone, Copy)]
pub struct ScanLimits {
    pub max_photos: usize,
    pub max_entries: usize,
    pub max_depth: usize,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self {
            max_photos: 100_000,
            max_entries: 300_000,
            max_depth: 32,
        }
    }
}

#[derive(Debug, Default)]
pub struct ScanReport {
    pub photos: Vec<Photo>,
    pub warnings: Vec<String>,
    pub skipped: usize,
    pub truncated: bool,
    pub cancelled: bool,
}

/// Recursively discovers supported photos without following child symlinks.
/// Roots may be symlinks selected by the user; overlapping roots are deduplicated.
#[must_use]
pub fn scan(roots: &[PathBuf], limits: ScanLimits, cancelled: impl Fn() -> bool) -> ScanReport {
    rescan(roots, limits, &[], cancelled, |_| {})
}

/// Refreshes a live library, reusing headers with unchanged path, length and
/// modification time. The observer sees discovery order before the final sort.
#[must_use]
pub fn rescan(
    roots: &[PathBuf],
    limits: ScanLimits,
    previous: &[Photo],
    cancelled: impl Fn() -> bool,
    progress: impl FnMut(&[Photo]),
) -> ScanReport {
    std::thread::scope(|scope| scan_tree(roots, limits, previous, cancelled, scope, progress))
}

type Pending = Vec<(PathBuf, fs::Metadata)>;
fn scan_tree<'a>(
    roots: &[PathBuf],
    limits: ScanLimits,
    previous: &[Photo],
    cancelled: impl Fn() -> bool,
    scope: &'a std::thread::Scope<'a, '_>,
    mut progress: impl FnMut(&[Photo]),
) -> ScanReport {
    let mut readers = Vec::new();
    let mut flush =
        |pending: &mut Pending, report: &mut ScanReport, progress: &mut dyn FnMut(&[Photo])| {
            if pending.len() >= 16 && readers.is_empty() {
                readers.extend((0..4).map(|_| HeaderReader::new(scope)));
            }
            read_headers(pending, report, progress, &readers);
        };
    let known: std::collections::HashMap<_, _> =
        previous.iter().map(|p| (p.path.as_path(), p)).collect();
    let mut report = ScanReport::default();
    let mut pending = Vec::with_capacity(128);
    let mut visited = HashSet::new();
    let mut stack: Vec<(PathBuf, usize)> = roots.iter().rev().cloned().map(|p| (p, 0)).collect();
    let mut entries = 0usize;
    while let Some((path, depth)) = stack.pop() {
        if cancelled() {
            report.cancelled = true;
            break;
        }
        if entries >= limits.max_entries || report.photos.len() >= limits.max_photos {
            report.truncated = true;
            break;
        }
        entries += 1;
        // A child comes from read_dir on an already canonical parent.
        // Resolve selected roots once and reject child symlinks at visit time.
        let path = if depth == 0 {
            let Ok(root) = fs::canonicalize(&path) else {
                warn(&mut report, format!("Cannot access {}", path.display()));
                continue;
            };
            root
        } else {
            path
        };
        let Ok(meta) = fs::symlink_metadata(&path) else {
            report.skipped += 1;
            continue;
        };
        if meta.is_symlink() || !visited.insert(path.clone()) {
            continue;
        }
        if meta.is_dir() {
            if depth >= limits.max_depth {
                report.truncated = true;
                continue;
            }
            let children = match fs::read_dir(&path) {
                Ok(children) => children,
                Err(error) => {
                    warn(
                        &mut report,
                        format!("Cannot read {}: {error}", path.display()),
                    );
                    continue;
                }
            };
            for child in children {
                if cancelled() {
                    report.cancelled = true;
                    break;
                }
                let Ok(child) = child else {
                    report.skipped += 1;
                    continue;
                };
                let Ok(kind) = child.file_type() else {
                    report.skipped += 1;
                    continue;
                };
                if kind.is_symlink() || (!kind.is_dir() && !kind.is_file()) {
                    continue;
                }
                if child.file_name().as_encoded_bytes().starts_with(b".") {
                    continue;
                }
                if stack.len().saturating_add(entries) >= limits.max_entries {
                    report.truncated = true;
                    break;
                }
                stack.push((child.path(), depth + 1));
            }
        } else if meta.is_file() && is_supported_path(&path) {
            if is_video_path(&path) && paired_movie(&path) {
                continue;
            }
            let cached = known.get(path.as_path()).filter(|old| {
                old.bytes == meta.len()
                    && meta
                        .modified()
                        .ok()
                        .map(|t| t.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos())
                        == Some(old.modified_ns)
            });
            if let Some(old) = cached {
                report.photos.push((*old).clone());
                progress(&report.photos);
            } else {
                pending.push((path, meta));
            }
            if pending.len() == 128 || pending.len() + report.photos.len() == limits.max_photos {
                flush(&mut pending, &mut report, &mut progress);
            }
        }
    }
    if !report.cancelled {
        flush(&mut pending, &mut report, &mut progress);
    }
    report.photos.sort_by(|a, b| {
        b.captured_at
            .cmp(&a.captured_at)
            .then_with(|| a.path.cmp(&b.path))
    });
    report
}

// A persistent set of readers keeps large metadata scratch allocations
// in the same few allocator arenas across all batches of a scan.
struct HeaderReader {
    jobs: std::sync::mpsc::SyncSender<Pending>,
    results: std::sync::mpsc::Receiver<Vec<Option<Photo>>>,
}

impl HeaderReader {
    fn new<'a>(scope: &'a std::thread::Scope<'a, '_>) -> Self {
        let (jobs, input) = std::sync::mpsc::sync_channel::<Pending>(1);
        let (output, results) = std::sync::mpsc::sync_channel(1);
        scope.spawn(move || {
            for batch in input {
                let photos = batch
                    .into_iter()
                    .map(|(path, meta)| photo(&path, &meta).ok())
                    .collect();
                if output.send(photos).is_err() {
                    break;
                }
            }
        });
        Self { jobs, results }
    }
}

fn read_headers(
    pending: &mut Pending,
    report: &mut ScanReport,
    progress: &mut dyn FnMut(&[Photo]),
    readers: &[HeaderReader],
) {
    let mut accept = |result: Option<Photo>| {
        if let Some(photo) = result {
            report.photos.push(photo);
            progress(&report.photos);
        } else {
            report.skipped += 1;
        }
    };
    if pending.len() < 16 {
        for (path, meta) in pending.drain(..) {
            accept(photo(&path, &meta).ok());
        }
        return;
    }
    let chunk = pending.len().div_ceil(readers.len());
    let mut remaining = pending.drain(..);
    for reader in readers {
        reader
            .jobs
            .send(remaining.by_ref().take(chunk).collect())
            .expect("header reader");
    }
    // Preserve traversal order even when reads complete out of order.
    for reader in readers {
        for result in reader.results.recv().expect("header result") {
            accept(result);
        }
    }
}

fn warn(report: &mut ScanReport, warning: String) {
    if report.warnings.len() < 20 {
        report.warnings.push(warning);
    }
    report.skipped += 1;
}

/// Discoverable photo and video formats, including optional host-provided decoders.
#[must_use]
pub fn is_supported_path(path: &Path) -> bool {
    if is_video_path(path) {
        return true;
    }
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "jpg"
                    | "jpeg"
                    | "jpe"
                    | "png"
                    | "apng"
                    | "webp"
                    | "bmp"
                    | "heic"
                    | "heif"
                    | "heics"
                    | "heifs"
                    | "avif"
                    | "jxl"
                    | "gif"
                    | "tif"
                    | "tiff"
                    | "ico"
                    | "tga"
                    | "ppm"
                    | "pgm"
                    | "pbm"
                    | "pam"
                    | "pnm"
                    | "qoi"
                    | "hdr"
                    | "exr"
                    | "psd"
                    | "psb"
                    | "dng"
                    | "cr2"
                    | "cr3"
                    | "crw"
                    | "nef"
                    | "nrw"
                    | "arw"
                    | "srf"
                    | "sr2"
                    | "raf"
                    | "orf"
                    | "rw2"
                    | "pef"
                    | "ptx"
                    | "rwl"
                    | "srw"
                    | "x3f"
                    | "raw"
                    | "3fr"
                    | "fff"
                    | "iiq"
                    | "kdc"
                    | "dcr"
                    | "mos"
            )
        })
}

/// Whether opening the file requires developing camera sensor data.
#[must_use]
pub fn is_camera_raw(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "dng"
                    | "cr2"
                    | "cr3"
                    | "crw"
                    | "nef"
                    | "nrw"
                    | "arw"
                    | "srf"
                    | "sr2"
                    | "raf"
                    | "orf"
                    | "rw2"
                    | "pef"
                    | "ptx"
                    | "rwl"
                    | "srw"
                    | "x3f"
                    | "raw"
                    | "3fr"
                    | "fff"
                    | "iiq"
                    | "kdc"
                    | "dcr"
                    | "mos"
            )
        })
}

/// Common video containers; decoder availability is checked when opening the media.
#[must_use]
pub fn is_video_path(path: &Path) -> bool {
    path.extension().and_then(|s| s.to_str()).is_some_and(|s| {
        matches!(
            s.to_ascii_lowercase().as_str(),
            "mov"
                | "mp4"
                | "m4v"
                | "mkv"
                | "webm"
                | "avi"
                | "mpg"
                | "mpeg"
                | "mts"
                | "m2ts"
                | "ts"
                | "3gp"
                | "3g2"
                | "ogv"
                | "vob"
                | "wmv"
                | "flv"
        )
    })
}

fn paired_movie(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(ext.as_str(), "mov" | "mp4")
        && ["jpg", "JPG", "jpeg", "JPEG", "heic", "HEIC", "heif", "HEIF"]
            .into_iter()
            .any(|ext| {
                fs::symlink_metadata(path.with_extension(ext))
                    .is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
            })
}

/// Inspects one explicitly selected media file without scanning its parent folder.
///
/// # Errors
/// Rejects unsupported paths, nonregular files, oversized media and unreadable headers.
pub fn inspect_file(path: &Path) -> Result<Photo, Box<dyn std::error::Error>> {
    let path = fs::canonicalize(path)?;
    if !is_supported_path(&path) {
        return Err("unsupported media file".into());
    }
    let metadata = crate::raster::open_media(&path)?.metadata()?;
    photo(&path, &metadata)
}

const DISCOVERY_PREFIX: u64 = 4 * 1024 * 1024;
const JPEG_HEADER_PROBE: u64 = 8192;

// Skip complete marker segments, including embedded thumbnails. Only stop
// early when we reached the actual start of compressed image data.
fn jpeg_header_complete(bytes: &[u8]) -> bool {
    let Some(mut tail) = bytes.strip_prefix(&[0xff, 0xd8]) else {
        return false;
    };
    while let [0xff, marker, hi, lo, ..] = tail {
        if *marker == 0xda {
            return true;
        }
        let length = usize::from(u16::from_be_bytes([*hi, *lo]));
        if length < 2 || length + 2 > tail.len() {
            break;
        }
        tail = &tail[length + 2..];
    }
    false
}

fn still_dimensions(prefix: &[u8], extension: &str) -> image::ImageResult<(u32, u32)> {
    if prefix.get(4..8) == Some(b"ftyp") || matches!(extension, "jxl" | "psd" | "psb" | "tga") {
        Ok((0, 0))
    } else {
        image::ImageReader::new(Cursor::new(prefix))
            .with_guessed_format()?
            .into_dimensions()
    }
}

fn still_properties(
    path: &Path,
    extension: &str,
) -> Result<((u32, u32), metadata::Metadata), Box<dyn std::error::Error>> {
    let file = crate::raster::open_still(path)?;
    let mut prefix = Vec::new();
    let mut reader = file.take(DISCOVERY_PREFIX);
    if matches!(extension, "jpg" | "jpeg" | "jpe") {
        for size in [JPEG_HEADER_PROBE, 64 * 1024] {
            let remaining = size - prefix.len() as u64;
            prefix.reserve_exact(remaining as usize);
            (&mut reader).take(remaining).read_to_end(&mut prefix)?;
            if jpeg_header_complete(&prefix)
                && let Ok(dimensions) = still_dimensions(&prefix, extension)
            {
                return Ok((dimensions, metadata::summary(&prefix)));
            }
            if prefix.len() < size as usize {
                break;
            }
        }
    }
    reader.read_to_end(&mut prefix)?;
    let dimensions = if is_camera_raw(path) {
        (0, 0)
    } else {
        still_dimensions(&prefix, extension)?
    };
    Ok((dimensions, metadata::summary(&prefix)))
}

fn photo(path: &Path, meta: &fs::Metadata) -> Result<Photo, Box<dyn std::error::Error>> {
    if meta.len()
        > if is_video_path(path) {
            crate::raster::MAX_MEDIA_BYTES
        } else {
            MAX_ENCODED_BYTES
        }
    {
        return Err("photo is too large".into());
    }
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let ((mut width, mut height), exif) = if is_video_path(path) {
        ((0, 0), metadata::Metadata::default())
    } else {
        still_properties(path, &extension)?
    };
    if exif
        .orientation
        .is_some_and(|orientation| matches!(orientation, 5..=8))
    {
        std::mem::swap(&mut width, &mut height);
    }
    let modified = meta
        .modified()?
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Ok(Photo {
        id: PhotoId::for_path(path),
        path: path.to_owned(),
        name: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        width,
        height,
        bytes: meta.len(),
        modified_ns: modified.as_nanos(),
        captured_at: exif
            .captured_at
            .unwrap_or(i64::try_from(modified.as_secs()).unwrap_or(i64::MAX)),
        camera: exif.camera,
        has_location: exif.has_location,
        format: extension,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    #[test]
    fn jpeg_discovery_preserves_dimensions_and_exif_beyond_the_probe() {
        let sandbox = tempfile::tempdir().expect("photo library");
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode(&[80; 12 * 8 * 3], 12, 8, image::ExtendedColorType::Rgb8)
            .expect("encode JPEG");
        let orientation = exif::Field {
            tag: exif::Tag::Orientation,
            ifd_num: exif::In::PRIMARY,
            value: exif::Value::Short(vec![6]),
        };
        let mut tiff = Cursor::new(Vec::new());
        let mut writer = exif::experimental::Writer::new();
        writer.push_field(&orientation);
        writer.write(&mut tiff, false).expect("encode EXIF");
        let mut exif_segment = vec![0xff, 0xe1];
        let length = 8 + u16::try_from(tiff.get_ref().len()).expect("EXIF length");
        exif_segment.extend(length.to_be_bytes());
        exif_segment.extend(b"Exif\0\0");
        exif_segment.extend(tiff.into_inner());

        let mut padding = vec![0xff, 0xe2, 0xff, 0xff];
        padding.resize(65_537, 0);
        let before_probe = [&jpeg[..2], &exif_segment, &jpeg[2..], &padding].concat();
        let beyond_probe = [&jpeg[..2], &padding, &exif_segment, &jpeg[2..]].concat();
        for (name, bytes) in [("early.jpg", before_probe), ("late.jpg", beyond_probe)] {
            let path = sandbox.path().join(name);
            std::fs::write(&path, bytes).expect("write fixture");
            let discovered = photo(&path, &path.metadata().expect("file")).expect("scan JPEG");
            assert_eq!((discovered.width, discovered.height), (8, 12));
        }
    }

    fn seed(path: &Path) {
        RgbaImage::from_pixel(9, 7, Rgba([120, 80, 30, 255]))
            .save(path)
            .expect("image");
    }

    #[test]
    fn video_scan_groups_live_pairs_and_admits_large_standalone_movies() {
        let sandbox = tempfile::tempdir().expect("sandbox");
        seed(&sandbox.path().join("still.png"));
        image::RgbImage::new(4, 3)
            .save(sandbox.path().join("Live.jpg"))
            .expect("still");
        fs::write(sandbox.path().join("Live.MOV"), b"companion").expect("pair");
        let movie = sandbox.path().join("large.mp4");
        fs::File::create(&movie)
            .expect("movie")
            .set_len(MAX_ENCODED_BYTES + 100)
            .expect("length");
        let report = scan(&[sandbox.path().to_owned()], Default::default(), || false);
        assert_eq!(report.photos.len(), 3);
        assert!(report.photos.iter().any(|p| p.path == movie));
        assert!(!report.photos.iter().any(|p| p.name == "Live.MOV"));
        fs::remove_file(sandbox.path().join("Live.jpg")).expect("still removed");
        let report = scan(&[sandbox.path().to_owned()], Default::default(), || false);
        assert!(report.photos.iter().any(|p| p.name == "Live.MOV"));
        for ext in [
            "mov", "mp4", "m4v", "mkv", "webm", "avi", "mpg", "mpeg", "mts", "m2ts", "ts", "3gp",
            "3g2", "ogv", "vob", "wmv", "flv",
        ] {
            assert!(is_supported_path(&PathBuf::from(format!("clip.{ext}"))));
        }
    }

    #[test]
    fn rescan_reuses_only_current_files_and_publishes_incremental_counts() {
        let sandbox = tempfile::tempdir().expect("library");
        let roots = [sandbox.path().to_owned(), sandbox.path().to_owned()];
        let first = sandbox.path().join("first.png");
        let second = sandbox.path().join("second.png");
        let third = sandbox.path().join("third.png");
        seed(&first);
        seed(&second);
        seed(&third);
        let mut original = scan(&roots, Default::default(), || false);
        assert_eq!(original.photos.len(), 3);
        for photo in &mut original.photos {
            photo.camera = Some("cached".into());
        }
        fs::remove_file(second).expect("remove fixture");
        RgbaImage::new(200, 150)
            .save(third)
            .expect("replace fixture");
        let mut counts = Vec::new();
        let fresh = rescan(
            &roots,
            Default::default(),
            &original.photos,
            || false,
            |photos| counts.push(photos.len()),
        );
        assert_eq!(counts, [1, 2]);
        assert!(
            fresh
                .photos
                .iter()
                .any(|photo| photo.path == first && photo.camera.as_deref() == Some("cached"))
        );
        assert!(
            fresh
                .photos
                .iter()
                .any(|photo| photo.width == 200 && photo.camera.is_none())
        );
    }

    #[test]
    fn scan_cancellation_and_capacity_are_reported() {
        let dir = tempfile::tempdir().expect("sandbox");
        seed(&dir.path().join("one.png"));
        seed(&dir.path().join("two.png"));
        let result = scan(
            &[dir.path().to_owned()],
            ScanLimits {
                max_photos: 1,
                ..Default::default()
            },
            || false,
        );
        assert_eq!(result.photos.len(), 1);
        assert!(result.truncated);
        assert!(scan(&[dir.path().to_owned()], ScanLimits::default(), || true).cancelled);
    }

    #[cfg(unix)]
    #[test]
    fn scan_child_symlink_does_not_escape_the_selected_folder() {
        let dir = tempfile::tempdir().expect("sandbox");
        let other = tempfile::tempdir().expect("sandbox");
        seed(&other.path().join("private.png"));
        std::os::unix::fs::symlink(other.path(), dir.path().join("outside")).expect("link");
        assert!(
            scan(&[dir.path().to_owned()], ScanLimits::default(), || false)
                .photos
                .is_empty()
        );
    }
}
