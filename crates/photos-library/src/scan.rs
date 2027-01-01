use std::collections::HashSet;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::catalog::{Photo, PhotoId, Revision, filesystem_id};
use crate::metadata;
use crate::raster::MAX_ENCODED_BYTES;
use std::os::unix::fs::MetadataExt;

/// The hidden folder at the top of a library folder that keeps its deleted photos.
pub const DELETED_FOLDER: &str = ".recently-deleted";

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
    pub unreadable: Vec<PathBuf>,
    pub unavailable: Vec<PathBuf>,
    pub truncated: bool,
    pub cancelled: bool,
    /// Folders of deleted photos found on the way; their contents are never listed.
    pub deleted: Vec<PathBuf>,
}

/// Recursively discovers supported photos without following child symlinks.
/// Roots may be symlinks selected by the user; overlapping roots are deduplicated.
#[must_use]
pub fn scan(roots: &[PathBuf], limits: ScanLimits, cancelled: impl Fn() -> bool) -> ScanReport {
    rescan(roots, &[], limits, &[], cancelled, |_| {})
}

/// Refreshes a live library, reusing headers with unchanged path, length and
/// modification time. The observer sees discovery order before the final sort.
/// Folders in `skip` are left out below a root; one that is itself a root is read.
#[must_use]
pub fn rescan(
    roots: &[PathBuf],
    skip: &[PathBuf],
    limits: ScanLimits,
    previous: &[Photo],
    cancelled: impl Fn() -> bool,
    progress: impl FnMut(&[Photo]),
) -> ScanReport {
    std::thread::scope(|scope| scan_tree(roots, skip, limits, previous, cancelled, scope, progress))
}

type Pending = Vec<(PathBuf, fs::Metadata, Revision)>;
fn scan_tree<'a>(
    roots: &[PathBuf],
    skip: &[PathBuf],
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
    let mut pairings = std::collections::HashMap::new();
    let mut report = ScanReport::default();
    let mut pending = Vec::with_capacity(128);
    let mut visited = HashSet::new();
    let mut filesystems = std::collections::HashMap::new();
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
                report.unavailable.push(path.clone());
                warn(&mut report, format!("Cannot access {}", path.display()));
                continue;
            };
            root
        } else {
            path
        };
        if depth == 0
            && path
                .components()
                .any(|part| part.as_os_str() == DELETED_FOLDER)
        {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            if depth == 0 {
                report.unavailable.push(path.clone());
            }
            report.skipped += 1;
            continue;
        };
        if meta.is_symlink() || !visited.insert(path.clone()) {
            continue;
        }
        if meta.is_dir() {
            if depth > 0 && skip.contains(&path) {
                continue;
            }
            if depth >= limits.max_depth {
                report.truncated = true;
                continue;
            }
            let children = match fs::read_dir(&path) {
                Ok(children) => children,
                Err(error) => {
                    report.unavailable.push(path.clone());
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
                    if kind.is_dir() && child.file_name() == DELETED_FOLDER {
                        report.deleted.push(child.path());
                    }
                    continue;
                }
                if stack.len().saturating_add(entries) >= limits.max_entries {
                    report.truncated = true;
                    break;
                }
                stack.push((child.path(), depth + 1));
            }
        } else if meta.is_file() && is_supported_path(&path) {
            if is_video_path(&path) && paired_movie(&path, &mut pairings, &known) {
                continue;
            }
            let filesystem = *filesystems
                .entry(meta.dev())
                .or_insert_with(|| filesystem_id(&path));
            let revision = Revision::of(&meta, filesystem);
            let cached = known
                .get(path.as_path())
                .filter(|old| old.revision.is_some_and(|r| r.reusable(revision)));
            if let Some(old) = cached {
                let mut cached = (*old).clone();
                cached.revision = Some(revision);
                report.photos.push(cached);
                progress(&report.photos);
            } else {
                pending.push((path, meta, revision));
            }
            if pending.len() == 128 || pending.len() + report.photos.len() == limits.max_photos {
                flush(&mut pending, &mut report, &mut progress);
            }
        }
    }
    if !report.cancelled {
        flush(&mut pending, &mut report, &mut progress);
    }
    for photo in &mut report.photos {
        photo.live = pairings.remove(&photo.path).map(Box::new);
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
    results: std::sync::mpsc::Receiver<Vec<Result<Photo, PathBuf>>>,
}

impl HeaderReader {
    fn new<'a>(scope: &'a std::thread::Scope<'a, '_>) -> Self {
        let (jobs, input) = std::sync::mpsc::sync_channel::<Pending>(1);
        let (output, results) = std::sync::mpsc::sync_channel(1);
        scope.spawn(move || {
            for batch in input {
                let photos = batch
                    .into_iter()
                    .map(|(path, meta, revision)| photo(&path, &meta, revision).map_err(|_| path))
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
    let mut accept = |result: Result<Photo, PathBuf>| match result {
        Ok(photo) => {
            report.photos.push(photo);
            progress(&report.photos);
        }
        Err(path) => {
            report.unreadable.push(path);
            report.skipped += 1;
        }
    };
    if pending.len() < 16 {
        for (path, meta, revision) in pending.drain(..) {
            accept(photo(&path, &meta, revision).map_err(|_| path));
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

/// Find the movie with the same Live Photo identifier.
#[must_use]
pub fn motion_companion(path: &Path) -> Option<PathBuf> {
    if !matches!(
        path.extension()?.to_str()?.to_ascii_lowercase().as_str(),
        "heic" | "heif" | "jpg" | "jpeg"
    ) {
        return None;
    }
    crate::live::pairing(path, None).movie
}

fn unchanged(photo: &Photo, meta: &fs::Metadata) -> bool {
    photo
        .revision
        .is_some_and(|r| r.reusable(Revision::at(&photo.path, meta)))
}

fn paired_movie(
    path: &Path,
    pairings: &mut std::collections::HashMap<PathBuf, crate::live::Pairing>,
    known: &std::collections::HashMap<&Path, &Photo>,
) -> bool {
    if !matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("mov" | "MOV" | "mp4" | "MP4")
    ) {
        return false;
    }
    ["jpg", "JPG", "jpeg", "JPEG", "heic", "HEIC", "heif", "HEIF"]
        .into_iter()
        .any(|ext| {
            let still = path.with_extension(ext);
            let Ok(meta) = still.symlink_metadata() else {
                return false;
            };
            if !meta.is_file() {
                return false;
            }
            let cached = known
                .get(still.as_path())
                .filter(|old| unchanged(old, &meta))
                .and_then(|old| old.live.as_deref());
            pairings
                .entry(still.clone())
                .or_insert_with(|| crate::live::pairing(&still, cached))
                .movie
                .as_deref()
                == Some(path)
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
    let mut entry = photo(&path, &metadata, Revision::at(&path, &metadata))?;
    if matches!(entry.format.as_str(), "jpg" | "jpeg" | "heif" | "heic") {
        entry.live = Some(Box::new(crate::live::pairing(&path, None)));
    }
    Ok(entry)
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

fn photo(
    path: &Path,
    meta: &fs::Metadata,
    revision: Revision,
) -> Result<Photo, Box<dyn std::error::Error>> {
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
        revision: Some(revision),
        live: None,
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

    fn seed(path: &Path) {
        RgbaImage::from_pixel(9, 7, Rgba([120, 80, 30, 255]))
            .save(path)
            .expect("image");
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
