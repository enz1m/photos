use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use photos_library::catalog::{Catalog, PhotoId};

use crate::platform::{Persistence, Storage};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Migration {
    pub changed: bool,
    pub adopted: Option<PathBuf>,
}

/// Keeps persistent legacy folders in the catalog and copies readable transient media
/// before recording the new library root. Missing media can still reappear later.
pub(crate) fn migrate(
    catalog: &mut Catalog,
    current: &Path,
    storage: &Storage,
) -> Result<Migration> {
    if catalog.library_root.as_deref() == Some(current) {
        return Ok(Migration::default());
    }
    let previous = catalog
        .library_root
        .clone()
        .unwrap_or_else(|| storage.legacy_library());
    let mut migration = Migration {
        changed: true,
        ..Default::default()
    };
    if previous != current {
        if catalog.settings.import_destination.as_deref() == Some(previous.as_path()) {
            catalog.settings.import_destination = None;
        }
        if storage.persistence(&previous) == Persistence::SandboxOnly {
            if previous == storage.legacy_library() && previous.is_dir() {
                let recovered = recover_media(&previous, current, storage)
                    .context("cannot recover the previous Photos library")?;
                remap_ids(catalog, &recovered);
            }
            for rule in catalog.transfer_rules.values_mut() {
                if rule.plan.folder == previous {
                    current.clone_into(&mut rule.plan.folder);
                }
            }
        } else if fs::read_dir(&previous).is_ok_and(|mut entries| entries.next().is_some()) {
            let folder = fs::canonicalize(&previous).unwrap_or(previous);
            if !catalog.sources.contains(&folder) && folder != current {
                catalog.sources.push(folder.clone());
            }
            migration.adopted = Some(folder);
        }
    }
    catalog.library_root = Some(current.to_owned());
    Ok(migration)
}

fn recover_media(
    previous: &Path,
    current: &Path,
    storage: &Storage,
) -> Result<BTreeMap<PhotoId, PhotoId>> {
    let source = previous.canonicalize()?;
    let destination = current.join("Recovered Photos");
    fs::create_dir_all(&destination)?;
    let destination = destination.canonicalize()?;
    ensure!(
        storage.persistence(&destination) == Persistence::Writable
            && !destination.starts_with(&source),
        "recovery requires a persistent Pictures directory"
    );

    let mut identities = BTreeMap::new();
    let mut pending = vec![source.clone()];
    while let Some(folder) = pending.pop() {
        for child in fs::read_dir(folder)? {
            let child = child?;
            let kind = child.file_type()?;
            let path = child.path();
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() && photos_library::scan::is_supported_path(&path) {
                let parent = path.parent().context("legacy file has no parent")?;
                let target = destination.join(parent.strip_prefix(&source)?);
                fs::create_dir_all(&target)?;
                let target = target.canonicalize()?;
                ensure!(
                    target.starts_with(&destination),
                    "recovery folder link leaves Pictures"
                );
                let saved = recover_file(&path, &target)?;
                identities.insert(PhotoId::for_path(&path), PhotoId::for_path(&saved));
            }
        }
    }
    Ok(identities)
}

