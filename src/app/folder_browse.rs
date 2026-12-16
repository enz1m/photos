use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use enzui_iced_core::blocking_task::BlockingTaskCancellation;
use enzui_iced_core::localization::text;
use iced::Task;
use photos_library::catalog::{Photo, PhotoId};

use super::{Message, Photos};
use crate::platform::Storage;

const FOLDER_LIMIT: usize = 2_000;
type FolderListing = Result<Vec<Photo>, String>;

/// Next and previous for a file opened from outside the library step through its folder.
#[derive(Default)]
pub(crate) struct FolderBrowse {
    pub generation: u64,
    pub opened: Option<PhotoId>,
    pub state: BrowseState,
    listing: Option<BlockingTaskCancellation<FolderListing>>,
    /// Folder siblings that are not part of the library and stay out of the gallery.
    pub transient: BTreeSet<PhotoId>,
}

impl FolderBrowse {
    fn awaiting_host(&self, generation: u64) -> bool {
        generation == self.generation
            && self.state == BrowseState::Loading
            && self.listing.is_none()
    }

    fn finish_listing(&mut self, generation: u64) -> bool {
        generation == self.generation && self.listing.take().is_some()
    }

    pub(super) fn retire_listing(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if let Some(listing) = self.listing.take() {
            listing.cancel();
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum BrowseState {
    #[default]
    Idle,
    Loading,
    Ready(Vec<PhotoId>),
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BrowsePlan {
    List(PathBuf),
    ResolveHost,
    Unavailable,
}

/// Chooses how to find the siblings of an opened file, given where it lives.
pub(crate) fn plan(path: &Path, storage: &Storage) -> BrowsePlan {
    if crate::platform::document_id(path).is_some() {
        return BrowsePlan::ResolveHost;
    }
    match path.parent() {
        Some(folder) if storage.can_browse(folder) => BrowsePlan::List(folder.to_owned()),
        _ => BrowsePlan::Unavailable,
    }
}

/// Supported media directly inside `folder`, ordered by file name.
pub(crate) fn list(folder: &Path, cancelled: impl Fn() -> bool) -> anyhow::Result<Vec<Photo>> {
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        anyhow::ensure!(!cancelled(), "folder listing cancelled");
        let path = entry?.path();
        if photos_library::scan::is_supported_path(&path)
            && !path
                .file_name()
                .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."))
        {
            paths.push(path);
        }
        if paths.len() >= FOLDER_LIMIT {
            break;
        }
    }
    paths.sort_by(|a, b| natural_order(a, b));
    Ok(paths
        .iter()
        .take_while(|_| !cancelled())
        .filter_map(|path| photos_library::scan::inspect_file(path).ok())
        .collect())
}

fn natural_order(a: &Path, b: &Path) -> std::cmp::Ordering {
    let key = |path: &Path| {
        path.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase()
    };
    let (a, b) = (key(a), key(b));
    let mut left = a.chars().peekable();
    let mut right = b.chars().peekable();
    loop {
        match (left.peek().copied(), right.peek().copied()) {
            (None, None) => return a.cmp(&b),
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let number = |chars: &mut std::iter::Peekable<std::str::Chars<'_>>| {
                    let mut digits = String::new();
                    while let Some(c) = chars.peek().copied().filter(char::is_ascii_digit) {
                        digits.push(c);
                        chars.next();
                    }
                    let trimmed = digits.trim_start_matches('0').to_owned();
                    (trimmed.len(), trimmed)
                };
                let order = number(&mut left).cmp(&number(&mut right));
                if order.is_ne() {
                    return order;
                }
            }
            (Some(x), Some(y)) => {
                if x != y {
                    return x.cmp(&y);
                }
                left.next();
                right.next();
            }
        }
    }
}

impl Photos {
    pub(crate) fn display_path<'a>(&'a self, path: &'a Path) -> &'a Path {
        self.display_paths.get(path).map_or(path, PathBuf::as_path)
    }

    pub(crate) fn saved_location<'a>(&'a self, path: &'a Path) -> &'a Path {
        let display = self.display_path(path);
        if crate::platform::document_id(display).is_some()
            && let Some(name) = display.file_name()
        {
            return Path::new(name);
        }
        display
    }

