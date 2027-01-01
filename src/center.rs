//! Photos' enzui-center functions, behind the `center` feature.

use std::os::unix::fs::MetadataExt;

use enzui_iced_agent::center::background::{
    BackgroundApp, BackgroundExit, DEFAULT_IDLE_EXIT, Disposition, run as run_background_loop,
};
use enzui_iced_agent::center::task_host::{TaskHost, TaskHostError};
use enzui_iced_agent::center::{
    AppFunction, AppFunctionRegistry, AppMetadata, CenterFailure, CenterHost, CenterOutcome,
    CenterProvision, CenterStatus, CenterTurn, ConnectorEvent, ConsentScope, FunctionRisk,
    FunctionSpec, Subject, SubjectLabel, object_schema,
};
use iced::{Subscription, Task};
use photos_library::catalog::{Album, PhotoId};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use crate::app::{Message, Photos};

pub(crate) const CENTER_APP_ID: &str = "dev.enzim.Photos";
pub(crate) const SEARCH_LIMIT_MAX: usize = 100;
pub(crate) const WAITING_CALLS_MAX: usize = 16;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CenterCall {
    SearchPhotos {
        query: Option<String>,
        limit: usize,
    },
    ListAlbums,
    OpenPhoto {
        photo_id: String,
    },
    AddToAlbum {
        photo_id: String,
        album_id: Option<u64>,
        album_name: Option<String>,
    },
    Describe(Box<CenterCall>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PhotoArgs {
    photo_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AddToAlbumArgs {
    photo_id: String,
    #[serde(default)]
    album_id: Option<u64>,
    #[serde(default)]
    album_name: Option<String>,
}

pub(crate) fn registry() -> AppFunctionRegistry<CenterCall> {
    let scopes = vec![
        ConsentScope::Once,
        ConsentScope::Session,
        ConsentScope::Always,
    ];
    let photo_schema = object_schema(
        json!({
            "photo_id": {"type": "string"},
            "name": {"type": "string"},
            "width": {"type": "integer"},
            "height": {"type": "integer"},
            "captured_at": {"type": "integer"},
            "format": {"type": "string"}
        }),
        &[
            "photo_id",
            "name",
            "width",
            "height",
            "captured_at",
            "format",
        ],
    );
    let search = FunctionSpec::new(
        "search_photos",
        "Search photos",
        "Lists or searches photos in the library by filename, camera, or format, returning stable photo_ids.",
        object_schema(
            json!({
                "query": {"type": "string", "maxLength": 200},
                "limit": {"type": "integer", "minimum": 1, "maximum": SEARCH_LIMIT_MAX}
            }),
            &[],
        ),
        object_schema(
            json!({
                "photos": {"type": "array", "items": photo_schema},
                "total": {"type": "integer"}
            }),
            &["photos", "total"],
        ),
        FunctionRisk::SensitiveRead,
        scopes.clone(),
    );
    let albums = FunctionSpec::new(
        "list_albums",
        "List photo albums",
        "Lists all photo albums with their album_id, name, and photo count.",
        object_schema(json!({}), &[]),
        object_schema(
            json!({
                "albums": {"type": "array", "items": object_schema(json!({
                    "album_id": {"type": "integer"},
                    "name": {"type": "string"},
                    "count": {"type": "integer"}
                }), &["album_id", "name", "count"])}
            }),
            &["albums"],
        ),
        FunctionRisk::SensitiveRead,
        scopes.clone(),
    );
    let open = FunctionSpec::new(
        "open_photo",
        "Open a photo",
        "Opens a photo (by photo_id from search_photos) in the Photos viewer.",
        object_schema(
            json!({
                "photo_id": {"type": "string", "minLength": 1, "maxLength": 512}
            }),
            &["photo_id"],
        ),
        object_schema(
            json!({
                "photo_id": {"type": "string"},
                "opened": {"type": "boolean"}
            }),
            &["photo_id", "opened"],
        ),
        FunctionRisk::Mutating,
        scopes.clone(),
    );
    let add = FunctionSpec::new(
        "add_to_album",
        "Add a photo to an album",
        "Adds a photo (by photo_id from search_photos) to an album identified by album_id from list_albums or exact album_name.",
        object_schema(
            json!({
                "photo_id": {"type": "string", "minLength": 1, "maxLength": 512},
                "album_id": {"type": "integer", "minimum": 1},
                "album_name": {"type": "string", "minLength": 1, "maxLength": 200}
            }),
            &["photo_id"],
        ),
        object_schema(
            json!({
                "photo_id": {"type": "string"},
                "album_id": {"type": "integer"},
                "album_name": {"type": "string"}
            }),
            &["photo_id", "album_id", "album_name"],
        ),
        FunctionRisk::Mutating,
        scopes,
    );
    let mut registry = AppFunctionRegistry::from_functions(vec![
        AppFunction::typed(search, |args: SearchArgs| CenterCall::SearchPhotos {
            query: args.query.filter(|q| !q.trim().is_empty()),
            limit: args.limit.unwrap_or(30).clamp(1, SEARCH_LIMIT_MAX),
        })
        .expect("search_photos spec"),
        AppFunction::new(albums, |_| CenterCall::ListAlbums).expect("list_albums spec"),
        AppFunction::typed(open, |args: PhotoArgs| CenterCall::OpenPhoto {
            photo_id: args.photo_id,
        })
        .expect("open_photo spec"),
        AppFunction::typed(add, |args: AddToAlbumArgs| CenterCall::AddToAlbum {
            photo_id: args.photo_id,
            album_id: args.album_id,
            album_name: args.album_name,
        })
        .expect("add_to_album spec"),
    ])
    .expect("the photos registry is valid");
    registry
        .describe_subjects(&["open_photo", "add_to_album"], CenterCall::Describe)
        .expect("approval subjects");
    registry
}

pub(crate) fn metadata() -> AppMetadata {
    AppMetadata {
        id: CENTER_APP_ID.into(),
        name: "Photos".into(),
        description: "Local photo library and albums".into(),
        version: env!("CARGO_PKG_VERSION").into(),
    }
}

impl Photos {
    pub(crate) fn start_center(&mut self) {
        let Some(provision) = CenterProvision::discover(CENTER_APP_ID) else {
            return;
        };
        match CenterHost::spawn(provision, metadata(), registry()) {
            Ok(host) => self.center = Some(host),
            Err(error) => eprintln!("enzim-photos: center connector disabled: {error}"),
        }
    }

    pub(crate) fn center_subscription(&self) -> Subscription<Message> {
        self.center
            .as_ref()
            .map_or_else(Subscription::none, |host| {
                host.subscription(Message::Center)
            })
    }

    pub(crate) fn center_event(&mut self, event: ConnectorEvent) -> Task<Message> {
        let Some(host) = self.center.as_mut() else {
            return Task::none();
        };
        let update = host.receive_with_ends(event);
        self.waiting_center_calls.retain(|(call, _)| {
            !update
                .ended
                .iter()
                .any(|ended| ended.call == call.reference())
        });
        let CenterTurn::Call(call, request) = update.turn else {
            return Task::none();
        };
        if !self.center_loaded {
            if self.waiting_center_calls.len() >= WAITING_CALLS_MAX {
                host.fail(
                    call,
                    "busy",
                    "too many calls are waiting for Photos to load",
                );
            } else {
                self.waiting_center_calls.push((call, request));
            }
            return Task::none();
        }
        self.answer_center_call(call, request)
    }

    fn answer_center_call(
        &mut self,
        call: enzui_iced_agent::center::CenterCall,
        request: CenterCall,
    ) -> Task<Message> {
        let (task, outcome) = match call.confirm(|| self.subject(&request)) {
            Ok(()) => self.apply_center_call(request),
            Err(failure) => (Task::none(), Err(failure)),
        };
        if let Some(host) = self.center.as_mut() {
            host.answer(call, outcome);
        }
        task
    }

    fn subject(&self, request: &CenterCall) -> Result<Subject, CenterFailure> {
        let (CenterCall::OpenPhoto { photo_id } | CenterCall::AddToAlbum { photo_id, .. }) =
            request
        else {
            return Err(CenterFailure::new("not_found", "no such item"));
        };
        let photo = self
            .library
            .index
            .by_id
            .get(&PhotoId(photo_id.clone()))
            .and_then(|index| self.library.photos.get(*index))
            .ok_or_else(|| CenterFailure::new("not_found", "no photo has that photo_id"))?;
        let meta = photo.path.symlink_metadata().map_err(|_| {
            CenterFailure::new("unavailable", "the photo's file cannot be read now")
        })?;
        let file = (
            photo_id,
            (meta.dev(), meta.ino(), meta.len()),
            (meta.mtime(), meta.mtime_nsec()),
        );
        let subject = |revision: String| {
            let subject = Subject::new(revision)
                .quote(SubjectLabel::Photo, &*photo.name)
                .row(
                    SubjectLabel::When,
                    crate::view::gallery_scroll::section_label(
                        photo.captured_at,
                        photos_library::catalog::GallerySections::Day,
                    ),
                );
            match photo.path.parent() {
                Some(folder) => subject.quote(SubjectLabel::Folder, folder.to_string_lossy()),
                None => subject,
            }
        };
        let CenterCall::AddToAlbum {
            album_id,
            album_name,
            ..
        } = request
        else {
            return Ok(subject(format!("{file:?}")).row(
                SubjectLabel::Opens,
                enzui_iced_core::localization::text("photos-agent-shows-photo"),
            ));
        };
        let index = album_index(&self.catalog.albums, *album_id, album_name.as_deref())?;
        let album = &self.catalog.albums[index];
        let count = match album.photos.len() {
            1 => "1 photo".to_owned(),
            count => format!("{count} photos"),
        };
        Ok(subject(format!("{:?}", (file, album.id)))
            .quote(SubjectLabel::Album, &*album.name)
            .row(SubjectLabel::Contents, count))
    }

    pub(crate) fn mark_center_loaded(&mut self) -> Task<Message> {
        self.center_loaded = true;
        if self.waiting_center_calls.is_empty() {
            return Task::none();
        }
        let waiting = std::mem::take(&mut self.waiting_center_calls);
        let mut tasks = Vec::new();
        for (call, request) in waiting {
            if !self.center.as_ref().is_some_and(|host| host.is_live(&call)) {
                continue;
            }
            tasks.push(self.answer_center_call(call, request));
        }
        Task::batch(tasks)
    }

    fn apply_center_call(&mut self, request: CenterCall) -> (Task<Message>, CenterOutcome) {
        match request {
            CenterCall::Describe(call) => (
                Task::none(),
                self.subject(&call).map(|subject| subject.answer()),
            ),
            CenterCall::SearchPhotos { query, limit } => {
                let needle = query.as_deref().map(|q| q.trim().to_lowercase());
                let mut matched: Vec<Value> = self
                    .library
                    .photos
                    .iter()
                    .filter(|photo| match &needle {
                        None => true,
                        Some(q) => {
                            photo.name.to_lowercase().contains(q)
                                || photo.format.to_lowercase().contains(q)
                                || photo
                                    .camera
                                    .as_deref()
                                    .is_some_and(|c| c.to_lowercase().contains(q))
                        }
                    })
                    .map(|photo| {
                        json!({
                            "photo_id": photo.id.0,
                            "name": photo.name,
                            "width": photo.width,
                            "height": photo.height,
                            "captured_at": photo.captured_at,
                            "format": photo.format,
                        })
                    })
                    .collect();
                let total = matched.len();
                matched.truncate(limit);
                (
                    Task::none(),
                    Ok(json!({ "photos": matched, "total": total })),
                )
            }
            CenterCall::ListAlbums => {
                let albums: Vec<Value> = self
                    .catalog
                    .albums
                    .iter()
                    .map(|album| {
                        json!({
                            "album_id": album.id,
                            "name": album.name,
                            "count": album.photos.len(),
                        })
                    })
                    .collect();
                (Task::none(), Ok(json!({ "albums": albums })))
            }
            CenterCall::OpenPhoto { photo_id } => {
                let pid = PhotoId(photo_id.clone());
                if !self.library.index.by_id.contains_key(&pid) {
                    return (
                        Task::none(),
                        Err(CenterFailure::new(
                            "not_found",
                            "no photo has that photo_id",
                        )),
                    );
                }
                self.center_present_requested = true;
                let task = self.update(Message::Open(pid));
                (task, Ok(json!({ "photo_id": photo_id, "opened": true })))
            }
            CenterCall::AddToAlbum {
                photo_id,
                album_id,
                album_name,
            } => {
                let pid = PhotoId(photo_id.clone());
                if !self.library.index.by_id.contains_key(&pid) {
                    return (
                        Task::none(),
                        Err(CenterFailure::new(
                            "not_found",
                            "no photo has that photo_id",
                        )),
                    );
                }
                let idx = match album_index(&self.catalog.albums, album_id, album_name.as_deref()) {
                    Ok(idx) => idx,
                    Err(failure) => return (Task::none(), Err(failure)),
                };
                let album = &mut self.catalog.albums[idx];
                let resolved_id = album.id;
                let resolved_name = album.name.clone();
                album.photos.insert(pid);
                self.refresh_projection();
                let task = Task::batch([self.changed(), self.schedule_thumbnails()]);
                (
                    task,
                    Ok(json!({
                        "photo_id": photo_id,
                        "album_id": resolved_id,
                        "album_name": resolved_name,
                    })),
                )
            }
        }
    }
}

/// The album a call names by id, by name, or by both when they agree.
fn album_index(
    albums: &[Album],
    id: Option<u64>,
    name: Option<&str>,
) -> Result<usize, CenterFailure> {
    let name = name.map(str::trim).filter(|name| !name.is_empty());
    let called = |album: &Album, name: &str| album.name.trim().eq_ignore_ascii_case(name);
    if let Some(id) = id {
        let index = albums.iter().position(|album| album.id == id);
        let index =
            index.ok_or_else(|| CenterFailure::new("not_found", "no album has that album_id"))?;
        return match name {
            Some(name) if !called(&albums[index], name) => Err(CenterFailure::new(
                "invalid_arguments",
                format!(
                    "album_id {id} is the album \"{}\", not \"{name}\". Nothing was added. New albums cannot be created here",
                    albums[index].name
                ),
            )),
            _ => Ok(index),
        };
    }
    let Some(name) = name else {
        return Err(CenterFailure::new(
            "invalid_arguments",
            "provide album_id or album_name",
        ));
    };
    let mut matches = (0..albums.len()).filter(|index| called(&albums[*index], name));
    match (matches.next(), matches.next()) {
        (Some(index), None) => Ok(index),
        (Some(_), Some(_)) => Err(CenterFailure::new(
            "ambiguous",
            "multiple albums match album_name; pass album_id from list_albums",
        )),
        _ => Err(CenterFailure::new(
            "not_found",
            format!("no album is called \"{name}\". New albums cannot be created here"),
        )),
    }
}

struct Background {
    app: Photos,
    present: bool,
    pending_intents: Vec<enzui_iced_core::activation::ApplicationIntent>,
    tasks: Arc<TaskHost<Message>>,
    #[cfg(test)]
    test_query: Option<String>,
    #[cfg(test)]
    test_reply: Option<Result<serde_json::Value, CenterFailure>>,
    #[cfg(test)]
    test_stop_on_viewer: bool,
}

impl BackgroundApp for Background {
    type Message = Message;

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::InstanceWake => {
                let (intents, _raise) = self.app.instance.drain::<()>(None);
                if !intents.is_empty() {
                    self.pending_intents.extend(intents);
                    self.present = true;
                }
                Task::none()
            }
            Message::BackgroundTaskRefused => Task::none(),
            msg => {
                #[cfg_attr(not(test), allow(unused_mut))]
                let mut task = self.app.update(msg);
                if self.app.center_present_requested {
                    self.present = true;
                }
                #[cfg(test)]
                if self.app.center_loaded
                    && self.test_reply.is_none()
                    && let Some(query) = self.test_query.take()
                {
                    let (t, reply) = self.app.apply_center_call(CenterCall::SearchPhotos {
                        query: Some(query),
                        limit: 10,
                    });
                    self.test_reply = Some(reply);
                    task = Task::batch([task, t]);
                }
                task
            }
        }
    }

    fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            self.app.center_subscription(),
            self.app.instance.subscription(|_| Message::InstanceWake),
            self.tasks
                .subscription(1, |res| res.unwrap_or(Message::BackgroundTaskRefused)),
        ])
    }

    fn disposition(&self) -> Disposition {
        if self.present || self.app.center_present_requested {
            return Disposition::Present;
        }
        #[cfg(test)]
        if self.test_stop_on_viewer && self.app.viewer.is_some() {
            return Disposition::Exit;
        }
        let live_calls = self.app.center.as_ref().map_or(0, CenterHost::live_calls);
        if !self.app.center_loaded
            || self.app.scanning
            || self.app.save_inflight
            || live_calls > 0
            || self.tasks.has_work()
        {
            return Disposition::Working;
        }
        let Some(host) = self.app.center.as_ref() else {
            return Disposition::Idle;
        };
        match host.status() {
            CenterStatus::Stopped(_) | CenterStatus::Disconnected(_) => Disposition::Exit,
            _ => Disposition::Idle,
        }
    }

    fn wake_at(&self) -> Option<Instant> {
        let deadline = self.app.center.as_ref()?.next_deadline()?;
        let wait = deadline
            .duration_since(SystemTime::now())
            .unwrap_or_default();
        Some(Instant::now() + wait)
    }

    fn wake(&mut self) -> Task<Message> {
        if let Some(host) = self.app.center.as_mut() {
            let _ = host.poll_ended();
        }
        Task::none()
    }

    fn refused(&mut self, _error: TaskHostError) -> Task<Message> {
        Task::none()
    }
}

