//! Photos' enzui-center functions, behind the `center` feature.

use enzui_iced_agent::center::background::{
    BackgroundApp, BackgroundExit, DEFAULT_IDLE_EXIT, Disposition, run as run_background_loop,
};
use enzui_iced_agent::center::task_host::{TaskHost, TaskHostError};
use enzui_iced_agent::center::{
    AppFunction, AppFunctionRegistry, AppMetadata, CenterFailure, CenterHost, CenterOutcome,
    CenterProvision, CenterStatus, CenterTurn, ConnectorEvent, ConsentScope, FunctionRisk,
    FunctionSpec, object_schema,
};
use iced::{Subscription, Task};
use photos_library::catalog::PhotoId;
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
        &["photo_id", "name", "width", "height", "captured_at", "format"],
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
    AppFunctionRegistry::from_functions(vec![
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
    .expect("the photos registry is valid")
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
                host.fail(call, "busy", "too many calls are waiting for Photos to load");
            } else {
                self.waiting_center_calls.push((call, request));
            }
            return Task::none();
        }
        let (task, outcome) = self.apply_center_call(request);
        if let Some(host) = self.center.as_mut() {
            host.answer(call, outcome);
        }
        task
    }

    pub(crate) fn mark_center_loaded(&mut self) -> Task<Message> {
        self.center_loaded = true;
        if self.waiting_center_calls.is_empty() {
            return Task::none();
        }
        let waiting = std::mem::take(&mut self.waiting_center_calls);
        let mut tasks = Vec::new();
        for (call, request) in waiting {
            if !self
                .center
                .as_ref()
                .is_some_and(|host| host.is_live(&call))
            {
                continue;
            }
            let (task, outcome) = self.apply_center_call(request);
            if let Some(host) = self.center.as_mut() {
                host.answer(call, outcome);
            }
            tasks.push(task);
        }
        Task::batch(tasks)
    }

    fn apply_center_call(&mut self, request: CenterCall) -> (Task<Message>, CenterOutcome) {
        match request {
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
                        Err(CenterFailure::new("not_found", "no photo has that photo_id")),
                    );
                }
                self.center_present_requested = true;
                let task = self.update(Message::Open(pid));
                (
                    task,
                    Ok(json!({ "photo_id": photo_id, "opened": true })),
                )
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
                        Err(CenterFailure::new("not_found", "no photo has that photo_id")),
                    );
                }
                let album_idx = if let Some(id) = album_id {
                    self.catalog.albums.iter().position(|a| a.id == id)
                } else if let Some(name) = album_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let matches: Vec<usize> = self
                        .catalog
                        .albums
                        .iter()
                        .enumerate()
                        .filter(|(_, a)| a.name.trim().eq_ignore_ascii_case(name))
                        .map(|(idx, _)| idx)
                        .collect();
                    match matches.as_slice() {
                        [idx] => Some(*idx),
                        [] => None,
                        _ => {
                            return (
                                Task::none(),
                                Err(CenterFailure::new(
                                    "ambiguous",
                                    "multiple albums match album_name; pass album_id from list_albums",
                                )),
                            );
                        }
                    }
                } else {
                    return (
                        Task::none(),
                        Err(CenterFailure::new(
                            "invalid_arguments",
                            "provide album_id or album_name",
                        )),
                    );
                };
                let Some(idx) = album_idx else {
                    return (
                        Task::none(),
                        Err(CenterFailure::new("not_found", "no matching album found")),
                    );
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

#[derive(Clone, Debug)]
enum BgMsg {
    App(Box<Message>),
    TaskRefused,
}

struct Background {
    app: Photos,
    present: bool,
    tasks: Arc<TaskHost<BgMsg>>,
    #[cfg(test)]
    allow_idle_without_host: bool,
    #[cfg(test)]
    test_query: Option<String>,
    #[cfg(test)]
    test_reply: Option<Result<serde_json::Value, CenterFailure>>,
}

impl BackgroundApp for Background {
    type Message = BgMsg;

    fn update(&mut self, message: BgMsg) -> Task<BgMsg> {
        match message {
            BgMsg::App(msg) => {
                if matches!(*msg, Message::InstanceWake) {
                    if !self.app.instance.drain::<()>(None).0.is_empty() {
                        self.present = true;
                    }
                    return Task::none();
                }
                #[cfg_attr(not(test), allow(unused_mut))]
                let mut task = self.app.update(*msg).map(|m| BgMsg::App(Box::new(m)));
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
                    task = Task::batch([task, t.map(|m| BgMsg::App(Box::new(m)))]);
                }
                task
            }
            BgMsg::TaskRefused => Task::none(),
        }
    }

    fn subscription(&self) -> Subscription<BgMsg> {
        Subscription::batch([
            self.app
                .center_subscription()
                .map(|m| BgMsg::App(Box::new(m))),
            self.app
                .instance
                .subscription(|_| Message::InstanceWake)
                .map(|m| BgMsg::App(Box::new(m))),
            self.tasks
                .subscription(1, |res| res.unwrap_or(BgMsg::TaskRefused)),
        ])
    }

    fn disposition(&self) -> Disposition {
        if self.present || self.app.center_present_requested {
            return Disposition::Present;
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
            #[cfg(test)]
            if self.allow_idle_without_host {
                return Disposition::Idle;
            }
            return Disposition::Exit;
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

    fn wake(&mut self) -> Task<BgMsg> {
        if let Some(host) = self.app.center.as_mut() {
            let _ = host.poll_ended();
        }
        Task::none()
    }

    fn refused(&mut self, _error: TaskHostError) -> Task<BgMsg> {
        Task::none()
    }
}

pub(crate) fn run_background(
    instance: enzui_iced_widgets::single_instance::SingleInstance,
    launch: crate::platform::Launch,
) -> Result<Option<Photos>, String> {
    let tasks =
        Arc::new(TaskHost::spawn().map_err(|error| format!("task host did not start: {error}"))?);
    let (mut app, boot) = Photos::new_launch(crate::platform::Paths::discover(), launch);
    app.instance = instance;
    match run_background_loop(
        Background {
            app,
            present: false,
            tasks: Arc::clone(&tasks),
            #[cfg(test)]
            allow_idle_without_host: false,
            #[cfg(test)]
            test_query: None,
            #[cfg(test)]
            test_reply: None,
        },
        boot.map(|m| BgMsg::App(Box::new(m))),
        &tasks,
        DEFAULT_IDLE_EXIT,
    )
    .map_err(|error| error.to_string())?
    {
        BackgroundExit::Present(bg) => Ok(Some(bg.app)),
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
    use std::time::Duration;

    #[test]
    fn photos_registry_exposes_flat_search_open_album_schemas() {
        let reg = registry();
        for id in ["search_photos", "list_albums", "open_photo", "add_to_album"] {
            let desc = reg.descriptor(id).expect("registered");
            assert!(desc.input_schema.get("oneOf").is_none());
        }
    }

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
                tasks: Arc::clone(&tasks),
                allow_idle_without_host: true,
                test_query: Some("beach".to_owned()),
                test_reply: None,
            },
            boot.map(|m| BgMsg::App(Box::new(m))),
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
}