    pub(crate) fn start_folder_browse(&mut self, opened: &Photo) -> Task<Message> {
        self.end_folder_browse();
        self.folder.generation = self.folder.generation.wrapping_add(1);
        self.folder.opened = Some(opened.id.clone());
        let generation = self.folder.generation;
        match plan(&opened.path, &self.paths.storage) {
            BrowsePlan::List(folder) => self.list_folder(generation, folder),
            BrowsePlan::ResolveHost => {
                self.folder.state = BrowseState::Loading;
                let path = opened.path.clone();
                Task::perform(crate::platform::host_path(path.clone()), move |host| {
                    Message::HostPathResolved(generation, path.clone(), host)
                })
            }
            BrowsePlan::Unavailable => {
                self.folder.state = BrowseState::Unavailable;
                Task::none()
            }
        }
    }

    fn list_folder(&mut self, generation: u64, folder: PathBuf) -> Task<Message> {
        self.folder.state = BrowseState::Loading;
        let work = self.workers.submit(generation, move |context| {
            list(&folder, || context.is_cancelled()).map_err(|error| error.to_string())
        });
        self.folder.listing = Some(work.cancellation());
        Task::perform(work, move |settled| {
            Message::FolderListed(
                generation,
                settled
                    .into_result()
                    .map_err(|error| error.to_string())
                    .and_then(|listed| listed),
            )
        })
    }

    pub(crate) fn host_path_resolved(
        &mut self,
        generation: u64,
        document: PathBuf,
        host: Option<PathBuf>,
    ) -> Task<Message> {
        if !self.folder.awaiting_host(generation) {
            return Task::none();
        }
        let Some(host) = host else {
            self.folder.state = BrowseState::Unavailable;
            return Task::none();
        };
        self.display_paths.insert(document, host.clone());
        match host.parent() {
            Some(folder) if self.paths.storage.can_browse(folder) => {
                self.list_folder(generation, folder.to_owned())
            }
            _ => {
                self.folder.state = BrowseState::Unavailable;
                Task::none()
            }
        }
    }

    pub(crate) fn folder_listed(&mut self, generation: u64, result: FolderListing) {
        if !self.folder.finish_listing(generation) {
            return;
        }
        let Ok(listed) = result else {
            self.folder.state = BrowseState::Unavailable;
            return;
        };
        let Some(opened) = self.folder.opened.clone() else {
            return;
        };
        let opened_path = self
            .library
            .photos
            .iter()
            .find(|photo| photo.id == opened)
            .map(|photo| self.display_path(&photo.path).to_owned());
        let mut order = Vec::with_capacity(listed.len());
        for photo in listed {
            if opened_path.as_ref() == Some(&photo.path) {
                order.push(opened.clone());
                continue;
            }
            if !self.library.index.by_id.contains_key(&photo.id) {
                self.folder.transient.insert(photo.id.clone());
                self.library.index.push(&photo);
                std::sync::Arc::make_mut(&mut self.library.photos).push(photo.clone());
            }
            order.push(photo.id);
        }
        if !order.contains(&opened) {
            order.insert(0, opened);
        }
        self.folder.state = BrowseState::Ready(order);
        self.refresh_projection();
    }

    /// Keeps listed siblings that a library scan did not find; returns them for reinsertion.
    pub(crate) fn folder_photos_missing_from(
        &mut self,
        index: &super::state::PhotoIndex,
    ) -> Vec<Photo> {
        let BrowseState::Ready(order) = &self.folder.state else {
            return Vec::new();
        };
        let order: BTreeSet<_> = order.iter().collect();
        let missing: Vec<Photo> = self
            .library
            .photos
            .iter()
            .filter(|photo| order.contains(&photo.id) && !index.by_id.contains_key(&photo.id))
            .cloned()
            .collect();
        self.folder
            .transient
            .retain(|id| missing.iter().any(|photo| &photo.id == id));
        missing
    }

    pub(crate) fn end_folder_browse(&mut self) {
        if self.folder.opened.is_none() && self.folder.transient.is_empty() {
            return;
        }
        self.folder.retire_listing();
        let transient = std::mem::take(&mut self.folder.transient);
        std::sync::Arc::make_mut(&mut self.library.photos)
            .retain(|photo| !transient.contains(&photo.id));
        self.folder.opened = None;
        self.folder.state = BrowseState::Idle;
        self.library.index = super::state::PhotoIndex::build(&self.library.photos);
        self.refresh_projection();
    }

