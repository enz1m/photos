//! Recently Deleted: deleting photos, recovering them and removing them for good.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use enzui_iced_core::list_selection::{ClickModifiers, SelectionOrder};
use enzui_iced_core::localization::text;
use enzui_iced_core::localized;
use enzui_iced_widgets::toast::ToastTone;
use enzui_iced_widgets::toast_host::ToastSpec;
use iced::Task;
use photos_library::catalog::{Photo, PhotoId};

use super::{Destination, Dialog, Message, Photos};
use crate::services::deleted::{self, Item, Kept, Recovered, Refusal};

#[derive(Debug, Clone)]
pub(crate) enum Event {
    /// Deletes the viewed or the selected photos.
    Delete,
    Deleted(Arc<Done<(PhotoId, Item)>>, Vec<String>),
    Clicked(PhotoId, ClickModifiers),
    Recover,
    Recovered(Arc<Done<(PathBuf, Recovered)>>),
    /// Asks before removing the selected photos for good.
    AskRemove,
    AskRemoveAll,
    Remove(Vec<PathBuf>),
    Removed(Arc<Done<PathBuf>>),
}

/// What a file job achieved, and why the rest was refused.
#[derive(Debug)]
pub(crate) struct Done<T> {
    items: Vec<T>,
    refused: Option<Refusal>,
}

impl<T> Default for Done<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            refused: None,
        }
    }
}

impl<T> Done<T> {
    fn add(&mut self, result: Result<T, Refusal>) {
        match result {
            Ok(item) => self.items.push(item),
            Err(refusal) => {
                tracing::warn!(?refusal, "photo not moved");
                self.refused.get_or_insert(refusal);
            }
        }
    }
}

#[derive(Debug)]
pub(crate) enum ToastAction {
    RestoreFolder(super::folders::RemovedFolder),
    RecoverPhotos(Vec<PathBuf>),
    ShowDeleted,
}

/// Deleted photos stay apart from the library, so nothing else can list, find or upload them.
#[derive(Debug, Default)]
pub(crate) struct Trash {
    pub items: Vec<Item>,
    pub visible: Vec<usize>,
    order: Vec<PhotoId>,
    /// The library folders that can be changed.
    pub writable: Vec<PathBuf>,
    pub busy: bool,
}

impl SelectionOrder<PhotoId> for Trash {
    fn order(&self) -> &[PhotoId] {
        &self.order
    }

    fn index_of(&self, id: &PhotoId) -> Option<usize> {
        self.order.iter().position(|other| other == id)
    }
}

impl Trash {
    pub fn project(&mut self, query: &str) {
        self.visible = (0..self.items.len())
            .filter(|&index| {
                query.is_empty() || self.items[index].photo.name.to_lowercase().contains(query)
            })
            .collect();
        self.order = self
            .visible
            .iter()
            .map(|&index| self.items[index].photo.id.clone())
            .collect();
    }

    /// The library folder that keeps this photo once it is deleted. The outermost one still
    /// belongs to the library after a folder inside it is removed.
    fn root(&self, photo: &Path) -> Option<&Path> {
        self.writable
            .iter()
            .map(PathBuf::as_path)
            .filter(|root| photo.starts_with(root))
            .min_by_key(|root| root.components().count())
    }
}

impl Photos {
    pub(crate) fn shows_deleted(&self) -> bool {
        self.destination == Destination::Deleted
    }

    fn photos_to_delete(&self) -> Vec<PhotoId> {
        match &self.viewer {
            _ if self.cloud.open || self.cloud.playback_service => Vec::new(),
            Some(viewer) if viewer.editing || viewer.video_editor.is_some() => Vec::new(),
            Some(viewer) => vec![viewer.id.clone()],
            None => self.selection.selected_in_order(self.library.order()),
        }
    }

    fn library_photo(&self, id: &PhotoId) -> Option<&Photo> {
        self.library.photos.get(*self.library.index.by_id.get(id)?)
    }

    pub(crate) fn can_delete(&self) -> bool {
        !self.trash.busy
            && self.photos_to_delete().iter().any(|id| {
                self.library_photo(id)
                    .is_some_and(|photo| self.trash.root(&photo.path).is_some())
            })
    }

    pub(crate) fn selected_deleted(&self) -> impl Iterator<Item = &Item> {
        self.trash
            .visible
            .iter()
            .map(|&index| &self.trash.items[index])
            .filter(|item| self.selection.contains(&item.photo.id))
    }

