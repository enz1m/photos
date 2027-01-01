use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use enzui_iced_core::blocking_task::{BlockingTaskError, BlockingTaskSettlement};
use photos_library::{catalog::PhotoId, raster, scan};

#[derive(Debug, Default, Clone)]
pub(crate) struct ImportReport {
    pub ids: std::collections::BTreeSet<PhotoId>,
    pub paths: Vec<PathBuf>,
    /// Files that were already in the destination, in place of the copies.
    pub known: Vec<PathBuf>,
    pub known_ids: Vec<PhotoId>,
    pub skipped: usize,
    pub errors: Vec<String>,
    pub cancelled: bool,
    /// The disk filled up, so the photos after that were left out.
    pub full: bool,
    pub destination: Option<PathBuf>,
}

impl ImportReport {
    /// Resolve all successful copies on the worker, including partial imports.
    pub(crate) fn for_catalog(mut self) -> Arc<Self> {
        self.ids = self
            .paths
            .iter()
            .map(|path| PhotoId::for_path(path))
            .collect();
        self.known_ids = self
            .known
            .iter()
            .map(|path| PhotoId::for_path(path))
            .collect();
        Arc::new(self)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ImportProgress {
    pub completed: usize,
    pub total: usize,
}

pub(crate) fn settled(
    worker: BlockingTaskSettlement<Result<Arc<ImportReport>, String>>,
) -> Result<Arc<ImportReport>, String> {
    match worker.into_result() {
        Ok(result) => result,
        Err(BlockingTaskError::Cancelled) => Ok(Arc::new(cancelled_report())),
        Err(error) => Err(error.to_string()),
    }
}

fn cancelled_report() -> ImportReport {
    ImportReport {
        cancelled: true,
        ..Default::default()
    }
}

#[cfg(test)]
pub(crate) fn from_folder(
    folder: &Path,
    destination: &Path,
    cancelled: impl Fn() -> bool,
) -> Result<ImportReport> {
    from_folder_with_progress(folder, destination, cancelled, |_| {})
}

#[cfg(test)]
pub(crate) fn from_folder_with_progress(
    folder: &Path,
    destination: &Path,
    cancelled: impl Fn() -> bool,
    progress: impl Fn(ImportProgress),
) -> Result<ImportReport> {
    from_folder_organized(
        folder,
        destination,
        photos_library::catalog::ImportLayout::Flat,
        cancelled,
        progress,
    )
}

pub(crate) fn from_folder_organized(
    folder: &Path,
    destination: &Path,
    layout: photos_library::catalog::ImportLayout,
    cancelled: impl Fn() -> bool,
    progress: impl Fn(ImportProgress),
) -> Result<ImportReport> {
    let source = fs::canonicalize(folder).context("cannot access import folder")?;
    anyhow::ensure!(source.is_dir(), "choose an import folder, not a file");
    fs::create_dir_all(destination).context("cannot create Photos folder")?;
    let destination = fs::canonicalize(destination)?;
    anyhow::ensure!(
        !destination.starts_with(&source) && !source.starts_with(&destination),
        "{}",
        enzui_iced_core::localization::text("photos-import-library-overlap")
    );
    let found = scan::scan(&[source], scan::ScanLimits::default(), &cancelled);
    import_scanned(found, &destination, layout, folder, cancelled, progress)
}

pub(crate) const ENCODED_IMAGE_LIMIT: usize = 16 * 1024 * 1024;
pub(crate) const IMAGE_MIME_TYPES: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/webp",
    "image/gif",
    "image/tiff",
    "image/bmp",
    "image/avif",
    "image/heic",
    "image/heif",
];

pub(crate) fn from_encoded_image(
    bytes: &[u8],
    mime: &str,
    destination: &Path,
    layout: photos_library::catalog::ImportLayout,
    cancelled: impl Fn() -> bool + Sync,
    progress: impl Fn(ImportProgress),
) -> Result<ImportReport> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    anyhow::ensure!(
        !bytes.is_empty() && bytes.len() <= ENCODED_IMAGE_LIMIT,
        "drop an encoded image of at most 16 MiB"
    );
    let (format, extension) = match mime {
        "image/png" => (Some(image::ImageFormat::Png), "png"),
        "image/jpeg" => (Some(image::ImageFormat::Jpeg), "jpg"),
        "image/webp" => (Some(image::ImageFormat::WebP), "webp"),
        "image/gif" => (Some(image::ImageFormat::Gif), "gif"),
        "image/tiff" => (Some(image::ImageFormat::Tiff), "tiff"),
        "image/bmp" => (Some(image::ImageFormat::Bmp), "bmp"),
        "image/avif" => (Some(image::ImageFormat::Avif), "avif"),
        "image/heic" => (None, "heic"),
        "image/heif" => (None, "heif"),
        _ => anyhow::bail!("unsupported dropped image format"),
    };
    if let Some(format) = format {
        anyhow::ensure!(
            image::guess_format(bytes)? == format,
            "dropped image does not match its declared format"
        );
    } else {
        anyhow::ensure!(
            bytes.get(4..8) == Some(b"ftyp"),
            "dropped image is not a HEIF container"
        );
    }
    if cancelled() {
        return Ok(cancelled_report());
    }
    let directory = tempfile::Builder::new()
        .prefix("enz-photos-drop-")
        .tempdir()?;
    let path = directory.path().join(format!("Dropped image.{extension}"));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    for chunk in bytes.chunks(64 * 1024) {
        if cancelled() {
            return Ok(cancelled_report());
        }
        file.write_all(chunk)?;
    }
    file.flush()?;
    if format.is_none() {
        let decoded = super::formats::decode(&path, bytes, Some(1), &cancelled);
        if cancelled() {
            return Ok(cancelled_report());
        }
        decoded?;
    }
    from_paths_organized(&[path], destination, layout, cancelled, progress)
}

