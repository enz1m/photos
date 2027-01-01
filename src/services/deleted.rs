//! Recently Deleted: photos wait in a hidden folder at the top of their library folder.
//!
//! Every deleted photo has a folder of its own there, holding the file under its original
//! name and a record of where it came from. Files only ever move by renaming, so a photo is
//! always whole in one of the two places, and the record is on disk before the photo moves.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use photos_library::catalog::{Catalog, ObjectLabels, Photo, PhotoId};
use photos_library::edit::EditRecipe;
use photos_library::scan::{self, DELETED_FOLDER};
use rustix::fd::{AsFd, OwnedFd};
use rustix::fs::{AtFlags, FileType, Mode, OFlags, RenameFlags};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};

pub(crate) const DAYS: i64 = 30;
const DAY: i64 = 24 * 60 * 60;
/// 2026-01-01. An earlier clock was never set, so its dates mean nothing.
const EARLIEST: i64 = 1_767_225_600;
const RECORD: &str = "record.json";
const DRAFT: &str = "record.json.new";
const RECORD_LIMIT: u64 = 4 * 1024 * 1024;

/// Listing cleans up after interruptions, so it must not meet a move that is still running.
static MOVES: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The folder can't be changed.
    ReadOnly,
    /// There is no room for the record.
    Full,
    /// The photo is no longer there.
    Missing,
    /// The record can't be read, so nothing may be removed for good.
    Unreadable,
    Other(String),
}

impl From<Errno> for Refusal {
    fn from(error: Errno) -> Self {
        match error {
            Errno::ROFS | Errno::ACCESS | Errno::PERM => Self::ReadOnly,
            Errno::NOSPC | Errno::DQUOT => Self::Full,
            Errno::NOENT => Self::Missing,
            error => Self::Other(std::io::Error::from(error).to_string()),
        }
    }
}

impl From<std::io::Error> for Refusal {
    fn from(error: std::io::Error) -> Self {
        Errno::from_io_error(&error).map_or_else(|| Self::Other(error.to_string()), Self::from)
    }
}

type Outcome<T> = Result<T, Refusal>;

/// What the catalog knew about a photo, to put back when it is recovered.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Kept {
    favorite: bool,
    hidden: bool,
    imported: bool,
    pub edit: Option<EditRecipe>,
    labels: Option<ObjectLabels>,
    albums: BTreeMap<u64, String>,
}

impl Kept {
    pub fn of(catalog: &Catalog, id: &PhotoId) -> Self {
        Self {
            favorite: catalog.favorites.contains(id),
            hidden: catalog.hidden.contains(id),
            imported: catalog.imported.contains(id),
            edit: catalog.edits.get(id).cloned(),
            labels: catalog.object_labels.get(id).cloned(),
            albums: catalog
                .albums
                .iter()
                .filter(|album| album.photos.contains(id))
                .map(|album| (album.id, album.name.clone()))
                .collect(),
        }
    }

    pub fn forget(catalog: &mut Catalog, id: &PhotoId) {
        catalog.favorites.remove(id);
        catalog.hidden.remove(id);
        catalog.imported.remove(id);
        catalog.edits.remove(id);
        catalog.object_labels.remove(id);
        for album in &mut catalog.albums {
            album.photos.remove(id);
        }
    }

    pub fn restore(self, catalog: &mut Catalog, id: &PhotoId) {
        if self.favorite {
            catalog.favorites.insert(id.clone());
        }
        if self.hidden {
            catalog.hidden.insert(id.clone());
        }
        if self.imported {
            catalog.imported.insert(id.clone());
        }
        if let Some(edit) = self.edit {
            catalog.edits.insert(id.clone(), edit);
        }
        if let Some(labels) = self.labels {
            catalog.object_labels.insert(id.clone(), labels);
        }
        for album in &mut catalog.albums {
            if self.albums.contains_key(&album.id) {
                album.photos.insert(id.clone());
            }
        }
    }
}

