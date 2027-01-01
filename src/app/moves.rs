use photos_library::catalog::{Catalog, Photo, PhotoId};
use std::collections::{BTreeMap, BTreeSet};

fn associated(catalog: &Catalog) -> BTreeSet<PhotoId> {
    catalog
        .favorites
        .iter()
        .chain(&catalog.hidden)
        .chain(&catalog.imported)
        .chain(catalog.edits.keys())
        .chain(catalog.object_labels.keys())
        .chain(catalog.albums.iter().flat_map(|a| &a.photos))
        .cloned()
        .collect()
}

impl super::Photos {
    pub(super) fn hidden_keys(&self) -> BTreeSet<String> {
        self.catalog
            .hidden
            .iter()
            .filter_map(|id| self.catalog.originals.get(id).cloned())
            .collect()
    }

    pub(super) fn hidden_photo(&self, photo: &Photo) -> bool {
        self.catalog.hidden.contains(&photo.id)
            || (!self.library.hidden_keys.is_empty()
                && photo
                    .file_key()
                    .is_some_and(|key| self.library.hidden_keys.contains(&key)))
    }

    pub(super) fn remember_originals(&mut self) -> bool {
        let mut ids = associated(&self.catalog);
        if let Some(viewer) = &self.viewer
            && viewer.editing
        {
            ids.insert(viewer.id.clone());
        }
        let before = self.catalog.originals.len();
        self.catalog.originals.retain(|id, _| ids.contains(id));
        let mut changed = self.catalog.originals.len() != before;
        for id in ids {
            if !self.catalog.originals.contains_key(&id)
                && let Some(index) = self.library.index.by_id.get(&id)
                && let Some(key) = self.library.photos[*index].file_key()
            {
                self.catalog.originals.insert(id, key);
                changed = true;
            }
        }
        changed
    }
}

pub(super) fn reconcile(catalog: &mut Catalog, photos: &[Photo]) -> BTreeMap<PhotoId, PhotoId> {
    if catalog.originals.is_empty() {
        return BTreeMap::new();
    }
    use std::os::unix::fs::MetadataExt;
    let mut at = BTreeMap::new();
    let mut unique = BTreeMap::new();
    for photo in photos {
        let key = photo.file_key();
        if let Some(key) = &key {
            unique
                .entry(key.clone())
                .and_modify(|candidate| *candidate = None)
                .or_insert(Some(photo));
        }
        at.insert(&photo.id, key);
    }
    let mut owners = BTreeSet::new();
    let mut multiple = BTreeSet::new();
    for key in catalog.originals.values() {
        if !owners.insert(key) {
            multiple.insert(key);
        }
    }
    let associated = associated(catalog);
    let mut moves = BTreeMap::new();
    for (old, key) in &catalog.originals {
        if at.get(old).and_then(Option::as_ref) == Some(key) {
            continue;
        }
        if !multiple.contains(key)
            && let Some(Some(new)) = unique.get(key)
            && !associated.contains(&new.id)
            && new.revision.is_some_and(|r| r.birth.is_some())
            && new.path.symlink_metadata().is_ok_and(|meta| {
                meta.is_file()
                    && meta.nlink() == 1
                    && new.revision.is_some_and(|r| r.matches_current(&meta))
            })
        {
            moves.insert(old.clone(), new.id.clone());
        }
    }
    catalog
        .originals
        .retain(|id, key| unique.contains_key(key) || !matches!(at.get(id), Some(Some(_))));
    if moves.is_empty() {
        return BTreeMap::new();
    }
    let remap = |id: PhotoId| moves.get(&id).cloned().unwrap_or(id);
    for set in [
        &mut catalog.favorites,
        &mut catalog.hidden,
        &mut catalog.imported,
    ]
    .into_iter()
    .chain(catalog.albums.iter_mut().map(|album| &mut album.photos))
    {
        *set = std::mem::take(set).into_iter().map(&remap).collect();
    }
    catalog.edits = std::mem::take(&mut catalog.edits)
        .into_iter()
        .map(|(id, value)| (remap(id), value))
        .collect();
    catalog.object_labels = std::mem::take(&mut catalog.object_labels)
        .into_iter()
        .map(|(id, value)| (remap(id), value))
        .collect();
    catalog.originals = std::mem::take(&mut catalog.originals)
        .into_iter()
        .map(|(id, value)| (remap(id), value))
        .collect();
    moves
}
