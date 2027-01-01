use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use iced::Task;
use photos_library::catalog::PhotoId;
use photos_library::edit::EditRecipe;

use super::{Destination, Message, Photos, Viewer};

// Reserve for encoded input and two full raster surfaces in case a
// thumbnail codec needs a fallback. Unknown and oversized jobs run alone.
const DECODE_BUDGET: u64 = 48 * 1024 * 1024;
fn decode_charge(photo: &photos_library::catalog::Photo) -> u64 {
    let area = u64::from(photo.width) * u64::from(photo.height);
    if area == 0 {
        return DECODE_BUDGET;
    }
    photo
        .bytes
        .saturating_add(area.saturating_mul(8))
        .clamp(1024 * 1024, DECODE_BUDGET)
}

// Allow two pixels per logical pixel, but keep the visible rows and
// overscan resident together even for square images at the smallest density.
pub(super) fn thumbnail_limit(density: u8, covers: bool, tiles: usize) -> u32 {
    let desired = if covers {
        crate::services::THUMBNAIL_LIMIT
    } else {
        [128, 176, 224, 288, 352, 448, 512, 512][usize::from(density.min(7))]
    };
    let fit = (super::state::THUMBNAIL_BYTES / 4 / tiles.max(1)).isqrt() as u32;
    super::state::THUMBNAIL_STEPS
        .into_iter()
        .rev()
        .find(|step| *step <= desired.min(fit))
        .unwrap_or(super::state::THUMBNAIL_STEPS[0])
}

impl Photos {
    pub(super) fn replace_scan(&mut self, snapshot: super::state::ScanSnapshot) -> Task<Message> {
        let retired = (
            std::mem::replace(&mut self.library.photos, snapshot.photos),
            std::mem::replace(&mut self.library.index, snapshot.index),
        );
        self.library.imported_count = self
            .catalog
            .imported
            .iter()
            .filter(|id| self.library.index.by_id.contains_key(*id))
            .count();
        if retired.0.len() > 1024 {
            // Dropping thousands of paths and ids can take a frame by itself.
            let task = self
                .scanner
                .submit(self.scan_generation, move |_| drop(retired));
            return Task::perform(task, |_| Message::Ignore);
        }
        Task::none()
    }

    pub(crate) fn folder_count(&self, path: &std::path::Path) -> usize {
        let path = if path == self.paths.photos {
            self.canonical_home.as_deref().unwrap_or(path)
        } else {
            path
        };
        self.library
            .index
            .folder_counts
            .get(path)
            .copied()
            .unwrap_or(0)
    }

    pub(super) fn photo_in_scope(&self, photo: &photos_library::catalog::Photo) -> bool {
        if self.hidden_photo(photo) || self.folder.transient.contains(&photo.id) {
            return false;
        }
        let destination_matches = match &self.destination {
            Destination::Library | Destination::Albums => true,
            Destination::Deleted => false,
            Destination::Favorites => self.catalog.favorites.contains(&photo.id),
            Destination::Imports => self.catalog.imported.contains(&photo.id),
            Destination::Album(id) => self
                .catalog
                .albums
                .iter()
                .find(|album| album.id == *id)
                .is_some_and(|album| album.photos.contains(&photo.id)),
            Destination::Source(path) => photo.path.starts_with(if path == &self.paths.photos {
                self.canonical_home.as_ref().unwrap_or(path)
            } else {
                path
            }),
        };
        destination_matches
            && self.period_filter.as_ref().is_none_or(|(start, end, _)| {
                photo.captured_at >= *start && photo.captured_at < *end
            })
    }