/// A file name, which need not be UTF-8.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum Name {
    Text(String),
    Bytes(Vec<u8>),
}

impl From<&OsStr> for Name {
    fn from(name: &OsStr) -> Self {
        name.to_str().map_or_else(
            || Self::Bytes(name.as_bytes().to_vec()),
            |name| Self::Text(name.to_owned()),
        )
    }
}

impl Name {
    /// The name, unless it could lead out of its folder.
    fn checked(&self) -> Option<OsString> {
        let name = match self {
            Self::Text(name) => OsString::from(name),
            Self::Bytes(name) => OsString::from_vec(name.clone()),
        };
        let mut parts = Path::new(&name).components();
        (matches!(parts.next(), Some(Component::Normal(part)) if part == name)
            && parts.next().is_none()
            && !name.as_bytes().contains(&0))
        .then_some(name)
    }
}

#[derive(Serialize, Deserialize)]
struct Record {
    version: u32,
    /// Folders between the library folder and the photo. Relative, because a drive can
    /// return under another path.
    folder: Vec<Name>,
    /// The photo, then the movie of a live photo.
    files: Vec<Name>,
    photo: Photo,
    deleted_at: i64,
    /// When the photo was first found to be past its time.
    expired_at: Option<i64>,
    kept: Kept,
}

impl Record {
    fn names(&self, names: &[Name]) -> Option<Vec<OsString>> {
        names.iter().map(Name::checked).collect()
    }

    fn valid(&self) -> bool {
        self.version == 1
            && !self.files.is_empty()
            && self.names(&self.files).is_some()
            && self.names(&self.folder).is_some()
            && self
                .files
                .iter()
                .all(|name| ![Some(RECORD.into()), Some(DRAFT.into())].contains(&name.checked()))
    }
}

/// A photo in Recently Deleted.
#[derive(Debug, Clone)]
pub(crate) struct Item {
    /// The item's own folder, which identifies it.
    pub place: PathBuf,
    /// The photo where it is now.
    pub photo: Photo,
    pub edit: Option<EditRecipe>,
    /// Unknown when the record can't be read; such a photo stays until it is recovered.
    pub days_left: Option<i64>,
}

#[derive(Debug, Clone)]
pub(crate) struct Recovered {
    pub path: PathBuf,
    pub kept: Kept,
}