pub(crate) fn from_paths_organized(
    paths: &[PathBuf],
    destination: &Path,
    layout: photos_library::catalog::ImportLayout,
    cancelled: impl Fn() -> bool,
    progress: impl Fn(ImportProgress),
) -> Result<ImportReport> {
    anyhow::ensure!(
        !paths.is_empty() && paths.len() <= 128,
        "drop between 1 and 128 files or folders"
    );
    fs::create_dir_all(destination).context("cannot create Photos folder")?;
    let destination = fs::canonicalize(destination)?;
    let mut roots = Vec::with_capacity(paths.len());
    for path in paths {
        let source = fs::canonicalize(path).context("cannot access dropped media")?;
        anyhow::ensure!(
            source.is_dir() || scan::is_supported_path(&source),
            "unsupported dropped media: {}",
            source.display()
        );
        anyhow::ensure!(
            !source.starts_with(&destination) && !destination.starts_with(&source),
            "choose media outside the import destination"
        );
        roots.push(source);
    }
    let found = scan::scan(&roots, scan::ScanLimits::default(), &cancelled);
    import_scanned(
        found,
        &destination,
        layout,
        Path::new("Dropped media"),
        cancelled,
        progress,
    )
}

fn import_scanned(
    found: scan::ScanReport,
    destination: &Path,
    layout: photos_library::catalog::ImportLayout,
    folder: &Path,
    cancelled: impl Fn() -> bool,
    progress: impl Fn(ImportProgress),
) -> Result<ImportReport> {
    let mut report = ImportReport {
        destination: Some(destination.to_path_buf()),
        skipped: found.skipped,
        errors: found.warnings,
        cancelled: found.cancelled,
        ..Default::default()
    };
    if found.truncated {
        report
            .errors
            .push("Import limit reached; choose a smaller folder for remaining photos.".into());
    }
    let total = found.photos.len();
    progress(ImportProgress {
        completed: 0,
        total,
    });
    let sizes = found.photos.iter().map(|photo| photo.bytes).collect();
    let mut existing = Existing::find(destination, &sizes, &cancelled);
    let mut session = None;
    let new_session = || {
        let source_name = folder.file_name().unwrap_or_default().to_string_lossy();
        let source_name: String = source_name
            .chars()
            .filter(|c| !c.is_control())
            .take(64)
            .collect();
        let name = format!(
            "{} {}",
            chrono::Utc::now().format("%Y-%m-%d %H%M%S"),
            source_name
        );
        create_session_folder(destination, &name)
    };
    let mut last_update = std::time::Instant::now();
    for (index, photo) in found.photos.into_iter().enumerate() {
        if cancelled() {
            report.cancelled = true;
            break;
        }
        let copy_cancelled = std::cell::Cell::new(false);
        let result = (|| {
            if let Some(known) = existing.same_as(&photo.path, photo.bytes, &cancelled) {
                return Ok((known, true));
            }
            if report.full {
                return Err(std::io::Error::from(std::io::ErrorKind::StorageFull).into());
            }
            let target = if layout == photos_library::catalog::ImportLayout::PerImport {
                match &session {
                    Some(folder) => PathBuf::clone(folder),
                    None => session.insert(new_session()?).clone(),
                }
            } else if layout == photos_library::catalog::ImportLayout::YearMonth {
                let date = chrono::DateTime::<chrono::Utc>::from_timestamp(photo.captured_at, 0);
                let subfolder = date.map_or_else(
                    || PathBuf::from("Undated"),
                    |date| PathBuf::from(date.format("%Y/%m").to_string()),
                );
                create_date_folder(destination, &subfolder)?
            } else {
                destination.to_path_buf()
            };
            copy_photo(&photo.path, &target, || {
                let stop = cancelled();
                copy_cancelled.set(stop);
                stop
            })
            .map(|path| (path, false))
        })();
        match result {
            Ok((path, true)) => report.known.push(path),
            Ok((path, false)) => {
                existing.add(photo.bytes, path.clone());
                report.paths.push(path);
            }
            Err(_) if copy_cancelled.get() => {
                report.cancelled = true;
                break;
            }
            Err(error) => {
                report.skipped += 1;
                if super::disk_full(&error) {
                    report.full = true;
                } else if report.errors.len() < 20 {
                    report.errors.push(format!("{}: {error}", photo.name));
                }
            }
        }
        if index == 0 || index + 1 == total || last_update.elapsed().as_millis() >= 100 {
            progress(ImportProgress {
                completed: index + 1,
                total,
            });
            last_update = std::time::Instant::now();
        }
    }
    Ok(report)
}