fn recover_file(source: &Path, directory: &Path) -> Result<PathBuf> {
    let name = source.file_name().context("legacy file has no name")?;
    let mut target = directory.join(name);
    for number in 1..=10_000 {
        match fs::symlink_metadata(&target) {
            Ok(meta) if meta.is_file() && equal_files(source, &target)? => return Ok(target),
            Ok(_) => {
                let mut alternative = std::ffi::OsString::from(format!("{number} - "));
                alternative.push(name);
                target = directory.join(alternative);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                super::video::copy_atomic(source, &target, &|| false)?;
                return Ok(target);
            }
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::bail!(
        "too many recovery filename collisions for {}",
        source.display()
    )
}

fn equal_files(first: &Path, second: &Path) -> Result<bool> {
    let mut first = BufReader::new(photos_library::raster::open_media(first)?);
    let mut second = BufReader::new(photos_library::raster::open_media(second)?);
    loop {
        let left = first.fill_buf()?;
        let right = second.fill_buf()?;
        let count = left.len().min(right.len());
        if count == 0 {
            return Ok(left.is_empty() && right.is_empty());
        }
        if left[..count] != right[..count] {
            return Ok(false);
        }
        first.consume(count);
        second.consume(count);
    }
}

fn remap_ids(catalog: &mut Catalog, recovered: &BTreeMap<PhotoId, PhotoId>) {
    fn remap(ids: &mut BTreeSet<PhotoId>, recovered: &BTreeMap<PhotoId, PhotoId>) {
        for (old, new) in recovered {
            if ids.remove(old) {
                ids.insert(new.clone());
            }
        }
    }
    remap(&mut catalog.imported, recovered);
    remap(&mut catalog.favorites, recovered);
    remap(&mut catalog.hidden, recovered);
    for album in &mut catalog.albums {
        remap(&mut album.photos, recovered);
    }
    for (old, new) in recovered {
        if let Some(recipe) = catalog.edits.remove(old) {
            catalog.edits.entry(new.clone()).or_insert(recipe);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLATPAK_INFO: &str = "[Application]\nname=org.enzimos.Photos\n[Context]\nfilesystems=xdg-pictures;xdg-videos:ro;\n";

    fn legacy_catalog(home: &Path) -> Catalog {
        let mut catalog = Catalog::default();
        let old = home.join("Photos/a.jpg");
        catalog.imported.insert(PhotoId::for_path(&old));
        catalog.favorites.insert(PhotoId::for_path(&old));
        catalog.settings.import_destination = Some(home.join("Photos"));
        catalog
    }

    #[test]
    fn library_root_native_legacy_folder_with_media_is_adopted_in_place_once() {
        let sandbox = tempfile::tempdir().expect("sandbox");
        let home = sandbox.path().to_owned();
        std::fs::create_dir_all(home.join("Photos")).expect("legacy");
        std::fs::write(home.join("Photos/a.jpg"), b"original").expect("media");
        std::fs::create_dir_all(home.join("Pictures/Photos")).expect("new");
        std::fs::write(home.join("Pictures/Photos/a.jpg"), b"same name").expect("collision");
        let storage = Storage::new(home.clone(), "", None);
        let current = storage.library();
        let mut catalog = legacy_catalog(&home);
        let ids = catalog.imported.clone();

        let first = migrate(&mut catalog, &current, &storage).expect("migration");
        let canonical = std::fs::canonicalize(home.join("Photos")).expect("canonical");
        assert_eq!(first.adopted.as_ref(), Some(&canonical));
        assert!(first.changed);
        assert_eq!(catalog.sources, vec![canonical]);
        assert_eq!(catalog.settings.import_destination, None);
        assert_eq!(catalog.library_root.as_ref(), Some(&current));
        assert_eq!(catalog.imported, ids);
        assert_eq!(
            std::fs::read(home.join("Photos/a.jpg")).expect("kept"),
            b"original"
        );
        assert_eq!(
            std::fs::read(home.join("Pictures/Photos/a.jpg")).expect("kept"),
            b"same name"
        );

        let snapshot = catalog.clone();
        assert_eq!(
            migrate(&mut catalog, &current, &storage).expect("migration"),
            Migration::default()
        );
        assert_eq!(catalog, snapshot);
    }

    #[test]
    fn library_root_flatpak_recovers_readable_media_and_preserves_catalog_ids() {
        let sandbox = tempfile::tempdir().expect("sandbox");
        let home = sandbox.path().to_owned();
        std::fs::create_dir_all(home.join("Photos")).expect("sandbox-only copy");
        std::fs::write(home.join("Photos/a.jpg"), b"legacy media").expect("media");
        let storage = Storage::new(
            home.clone(),
            crate::platform::DEFAULT_USER_DIRS,
            Some(FLATPAK_INFO),
        );
        let current = storage.library();
        let mut catalog = legacy_catalog(&home);
        catalog.transfer_rules.insert(
            1,
            photos_library::catalog::TransferRule {
                account: 1,
                enabled: true,
                source: photos_library::catalog::TransferSource::Folder,
                remote_label: "Server".into(),
                plan: photos_library::catalog::ServiceSync {
                    folder: home.join("Photos"),
                    direction: photos_library::catalog::SyncDirection::Download,
                    album: None,
                },
                legacy_receipts: false,
            },
        );

        let unrelated = PhotoId::for_path(&home.join("Offline/b.jpg"));
        catalog.favorites.insert(unrelated.clone());
        let migration = migrate(&mut catalog, &current, &storage).expect("migration");
        assert!(migration.changed);
        assert_eq!(migration.adopted, None);
        assert!(catalog.sources.is_empty());
        assert_eq!(catalog.settings.import_destination, None);
        assert_eq!(catalog.transfer_rules[&1].plan.folder, current);

        let recovered = current.join("Recovered Photos/a.jpg");
        let kept = PhotoId::for_path(&recovered);
        assert_eq!(
            std::fs::read(&recovered).expect("read recovered file"),
            b"legacy media"
        );
        assert_eq!(catalog.imported, BTreeSet::from([kept.clone()]));
        assert_eq!(catalog.favorites, BTreeSet::from([kept, unrelated]));
        assert_eq!(
            std::fs::read(home.join("Photos/a.jpg")).expect("read original file"),
            b"legacy media"
        );
        assert_eq!(
            migrate(&mut catalog, &current, &storage).expect("migration"),
            Migration::default()
        );
    }

    #[test]
    fn library_root_new_or_empty_catalogs_only_record_the_folder() {
        let sandbox = tempfile::tempdir().expect("sandbox");
        let home = sandbox.path().to_owned();
        let storage = Storage::new(home.clone(), "", None);
        let current = storage.library();
        let mut fresh = Catalog::default();
        let migration = migrate(&mut fresh, &current, &storage).expect("migration");
        assert!(migration.changed);
        assert_eq!(fresh.library_root.as_ref(), Some(&current));

        std::fs::create_dir_all(home.join("Photos")).expect("empty legacy folder");
        let mut used = legacy_catalog(&home);
        let migration = migrate(&mut used, &current, &storage).expect("migration");
        assert!(migration.changed);
        assert!(used.sources.is_empty());

        let mut same = Catalog::default();
        let migration = migrate(&mut same, &home.join("Photos"), &storage).expect("migration");
        assert!(migration.changed);
        assert_eq!(migration.adopted, None);
    }
}
