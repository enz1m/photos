pub(crate) mod ai;
mod chooser;
pub(crate) mod cloud;
pub(crate) mod cloud_sync;
pub(crate) mod context;
mod folder_browse;
mod folders;
mod import_activity;
mod message;
mod native_drop;
mod phone;
mod reduce;
#[cfg(test)]
mod render_tests;
pub(crate) mod shortcuts;
mod state;
#[cfg(test)]
mod tests;
pub(crate) mod trash;
mod video;
pub(crate) mod viewer_actions;
mod work;

pub(crate) use message::Message;
pub(crate) use state::{
    Adjustment, Destination, Dialog, EditorTab, Grouping, Photos, PickPurpose, Viewer,
};

use std::num::NonZeroUsize;

use enzui_iced_core::blocking_task::BlockingTaskOwner;
use enzui_iced_core::theme_file::integration::ThemeIntegration;
use enzui_iced_widgets::file_chooser::ChooserSession;
use iced::{Element, Subscription, Task};

impl Photos {
    #[cfg(test)]
    pub(crate) fn new_at(paths: crate::platform::Paths) -> (Self, Task<Message>) {
        Self::new_launch(paths, Default::default())
    }

    pub(crate) fn new_launch(
        paths: crate::platform::Paths,
        launch: crate::platform::Launch,
    ) -> (Self, Task<Message>) {
        let (theme, theme_task) = ThemeIntegration::boot();
        let workers = match BlockingTaskOwner::new(
            "photos",
            NonZeroUsize::MIN,
            NonZeroUsize::new(16).expect("nonzero capacity"),
        ) {
            Ok(workers) => workers,
            Err(error) => {
                tracing::error!(%error, "cannot start photo worker");
                std::process::exit(1);
            }
        };
        // A slow source must not queue catalog saves behind directory I/O.
        let scanner = BlockingTaskOwner::new(
            "photos-scan",
            NonZeroUsize::MIN,
            NonZeroUsize::new(4).expect("nonzero capacity"),
        )
        .unwrap_or_else(|error| {
            tracing::error!(%error, "cannot start scanner");
            std::process::exit(1);
        });
        let interactive = BlockingTaskOwner::new(
            "photos-viewer",
            NonZeroUsize::MIN,
            NonZeroUsize::new(4).expect("nonzero capacity"),
        )
        .unwrap_or_else(|error| {
            tracing::error!(%error, "cannot start viewer worker");
            std::process::exit(1);
        });
        let thumbnails = BlockingTaskOwner::new(
            "photos-thumbnails",
            NonZeroUsize::new(2).expect("two thumbnail workers"),
            NonZeroUsize::new(16).expect("nonzero capacity"),
        )
        .unwrap_or_else(|error| {
            tracing::error!(%error, "cannot start thumbnail workers");
            std::process::exit(1);
        });
        let thumbnail_store = std::sync::Arc::new(crate::services::thumbnail_cache::Cache::new(
            paths.thumbnail_cache(),
        ));
        let catalog_path = paths.catalog.clone();
        let library = paths.photos.clone();
        let storage = paths.storage.clone();
        let add_folder = launch.add_folder.clone();
        let load = workers.submit(0, move |_| {
            (|| -> anyhow::Result<_> {
                let mut session = crate::services::persistence::open(&catalog_path)?;
                session.migration = crate::services::library_root::migrate(
                    &mut session.catalog,
                    &library,
                    &storage,
                )?;
                let mut changed = session.migration.changed;
                if let Some(path) = add_folder {
                    let folder = crate::services::validate_source(&path, &storage.home)?;
                    if !session.catalog.sources.contains(&folder) {
                        session.catalog.sources.push(folder);
                        changed = true;
                    }
                }
                if changed {
                    crate::services::persistence::publish(&session.authority, &session.catalog)?;
                }
                Ok(session)
            })()
            .map_err(|e| e.to_string())
        });
        let file = launch.file.clone();
        #[cfg_attr(not(feature = "center"), allow(unused_mut))]
        let mut app = Self {
            instance: enzui_iced_widgets::single_instance::SingleInstance::standalone(),
            opening_file: file.is_some(),
            launch,
            after_load: None,
            gallery_generation: 0,
            context: Default::default(),
            paths,
            canonical_home: None,
            catalog: Default::default(),
            cloud: cloud::State::new(),
            library: Default::default(),
            theme,
            workers,
            scanner,
            scan_cancel: Default::default(),
            interactive,
            thumbnails,
            thumbnail_store,
            thumbnail_usage: Default::default(),
            video_edit: Default::default(),
            nav: enzui_iced_widgets::nav_split::NavSplitState {
                preference: if file.is_some() {
                    enzui_iced_widgets::nav_split::SidebarPreference::Hidden
                } else {
                    Default::default()
                },
                ..Default::default()
            },
            destination: Destination::Library,
            grouping: Grouping::All,
            period_filter: None,
            query: String::new(),
            ai: ai::State::default(),
            search_open: false,
            viewport_width: std::cell::Cell::new(iced::window::Settings::default().size.width),
            window_height: std::cell::Cell::new(iced::window::Settings::default().size.height),
            // phone: 4 columns
            density: 4,
            viewer: None,
            selection: Default::default(),
            load_generation: 0,
            scanning: false,
            scan_generation: 0,
            scan_requested: false,
            busy: false,
            import_generation: 0,
            import_progress: None,
            import_progress_hidden: false,
            import_cancel: None,
            import_activity: Default::default(),
            dialog: None,
            dialogs: Default::default(),
            dialog_text: String::new(),
            confirm_name_discard: false,
            shortcuts: shortcuts::restore("").expect("empty shortcut overrides"),
            shortcut_capture: None,
            shortcut_feedback: None,
            settings_page: "gallery".into(),
            settings_menu: None,
            folder_menu: Default::default(),
            toast_action: None,
            trash: Default::default(),
            export_options: Default::default(),
            toasts: enzui_iced_widgets::toast_host::ToastHost::new()
                .max_visible(2)
                .id_prefix("photos-toast"),
            chooser: ChooserSession::new().with_fallback(),
            chooser_generation: 0,
            chooser_request: None,
            chooser_cancel: None,
            parent_exports: enzui_iced_widgets::export_pool::ExportPoolOwner::start()
                .unwrap_or_else(|_| {
                    enzui_iced_widgets::export_pool::ExportPoolOwner::unavailable()
                }),
            window: None,
            notice: None,
            revision: 0,
            saved_revision: 0,
            save_inflight: false,
            persistence_blocked: false,
            catalog_authority: None,
            overflow_open: false,
            close_requested: false,
            pending_navigation: None,
            pending_add_folders: std::collections::VecDeque::new(),
            native_drops: Vec::new(),
            folder: Default::default(),
            display_paths: Default::default(),
            #[cfg(feature = "center")]
            center: None,
            #[cfg(feature = "center")]
            waiting_center_calls: Vec::new(),
            #[cfg(feature = "center")]
            center_loaded: false,
            #[cfg(feature = "center")]
            center_present_requested: false,
            #[cfg(feature = "center")]
            background_tasks: None,
        };
        #[cfg(feature = "center")]
        if !cfg!(test) {
            app.start_center();
        }
        let load = Task::perform(load, |settled| {
            Message::CatalogLoaded(
                settled
                    .into_result()
                    .map_err(|e| e.to_string())
                    .and_then(|r| r),
            )
        });
        let opening = file.map_or_else(Task::none, |path| {
            let work = app.interactive.submit(0, move |context| {
                (|| -> anyhow::Result<_> {
                    anyhow::ensure!(!context.is_cancelled(), "opening cancelled");
                    let photo = photos_library::scan::inspect_file(&path)
                        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
                    let loaded =
                        crate::services::load_photo(&photo.path, || context.is_cancelled())?;
                    Ok((photo, std::sync::Arc::new(loaded)))
                })()
                .map_err(|e| e.to_string())
            });
            Task::perform(work, |settled| {
                Message::FileOpened(
                    0,
                    settled
                        .into_result()
                        .map_err(|e| e.to_string())
                        .and_then(|r| r),
                )
            })
        });
        (
            app,
            Task::batch([theme_task.map(Message::Theme), load, opening]),
        )
    }