    pub(crate) fn refresh_projection(&mut self) {
        self.library.hidden_keys = self.hidden_keys();
        self.gallery_generation = self.gallery_generation.wrapping_add(1);
        self.context.close();
        *self.library.gallery_layout.get_mut() = None;
        self.library.recipes.clone_from(&self.catalog.edits);
        let query = self.query.trim().to_lowercase();
        let words = super::state::filename_words(&query);
        self.trash.project(&query);
        self.library.visible = self
            .library
            .photos
            .iter()
            .enumerate()
            .filter_map(|(index, photo)| {
                if !self.photo_in_scope(photo) {
                    return None;
                }
                let text_matches = if let Some(matches) = &self.ai.matches {
                    matches.contains_key(&photo.id) && self.catalog.labels_for(photo).is_some()
                } else {
                    query.is_empty()
                        || self.library.index.search[index].contains(&query)
                        || (!words.is_empty()
                            && words != query
                            && self.library.index.search[index].contains(&words))
                        || self.catalog.labels_for(photo).is_some_and(|labels| {
                            labels
                                .iter()
                                .any(|label| label.to_lowercase().contains(&query))
                        })
                };
                text_matches.then_some(index)
            })
            .collect();
        self.library.visible.sort_by(|a, b| {
            let a = &self.library.photos[*a];
            let b = &self.library.photos[*b];
            if let Some(matches) = &self.ai.matches {
                let score_order = matches[&b.id].total_cmp(&matches[&a.id]);
                if !score_order.is_eq() {
                    return score_order;
                }
            }
            let order = a.captured_at.cmp(&b.captured_at);
            if self.catalog.settings.oldest_first {
                order
            } else {
                order.reverse()
            }
        });
        self.library.groups =
            if self.grouping == super::Grouping::All || self.period_filter.is_some() {
                Vec::new()
            } else {
                photos_library::grouping::groups(
                    &self.library.photos,
                    &self.library.visible,
                    if self.grouping == super::Grouping::Years {
                        photos_library::grouping::Period::Year
                    } else {
                        photos_library::grouping::Period::Month
                    },
                )
            };
        self.library.selection_order.take();
        let by_id = &self.library.index.by_id;
        self.library.albums = self
            .catalog
            .albums
            .iter()
            .filter(|album| {
                self.destination != Destination::Albums
                    || query.is_empty()
                    || album.name.to_lowercase().contains(&query)
            })
            .map(|album| super::state::AlbumTile {
                id: album.id,
                name: album.name.clone(),
                count: album.photos.len(),
                cover: album
                    .photos
                    .iter()
                    .filter_map(|id| by_id.get(id).copied())
                    .filter(|index| !self.hidden_photo(&self.library.photos[*index]))
                    .min(),
            })
            .collect();
    }

    pub(crate) fn scan(&mut self) -> Task<Message> {
        if self.scanning {
            self.scan_requested = true;
            self.scan_cancel.store(true, Ordering::Relaxed);
            return Task::none();
        }
        self.scanning = true;
        self.scan_requested = false;
        self.scan_generation = self.scan_generation.saturating_add(1);
        let generation = self.scan_generation;
        let home = self.paths.photos.clone();
        let roots = crate::services::roots(&home, &self.catalog);
        let hidden: Vec<_> = self.catalog.hidden_folders.iter().cloned().collect();
        let previous = Arc::clone(&self.library.photos);
        let index = self
            .paths
            .thumbnail_cache()
            .with_file_name("library-index.json");
        let folders: Vec<_> = std::iter::once(home.clone())
            .chain(self.catalog.sources.iter().cloned())
            .collect();
        let changes = self.catalog_authority.is_some();
        let allow_sample = self.catalog.originals.is_empty();
        self.library.scan_count = 0;
        let (mut sender, progress) = iced::futures::channel::mpsc::channel(1);
        self.scan_cancel = Arc::default();
        let cancelled = Arc::clone(&self.scan_cancel);
        let task = self.scanner.submit(generation, move |context| {
            let mut last = std::time::Instant::now();
            let previous = if previous.is_empty() {
                Arc::new(crate::services::read_index(&index))
            } else {
                previous
            };
            let mut report = crate::services::discovery(
                &home,
                &roots,
                &hidden,
                &previous,
                || cancelled.load(Ordering::Relaxed) || context.is_cancelled(),
                |photos| {
                    let count = photos.len();
                    // Publish a small, usable grid once. Re-sorting under the
                    // pointer on every progress tick would move the user's target.
                    let first = allow_sample && previous.is_empty() && count == 128;
                    if first || (count.is_multiple_of(64) && last.elapsed().as_millis() >= 400) {
                        let sample = first.then(|| {
                            let mut sample = photos.to_vec();
                            sample.sort_by_key(|p| std::cmp::Reverse(p.captured_at));
                            Arc::new(super::state::ScanSnapshot::from(
                                photos_library::scan::ScanReport {
                                    photos: sample,
                                    ..Default::default()
                                },
                            ))
                        });
                        let _ = sender.try_send((count, sample));
                        last = std::time::Instant::now();
                    }
                },
            );
            if report.cancelled {
                return (super::state::ScanSnapshot::default(), None);
            }
            if changes
                && !report.truncated
                && crate::services::index_changed(&previous, &report.photos)
            {
                let _ = crate::services::save_index(&index, &report.photos);
            }
            let mut deleted = std::mem::take(&mut report.deleted);
            let mut snapshot = super::state::ScanSnapshot::from(report);
            if changes {
                snapshot.writable = crate::services::deleted::writable(&folders, &mut deleted);
                snapshot.deleted =
                    crate::services::deleted::list(&deleted, crate::services::deleted::now());
            }
            (snapshot, std::fs::canonicalize(&home).ok())
        });
        Task::batch([
            Task::run(progress, move |(count, sample)| {
                Message::ScanProgress(generation, count, sample)
            }),
            Task::perform(task, move |settled| {
                let (report, canonical_home) = settled.into_result().unwrap_or_else(|error| {
                    (
                        super::state::ScanSnapshot {
                            warnings: vec![error.to_string()],
                            ..Default::default()
                        },
                        None,
                    )
                });
                Message::Scanned(generation, Arc::new(report), canonical_home)
            }),
        ])
    }