/// The files of an import destination that could be the same as a file being imported.
struct Existing(HashMap<u64, Vec<PathBuf>>);

impl Existing {
    fn find(root: &Path, sizes: &HashSet<u64>, cancelled: impl Fn() -> bool) -> Self {
        let mut existing = Self(HashMap::new());
        let mut folders = vec![root.to_owned()];
        while let Some(folder) = folders.pop() {
            if cancelled() {
                break;
            }
            for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
                let Ok(meta) = entry.metadata() else { continue };
                let path = entry.path();
                if meta.is_dir() && entry.file_name() != scan::DELETED_FOLDER {
                    folders.push(path);
                } else if meta.is_file()
                    && sizes.contains(&meta.len())
                    && scan::is_supported_path(&path)
                {
                    existing.add(meta.len(), path);
                }
            }
        }
        existing
    }

    fn add(&mut self, size: u64, path: PathBuf) {
        self.0.entry(size).or_default().push(path);
    }

    /// A file with the same bytes, and the same movie if it is a live photo. A file that can't
    /// be read is not the same as any other.
    fn same_as(&self, path: &Path, size: u64, cancelled: impl Fn() -> bool) -> Option<PathBuf> {
        let candidates = self.0.get(&size)?;
        let movie = super::formats::motion_companion(path);
        candidates
            .iter()
            .find(|candidate| {
                same_bytes(path, candidate, &cancelled).unwrap_or(false)
                    && match (&movie, super::formats::motion_companion(candidate)) {
                        (Some(movie), Some(other)) => {
                            same_bytes(movie, &other, &cancelled).unwrap_or(false)
                        }
                        (movie, other) => movie.is_none() && other.is_none(),
                    }
            })
            .cloned()
    }
}

fn same_bytes(one: &Path, other: &Path, cancelled: impl Fn() -> bool) -> std::io::Result<bool> {
    let (mut one, mut other) = (fs::File::open(one)?, fs::File::open(other)?);
    if one.metadata()?.len() != other.metadata()?.len() {
        return Ok(false);
    }
    let (mut left, mut right) = (vec![0; 256 * 1024], vec![0; 256 * 1024]);
    loop {
        if cancelled() {
            return Ok(false);
        }
        let read = one.read(&mut left)?;
        if read == 0 {
            // The other file may have grown since its size was read.
            return Ok(other.read(&mut right[..1])? == 0);
        }
        match other.read_exact(&mut right[..read]) {
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(false),
            result => result?,
        }
        if left[..read] != right[..read] {
            return Ok(false);
        }
    }
}

