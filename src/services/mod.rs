use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use iced::widget::image::Handle;
use image::{ImageDecoder, ImageEncoder, RgbaImage};
use photos_library::catalog::{Catalog, Photo};
use photos_library::edit::EditRecipe;
use photos_library::{metadata, raster, scan};

pub(crate) mod ai_mask;
pub(crate) mod deleted;
pub(crate) mod formats;
pub(crate) mod import;
pub(crate) mod library_root;
pub(crate) mod persistence;
pub(crate) mod remote;
#[cfg(test)]
mod tests;
pub(crate) mod thumbnail_cache;
pub(crate) mod video;

pub(crate) fn clipboard_error(error: iced::clipboard::Error) -> String {
    match error {
        iced::clipboard::Error::ClipboardOccupied => {
            "The desktop clipboard is busy. Try copying again.".into()
        }
        iced::clipboard::Error::ConversionFailure => {
            "This image could not be converted for the clipboard.".into()
        }
        _ => "The desktop clipboard could not accept the image. Save a copy instead.".into(),
    }
}

#[derive(Debug)]
pub(crate) enum SourcePixels {
    Decoded(RgbaImage),
    Jpeg {
        bytes: Vec<u8>,
        dimensions: (u32, u32),
        path: PathBuf,
    },
}

impl SourcePixels {
    pub fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::Decoded(image) => image.dimensions(),
            Self::Jpeg { dimensions, .. } => *dimensions,
        }
    }

    // Only full-quality worker operations need the original raster. Keep
    // the opened bytes stable even if the file is replaced during an edit.
    pub fn full(
        &self,
        cancelled: impl Fn() -> bool + Sync,
    ) -> Result<std::borrow::Cow<'_, RgbaImage>> {
        match self {
            Self::Decoded(image) => Ok(std::borrow::Cow::Borrowed(image)),
            Self::Jpeg {
                bytes,
                path,
                dimensions,
            } => {
                let pixels = formats::decode(path, bytes, None, &cancelled)?;
                anyhow::ensure!(
                    pixels.dimensions() == *dimensions,
                    "inconsistent JPEG dimensions"
                );
                Ok(std::borrow::Cow::Owned(pixels))
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct LoadedPhoto {
    pub motion: Option<formats::Motion>,
    pub animate: bool,
    pub stream: Option<PathBuf>,
    pub video_info: Option<video::VideoInfo>,
    pub motion_warning: Option<String>,
    pub pixels: SourcePixels,
    pub proxy: RgbaImage,
    pub original_preview: Handle,
    pub metadata: metadata::Metadata,
    pub icc_profile: Option<Vec<u8>>,
}

pub(crate) fn thumbnail(
    photo: &Photo,
    recipe: Option<&EditRecipe>,
    cancelled: impl Fn() -> bool + Sync,
) -> Result<Handle> {
    thumbnail_sized(photo, recipe, 512, cancelled)
}

pub(crate) fn thumbnail_sized(
    photo: &Photo,
    recipe: Option<&EditRecipe>,
    limit: u32,
    cancelled: impl Fn() -> bool + Sync,
) -> Result<Handle> {
    anyhow::ensure!(!cancelled(), "thumbnail cancelled");
    if scan::is_video_path(&photo.path) {
        return Ok(handle(video::frame(
            &photo.path,
            0.0,
            Some(limit),
            &cancelled,
        )?));
    }
    let bytes = raster::read_bounded(&photo.path)?;
    let pixels = formats::decode(&photo.path, &bytes, Some(limit), &cancelled)?;
    anyhow::ensure!(!cancelled(), "thumbnail cancelled");
    let pixels = fit(pixels, limit);
    if let Some(recipe) = recipe {
        return preview_bounded(&pixels, recipe, limit);
    }
    Ok(handle(pixels))
}

pub(crate) fn load_photo(path: &Path, cancelled: impl Fn() -> bool + Sync) -> Result<LoadedPhoto> {
    anyhow::ensure!(!cancelled(), "photo load cancelled");
    if scan::is_video_path(path) {
        let video_info = video::probe(path, &cancelled)?;
        let pixels = video::frame(path, 0.0, Some(1600), &cancelled)?;
        let proxy = pixels.clone();
        return Ok(LoadedPhoto {
            animate: false,
            stream: Some(path.to_owned()),
            video_info: Some(video_info),
            motion: None,
            motion_warning: None,
            original_preview: handle(proxy.clone()),
            pixels: SourcePixels::Decoded(pixels),
            proxy,
            metadata: Default::default(),
            icc_profile: None,
        });
    }
    let load_started = std::time::Instant::now();
    let bytes = raster::read_bounded(path)?;
    let metadata = metadata::inspect(&bytes);
    let icc_profile = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .ok()
        .and_then(|reader| reader.into_decoder().ok())
        .and_then(|mut decoder| decoder.icc_profile().ok().flatten())
        .filter(|profile| profile.len() <= 4 * 1024 * 1024)
        .and_then(|profile| moxcms::ColorProfile::new_from_slice(&profile).ok())
        .filter(|profile| profile.color_space == moxcms::DataColorSpace::Rgb)
        .and_then(|_| moxcms::ColorProfile::new_srgb().encode().ok());
    tracing::debug!(
        elapsed_ms = load_started.elapsed().as_millis(),
        "photo headers loaded"
    );
    let animate = formats::may_animate(path, &bytes);
    let (pixels, proxy) = if bytes.starts_with(&[0xff, 0xd8])
        && !scan::is_camera_raw(path)
        && let Some((small, dimensions)) = formats::scaled_jpeg(&bytes, 1600, &cancelled)
    {
        (
            SourcePixels::Jpeg {
                bytes,
                dimensions,
                path: path.to_owned(),
            },
            fit(small, 1600),
        )
    } else {
        anyhow::ensure!(!cancelled(), "photo load cancelled");
        let pixels = formats::decode(path, &bytes, None, &cancelled)?;
        let proxy = reduced(&pixels, 1600);
        (SourcePixels::Decoded(pixels), proxy)
    };
    tracing::debug!(
        elapsed_ms = load_started.elapsed().as_millis(),
        "photo pixels decoded"
    );
    let stream = formats::motion_companion(path);
    let motion = None;
    let motion_warning = None;
    anyhow::ensure!(!cancelled(), "photo load cancelled");

    tracing::debug!(
        elapsed_ms = load_started.elapsed().as_millis(),
        "photo display proxy prepared"
    );
    let original_preview = handle(proxy.clone());
    Ok(LoadedPhoto {
        animate,
        stream,
        video_info: None,
        motion,
        motion_warning,
        pixels,
        proxy,
        original_preview,
        metadata,
        icc_profile,
    })
}

fn pixels_from_handle(handle: Handle) -> Result<RgbaImage> {
    match handle {
        Handle::Rgba {
            width,
            height,
            pixels,
            ..
        } => RgbaImage::from_raw(width, height, pixels.into())
            .context("decoder returned invalid pixels"),
        _ => anyhow::bail!("decoder returned an unsupported image handle"),
    }
}

fn fit(pixels: RgbaImage, limit: u32) -> RgbaImage {
    if pixels.width().max(pixels.height()) <= limit {
        pixels
    } else {
        reduced(&pixels, limit)
    }
}

fn reduced(pixels: &RgbaImage, limit: u32) -> RgbaImage {
    raster::display_proxy(pixels, limit)
}

pub(crate) fn handle(pixels: RgbaImage) -> Handle {
    Handle::from_rgba(pixels.width(), pixels.height(), pixels.into_raw())
}

pub(crate) fn preview(source: &RgbaImage, recipe: &EditRecipe) -> Result<Handle> {
    preview_bounded(source, recipe, 1600)
}

fn preview_bounded(source: &RgbaImage, recipe: &EditRecipe, limit: u32) -> Result<Handle> {
    let mut recipe = recipe.clone();
    if let Some((w, h)) = recipe.resize {
        let ratio = (f64::from(limit) / f64::from(w))
            .min(f64::from(limit) / f64::from(h))
            .min(1.0);
        recipe.resize = Some((
            (f64::from(w) * ratio).round().max(1.0) as u32,
            (f64::from(h) * ratio).round().max(1.0) as u32,
        ));
    }
    let pixels = recipe.preview(source)?;
    Ok(handle(fit(pixels, limit)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ExportFormat {
    #[default]
    Png,
    Jpeg,
    Webp,
}

impl ExportFormat {
    pub(crate) fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
        }
    }

    /// The format named by a file's extension.
    fn of(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            "webp" => Some(Self::Webp),
            _ => None,
        }
    }

    /// Names a cutout, which is always a PNG.
    pub(crate) fn name_cutout(path: PathBuf) -> PathBuf {
        match Self::of(&path) {
            Some(Self::Jpeg | Self::Webp) if crate::platform::document_id(&path).is_none() => {
                path.with_extension("png")
            }
            _ => Self::Png.name_copy(path),
        }
    }

    /// Keeps a chosen name that already names an image format, and adds this format's
    /// extension to any other name. The document portal only publishes the exact name that
    /// was chosen, so those names are never changed.
    pub(crate) fn name_copy(self, path: PathBuf) -> PathBuf {
        if Self::of(&path).is_some() || crate::platform::document_id(&path).is_some() {
            return path;
        }
        let mut name = path.into_os_string();
        name.push(".");
        name.push(self.extension());
        name.into()
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ExportOptions {
    pub format: ExportFormat,
    pub quality: u8,
    pub scale_percent: u8,
    pub keep_metadata: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: ExportFormat::Png,
            quality: 92,
            scale_percent: 100,
            keep_metadata: false,
        }
    }
}

pub(crate) fn scaled_dimensions(dimensions: (u32, u32), percent: u8) -> (u32, u32) {
    let factor = f64::from(percent.clamp(1, 100)) / 100.0;
    (
        (f64::from(dimensions.0) * factor).round().max(1.0) as u32,
        (f64::from(dimensions.1) * factor).round().max(1.0) as u32,
    )
}

pub(crate) fn export_with_metadata(
    source: &LoadedPhoto,
    recipe: &EditRecipe,
    path: &Path,
    options: ExportOptions,
    existing: Existing<'_>,
    cancelled: impl Fn() -> bool + Sync,
) -> Result<PathBuf> {
    ensure_not_original(path, existing)?;
    let original = source.pixels.full(&cancelled)?;
    export_encoded(
        &original,
        recipe,
        path,
        options,
        options.keep_metadata.then_some(source),
        existing,
        cancelled,
    )
}

#[cfg(test)]
pub(crate) fn export(
    source: &RgbaImage,
    recipe: &EditRecipe,
    path: &Path,
    cancelled: impl Fn() -> bool,
) -> Result<PathBuf> {
    export_with_options(source, recipe, path, ExportOptions::default(), cancelled)
}

#[cfg(test)]
pub(crate) fn export_with_options(
    source: &RgbaImage,
    recipe: &EditRecipe,
    path: &Path,
    options: ExportOptions,
    cancelled: impl Fn() -> bool,
) -> Result<PathBuf> {
    export_encoded(
        source,
        recipe,
        path,
        options,
        None,
        Existing::Keep,
        cancelled,
    )
}

fn configure_metadata<E: ImageEncoder>(
    mut encoder: E,
    source: Option<&LoadedPhoto>,
    dimensions: (u32, u32),
) -> Result<E> {
    if let Some(source) = source {
        if let Some(exif) = metadata::encode_for_export(&source.metadata, dimensions)? {
            encoder.set_exif_metadata(exif)?;
        }
        if let Some(profile) = &source.icc_profile {
            encoder.set_icc_profile(profile.clone())?;
        }
    }
    Ok(encoder)
}

fn export_encoded(
    source: &RgbaImage,
    recipe: &EditRecipe,
    path: &Path,
    options: ExportOptions,
    metadata: Option<&LoadedPhoto>,
    existing: Existing<'_>,
    cancelled: impl Fn() -> bool,
) -> Result<PathBuf> {
    anyhow::ensure!(!cancelled(), "export cancelled");
    let mut pixels = recipe.apply(source)?;
    if options.scale_percent != 100 {
        let (width, height) = scaled_dimensions(pixels.dimensions(), options.scale_percent);
        pixels = image::imageops::resize(
            &pixels,
            width,
            height,
            image::imageops::FilterType::Lanczos3,
        );
    }
    let mut bytes = Vec::new();
    match ExportFormat::of(path).unwrap_or(options.format) {
        ExportFormat::Png => {
            configure_metadata(
                image::codecs::png::PngEncoder::new(&mut bytes),
                metadata,
                pixels.dimensions(),
            )?
            .write_image(
                &pixels,
                pixels.width(),
                pixels.height(),
                image::ExtendedColorType::Rgba8,
            )?;
        }
        ExportFormat::Jpeg => {
            let rgb = image::RgbImage::from_fn(pixels.width(), pixels.height(), |x, y| {
                let p = pixels.get_pixel(x, y);
                let alpha = u32::from(p[3]);
                image::Rgb(std::array::from_fn(|i| {
                    ((u32::from(p[i]) * alpha + 255 * (255 - alpha) + 127) / 255) as u8
                }))
            });
            configure_metadata(
                image::codecs::jpeg::JpegEncoder::new_with_quality(
                    &mut bytes,
                    options.quality.clamp(1, 100),
                ),
                metadata,
                pixels.dimensions(),
            )?
            .encode_image(&rgb)?;
        }
        ExportFormat::Webp => {
            configure_metadata(
                image::codecs::webp::WebPEncoder::new_lossless(&mut bytes),
                metadata,
                pixels.dimensions(),
            )?
            .write_image(
                &pixels,
                pixels.width(),
                pixels.height(),
                image::ExtendedColorType::Rgba8,
            )?;
        }
    }
    anyhow::ensure!(!cancelled(), "export cancelled");
    save_copy(path, existing, |output| output.write_all(&bytes))
        .map_err(|error| explain_save_failure(error, path))
}

fn io_error_kind(error: &anyhow::Error) -> Option<std::io::ErrorKind> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<std::io::Error>())
        .map(std::io::Error::kind)
}