    /// The folder order around the current viewer photo while browsing an opened file's folder.
    pub(crate) fn folder_position(&self) -> Option<(usize, &[PhotoId])> {
        let viewer = self.viewer.as_ref()?;
        let BrowseState::Ready(order) = &self.folder.state else {
            return None;
        };
        Some((order.iter().position(|id| id == &viewer.id)?, order))
    }

    pub(crate) fn folder_unavailable(&self) -> bool {
        self.folder.state == BrowseState::Unavailable
            && self.viewer.as_ref().map(|viewer| &viewer.id) == self.folder.opened.as_ref()
    }

    pub(crate) fn step_folder(&mut self, direction: i8) -> Option<Task<Message>> {
        if self.folder_unavailable() {
            self.notice(text("photos-folder-browse-unavailable"), false);
            return Some(Task::none());
        }
        let (position, order) = self.folder_position()?;
        let next = position
            .saturating_add_signed(isize::from(direction))
            .min(order.len().saturating_sub(1));
        if next == position {
            return Some(Task::none());
        }
        let id = order[next].clone();
        Some(self.open_photo(id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLATPAK_INFO: &str = "[Application]\nname=dev.enzim.Photos\n[Context]\nfilesystems=xdg-pictures;xdg-videos:ro;\n";

    #[test]
    fn folder_browse_plan_lists_readable_folders_and_resolves_portal_documents() {
        let home = PathBuf::from("/home/qa");
        let native = Storage::new(home.clone(), "", None);
        assert_eq!(
            plan(&home.join("qa/photo1.jpg"), &native),
            BrowsePlan::List(home.join("qa"))
        );
        let flatpak = Storage::new(
            home.clone(),
            crate::platform::DEFAULT_USER_DIRS,
            Some(FLATPAK_INFO),
        );
        assert_eq!(
            plan(&home.join("Pictures/Trip/a.jpg"), &flatpak),
            BrowsePlan::List(home.join("Pictures/Trip"))
        );
        assert_eq!(
            plan(&home.join("Videos/clip.mp4"), &flatpak),
            BrowsePlan::List(home.join("Videos"))
        );
        assert_eq!(
            plan(Path::new("/run/flatpak/doc/dQhiz/photo1.jpg"), &flatpak),
            BrowsePlan::ResolveHost
        );
        assert_eq!(
            plan(&home.join("qa/photo1.jpg"), &flatpak),
            BrowsePlan::Unavailable
        );
    }
    #[test]
    fn retiring_a_folder_listing_keeps_other_jobs_and_the_new_listing() {
        use enzui_iced_core::blocking_task::{BlockingTaskError, BlockingTaskOwner};
        use iced::futures::executor::block_on;
        use std::{num::NonZeroUsize, sync::mpsc::sync_channel, time::Duration};

        let workers = BlockingTaskOwner::new(
            "folder-test",
            NonZeroUsize::MIN,
            NonZeroUsize::new(4).expect("queue capacity"),
        )
        .expect("worker");
        let mut browse = FolderBrowse {
            generation: 1,
            state: BrowseState::Loading,
            ..Default::default()
        };
        let old_generation = browse.generation;
        let timeout = Duration::from_secs(2);
        let (started, entered) = sync_channel(1);
        let (release, resume) = sync_channel(1);
        let (cancel_seen, canceled) = sync_channel(1);
        let retired = workers.submit(old_generation, move |context| {
            started.send(()).expect("listing entered");
            resume.recv_timeout(timeout).expect("release");
            cancel_seen
                .send(context.is_cancelled())
                .expect("cancel state");
            Ok(Vec::new())
        });
        browse.listing = Some(retired.cancellation());
        entered.recv_timeout(timeout).expect("listing started");
        let unrelated = workers.submit(old_generation, |_| ());
        browse.retire_listing();

        let new_generation = browse.generation;
        let current = workers.submit(new_generation, |_| Ok(Vec::new()));
        browse.listing = Some(current.cancellation());
        assert!(!browse.finish_listing(old_generation));
        assert!(matches!(
            block_on(retired).into_result(),
            Err(BlockingTaskError::Cancelled)
        ));

        release.send(()).expect("release listing");
        assert!(canceled.recv_timeout(timeout).expect("worker saw cancel"));
        block_on(unrelated)
            .into_result()
            .expect("unrelated job runs");
        assert!(
            block_on(current)
                .into_result()
                .expect("current listing runs")
                .is_ok()
        );
        assert!(browse.finish_listing(new_generation));
        assert!(!browse.finish_listing(new_generation));
    }
}