    pub(crate) fn refresh_thumbnail_cache(&self) -> Task<Message> {
        let store = self.thumbnail_store.clone();
        let generation = store.generation();
        let task = self.thumbnails.submit(generation, move |_| {
            store.maintain().map_err(|e| e.to_string())
        });
        Task::perform(task, move |settled| {
            Message::ThumbnailCacheUpdated(
                generation,
                settled
                    .into_result()
                    .map_err(|e| e.to_string())
                    .and_then(|r| r),
            )
        })
    }

    /// The photo and edits behind an entry of the grid that is shown.
    pub(crate) fn tile_photo(
        &self,
        index: usize,
    ) -> (&photos_library::catalog::Photo, Option<&EditRecipe>) {
        if self.shows_deleted() {
            let item = &self.trash.items[index];
            (&item.photo, item.edit.as_ref())
        } else {
            let photo = &self.library.photos[index];
            (photo, self.catalog.edits.get(&photo.id))
        }
    }

    pub(crate) fn schedule_thumbnails(&mut self) -> Task<Message> {
        if self.viewer.is_some() {
            return Task::none();
        }
        let geometry = self.library.geometry.get();
        let columns = if geometry.columns == 0 {
            4
        } else {
            geometry.columns
        };
        let row_height = if geometry.is_resolved() {
            (geometry.tile_height + geometry.gap_y).max(1.0)
        } else {
            224.0
        };
        let first_row = ((self.library.scroll_top - crate::view::gallery_scroll::top_inset())
            .max(0.0)
            / row_height)
            .floor()
            .max(0.0) as usize;
        let first = first_row.saturating_sub(1).saturating_mul(columns);
        let count = ((self.library.viewport_height / row_height).ceil() as usize + 4)
            .saturating_mul(columns);
        let limit = thumbnail_limit(
            self.density,
            self.destination == Destination::Albums
                || (self.grouping != super::Grouping::All
                    && self.period_filter.is_none()
                    && !self.shows_deleted()),
            count,
        );
        // Also load the photos below, visible ones first, so a window that
        // grows has them ready.
        let ahead = (super::state::THUMBNAIL_BYTES / 8 / (limit * limit) as usize).max(count);
        let mut tasks = Vec::new();
        let requested: Vec<usize> = if self.destination == Destination::Albums {
            self.library
                .albums
                .iter()
                .skip(first)
                .take(ahead)
                .filter_map(|album| album.cover)
                .collect()
        } else if self.shows_deleted()
            || self.grouping == super::Grouping::All
            || self.period_filter.is_some()
        {
            let visible = if self.shows_deleted() {
                &self.trash.visible
            } else {
                &self.library.visible
            };
            let layout = self.library.gallery_layout.borrow();
            let rows = layout
                .as_ref()
                .map_or(&[][..], |layout| layout.tile_rows.as_slice());
            if rows.is_empty() {
                visible.iter().skip(first).take(ahead).copied().collect()
            } else {
                let top = (self.library.scroll_top - row_height).max(0.0);
                rows[rows.partition_point(|(y, _, _)| *y + row_height < top)..]
                    .iter()
                    .flat_map(|(_, start, count)| visible[*start..*start + *count].iter().copied())
                    .take(ahead)
                    .collect()
            }
        } else {
            self.library
                .groups
                .iter()
                .skip(first)
                .take(ahead)
                .filter_map(|group| group.indices.first().copied())
                .collect()
        };
        self.library.thumbnail_limit = limit;
        let requests: Vec<_> = requested
            .into_iter()
            .map(|index| {
                let (photo, recipe) = self.tile_photo(index);
                (index, crate::services::thumbnail_key(photo, recipe, limit))
            })
            .collect();
        for (key, (cancelled, _)) in &self.library.inflight {
            if !requests.iter().any(|(_, k)| k == key) {
                cancelled.store(true, Ordering::Relaxed);
            }
        }
        let changed = self
            .thumbnail_store
            .protect(requests.iter().map(|(_, key)| key.clone()));
        let mut reserved: u64 = self.library.inflight.values().map(|(_, size)| size).sum();
        for (index, key) in requests {
            if self.library.inflight.len() >= 8 {
                break;
            }
            if self.library.cache.borrow().contains(&key)
                || self.library.inflight.contains_key(&key)
                || self.library.failed.contains(&key)
            {
                continue;
            }
            let (photo, recipe) = self.tile_photo(index);
            let (photo, recipe) = (photo.clone(), recipe.cloned());
            let charge = decode_charge(&photo);
            if reserved + charge > DECODE_BUDGET {
                break;
            }
            reserved += charge;
            let cancelled = Arc::new(AtomicBool::new(false));
            self.library
                .inflight
                .insert(key.clone(), (Arc::clone(&cancelled), charge));
            let store = self.thumbnail_store.clone();
            let generation = store.generation();
            let work = self.thumbnails.submit(generation, move |context| {
                store
                    .thumbnail(&photo, recipe.as_ref(), limit, generation, || {
                        cancelled.load(Ordering::Relaxed) || context.is_cancelled()
                    })
                    .map_err(|error| error.to_string())
            });
            tasks.push(Task::perform(work, move |settled| {
                Message::Thumbnail(
                    generation,
                    key.clone(),
                    settled
                        .into_result()
                        .map_err(|e| e.to_string())
                        .and_then(|r| r),
                )
            }));
        }
        if changed && self.library.inflight.is_empty() {
            tasks.push(self.refresh_thumbnail_cache());
        }
        Task::batch(tasks)
    }