    pub(crate) fn title(&self) -> String {
        if self.cloud.open {
            let name = self
                .cloud
                .preview
                .as_ref()
                .and_then(|id| {
                    self.cloud
                        .page
                        .as_ref()?
                        .assets
                        .iter()
                        .find(|(a, _)| &a.id == id)
                })
                .map(|(a, _)| a.label())
                .unwrap_or_else(|| self.cloud.name.clone());
            return format!("{name} — Photos");
        }
        self.selected_photo().map_or_else(
            || enzui_iced_core::localization::text("photos-title"),
            |photo| {
                format!(
                    "{} — {}",
                    photo.name,
                    enzui_iced_core::localization::text("photos-title")
                )
            },
        )
    }

    pub(crate) fn view(&self) -> Element<'_, Message> {
        crate::view::view(self)
    }

    pub(crate) fn theme(&self) -> iced::Theme {
        self.theme.iced_theme()
    }

    pub(crate) fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            if !self
                .catalog
                .transfer_rules
                .values()
                .any(|rule| rule.enabled)
            {
                Subscription::none()
            } else {
                iced::time::every(std::time::Duration::from_secs(60))
                    .map(|_| Message::Cloud(cloud::Event::Sync(cloud_sync::Event::Tick)))
            },
            crate::mount_watch::subscription(&self.catalog.sources).map(|_| Message::Refresh),
            // Refresh library on window focus so newly moved/saved media shows up on re-entry.
            if !self.scanning && self.viewer.is_none() && self.dialog.is_none() {
                iced::event::listen_with(|event, _, _| match event {
                    iced::Event::Window(iced::window::Event::Focused) => Some(Message::Refresh),
                    _ => None,
                })
            } else {
                Subscription::none()
            },
            self.instance.subscription(|_| Message::InstanceWake),
            self.theme.subscription().map(Message::Theme),
            #[cfg(feature = "center")]
            self.center_subscription(),
            #[cfg(feature = "center")]
            self.background_tasks_subscription(),
            self.viewer
                .as_ref()
                .and_then(|v| v.stream.as_ref())
                .map_or_else(Subscription::none, |stream| {
                    let generation = self.load_generation;
                    stream
                        .player
                        .subscription()
                        .with(generation)
                        .map(|(generation, _)| Message::VideoWake(generation))
                }),
            if self
                .viewer
                .as_ref()
                .is_some_and(|v| v.motion_playing && !v.editing)
            {
                iced::time::every(std::time::Duration::from_secs_f32(
                    1.0 / crate::services::formats::MOTION_FPS,
                ))
                .map(|_| Message::MotionTick)
            } else {
                Subscription::none()
            },
            // Outline reveals redraw every frame until they settle.
            if self.ai.revealed.is_some() && !self.theme.reduced_motion() {
                iced::window::frames().map(|_| Message::AiTick)
            } else {
                Subscription::none()
            },
            // Only an expiring toast needs ticks; an error waits to be closed.
            if self.toasts.next_expiry().is_none() {
                Subscription::none()
            } else {
                iced::time::every(std::time::Duration::from_millis(100)).map(|now| {
                    Message::Toast(enzui_iced_widgets::toast_host::ToastEvent::Tick(now))
                })
            },
            self.chooser.subscription().map(|_| Message::ChooserWake),
            iced::window::close_requests().map(|_| Message::CloseRequested),
            iced::event::listen_with(|event, status, window| {
                if matches!(
                    event,
                    iced::Event::Window(
                        iced::window::Event::Opened { .. }
                            | iced::window::Event::Closed
                            | iced::window::Event::Resized(_)
                    )
                ) || (status == iced::event::Status::Ignored
                    && matches!(
                        event,
                        iced::Event::Keyboard(iced::keyboard::Event::KeyPressed { .. })
                    ))
                    // phone Back reaches the app even when an open sheet or field took the key
                    || matches!(
                        &event,
                        iced::Event::Keyboard(iced::keyboard::Event::KeyPressed { key, modifiers, .. })
                            if enzui_iced_widgets::phone::is_phone()
                                && enzui_iced_widgets::phone::is_back_key(key, *modifiers)
                    )
                {
                    Some(Message::Event(event, status, window))
                } else {
                    None
                }
            }),
        ])
    }

    pub(crate) fn pump_pending_add_folders(&mut self) -> Task<Message> {
        if self.catalog_authority.is_none() || self.persistence_blocked || self.busy {
            return Task::none();
        }
        while let Some(path) = self.pending_add_folders.pop_front() {
            let task = self.folder_chosen(PickPurpose::Source, path);
            if self.busy {
                return task;
            }
        }
        Task::none()
    }

    pub(crate) fn apply_forwarded_intents(
        &mut self,
        intents: Vec<enzui_iced_core::activation::ApplicationIntent>,
    ) -> Task<Message> {
        use enzui_iced_core::activation::ApplicationIntent;
        let mut tasks = Vec::new();
        for intent in intents {
            match intent {
                ApplicationIntent::ActivateAction { name } => {
                    if let Some(uri) = name.strip_prefix(crate::ADD_FOLDER_ACTION_PREFIX) {
                        match enzui_iced_core::portal::uri::file_uri_to_path(uri) {
                            Ok(path) => self.pending_add_folders.push_back(path),
                            Err(error) => self.notice(error.to_string(), true),
                        }
                    }
                }
                ApplicationIntent::Open(uris) => {
                    if uris.len() != 1 {
                        self.notice("Open one local media file at a time.", true);
                        continue;
                    }
                    match enzui_iced_core::portal::uri::file_uri_to_path(&uris[0]) {
                        Ok(path) if path.is_dir() => {
                            self.notice(
                                "Open a single photo or video file, or use --add-folder to add a library folder.",
                                true,
                            );
                        }
                        Ok(path) => tasks.push(self.update(Message::OpenExternal(path))),
                        Err(error) => self.notice(error.to_string(), true),
                    }
                }
                ApplicationIntent::Activate => {}
            }
        }
        tasks.push(self.pump_pending_add_folders());
        Task::batch(tasks)
    }

    #[cfg(feature = "center")]
    fn background_tasks_subscription(&self) -> Subscription<Message> {
        self.background_tasks
            .as_ref()
            .map_or_else(Subscription::none, |tasks| {
                tasks.subscription(1, |delivered| match delivered {
                    Ok(message) => message,
                    Err(_) => Message::BackgroundTaskRefused,
                })
            })
    }

    #[cfg(feature = "center")]
    pub(crate) fn present_task(
        &mut self,
        intents: Vec<enzui_iced_core::activation::ApplicationIntent>,
    ) -> Task<Message> {
        let deferred = self
            .background_tasks
            .as_ref()
            .map_or_else(Task::none, |tasks| tasks.take_deferred());
        let forwarded = self.apply_forwarded_intents(intents);
        Task::batch([deferred, forwarded])
    }
}