pub(crate) fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn folder_flags() -> OFlags {
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

fn open_folder(path: &Path) -> Outcome<OwnedFd> {
    Ok(rustix::fs::open(path, folder_flags(), Mode::empty())?)
}

fn folder_in(parent: impl AsFd, name: &OsStr) -> Outcome<OwnedFd> {
    Ok(rustix::fs::openat(
        parent,
        name,
        folder_flags(),
        Mode::empty(),
    )?)
}

fn is_file(folder: impl AsFd, name: &OsStr) -> bool {
    rustix::fs::statat(folder, name, AtFlags::SYMLINK_NOFOLLOW)
        .is_ok_and(|stat| FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile)
}

fn exists(folder: impl AsFd, name: &OsStr) -> bool {
    !matches!(
        rustix::fs::statat(folder, name, AtFlags::SYMLINK_NOFOLLOW),
        Err(Errno::NOENT)
    )
}

/// Not every filesystem can sync a folder.
fn settle(folder: impl AsFd) {
    let _ = rustix::fs::fsync(folder);
}

/// Renames without ever replacing a file.
fn move_file(from: impl AsFd, name: &OsStr, to: impl AsFd, new: &OsStr) -> rustix::io::Result<()> {
    match rustix::fs::renameat_with(&from, name, &to, new, RenameFlags::NOREPLACE) {
        Err(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP) => {
            // This filesystem can't refuse to replace a file. Claim the name first.
            let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
            drop(rustix::fs::openat(
                &to,
                new,
                flags,
                Mode::RUSR | Mode::WUSR,
            )?);
            rustix::fs::renameat(&from, name, &to, new).inspect_err(|_| {
                let _ = rustix::fs::unlinkat(&to, new, AtFlags::empty());
            })
        }
        result => result,
    }
}

fn write_record(item: impl AsFd, record: &Record) -> Outcome<()> {
    let bytes = serde_json::to_vec(record).map_err(|error| Refusal::Other(error.to_string()))?;
    let _ = rustix::fs::unlinkat(&item, DRAFT, AtFlags::empty());
    let written = (|| {
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
        let mut file = std::fs::File::from(rustix::fs::openat(
            &item,
            DRAFT,
            flags,
            Mode::RUSR | Mode::WUSR,
        )?);
        file.write_all(&bytes)?;
        file.sync_all()?;
        rustix::fs::renameat(&item, DRAFT, &item, RECORD)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = rustix::fs::unlinkat(&item, DRAFT, AtFlags::empty());
    }
    settle(&item);
    written
}

fn read_record(item: impl AsFd) -> Option<Record> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = std::fs::File::from(rustix::fs::openat(item, RECORD, flags, Mode::empty()).ok()?);
    let mut bytes = Vec::new();
    file.take(RECORD_LIMIT).read_to_end(&mut bytes).ok()?;
    serde_json::from_slice::<Record>(&bytes)
        .ok()
        .filter(Record::valid)
}

/// Removes an item that holds no photo. A folder with anything else in it stays.
fn discard(folder: impl AsFd, name: &OsStr) {
    if let Ok(item) = folder_in(&folder, name) {
        for own in [DRAFT, RECORD] {
            let _ = rustix::fs::unlinkat(&item, own, AtFlags::empty());
        }
    }
    let _ = rustix::fs::unlinkat(folder, name, AtFlags::REMOVEDIR);
}

/// The highest folder within `root` that shares a filesystem with the photo, since a rename
/// can't leave it.
fn top_folder(photo: &Path, root: &Path) -> Outcome<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let parent = photo.parent().ok_or(Refusal::Missing)?;
    let device = std::fs::metadata(parent)?.dev();
    let mut top = parent;
    for folder in parent.ancestors() {
        if !folder.starts_with(root) || std::fs::metadata(folder)?.dev() != device {
            break;
        }
        top = folder;
    }
    Ok(top.to_owned())
}

/// The movie of a live photo goes with it, unless another picture shares that movie.
fn companion(photo: &Path) -> Option<PathBuf> {
    let movie = super::formats::motion_companion(photo)?;
    let shared = ["jpg", "JPG", "jpeg", "JPEG", "heic", "HEIC", "heif", "HEIF"]
        .into_iter()
        .map(|extension| photo.with_extension(extension))
        .any(|other| {
            other != photo && super::formats::motion_companion(&other).as_ref() == Some(&movie)
        });
    (!shared).then_some(movie)
}