    pub(crate) fn open_external(&mut self, path: std::path::PathBuf) -> Task<Message> {
        if self.busy || self.dialog.is_some() || self.opening_file {
            self.notice(
                "Finish the current operation before opening another file.",
                true,
            );
            return Task::none();
        }
        self.nav.preference = enzui_iced_widgets::nav_split::SidebarPreference::Hidden;
        self.retire_viewer();
        self.load_generation = self.load_generation.saturating_add(1);
        let generation = self.load_generation;
        self.opening_file = true;
        let work = self.interactive.submit(generation, move |context| {
            (|| -> anyhow::Result<_> {
                anyhow::ensure!(!context.is_cancelled(), "opening cancelled");
                let photo = photos_library::scan::inspect_file(&path)
                    .map_err(|error| anyhow::anyhow!(error.to_string()))?;
                let loaded = crate::services::load_photo(&photo.path, || context.is_cancelled())?;
                Ok((photo, std::sync::Arc::new(loaded)))
            })()
            .map_err(|error| error.to_string())
        });
        Task::perform(work, move |settled| {
            Message::FileOpened(
                generation,
                settled
                    .into_result()
                    .map_err(|error| error.to_string())
                    .and_then(|result| result),
            )
        })
    }

    pub(crate) fn open_photo(&mut self, id: PhotoId) -> Task<Message> {
        let Some((path, generation, opening)) = self.prepare_photo(id) else {
            return Task::none();
        };
        let work = self.interactive.submit(generation, move |context| {
            crate::services::load_photo(&path, || context.is_cancelled())
                .map(Arc::new)
                .map_err(|e| e.to_string())
        });
        if let Some(viewer) = self.viewer.as_mut() {
            viewer.load_cancel = Some(work.cancellation());
        }
        let loading = Task::perform(work, move |settled| {
            Message::Loaded(
                generation,
                settled
                    .into_result()
                    .map_err(|e| e.to_string())
                    .and_then(|r| r),
            )
        });
        Task::batch([loading, opening])
    }