pub(super) fn create_date_folder(root: &Path, relative: &Path) -> Result<PathBuf> {
    let mut target = root.to_owned();
    for component in relative.components() {
        target.push(component);
        match fs::create_dir(&target) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).context("cannot create import date folder"),
        }
        target = fs::canonicalize(&target)?;
        anyhow::ensure!(
            target.starts_with(root),
            "import folder resolves outside the destination"
        );
        anyhow::ensure!(target.is_dir(), "import date folder is not a directory");
    }
    Ok(target)
}

pub(super) fn create_session_folder(root: &Path, name: &str) -> Result<PathBuf> {
    for collision in 0..10_000 {
        let folder = root.join(if collision == 0 {
            name.to_owned()
        } else {
            format!("{name} ({collision})")
        });
        match fs::create_dir(&folder) {
            Ok(()) => return Ok(folder),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::bail!("too many import folders with the same name")
}

fn copy_photo(path: &Path, destination: &Path, cancelled: impl Fn() -> bool) -> Result<PathBuf> {
    raster::open_media(path)?;
    anyhow::ensure!(!cancelled(), "import cancelled");
    let companion = super::formats::motion_companion(path);
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let extension = path.extension().unwrap_or_default().to_string_lossy();
    for collision in 0..10_000 {
        anyhow::ensure!(!cancelled(), "import cancelled");
        let name = if collision == 0 {
            path.file_name().unwrap_or_default().to_owned()
        } else {
            format!("{stem} ({collision}).{extension}").into()
        };
        let output = destination.join(name);
        let mut copied_movie = None;
        if let Some(companion) = &companion {
            let movie = output.with_extension(companion.extension().unwrap_or_default());
            if output.try_exists()? || movie.try_exists()? {
                continue;
            }
            anyhow::ensure!(!cancelled(), "import cancelled");
            super::video::copy_atomic(companion, &movie, &cancelled)
                .context("cannot copy the Live Photo companion")?;
            copied_movie = Some(movie);
        }
        // Without its photo, the movie would show up as a video of its own.
        let withdraw_movie = || {
            if let Some(movie) = &copied_movie {
                let _ = fs::remove_file(movie);
            }
        };
        match super::video::copy_atomic(path, &output, &cancelled) {
            Ok(()) => return Ok(output),
            Err(error)
                if error
                    .downcast_ref::<enzui_iced_core::user_file::SaveError>()
                    .is_some_and(|e| e.io_error().kind() == std::io::ErrorKind::AlreadyExists) =>
            {
                withdraw_movie();
                continue;
            }
            Err(error) => {
                if matches!(output.try_exists(), Ok(false)) {
                    withdraw_movie();
                }
                return Err(error);
            }
        }
    }
    anyhow::bail!("too many files with the same name")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};
    use photos_library::catalog::ImportLayout;

    pub(crate) fn live_pair(source: &Path) -> Vec<u8> {
        image::RgbImage::from_pixel(4, 3, image::Rgb([20, 40, 80]))
            .save(source.join("Live.jpg"))
            .expect("photo");
        let still = source.join("Live.jpg");
        let movie = source.join("Live.MOV");
        fs::write(&movie, b"unrelated").expect("movie");
        assert_eq!(scan::motion_companion(&still), None);

        let id = b"fa45f134-5e95-4420-a718-58a26719d7bf";
        let mut jpeg = fs::read(&still).expect("jpeg");
        let mut app1 =
            b"\xff\xe1\0yExif\0\0MM\0*\0\0\0\x08\0\x01\x87\x69\0\x04\0\0\0\x01\0\0\0\x1a\0\0\0\0"
                .to_vec();
        app1.extend_from_slice(b"\0\x01\x92\x7c\0\x07\0\0\0\x45\0\0\0\x2c\0\0\0\0");
        app1.extend_from_slice(
            b"Apple iOS\0\0\x01MM\0\x01\0\x11\0\x02\0\0\0\x25\0\0\0\x20\0\0\0\0",
        );
        app1.extend_from_slice(id);
        app1.push(0);
        jpeg.splice(2..2, app1);
        fs::write(&still, jpeg).expect("still");
        fn atom(name: &[u8; 4], bytes: &[u8]) -> Vec<u8> {
            [&((bytes.len() + 8) as u32).to_be_bytes()[..], name, bytes].concat()
        }
        let key = atom(b"mdta", b"com.apple.quicktime.content.identifier");
        let keys = atom(b"keys", &[&b"\0\0\0\0\0\0\0\x01"[..], &key].concat());
        let data = atom(b"data", &[&b"\0\0\0\x01\0\0\0\0"[..], id].concat());
        let list = atom(b"ilst", &atom(b"\0\0\0\x01", &data));
        let clip = atom(b"moov", &atom(b"meta", &[keys, list].concat()));
        fs::write(&movie, &clip).expect("movie");
        clip
    }

    #[test]
    fn formats_import_preserves_live_pair_stems_and_never_overwrites_existing_movies() {
        let sandbox = tempfile::tempdir().expect("sandbox");
        let source = sandbox.path().join("source");
        let destination = sandbox.path().join("destination");
        fs::create_dir(&source).expect("source");
        fs::create_dir(&destination).expect("destination");
        let mut clip = live_pair(&source);
        let movie = source.join("Live.MOV");
        fs::write(destination.join("Live.MOV"), b"existing movie").expect("existing");
        let report = from_folder(&source, &destination, || false).expect("import");
        assert_eq!(report.paths, vec![destination.join("Live (1).jpg")]);
        assert_eq!(
            fs::read(destination.join("Live (1).MOV")).expect("companion"),
            clip
        );
        assert_eq!(
            fs::read(destination.join("Live.MOV")).expect("unchanged existing"),
            b"existing movie"
        );
        let again = from_folder(&source, &destination, || false).expect("repeat import");
        assert!(again.paths.is_empty());
        assert_eq!(again.known, vec![destination.join("Live (1).jpg")]);
        clip.extend_from_slice(b"\0\0\0\x0cfreeedit");
        fs::write(&movie, &clip).expect("other movie");
        let changed = from_folder(&source, &destination, || false).expect("other movie import");
        assert_eq!(changed.paths, vec![destination.join("Live (2).jpg")]);
        assert_eq!(
            fs::read(source.join("Live.MOV")).expect("source unchanged"),
            clip
        );
    }

    #[test]
    fn only_a_file_with_the_same_bytes_is_already_there() {
        let sandbox = tempfile::tempdir().expect("sandbox");
        let source = sandbox.path().join("source");
        let destination = sandbox.path().join("destination");
        fs::create_dir(&source).expect("source");
        fs::create_dir_all(destination.join("Trip")).expect("destination");
        for (name, shade) in [("same.bmp", 10), ("other.bmp", 20)] {
            image::RgbImage::from_pixel(4, 3, image::Rgb([shade; 3]))
                .save(source.join(name))
                .expect("photo");
        }
        fs::copy(
            source.join("same.bmp"),
            destination.join("Trip/renamed.bmp"),
        )
        .expect("known photo");
        fs::copy(source.join("same.bmp"), destination.join("other.bmp")).expect("same name");
        let report = from_folder(&source, &destination, || false).expect("import");
        assert_eq!(report.paths, vec![destination.join("other (1).bmp")]);
        assert_eq!(report.known.len(), 1);
    }

    #[test]
    fn preferences_per_import_folders_are_unique_and_date_symlinks_cannot_escape() {
        use photos_library::catalog::ImportLayout;
        let sandbox = tempfile::tempdir().expect("sandbox");
        let source = sandbox.path().join("Camera");
        let destination = sandbox.path().join("Photos");
        fs::create_dir(&source).expect("source");
        RgbaImage::new(4, 3)
            .save(source.join("a.png"))
            .expect("photo");
        let first = from_folder_organized(
            &source,
            &destination,
            ImportLayout::PerImport,
            || false,
            |_| {},
        )
        .expect("import");
        RgbaImage::new(5, 3)
            .save(source.join("a.png"))
            .expect("another photo");
        let second = from_folder_organized(
            &source,
            &destination,
            ImportLayout::PerImport,
            || false,
            |_| {},
        )
        .expect("import");
        assert_eq!(first.paths.len(), 1);
        assert_eq!(second.paths.len(), 1);
        assert_ne!(first.paths[0].parent(), second.paths[0].parent());
        RgbaImage::new(6, 3)
            .save(source.join("a.png"))
            .expect("third photo");
        let outside = sandbox.path().join("outside");
        fs::create_dir(&outside).expect("outside");
        let year = chrono::Utc::now().format("%Y").to_string();
        std::os::unix::fs::symlink(&outside, destination.join(year)).expect("symlink");
        let rejected = from_folder_organized(
            &source,
            &destination,
            ImportLayout::YearMonth,
            || false,
            |_| {},
        )
        .expect("report");
        assert!(rejected.paths.is_empty());
        assert_eq!(rejected.skipped, 1);
        assert_eq!(fs::read_dir(outside).expect("outside").count(), 0);
    }

    #[test]
    fn import_collision_copies_without_overwriting_source_or_destination() {
        let sandbox = tempfile::tempdir().expect("sandbox");
        let source = sandbox.path().join("source");
        let destination = sandbox.path().join("Photos");
        fs::create_dir(&source).expect("dir");
        fs::create_dir(&destination).expect("dir");
        RgbaImage::from_pixel(4, 3, Rgba([255, 80, 20, 255]))
            .save(source.join("a.png"))
            .expect("photo");
        fs::write(destination.join("a.png"), b"existing").expect("existing");
        let original = fs::read(source.join("a.png")).expect("read");
        assert!(from_folder(&destination, &destination, || false).is_err());
        let report = from_folder(&source, &destination, || false).expect("import");
        assert_eq!(report.paths.len(), 1);
        assert_eq!(report.paths[0].file_name().expect("name"), "a (1).png");
        assert_eq!(fs::read(&report.paths[0]).expect("copy"), original);
        assert_eq!(fs::read(source.join("a.png")).expect("source"), original);
        assert_eq!(
            fs::read(destination.join("a.png")).expect("existing"),
            b"existing"
        );
        let organized = destination.join("Organized");
        let organized_report = from_paths_organized(
            std::slice::from_ref(&report.paths[0]),
            &organized,
            ImportLayout::Flat,
            || false,
            |_| {},
        )
        .expect("copy a library photo into a folder");
        assert_eq!(organized_report.paths.len(), 1);
        assert_eq!(
            fs::read(&organized_report.paths[0]).expect("organized copy"),
            original
        );
        assert_eq!(
            fs::read(&report.paths[0]).expect("library original"),
            original
        );
        let encoded = from_encoded_image(
            &original,
            "image/png",
            &destination,
            ImportLayout::Flat,
            || false,
            |_| {},
        )
        .expect("encoded GTK image");
        assert_eq!(encoded.known, report.paths);
        let before_encoded_refusal = fs::read_dir(&destination)
            .expect("import destination")
            .count();
        assert!(
            from_encoded_image(
                &original,
                "image/jpeg",
                &destination,
                ImportLayout::Flat,
                || false,
                |_| {}
            )
            .is_err()
        );
        assert!(
            from_encoded_image(
                b"not an image",
                "image/png",
                &destination,
                ImportLayout::Flat,
                || false,
                |_| {}
            )
            .is_err()
        );
        assert!(
            from_encoded_image(
                &original,
                "image/png",
                &destination,
                ImportLayout::Flat,
                || true,
                |_| {}
            )
            .expect("cancelled drop")
            .cancelled
        );
        assert_eq!(
            fs::read_dir(&destination)
                .expect("import destination")
                .count(),
            before_encoded_refusal
        );
        // Native file and folder batches use the same collision-safe copy
        // path and refuse an invalid mixed batch before publishing a subset.
        let dropped = from_paths_organized(
            &[source.join("a.png")],
            &destination,
            ImportLayout::Flat,
            || false,
            |_| {},
        )
        .expect("dropped file");
        assert_eq!(dropped.known, report.paths);
        let repeated = from_paths_organized(
            &[source.clone(), source.join("a.png")],
            &destination,
            ImportLayout::Flat,
            || false,
            |_| {},
        )
        .expect("overlapping drop roots");
        assert_eq!(repeated.known, report.paths);
        let before = fs::read_dir(&destination).expect("imports").count();
        assert!(
            from_paths_organized(
                &[source.join("a.png"), destination.join("a.png")],
                &destination,
                ImportLayout::Flat,
                || false,
                |_| {}
            )
            .is_err()
        );
        assert_eq!(fs::read_dir(&destination).expect("imports").count(), before);
        let unsupported = source.join("not-a-photo.txt");
        fs::write(&unsupported, b"plain text").expect("unsupported explicit file");
        assert!(
            from_paths_organized(
                &[source.join("a.png"), unsupported],
                &destination,
                ImportLayout::Flat,
                || false,
                |_| {}
            )
            .is_err()
        );
        assert_eq!(
            fs::read_dir(&destination)
                .expect("unchanged imports")
                .count(),
            before
        );
        assert_eq!(fs::read(source.join("a.png")).expect("source"), original);
    }
}