pub(crate) fn disk_full(error: &anyhow::Error) -> bool {
    use std::io::ErrorKind::{QuotaExceeded, StorageFull};
    matches!(io_error_kind(error), Some(StorageFull | QuotaExceeded))
}

/// Says in plain words why a new file could not be written.
pub(crate) fn explain_save_failure(error: anyhow::Error, path: &Path) -> anyhow::Error {
    use std::io::ErrorKind;
    let kind = io_error_kind(&error);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let reason = match kind {
        Some(ErrorKind::AlreadyExists) => {
            format!("“{name}” already exists. Choose another name.")
        }
        Some(ErrorKind::StorageFull | ErrorKind::QuotaExceeded) => {
            format!("There is not enough space to save “{name}”.")
        }
        Some(ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem) => {
            format!("You don’t have permission to save “{name}” in this folder.")
        }
        Some(ErrorKind::NotFound) => {
            format!("Could not save “{name}”: the folder no longer exists.")
        }
        _ => return error,
    };
    error.context(reason)
}

/// Whether a copy may take the place of a file that already has the chosen name.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Existing<'a> {
    Keep,
    /// The file chooser asked and the answer was yes. The original of the copy is still kept.
    Replace {
        original: &'a Path,
        /// What the chooser asked about; nothing that came or changed since is replaced.
        seen: Option<Seen>,
    },
}