    pub(crate) fn prepare_photo(
        &mut self,
        id: PhotoId,
    ) -> Option<(std::path::PathBuf, u64, Task<Message>)> {
        let photo = self
            .library
            .photos
            .get(*self.library.index.by_id.get(&id)?)?;
        self.library.cancel_thumbnails();
        let opened = photo.clone();
        let path = photo.path.clone();
        let recipe = self.catalog.edits.get(&id).cloned().unwrap_or_default();
        let cached = self.library.thumbnail(photo, self.catalog.edits.get(&id));
        let opening = cached.map(iced::widget::image::allocate);
        let transition_preview = self
            .viewer
            .as_ref()
            .and_then(|viewer| viewer.preview.clone());
        let transition_allocation = self
            .viewer
            .as_ref()
            .and_then(|viewer| viewer.preview_allocation.clone());
        self.retire_viewer();
        self.load_generation = self.load_generation.saturating_add(1);
        let generation = self.load_generation;
        self.video_edit = Default::default();
        self.viewer = Some(Viewer {
            opened,
            video_editor: None,
            video_revision: 0,
            stream: None,
            animation: None,
            animation_cancel: None,
            motion_position: 0,
            motion_playing: false,
            motion_request: 0,
            motion_busy: false,
            motion_preview: None,
            motion_allocation: None,
            id,
            loaded: None,
            load_cancel: None,
            preview_cancel: None,
            preview: transition_preview,
            preview_allocation: transition_allocation,
            original_allocation: None,
            before_edit_allocation: None,
            original_preview: None,
            recipe: recipe.clone(),
            before_edit: recipe,
            before_edit_preview: None,
            preview_inflight: None,
            preview_recipe: None,
            preview_inflight_recipe: None,
            editing: false,
            tab: super::EditorTab::Adjust,
            history: Vec::new(),
            redo: Vec::new(),
            transform: enzui_iced_core::zoom_pan::ViewTransform::IDENTITY,
            compare: false,
            drawing_crop: false,
            crop_draft: None,
            crop_aspect: None,
            info: self.catalog.viewer_info,
            preview_generation: 0,
            preview_busy: false,
            preview_dirty: false,
            width_input: String::new(),
            height_input: String::new(),
            lock_aspect: true,
            load_error: None,
        });
        let opening = opening.map_or_else(Task::none, |task| {
            task.map(move |result| {
                Message::OpeningReady(generation, result.map_err(|e| e.to_string()))
            })
        });
        Some((path, generation, opening))
    }

    pub(crate) fn motion_frame(&mut self, index: usize) -> Task<Message> {
        let Some(viewer) = self.viewer.as_mut().filter(|v| !v.editing) else {
            return Task::none();
        };
        let Some(motion) = viewer.motion() else {
            return Task::none();
        };
        let index = index.min(motion.frames.len().saturating_sub(1));
        let handle = motion.frames[index].clone();
        viewer.motion_request = viewer.motion_request.wrapping_add(1);
        viewer.motion_busy = true;
        let request = viewer.motion_request;
        let generation = self.load_generation;
        iced::widget::image::allocate(handle).map(move |result| {
            Message::MotionReady(
                generation,
                request,
                index,
                result.map_err(|error| error.to_string()),
            )
        })
    }

    pub(crate) fn request_preview(&mut self) -> Task<Message> {
        let Some(viewer) = self.viewer.as_mut() else {
            return Task::none();
        };
        if let Some(source) = &viewer.loaded {
            let (width, height) = viewer.recipe.output_dimensions(source.pixels.dimensions());
            viewer.width_input = width.to_string();
            viewer.height_input = height.to_string();
        }
        viewer.preview_dirty = true;
        viewer.preview_generation = viewer.preview_generation.saturating_add(1);
        self.start_preview()
    }

    pub(crate) fn start_preview(&mut self) -> Task<Message> {
        let Some(viewer) = self.viewer.as_mut() else {
            return Task::none();
        };
        if viewer.preview_busy {
            return Task::none();
        }
        let Some(source) = viewer.loaded.clone() else {
            return Task::none();
        };
        viewer.preview_busy = true;
        viewer.preview_dirty = false;
        let generation = viewer.preview_generation;
        viewer.preview_inflight = Some(generation);
        let load_generation = self.load_generation;
        let recipe = viewer.recipe.clone();
        viewer.preview_inflight_recipe = Some(recipe.clone());
        if recipe == EditRecipe::default() {
            return iced::widget::image::allocate(source.original_preview.clone()).map(
                move |result| {
                    Message::PreviewReady(
                        load_generation,
                        generation,
                        result.map_err(|error| error.to_string()),
                    )
                },
            );
        }
        let work = self.interactive.submit(generation, move |_| {
            crate::services::preview(&source.proxy, &recipe).map_err(|e| e.to_string())
        });
        viewer.preview_cancel = Some(work.cancellation());
        Task::perform(work, move |settled| {
            Message::Preview(
                load_generation,
                generation,
                settled
                    .into_result()
                    .map_err(|e| e.to_string())
                    .and_then(|r| r),
            )
        })
    }