fn verify_source(
    from: &OwnedFd,
    name: &OsStr,
    expected: Option<photos_library::catalog::Revision>,
) -> Outcome<std::fs::File> {
    let file = std::fs::File::from(rustix::fs::openat(
        from,
        name,
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let meta = file.metadata()?;
    if !meta.is_file() || expected != Some(photos_library::catalog::Revision::of(&meta)) {
        return Err(Refusal::Missing);
    }
    Ok(file)
}

fn move_verified(
    from: &OwnedFd,
    item: &OwnedFd,
    name: &OsStr,
    expected: Option<photos_library::catalog::Revision>,
) -> Outcome<()> {
    let source = verify_source(from, name, expected)?;
    move_file(from, name, item, name)?;
    // Rename takes a name, not a descriptor. Undo a last-moment swap without overwriting a new arrival.
    let original = rustix::fs::fstat(&source)?;
    if !rustix::fs::statat(item, name, AtFlags::SYMLINK_NOFOLLOW)
        .is_ok_and(|m| m.st_dev == original.st_dev && m.st_ino == original.st_ino)
    {
        let _ = move_file(item, name, from, name);
        return Err(Refusal::Missing);
    }
    Ok(())
}

/// Moves a photo out of the library folder `root`.
pub(crate) fn delete(photo: &Photo, root: &Path, kept: Kept, now: i64) -> Outcome<Item> {
    let _guard = MOVES.lock().unwrap_or_else(|error| error.into_inner());
    let top = top_folder(&photo.path, root)?;
    let source = photo.path.parent().ok_or(Refusal::Missing)?;
    let name = photo.path.file_name().ok_or(Refusal::Missing)?;
    let library = open_folder(&top)?;
    let from = open_folder(source)?;
    let mut files = vec![name.to_owned()];
    let movie = companion(&photo.path);
    let motion = movie
        .as_ref()
        .and_then(|path| photo.live.as_ref()?.revision(path));
    if movie.is_some() && motion.is_none() {
        return Err(Refusal::Missing);
    }
    files.extend(movie.and_then(|path| Some(path.file_name()?.to_owned())));
    let private = Mode::RWXU;
    match rustix::fs::mkdirat(&library, DELETED_FOLDER, private) {
        Ok(()) | Err(Errno::EXIST) => {}
        Err(error) => return Err(error.into()),
    }
    let deleted = folder_in(&library, OsStr::new(DELETED_FOLDER))?;
    let mut number = 0_u32;
    let place = loop {
        let place = OsString::from(format!("{now}-{number}"));
        match rustix::fs::mkdirat(&deleted, &place, private) {
            Ok(()) => break place,
            Err(Errno::EXIST) if number < 100_000 => number += 1,
            Err(error) => return Err(error.into()),
        }
    };
    let record = Record {
        version: 1,
        folder: source
            .strip_prefix(&top)
            .into_iter()
            .flat_map(Path::iter)
            .map(Name::from)
            .collect(),
        files: files
            .iter()
            .map(|name| Name::from(name.as_os_str()))
            .collect(),
        photo: Photo {
            path: PathBuf::new(),
            ..photo.clone()
        },
        deleted_at: now,
        expired_at: None,
        kept,
    };
    let moved = (|| {
        let item = folder_in(&deleted, &place)?;
        write_record(&item, &record)?;
        settle(&deleted);
        settle(&library);
        let _movie = files
            .get(1)
            .map(|file| verify_source(&from, file, motion))
            .transpose()?;
        move_verified(&from, &item, name, photo.revision)?;
        for movie in &files[1..] {
            // Left behind, the movie shows up as a video of its own.
            let _ = move_verified(&from, &item, movie, motion);
        }
        settle(&item);
        settle(&from);
        Ok(())
    })();
    if let Err(refusal) = moved {
        discard(&deleted, &place);
        tidy(&top.join(DELETED_FOLDER));
        return Err(refusal);
    }
    let place = top.join(DELETED_FOLDER).join(place);
    Ok(describe(place, &record, name, now))
}

fn describe(place: PathBuf, record: &Record, file: &OsStr, now: i64) -> Item {
    let path = place.join(file);
    let age = (now - record.deleted_at).max(0) / DAY;
    Item {
        photo: Photo {
            id: PhotoId::for_path(&path),
            path,
            ..record.photo.clone()
        },
        edit: record.kept.edit.clone(),
        days_left: Some((DAYS - age).max(0)),
        place,
    }
}

/// The library folders that can be changed. Adds the folder each keeps its deleted photos in
/// to `deleted`.
pub(crate) fn writable(folders: &[PathBuf], deleted: &mut Vec<PathBuf>) -> Vec<PathBuf> {
    let mut writable = Vec::new();
    for folder in folders {
        let Ok(folder) = std::fs::canonicalize(folder) else {
            continue;
        };
        let own = folder.join(DELETED_FOLDER);
        if own.is_dir() && !deleted.contains(&own) {
            deleted.push(own);
        }
        if rustix::fs::access(&folder, rustix::fs::Access::WRITE_OK).is_ok() {
            writable.push(folder);
        }
    }
    writable
}

/// Leaves no empty folder behind. A folder that holds anything stays.
fn tidy(folder: &Path) {
    let _ = std::fs::remove_dir(folder);
}

/// Lists the deleted photos in these folders, clears up after interruptions and removes
/// photos whose time is over.
pub(crate) fn list(folders: &[PathBuf], now: i64) -> Vec<Item> {
    let _guard = MOVES.lock().unwrap_or_else(|error| error.into_inner());
    let mut items = Vec::new();
    for folder in folders {
        let Ok(deleted) = open_folder(folder) else {
            continue;
        };
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                items.extend(read_item(folder, &deleted, &entry.file_name(), now));
            }
        }
        tidy(folder);
    }
    items.sort_by(|a, b| b.place.file_name().cmp(&a.place.file_name()));
    items
}