    pub(super) fn trash_event(&mut self, event: Event) -> Task<Message> {
        match event {
            Event::Delete if self.shows_deleted() => self.trash_event(Event::AskRemove),
            Event::Delete => self.delete_photos(),
            Event::Deleted(done, stays) => self.photos_deleted(&done, &stays),
            Event::Clicked(id, mut modifiers) => {
                modifiers.toggle |= !modifiers.range;
                self.selection.enter_selection_mode();
                self.selection.on_pointer_click(&self.trash, &id, modifiers);
                if self.selection.is_empty() {
                    self.selection.leave_selection_mode();
                }
                Task::none()
            }
            Event::Recover => {
                let places = self
                    .selected_deleted()
                    .map(|item| item.place.clone())
                    .collect();
                self.recover_photos(places)
            }
            Event::Recovered(done) => self.photos_recovered(&done),
            Event::AskRemove => {
                let places = removable(self.selected_deleted());
                self.ask_remove(places)
            }
            Event::AskRemoveAll => {
                let places = removable(self.trash.items.iter());
                self.ask_remove(places)
            }
            Event::Remove(places) => {
                let dismiss = self.dismiss_dialog();
                let work = self.trash_job(
                    move || {
                        let mut done = Done::default();
                        for place in places {
                            done.add(deleted::remove_for_good(&place).map(|()| place));
                        }
                        done
                    },
                    |done| Event::Removed(Arc::new(done)),
                );
                Task::batch([dismiss, work])
            }
            Event::Removed(done) => {
                self.trash_done(&done.items);
                let count = done.items.len();
                if count > 0 {
                    self.notice(
                        localized!("photos-deleted-for-good", "count" => count),
                        false,
                    );
                }
                self.refused(done.refused.as_ref(), false);
                Task::batch([self.after_trash(), self.schedule_thumbnails()])
            }
        }
    }

    fn ask_remove(&mut self, places: Vec<PathBuf>) -> Task<Message> {
        if places.is_empty() || self.trash.busy {
            return Task::none();
        }
        self.open_dialog(Dialog::DeleteForGood(places))
    }