    pub(crate) fn edit_with(&mut self, change: impl FnOnce(&mut EditRecipe)) -> Task<Message> {
        let Some(viewer) = self.viewer.as_mut().filter(|v| v.editing) else {
            return Task::none();
        };
        let before = viewer.recipe.clone();
        change(&mut viewer.recipe);
        if let Err(error) = viewer.recipe.validate() {
            viewer.recipe = before;
            self.notice(error.to_string(), true);
            return Task::none();
        }
        if viewer.recipe != before {
            let geometry_changed = before.quarter_turns != viewer.recipe.quarter_turns
                || before.flip_horizontal != viewer.recipe.flip_horizontal
                || before.crop != viewer.recipe.crop
                || before.resize != viewer.recipe.resize;
            viewer.history.push(before);
            if viewer.history.len() > 100 {
                viewer.history.remove(0);
            }
            viewer.redo.clear();
            if geometry_changed {
                viewer.transform = enzui_iced_core::zoom_pan::ViewTransform::IDENTITY;
            }
        }
        self.request_preview()
    }

    pub(crate) fn changed(&mut self) -> Task<Message> {
        self.remember_originals();
        self.revision = self.revision.saturating_add(1);
        self.persist()
    }

    pub(crate) fn reset_gallery_scroll(&mut self) -> Task<Message> {
        self.library.scroll_top = 0.0;
        self.library.scroll.set(iced::Vector::ZERO);
        iced::widget::operation::scroll_to(
            iced::widget::Id::new("photos-grid-scroll"),
            iced::widget::scrollable::AbsoluteOffset { x: 0.0, y: 0.0 },
            iced::advanced::widget::operation::Animation::Instant,
        )
    }

    pub(crate) fn persist(&mut self) -> Task<Message> {
        if self.save_inflight || self.persistence_blocked || self.revision == self.saved_revision {
            return Task::none();
        }
        let revision = self.revision;
        let catalog = self.catalog.clone();
        let Some(authority) = self.catalog_authority.clone() else {
            return Task::none();
        };
        self.save_inflight = true;
        let work = self.workers.submit(revision, move |_| {
            crate::services::persistence::publish(&authority, &catalog).map_err(|e| e.to_string())
        });
        Task::perform(work, move |settled| {
            Message::PersistenceFinished(
                revision,
                settled
                    .into_result()
                    .map_err(|e| e.to_string())
                    .and_then(|r| r),
            )
        })
    }

    pub(crate) fn notice(&mut self, text: impl Into<String>, error: bool) {
        use enzui_iced_widgets::toast::ToastTone;
        self.notice_with_tone(
            text.into(),
            if error {
                ToastTone::Error
            } else {
                ToastTone::Success
            },
        );
    }

    pub(super) fn notice_with_tone(
        &mut self,
        text: String,
        tone: enzui_iced_widgets::toast::ToastTone,
    ) {
        let error = matches!(tone, enzui_iced_widgets::toast::ToastTone::Error);
        self.toasts.push(
            enzui_iced_widgets::toast_host::ToastSpec::new(&text)
                .tone(tone)
                .duration(std::time::Duration::from_secs(if error { 6 } else { 4 }))
                .coalesce_key("photos-status"),
        );
        self.notice = Some((text, error));
    }

    pub(crate) fn finish_file_open(&mut self) -> Task<Message> {
        if !self.opening_file {
            return Task::none();
        }
        self.opening_file = false;
        if self.catalog_authority.is_some() || self.persistence_blocked {
            self.scan()
        } else {
            Task::none()
        }
    }

    pub(crate) fn retire_viewer(&mut self) {
        self.search_open = false;
        self.ai.retire();
        self.ai.settings_hint = None;
        self.cancel_chooser();
        self.after_load = None;
        if let Some(viewer) = self.viewer.take() {
            if let Some(editor) = viewer.video_editor
                && let Some(cancel) = editor.thumbnail_cancel
            {
                cancel.cancel();
            }
            if let Some(cancel) = viewer.animation_cancel {
                cancel.cancel();
            }
            if let Some(cancel) = viewer.load_cancel {
                cancel.cancel();
            }
            if let Some(cancel) = viewer.preview_cancel {
                cancel.cancel();
            }
        }
        self.load_generation = self.load_generation.saturating_add(1);
    }
}