fn read_item(folder: &Path, deleted: &OwnedFd, name: &OsStr, now: i64) -> Option<Item> {
    let item = folder_in(deleted, name).ok()?;
    let place = folder.join(name);
    let Some(mut record) = read_record(&item) else {
        let photo = std::fs::read_dir(&place).ok()?.flatten().find_map(|file| {
            let kind = file.file_type().ok()?;
            let path = file.path();
            (kind.is_file() && scan::is_supported_path(&path))
                .then(|| scan::inspect_file(&path).ok())?
        });
        if photo.is_none() && !exists(&item, OsStr::new(RECORD)) {
            discard(deleted, name);
        }
        return photo.map(|photo| Item {
            place,
            photo,
            edit: None,
            days_left: None,
        });
    };
    let files = record.names(&record.files)?;
    let Some(file) = files.iter().find(|file| is_file(&item, file)) else {
        // The photo never got here, or already left.
        discard(deleted, name);
        return None;
    };
    if expire(&item, &mut record, now) && remove(deleted, name).is_ok() {
        return None;
    }
    let mut listed = describe(place, &record, file, now);
    if file != &files[0]
        && let Ok(photo) = scan::inspect_file(&listed.photo.path)
    {
        listed.photo = photo;
    }
    Some(listed)
}

/// Whether a photo's time is over. It must have been over on an earlier day too, so that one
/// wrong clock can't remove anything.
fn expire(item: impl AsFd, record: &mut Record, now: i64) -> bool {
    if now < EARLIEST {
        return false;
    }
    let before = (record.deleted_at, record.expired_at);
    if record.deleted_at < EARLIEST {
        // Deleted while the clock was not set: the 30 days start now.
        record.deleted_at = now;
    }
    let expired = now - record.deleted_at >= DAYS * DAY;
    if expired {
        if let Some(first) = record.expired_at
            && now - first >= DAY
        {
            return true;
        }
        if record.expired_at.is_none_or(|first| first > now) {
            record.expired_at = Some(now);
        }
    } else {
        record.expired_at = None;
    }
    if before != (record.deleted_at, record.expired_at) {
        let _ = write_record(item, record);
    }
    false
}

/// Removes a photo for good: only the files its record names, and never through a link.
fn remove(deleted: impl AsFd, name: &OsStr) -> Outcome<()> {
    let item = folder_in(&deleted, name)?;
    let record = read_record(&item).ok_or(Refusal::Unreadable)?;
    let files = record.names(&record.files).ok_or(Refusal::Unreadable)?;
    for file in files {
        match rustix::fs::unlinkat(&item, &file, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => {}
            Err(error) => return Err(error.into()),
        }
    }
    settle(&item);
    discard(deleted, name);
    Ok(())
}