pub(crate) type Seen = photos_library::catalog::Revision;

pub(crate) fn seen(path: &Path) -> Option<Seen> {
    let file = std::fs::symlink_metadata(path).ok()?;
    file.is_file().then(|| Seen::of(&file, 0))
}

/// Writes a complete file before it gets its name, so a failure leaves an existing file as it
/// was. The portal filesystem cannot stage an unnamed inode, so its files are staged under a
/// hidden name in the same document folder.
pub(crate) fn save_copy(
    path: &Path,
    existing: Existing<'_>,
    write: impl FnOnce(&mut dyn std::io::Write) -> std::io::Result<()>,
) -> Result<PathBuf> {
    use enzui_iced_core::user_file::{self, SavePolicy};
    use std::os::unix::fs::PermissionsExt as _;
    ensure_not_original(path, existing)?;
    if matches!(existing, Existing::Keep) && crate::platform::document_id(path).is_none() {
        user_file::save_with(path, SavePolicy::CreateNew, write)?;
        return Ok(path.to_owned());
    }
    let mut staged = tempfile::Builder::new()
        .prefix(".photos-")
        .permissions(std::fs::Permissions::from_mode(0o600))
        .tempfile_in(path.parent().context("the copy has no folder")?)?;
    write(staged.as_file_mut())?;
    if let Existing::Replace {
        seen: Some(approved),
        ..
    } = existing
        && let Ok(meta) = path.symlink_metadata()
        && approved.matches_current(&meta)
    {
        staged
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(
                meta.permissions().mode() & 0o777,
            ))?;
    }
    staged.as_file().sync_all()?;
    if let Existing::Replace {
        seen: Some(approved),
        ..
    } = existing
    {
        if seen(path) == Some(approved) {
            staged.persist(path).map_err(|error| error.error)?;
            return Ok(path.to_owned());
        }
    } else {
        match staged.persist_noclobber(path) {
            Ok(_) => return Ok(path.to_owned()),
            Err(error)
                if matches!(existing, Existing::Replace { .. })
                    && error.error.kind() == std::io::ErrorKind::AlreadyExists =>
            {
                staged = error.file
            }
            Err(error) => return Err(error.error.into()),
        }
    }
    staged
        .as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    let stem = path.file_stem().context("missing file name")?;
    for number in 1..=10_000 {
        let mut name = stem.to_owned();
        name.push(format!(" ({number})"));
        if let Some(ext) = path.extension() {
            name.push(".");
            name.push(ext);
        }
        let free = path.with_file_name(name);
        match staged.persist_noclobber(&free) {
            Ok(_) => return Ok(free),
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                staged = error.file
            }
            Err(error) => return Err(error.error.into()),
        }
    }
    Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists).into())
}