    fn trash_job<T: Default + Send + 'static>(
        &mut self,
        job: impl FnOnce() -> T + Send + 'static,
        event: impl Fn(T) -> Event + Send + 'static,
    ) -> Task<Message> {
        self.trash.busy = true;
        let work = self.workers.submit(self.revision, move |_| job());
        Task::perform(work, move |settled| {
            Message::Trash(event(settled.into_result().unwrap_or_else(|error| {
                tracing::warn!(%error, "photo job failed");
                T::default()
            })))
        })
    }

    fn delete_photos(&mut self) -> Task<Message> {
        if self.trash.busy {
            return Task::none();
        }
        let ids = self.photos_to_delete();
        if ids.is_empty() {
            return Task::none();
        }
        let mut done = Done::<(PhotoId, Item)>::default();
        let mut photos = Vec::new();
        for id in ids {
            let Some(photo) = self.library_photo(&id) else {
                continue;
            };
            match self.trash.root(&photo.path) {
                Some(root) => {
                    photos.push((photo.clone(), root.to_owned(), Kept::of(&self.catalog, &id)))
                }
                None => done.add(Err(Refusal::ReadOnly)),
            }
        }
        let synced = self.sync_histories();
        self.trash_job(
            move || {
                let now = deleted::now();
                let synced: Vec<_> = synced
                    .into_iter()
                    .map(|(name, state)| (name, crate::services::remote::sync::synced(&state)))
                    .collect();
                let mut stays = BTreeSet::new();
                for (photo, root, kept) in photos {
                    let result = deleted::delete(&photo, &root, kept, now);
                    let full = matches!(result, Err(Refusal::Full));
                    if result.is_ok() {
                        stays.extend(
                            synced
                                .iter()
                                .filter(|(_, paths)| paths.contains(&photo.path))
                                .map(|(name, _)| name.clone()),
                        );
                    }
                    done.add(result.map(|item| (photo.id, item)));
                    if full {
                        break;
                    }
                }
                (done, stays.into_iter().collect())
            },
            |(done, stays)| Event::Deleted(Arc::new(done), stays),
        )
    }

    fn photos_deleted(&mut self, done: &Done<(PhotoId, Item)>, stays: &[String]) -> Task<Message> {
        let gone: BTreeSet<_> = done.items.iter().map(|(id, _)| id.clone()).collect();
        let next = self
            .viewer
            .as_ref()
            .filter(|viewer| gone.contains(&viewer.id))
            .map(|viewer| self.photo_after(&viewer.id));
        for id in &gone {
            Kept::forget(&mut self.catalog, id);
        }
        self.trash
            .items
            .splice(0..0, done.items.iter().rev().map(|(_, item)| item.clone()));
        self.drop_photos(&gone);
        self.selection.leave_selection_mode();
        self.refresh_projection();
        let count = gone.len();
        if count > 0 {
            let mut message = localized!("photos-deleted", "count" => count);
            for name in stays {
                message.push_str(" · ");
                message.push_str(&localized!("photos-deleted-stays", "name" => name.as_str()));
            }
            self.toast_action = Some(ToastAction::RecoverPhotos(
                done.items
                    .iter()
                    .map(|(_, item)| item.place.clone())
                    .collect(),
            ));
            self.toasts.push(
                ToastSpec::new(message)
                    .tone(ToastTone::Success)
                    .action_label(text("photos-undo"))
                    .duration(Duration::from_secs(8))
                    .coalesce_key("photos-status"),
            );
        }
        self.refused(done.refused.as_ref(), count > 0);
        let viewer = match next {
            Some(Some(id)) => self.open_photo(id),
            Some(None) => self.update(Message::Back),
            None => Task::none(),
        };
        let save = if count > 0 {
            self.changed()
        } else {
            Task::none()
        };
        Task::batch([viewer, save, self.after_trash(), self.schedule_thumbnails()])
    }

    /// The photo to show once this one is gone: the next one, or the previous at the end.
    fn photo_after(&self, id: &PhotoId) -> Option<PhotoId> {
        let order = match self.folder_position() {
            Some((_, order)) => order,
            None => self.library.order(),
        };
        let position = order.iter().position(|other| other == id)?;
        order
            .get(position + 1)
            .or_else(|| order.get(position.checked_sub(1)?))
            .cloned()
    }

    fn drop_photos(&mut self, gone: &BTreeSet<PhotoId>) {
        if gone.is_empty() {
            return;
        }
        Arc::make_mut(&mut self.library.photos).retain(|photo| !gone.contains(&photo.id));
        self.library.index = super::state::PhotoIndex::build(&self.library.photos);
        self.library.imported_count = self
            .catalog
            .imported
            .iter()
            .filter(|id| self.library.index.by_id.contains_key(*id))
            .count();
        self.folder.forget(gone);
    }

    pub(super) fn recover_photos(&mut self, places: Vec<PathBuf>) -> Task<Message> {
        if places.is_empty() || self.trash.busy {
            return Task::none();
        }
        self.trash_job(
            move || {
                let mut done = Done::default();
                for place in places {
                    done.add(deleted::recover(&place).map(|recovered| (place, recovered)));
                }
                done
            },
            |done| Event::Recovered(Arc::new(done)),
        )
    }

    fn photos_recovered(&mut self, done: &Done<(PathBuf, Recovered)>) -> Task<Message> {
        let places: Vec<_> = done.items.iter().map(|(place, _)| place.clone()).collect();
        for (_, recovered) in &done.items {
            let id = PhotoId::for_path(&recovered.path);
            recovered.kept.clone().restore(&mut self.catalog, &id);
        }
        self.trash_done(&places);
        let count = places.len();
        if count > 0 {
            self.notice(localized!("photos-recovered", "count" => count), false);
        }
        self.refused(done.refused.as_ref(), false);
        let save = if count > 0 {
            Task::batch([self.changed(), self.scan()])
        } else {
            Task::none()
        };
        Task::batch([save, self.after_trash()])
    }

    fn trash_done(&mut self, places: &[PathBuf]) {
        let places: BTreeSet<_> = places.iter().collect();
        self.trash
            .items
            .retain(|item| !places.contains(&item.place));
        self.selection.leave_selection_mode();
        self.refresh_projection();
    }

    /// A scan that ran meanwhile may have seen the files where they were before.
    fn after_trash(&mut self) -> Task<Message> {
        self.trash.busy = false;
        let scan = if self.scanning {
            self.scan()
        } else {
            Task::none()
        };
        Task::batch([scan, self.continue_close()])
    }

    fn refused(&mut self, refusal: Option<&Refusal>, undoable: bool) {
        let Some(refusal) = refusal else {
            return;
        };
        // One toast at a time can carry an action, and Undo goes first.
        let show_deleted = *refusal == Refusal::Full
            && !undoable
            && !self.shows_deleted()
            && !removable(self.trash.items.iter()).is_empty();
        let mut toast = ToastSpec::new(text(match refusal {
            Refusal::ReadOnly => "photos-delete-read-only",
            Refusal::Full => "photos-delete-disk-full",
            _ => "photos-delete-failed",
        }))
        .tone(ToastTone::Error)
        .duration(Duration::from_secs(8))
        .coalesce_key(if undoable {
            "photos-refused"
        } else {
            "photos-status"
        });
        if show_deleted {
            self.toast_action = Some(ToastAction::ShowDeleted);
            toast = toast.action_label(text("photos-delete-older"));
        }
        self.toasts.push(toast);
    }

    pub(super) fn toast_action(&mut self) -> Task<Message> {
        match self.toast_action.take() {
            Some(ToastAction::RestoreFolder(folder)) => self.restore_folder(folder),
            Some(ToastAction::RecoverPhotos(places)) => self.recover_photos(places),
            Some(ToastAction::ShowDeleted) => self.update(Message::Navigate(Destination::Deleted)),
            None => Task::none(),
        }
    }
}

/// A photo without a readable record can only be recovered.
fn removable<'a>(items: impl Iterator<Item = &'a Item>) -> Vec<PathBuf> {
    items
        .filter(|item| item.days_left.is_some())
        .map(|item| item.place.clone())
        .collect()
}