pub(crate) fn run_background(
    instance: enzui_iced_widgets::single_instance::SingleInstance,
    launch: crate::platform::Launch,
) -> Result<Option<(Photos, Vec<enzui_iced_core::activation::ApplicationIntent>)>, String> {
    let tasks =
        Arc::new(TaskHost::spawn().map_err(|error| format!("task host did not start: {error}"))?);
    let (mut app, boot) = Photos::new_launch(crate::platform::Paths::discover(), launch);
    app.instance = instance;
    app.background_tasks = Some(Arc::clone(&tasks));
    match run_background_loop(
        Background {
            app,
            present: false,
            pending_intents: Vec::new(),
            tasks: Arc::clone(&tasks),
            #[cfg(test)]
            test_query: None,
            #[cfg(test)]
            test_reply: None,
            #[cfg(test)]
            test_stop_on_viewer: false,
        },
        boot,
        &tasks,
        DEFAULT_IDLE_EXIT,
    )
    .map_err(|error| error.to_string())?
    {
        BackgroundExit::Present(bg) => Ok(Some((bg.app, bg.pending_intents))),
        BackgroundExit::Idle(mut bg) | BackgroundExit::Exit(mut bg) => {
            if let Some(host) = bg.app.center.take() {
                host.shutdown();
            }
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::time::Duration;

    #[test]
    fn background_worker_completes_cold_start_scan_serves_call_and_exits_on_idle() {
        let root = std::env::temp_dir().join(format!("enzim-photos-bg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let photos_dir = root.join("photos");
        std::fs::create_dir_all(&photos_dir).expect("create photos dir");
        // Write a minimal valid 1x1 PNG so the cold-start scanner indexes it.
        const TINY_PNG: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00,
            0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08,
            0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D,
            0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        std::fs::write(photos_dir.join("beach_sunset.png"), TINY_PNG).expect("write png");
        let paths = crate::platform::Paths {
            photos: photos_dir,
            catalog: root.join("catalog.json"),
            storage: crate::platform::Paths::discover().storage,
        };
        let tasks = Arc::new(TaskHost::spawn().expect("task host"));
        let (app, boot) = Photos::new_launch(paths, crate::platform::Launch::default());
        let exit = run_background_loop(
            Background {
                app,
                present: false,
                pending_intents: Vec::new(),
                tasks: Arc::clone(&tasks),
                test_query: Some("beach".to_owned()),
                test_reply: None,
                test_stop_on_viewer: false,
            },
            boot,
            &tasks,
            Duration::from_millis(80),
        )
        .expect("background loop");
        let _ = std::fs::remove_dir_all(&root);
        let BackgroundExit::Idle(bg) = exit else {
            panic!("expected BackgroundExit::Idle");
        };
        assert!(bg.app.center_loaded, "cold-start scan must complete");
        let reply = bg
            .test_reply
            .expect("call delivered after center_loaded")
            .expect("search_photos succeeded");
        assert_eq!(reply["total"], 1);
        assert_eq!(reply["photos"][0]["name"], "beach_sunset.png");
        assert!(!tasks.has_work());
    }

    #[test]
    fn handoff_carries_task_host_and_applies_forwarded_add_folder_after_catalog_load() {
        let root = std::env::temp_dir().join(format!(
            "enzim-photos-handoff-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let photos_dir = root.join("photos");
        let extra_dir = root.join("extra_album");
        std::fs::create_dir_all(&photos_dir).expect("create photos dir");
        std::fs::create_dir_all(&extra_dir).expect("create extra dir");
        let catalog_path = root.join("catalog.json");
        let paths = crate::platform::Paths {
            photos: photos_dir,
            catalog: catalog_path.clone(),
            storage: crate::platform::Paths::discover().storage,
        };
        let tasks = Arc::new(TaskHost::spawn().expect("task host"));
        let (mut app, boot) = Photos::new_launch(paths, crate::platform::Launch::default());
        app.background_tasks = Some(Arc::clone(&tasks));
        let extra_uri = url::Url::from_file_path(&extra_dir)
            .expect("dir uri")
            .to_string();
        // Simulate immediate presentation while CatalogLoaded is still in flight in `tasks`.
        let exit = run_background_loop(
            Background {
                app,
                present: true,
                pending_intents: vec![
                    enzui_iced_core::activation::ApplicationIntent::ActivateAction {
                        name: format!("{}{extra_uri}", crate::ADD_FOLDER_ACTION_PREFIX),
                    },
                ],
                tasks: Arc::clone(&tasks),
                test_query: None,
                test_reply: None,
                test_stop_on_viewer: false,
            },
            boot,
            &tasks,
            Duration::from_millis(80),
        )
        .expect("background loop");
        let BackgroundExit::Present(mut bg) = exit else {
            panic!("expected BackgroundExit::Present");
        };
        // Drive the presented app using the carried-over TaskHost until idle.
        let present_task = bg.app.present_task(bg.pending_intents);
        let settled = run_background_loop(
            Background {
                app: bg.app,
                present: false,
                pending_intents: Vec::new(),
                tasks: Arc::clone(&tasks),
                test_query: None,
                test_reply: None,
                test_stop_on_viewer: false,
            },
            present_task,
            &tasks,
            Duration::from_millis(120),
        )
        .expect("presented drain");
        let BackgroundExit::Idle(final_bg) = settled else {
            panic!("expected BackgroundExit::Idle after drain");
        };
        let canonical_extra = std::fs::canonicalize(&extra_dir).expect("canonical extra");
        assert!(
            final_bg.app.catalog_authority.is_some(),
            "CatalogLoaded must be delivered across handoff"
        );
        assert!(
            final_bg.app.catalog.sources.contains(&canonical_extra),
            "forwarded --add-folder must land in catalog.sources"
        );
        let saved = std::fs::read_to_string(&catalog_path).expect("catalog.json persisted");
        assert!(
            saved.contains(&canonical_extra.to_string_lossy().into_owned()),
            "catalog.json must persist added source folder"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "enzim-photos-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create temp root");
        root
    }

    fn add_folder_intent(path: &std::path::Path) -> enzui_iced_core::activation::ApplicationIntent {
        let uri = url::Url::from_file_path(path)
            .expect("file uri")
            .to_string();
        enzui_iced_core::activation::ApplicationIntent::ActivateAction {
            name: format!("{}{uri}", crate::ADD_FOLDER_ACTION_PREFIX),
        }
    }

    fn drive_until_idle(
        app: Photos,
        initial: Task<Message>,
        tasks: Arc<TaskHost<Message>>,
    ) -> Photos {
        let settled = run_background_loop(
            Background {
                app,
                present: false,
                pending_intents: Vec::new(),
                tasks: Arc::clone(&tasks),
                test_query: None,
                test_reply: None,
                test_stop_on_viewer: false,
            },
            initial,
            &tasks,
            Duration::from_millis(120),
        )
        .expect("background drain");
        let BackgroundExit::Idle(bg) = settled else {
            panic!("expected BackgroundExit::Idle");
        };
        bg.app
    }

    #[test]
    fn an_album_id_and_a_different_name_are_refused() {
        let album = |id, name: &str| Album {
            id,
            name: name.into(),
            photos: BTreeSet::new(),
        };
        let albums = [album(1, "Holiday"), album(2, "Garden")];
        assert_eq!(album_index(&albums, Some(1), Some("holiday")).ok(), Some(0));
        assert_eq!(album_index(&albums, None, Some("Garden")).ok(), Some(1));
        assert!(album_index(&albums, Some(1), Some("Garden")).is_err());
        assert!(album_index(&albums, None, Some("Coast")).is_err());
    }

    #[test]
    fn add_folder_rejects_home_and_root_before_first_scan() {
        let root = temp_root("reject-home-root");
        let fake_home = root.join("home");
        let photos_dir = fake_home.join("Pictures");
        std::fs::create_dir_all(&photos_dir).expect("photos dir");
        let mut storage = crate::platform::Paths::discover().storage;
        storage.home = fake_home.clone();
        let paths = crate::platform::Paths {
            photos: photos_dir,
            catalog: root.join("catalog.json"),
            storage,
        };
        let tasks = Arc::new(TaskHost::spawn().expect("task host"));
        let (mut app, boot) = Photos::new_launch(paths, crate::platform::Launch::default());
        app.background_tasks = Some(Arc::clone(&tasks));
        // Before the first scan finishes, canonical_home is None.
        assert!(app.canonical_home.is_none());
        let intents = vec![
            add_folder_intent(&fake_home),
            add_folder_intent(std::path::Path::new("/")),
        ];
        let present = app.present_task(intents);
        let app = drive_until_idle(app, Task::batch([boot, present]), tasks);
        assert!(
            app.catalog.sources.is_empty(),
            "$HOME and / must be rejected before the first scan"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_added_photo_and_its_album_are_named_and_go_stale_when_the_album_changes() {
        let root = temp_root("subject");
        let paths = crate::platform::Paths {
            photos: root.clone(),
            catalog: root.join("catalog.json"),
            storage: crate::platform::Paths::discover().storage,
        };
        let (mut app, _boot) = Photos::new_launch(paths, crate::platform::Launch::default());
        let id = PhotoId("photo".into());
        std::fs::write(root.join("beach.jpg"), "old").expect("photo file");
        app.library.photos = Arc::new(vec![photos_library::catalog::Photo {
            id: id.clone(),
            path: root.join("beach.jpg"),
            name: "beach.jpg".into(),
            width: 1,
            height: 1,
            bytes: 1,
            modified_ns: 0,
            revision: None,
            live: None,
            captured_at: 0,
            camera: None,
            has_location: false,
            format: "JPEG".into(),
        }]);
        app.library.index.by_id.insert(id, 0);
        app.catalog.albums.push(Album {
            id: 7,
            name: "Holiday".into(),
            photos: BTreeSet::new(),
        });
        let add = CenterCall::AddToAlbum {
            photo_id: "photo".into(),
            album_id: Some(7),
            album_name: None,
        };
        let asked = app.subject(&add).expect("described");
        let rows = asked.answer()["rows"].to_string();
        for part in [
            "beach.jpg",
            &root.to_string_lossy(),
            "1 January 1970",
            "Holiday",
            "0 photos",
        ] {
            assert!(rows.contains(part), "{rows}");
        }
        std::fs::write(root.join("beach.jpg"), "another").expect("photo file");
        let now = app.subject(&add).expect("described");
        assert!(now.confirm(Some(&asked.version())).is_err());
        let add = CenterCall::AddToAlbum {
            photo_id: "photo".into(),
            album_id: None,
            album_name: Some("Holiday".into()),
        };
        let by_name = app.subject(&add).expect("described");
        app.catalog.albums[0].id = 8;
        let now = app.subject(&add).expect("described");
        assert!(now.confirm(Some(&by_name.version())).is_err());
    }
}