/// Refuses to replace the file a copy is made from, also when it is reached through a link.
pub(crate) fn ensure_not_original(path: &Path, existing: Existing<'_>) -> Result<()> {
    let Existing::Replace { original, .. } = existing else {
        return Ok(());
    };
    anyhow::ensure!(
        !same_file(original, path)?,
        "“{}” is the original. Choose another name.",
        path.file_name().unwrap_or_default().to_string_lossy()
    );
    Ok(())
}

fn same_file(original: &Path, path: &Path) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt as _;
    let found = |path: &Path| match std::fs::metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    };
    let (Some(a), Some(b)) = (found(original)?, found(path)?) else {
        return Ok(false);
    };
    if (a.dev(), a.ino()) == (b.dev(), b.ino()) {
        return Ok(true);
    }
    // The document portal gives a file its own identity there, so compare the contents.
    let portal = [original, path]
        .iter()
        .any(|path| crate::platform::document_id(path).is_some());
    Ok(portal && a.len() == b.len() && same_contents(original, path)?)
}

fn same_contents(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::io::Read as _;
    let (mut a, mut b) = (std::fs::File::open(a)?, std::fs::File::open(b)?);
    let (mut left, mut right) = (Vec::new(), Vec::new());
    loop {
        left.clear();
        right.clear();
        a.by_ref().take(1 << 20).read_to_end(&mut left)?;
        b.by_ref().take(1 << 20).read_to_end(&mut right)?;
        if left != right {
            return Ok(false);
        }
        if left.is_empty() {
            return Ok(true);
        }
    }
}