fn split(place: &Path) -> Outcome<(&Path, &OsStr)> {
    let folder = place.parent().ok_or(Refusal::Missing)?;
    let name = place.file_name().ok_or(Refusal::Missing)?;
    if folder.file_name() != Some(OsStr::new(DELETED_FOLDER)) {
        return Err(Refusal::Missing);
    }
    Ok((folder, name))
}

pub(crate) fn remove_for_good(place: &Path) -> Outcome<()> {
    let _guard = MOVES.lock().unwrap_or_else(|error| error.into_inner());
    let (folder, name) = split(place)?;
    remove(open_folder(folder)?, name)?;
    tidy(folder);
    Ok(())
}

/// Opens the photo's old folder, creating what is gone. A link on the way ends the search.
fn old_folder(library: &OwnedFd, folder: &[OsString]) -> Outcome<OwnedFd> {
    let mut current = library.try_clone()?;
    for part in folder {
        match rustix::fs::mkdirat(&current, part, Mode::from_raw_mode(0o755)) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(error) => return Err(error.into()),
        }
        current = folder_in(&current, part)?;
    }
    Ok(current)
}

/// Puts a photo back where it was, under a free name. Without a readable record it goes to
/// the top of its library folder.
pub(crate) fn recover(place: &Path) -> Outcome<Recovered> {
    let _guard = MOVES.lock().unwrap_or_else(|error| error.into_inner());
    let (folder, name) = split(place)?;
    let top = folder.parent().ok_or(Refusal::Missing)?;
    let library = open_folder(top)?;
    let deleted = open_folder(folder)?;
    let item = folder_in(&deleted, name)?;
    let record = read_record(&item);
    let (parts, files) = match &record {
        Some(record) => (
            record.names(&record.folder).unwrap_or_default(),
            record.names(&record.files).unwrap_or_default(),
        ),
        None => (
            Vec::new(),
            std::fs::read_dir(place)?
                .flatten()
                .map(|file| file.file_name())
                .filter(|file| scan::is_supported_path(Path::new(file)))
                .collect(),
        ),
    };
    let files: Vec<_> = files
        .into_iter()
        .filter(|file| is_file(&item, file))
        .collect();
    if files.is_empty() {
        return Err(Refusal::Missing);
    }
    let (target, parts) = match old_folder(&library, &parts) {
        Ok(target) => (target, parts),
        Err(Refusal::Other(_)) => (library.try_clone()?, Vec::new()),
        Err(refusal) => return Err(refusal),
    };
    let mut path = None;
    let mut number = 0_u32;
    for file in &files {
        loop {
            let new = numbered(file, number);
            let free =
                path.is_some() || files.iter().all(|f| !exists(&target, &numbered(f, number)));
            let moved = if free {
                move_file(&item, file, &target, &new)
            } else {
                Err(Errno::EXIST)
            };
            match moved {
                Ok(()) => {
                    path.get_or_insert_with(|| {
                        let mut path = top.to_owned();
                        path.extend(&parts);
                        path.join(&new)
                    });
                    break;
                }
                Err(Errno::EXIST) if number < 100_000 => number += 1,
                Err(error) if path.is_none() => return Err(error.into()),
                // The movie stays behind and can be recovered by itself.
                Err(_) => break,
            }
        }
    }
    settle(&target);
    settle(&item);
    if files.iter().all(|file| !exists(&item, file)) {
        discard(&deleted, name);
        tidy(folder);
    }
    Ok(Recovered {
        path: path.ok_or(Refusal::Missing)?,
        kept: record.map(|record| record.kept).unwrap_or_default(),
    })
}