/// The library folders whose photos are shown.
pub(crate) fn roots(home: &Path, catalog: &Catalog) -> Vec<PathBuf> {
    std::iter::once(home)
        .chain(catalog.sources.iter().map(PathBuf::as_path))
        .filter(|root| !catalog.hidden_folders.contains(*root))
        .map(Path::to_owned)
        .collect()
}

pub(crate) fn discovery(
    home: &Path,
    roots: &[PathBuf],
    hidden: &[PathBuf],
    previous: &[Photo],
    cancelled: impl Fn() -> bool,
    progress: impl FnMut(&[Photo]),
) -> scan::ScanReport {
    let failed = roots.iter().any(|root| root == home) && std::fs::create_dir_all(home).is_err();
    let available: Vec<_> = roots
        .iter()
        .filter(|root| !failed || *root != home)
        .cloned()
        .collect();
    let mut report = scan::rescan(
        &available,
        &hidden
            .iter()
            .filter_map(|folder| std::fs::canonicalize(folder).ok())
            .collect::<Vec<_>>(),
        scan::ScanLimits::default(),
        previous,
        cancelled,
        progress,
    );
    if failed {
        report.unavailable.push(home.to_owned());
    }
    if !report.unavailable.is_empty() {
        let mut known: std::collections::BTreeSet<_> =
            report.photos.iter().map(|p| p.id.clone()).collect();
        for old in previous {
            if report
                .unavailable
                .iter()
                .any(|folder| old.path.starts_with(folder))
                && !hidden.iter().any(|folder| old.path.starts_with(folder))
                && known.insert(old.id.clone())
            {
                report.photos.push(old.clone());
            }
        }
        report
            .photos
            .sort_by_key(|p| std::cmp::Reverse(p.captured_at));
    }
    report
}