fn numbered(name: &OsStr, number: u32) -> OsString {
    if number == 0 {
        return name.to_owned();
    }
    let path = Path::new(name);
    let mut new = path.file_stem().unwrap_or(name).to_owned();
    new.push(format!(" ({number})"));
    if let Some(extension) = path.extension() {
        new.push(".");
        new.push(extension);
    }
    new
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = EARLIEST + 400 * DAY;

    struct Library(tempfile::TempDir);

    impl Library {
        fn new() -> Self {
            let library = Self(tempfile::tempdir().expect("library"));
            std::fs::create_dir(library.path("Trip")).expect("folder");
            library.photo(1);
            library
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.path().canonicalize().expect("library").join(name)
        }

        fn photo(&self, shade: u8) -> Photo {
            let path = self.path("Trip/beach.png");
            image::RgbImage::from_pixel(2, 2, image::Rgb([shade; 3]))
                .save(&path)
                .expect("photo");
            scan::inspect_file(&path).expect("photo")
        }

        fn delete(&self, photo: &Photo, now: i64) -> Item {
            delete(photo, &self.path(""), Kept::default(), now).expect("deleted")
        }

        fn items(&self, now: i64) -> Vec<Item> {
            list(&[self.path(DELETED_FOLDER)], now)
        }
    }

    #[test]
    fn deletion_refuses_a_replacement_with_the_same_size_and_time() {
        let library = Library::new();
        let photo = library.photo(1);
        let stamp = photo
            .path
            .metadata()
            .expect("metadata")
            .modified()
            .expect("time");
        std::fs::rename(&photo.path, library.path("original.png")).expect("rename");
        library.photo(1);
        std::fs::File::open(&photo.path)
            .expect("replacement")
            .set_modified(stamp)
            .expect("time");
        assert!(delete(&photo, &library.path(""), Kept::default(), NOW).is_err());
        assert!(photo.path.exists());
        assert!(library.items(NOW).is_empty());
    }

    #[test]
    fn recovering_never_replaces_a_photo() {
        let library = Library::new();
        let old = library.delete(&library.photo(10), NOW);
        let bytes = std::fs::read(&old.photo.path).expect("deleted photo");
        let newer = library.photo(20).path;
        let kept = std::fs::read(&newer).expect("newer photo");

        let recovered = recover(&old.place).expect("recovered");
        assert_eq!(recovered.path, library.path("Trip/beach (1).png"));
        assert_eq!(std::fs::read(recovered.path).expect("recovered"), bytes);
        assert_eq!(std::fs::read(newer).expect("newer photo"), kept);
        assert!(library.items(NOW).is_empty());
    }

    #[test]
    fn a_photo_survives_an_interrupted_move() {
        let library = Library::new();
        let photo = library.photo(10);
        let item = library.delete(&photo, NOW);
        // The record was written, but the photo had not moved yet.
        std::fs::rename(&item.photo.path, &photo.path).expect("before the move");
        assert!(library.items(NOW).is_empty());
        assert!(photo.path.exists() && !item.place.exists());

        // The photo has moved, but its record is damaged.
        let photo = scan::inspect_file(&photo.path).expect("refreshed original");
        let item = library.delete(&photo, NOW);
        std::fs::write(item.place.join(RECORD), "{").expect("damage");
        assert_eq!(library.items(NOW + 400 * DAY)[0].days_left, None);
        assert_eq!(remove_for_good(&item.place), Err(Refusal::Unreadable));
        assert!(recover(&item.place).expect("recovered").path.exists());
    }

    #[test]
    fn one_wrong_clock_removes_nothing() {
        let library = Library::new();
        let item = library.delete(&library.photo(10), NOW);
        assert_eq!(library.items(NOW + 3 * DAY)[0].days_left, Some(27));
        // A clock far ahead, right again, and one that was never set.
        for clock in [NOW + 9000 * DAY, NOW + 4 * DAY, 0] {
            assert_eq!(library.items(clock).len(), 1);
        }
        let end = NOW + DAYS * DAY;
        assert_eq!(library.items(end)[0].days_left, Some(0));
        assert_eq!(library.items(end + DAY - 1).len(), 1);
        assert!(library.items(end + DAY).is_empty());
        assert!(!item.place.exists());
    }
}