pub(crate) fn index_changed(previous: &[Photo], current: &[Photo]) -> bool {
    previous.len() != current.len()
        || previous.iter().zip(current).any(|(a, b)| {
            a.path != b.path || a.revision.map(|r| r.stored()) != b.revision.map(|r| r.stored())
        })
}

pub(crate) fn read_index(path: &Path) -> Vec<Photo> {
    let mut entries: Vec<Photo> = read_cache(path);
    entries.retain(|p| p.id == photos_library::catalog::PhotoId::for_path(&p.path));
    entries
}

pub(crate) fn read_cache<T: serde::de::DeserializeOwned + Default>(path: &Path) -> T {
    use std::io::Read;
    let read = || -> Option<T> {
        let file = std::fs::File::open(path).ok()?;
        let mut bytes = Vec::new();
        file.take(64 * 1024 * 1024).read_to_end(&mut bytes).ok()?;
        serde_json::from_slice(&bytes).ok()
    };
    read().unwrap_or_default()
}

pub(crate) fn save_index<T: serde::Serialize>(path: &Path, entries: &[T]) -> Result<()> {
    let dir = path.parent().context("missing index directory")?;
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    {
        use std::io::Write;
        let mut writer = std::io::BufWriter::new(file.as_file_mut());
        serde_json::to_writer(&mut writer, entries)?;
        writer.flush()?;
    }
    file.persist(path)?;
    Ok(())
}

pub(crate) const THUMBNAIL_LIMIT: u32 = 512;

pub(crate) fn thumbnail_key(photo: &Photo, recipe: Option<&EditRecipe>, limit: u32) -> String {
    format!("{}:p{limit}", photo_key(photo, recipe))
}

pub(crate) fn photo_key(photo: &Photo, recipe: Option<&EditRecipe>) -> String {
    use std::hash::{Hash, Hasher};
    let mut edit = std::collections::hash_map::DefaultHasher::new();
    if let Some(recipe) = recipe {
        recipe.quarter_turns.hash(&mut edit);
        recipe.flip_horizontal.hash(&mut edit);
        recipe.flip_vertical.hash(&mut edit);
        recipe.monochrome.hash(&mut edit);
        recipe.resize.hash(&mut edit);
        recipe
            .crop
            .map(|crop| {
                [
                    crop.x.to_bits(),
                    crop.y.to_bits(),
                    crop.width.to_bits(),
                    crop.height.to_bits(),
                ]
            })
            .hash(&mut edit);
        [
            recipe.exposure,
            recipe.brightness,
            recipe.contrast,
            recipe.saturation,
            recipe.temperature,
            recipe.tint,
            recipe.highlights,
            recipe.shadows,
            recipe.sharpness,
        ]
        .map(f32::to_bits)
        .hash(&mut edit);
    }
    format!(
        "srgb-v2:{}:{}:{}:{}",
        photo.id.0,
        photo.modified_ns,
        photo.bytes,
        edit.finish()
    )
}

pub(crate) fn validate_source(path: &Path, home: &Path) -> Result<PathBuf> {
    anyhow::ensure!(path.is_absolute(), "Choose an absolute folder path.");
    let path = std::fs::canonicalize(path).context(
        "Cannot access that folder. Use Choose folder… to grant Photos access to folders outside Pictures.",
    )?;
    anyhow::ensure!(path.is_dir(), "Choose an existing folder.");
    anyhow::ensure!(
        path.iter().all(|part| part != scan::DELETED_FOLDER),
        "Deleted photos can only be shown in Recently deleted."
    );
    anyhow::ensure!(
        path.parent().is_some(),
        "Cannot add the filesystem root as a source folder."
    );
    if let Ok(canonical_home) = std::fs::canonicalize(home) {
        anyhow::ensure!(
            path != canonical_home,
            "Cannot add your home folder as a source folder."
        );
    }
    std::fs::read_dir(&path)
        .context("Cannot read that folder. Use Choose folder… to grant Photos access.")?;
    Ok(path)
}
