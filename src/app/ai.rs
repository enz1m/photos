use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;
use std::time::Duration;

use enzui_ai::{Client, Error, Image, Options, PixelFormat};
use enzui_iced_core::portal::cancel::PortalCancel;
use enzui_iced_core::portal::parent::ParentHandle;
use enzui_iced_core::user_file::{self, SavePolicy};
use enzui_iced_widgets::portal_parent::{ParentExport, export_parent, export_parent_task};
use iced::{Task, window};
use photos_library::catalog::PhotoId;

use super::{Message, Photos};

#[derive(Debug, Clone)]
pub(crate) enum Action {
    Detect,
    Copy,
    RemoveBackground,
    Save(PathBuf),
    Search,
}

#[derive(Debug, Clone)]
pub(crate) enum Output {
    Labels(PhotoId, u128, Vec<String>),
    Clipboard(iced::clipboard::Image),
    Png(PathBuf, std::sync::Arc<[u8]>),
    Saved(PathBuf),
    Matches(BTreeMap<PhotoId, f32>),
}

#[derive(Debug, Clone)]
pub(crate) enum Failure {
    Settings(&'static str),
    Status(String),
    Cancelled,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        match error {
            Error::NotInstalled { .. } => {
                Self::Settings("The AI model for this action is not installed.")
            }
            Error::Disabled => Self::Settings("This local AI service is turned off."),
            Error::Unavailable => Self::Settings("Local AI is unavailable."),
            Error::Busy { retry_after } => {
                let seconds = retry_after.as_secs_f64().ceil().max(1.0);
                Self::Status(format!(
                    "Local AI is busy. Try again in {seconds:.0} seconds."
                ))
            }
            Error::Denied => Self::Status("Access to local AI was declined.".into()),
            Error::Cancelled => Self::Cancelled,
            error => Self::Status(format!("Local AI could not finish: {error}")),
        }
    }
}

#[derive(Default)]
pub(crate) struct State {
    generation: u64,
    task: Option<iced::task::Handle>,
    pub settings_hint: Option<&'static str>,
    pub matches: Option<BTreeMap<PhotoId, f32>>,
}

impl State {
    pub fn running(&self) -> bool {
        self.task.is_some()
    }

    pub fn cancel(&mut self) {
        self.task = None;
        self.generation = self.generation.wrapping_add(1);
    }
}

enum Job {
    Photo {
        source: std::sync::Arc<crate::services::LoadedPhoto>,
        id: PhotoId,
        modified_ns: u128,
        action: Action,
    },
    Search {
        query: String,
        documents: BTreeMap<String, Vec<PhotoId>>,
    },
}

impl Photos {
    pub(crate) fn open_ai_settings(&self) -> Task<Message> {
        use enzui_iced_core::activation::{ApplicationIntent, dbus::ApplicationService};
        let Some(window) = self.window else {
            return Task::none();
        };
        let workers = self.workers.dispatcher();
        window::request_activation_token(window).then(move |token| {
            let token = token.ok().map(window::ActivationToken::into_raw);
            let work = workers.submit(0, move |_| {
                ApplicationService::activate_installed(
                    "dev.enzui.Settings",
                    &ApplicationIntent::Open(vec!["enzui-settings:ai/services".into()]),
                    token.as_deref(),
                )
            });
            Task::perform(work, |settled| {
                Message::AiSettingsOpened(
                    settled
                        .into_result()
                        .map_err(|_| ())
                        .and_then(|result| result.map_err(|_| ())),
                )
            })
        })
    }

    pub(crate) fn photo_ai_available(&self) -> bool {
        !self.cloud.open
            && !self.cloud.playback_service
            && self.viewer.as_ref().is_some_and(|viewer| {
                !viewer.editing
                    && viewer.stream.is_none()
                    && viewer
                        .loaded
                        .as_ref()
                        .is_some_and(|source| source.video_info.is_none())
            })
    }

    pub(crate) fn start_ai(&mut self, action: Action) -> Task<Message> {
        if self.ai.running() || self.close_requested || self.busy {
            return Task::none();
        }
        let job = match action {
            Action::Search => {
                let query = self.query.trim();
                if !self.catalog.settings.description_search
                    || query.is_empty()
                    || self.viewer.is_some()
                    || self.cloud.open
                {
                    return Task::none();
                }
                let mut documents: BTreeMap<String, Vec<PhotoId>> = BTreeMap::new();
                for photo in &self.library.photos {
                    if !self.photo_in_scope(photo) {
                        continue;
                    }
                    if let Some(labels) = self
                        .catalog
                        .labels_for(photo)
                        .filter(|labels| !labels.is_empty())
                    {
                        documents
                            .entry(labels.join(", "))
                            .or_default()
                            .push(photo.id.clone());
                    }
                }
                if documents.is_empty() {
                    self.notice(
                        "Detect objects on a photo before searching by description.",
                        false,
                    );
                    return Task::none();
                }
                Job::Search {
                    query: query.to_owned(),
                    documents,
                }
            }
            _ if !self.photo_ai_available() => return Task::none(),
            Action::RemoveBackground => return self.update(Message::Dialog(super::Dialog::Cutout)),
            action => {
                let Some(photo) = self.selected_photo() else {
                    return Task::none();
                };
                let Some(source) = self.viewer.as_ref().and_then(|v| v.loaded.clone()) else {
                    return Task::none();
                };
                Job::Photo {
                    source,
                    id: photo.id.clone(),
                    modified_ns: photo.modified_ns,
                    action,
                }
            }
        };
        let Some(window) = self.window else {
            return Task::none();
        };
        self.ai.settings_hint = None;
        self.ai.cancel();
        let generation = self.ai.generation;
        let sandboxed = enzui_iced_core::portal::sandbox::is_sandboxed(
            &enzui_iced_core::portal::sandbox::SandboxEvidence::from_host(),
        );
        let task = if sandboxed {
            let job = enzui_parent_lease::Handoff::new(job);
            let exports = self.parent_exports.dispatcher();
            let workers = self.workers.dispatcher();
            window::run(window, |native| {
                native
                    .window_handle()
                    .ok()
                    .map(|handle| export_parent(&handle.as_raw()))
            })
            .then(move |parent| match parent {
                Some(ParentExport::Ready(handle)) => job.take().map_or_else(Task::none, |job| {
                    run_job(generation, workers.clone(), job, Some(handle), None)
                }),
                Some(ParentExport::NeedsWaylandExport) => {
                    let job = job.clone();
                    let workers = workers.clone();
                    export_parent_task(
                        &exports,
                        generation,
                        window,
                        PortalCancel::new(),
                        Duration::from_secs(3),
                    )
                    .then(move |handoff| {
                        let Some(job) = job.take() else {
                            return Task::none();
                        };
                        match handoff
                            .take()
                            .and_then(|settlement| settlement.into_result().ok())
                        {
                            Some(enzui_iced_wayland::ParentAdoption::Parented {
                                export, ..
                            }) => run_job(
                                generation,
                                workers.clone(),
                                job,
                                Some(export.parent_handle()),
                                Some(export),
                            ),
                            _ => parent_failed(generation),
                        }
                    })
                }
                _ => parent_failed(generation),
            })
        } else {
            run_job(generation, self.workers.dispatcher(), job, None, None)
        };
        let (task, handle) = task.abortable();
        self.ai.task = Some(handle.abort_on_drop());
        task
    }

    pub(crate) fn finish_ai(
        &mut self,
        generation: u64,
        result: Result<Output, Failure>,
    ) -> Task<Message> {
        if self.ai.generation != generation || !self.ai.running() {
            return Task::none();
        }
        self.ai.task = None;
        match result {
            Ok(Output::Labels(id, modified_ns, labels)) if self.catalog_authority.is_some() => {
                let present = self
                    .selected_photo()
                    .is_some_and(|p| p.id == id && p.modified_ns == modified_ns);
                if present {
                    self.catalog.object_labels.insert(
                        id,
                        photos_library::catalog::ObjectLabels {
                            modified_ns,
                            labels,
                        },
                    );
                    self.refresh_projection();
                    return self.changed();
                }
            }
            Ok(Output::Labels(..)) => self.notice("The photo catalog is unavailable.", true),
            Ok(Output::Clipboard(image)) => {
                let generation = self.load_generation;
                return iced::clipboard::write(image).map(move |result| {
                    Message::CopyFinished(
                        generation,
                        result.map_err(crate::services::clipboard_error),
                    )
                });
            }
            Ok(Output::Png(path, png)) => {
                let work = self.workers.submit(generation, move |context| {
                    user_file::save_with(&path, SavePolicy::CreateNew, |output| {
                        for chunk in png.chunks(64 * 1024) {
                            if context.is_cancelled() {
                                return Err(io::Error::from(io::ErrorKind::Interrupted));
                            }
                            output.write_all(chunk)?;
                        }
                        if context.is_cancelled() {
                            return Err(io::Error::from(io::ErrorKind::Interrupted));
                        }
                        Ok(())
                    })
                    .map(|()| Output::Saved(path))
                });
                let (task, handle) = Task::perform(work, move |settled| {
                    Message::AiDone(
                        generation,
                        settled
                            .into_result()
                            .map_err(|error| Failure::Status(error.to_string()))
                            .and_then(|result| {
                                result.map_err(|error| Failure::Status(error.to_string()))
                            }),
                    )
                })
                .abortable();
                self.ai.task = Some(handle.abort_on_drop());
                return task;
            }
            Ok(Output::Saved(path)) => self.notice(format!("Saved {}", path.display()), false),
            Ok(Output::Matches(matches)) => {
                self.ai.matches = Some(matches);
                self.refresh_projection();
                return Task::batch([self.reset_gallery_scroll(), self.schedule_thumbnails()]);
            }
            Err(Failure::Settings(hint)) => self.ai.settings_hint = Some(hint),
            Err(Failure::Status(message)) => self.notice(message, true),
            Err(Failure::Cancelled) => {}
        }
        Task::none()
    }
}

fn parent_failed(generation: u64) -> Task<Message> {
    Task::done(Message::AiDone(
        generation,
        Err(Failure::Status(
            "Could not open the AI permission prompt for this window.".into(),
        )),
    ))
}

fn run_job(
    generation: u64,
    workers: enzui_iced_core::blocking_task::BlockingTaskDispatcher,
    job: Job,
    parent: Option<ParentHandle>,
    parent_export: Option<enzui_iced_wayland::ParentExport>,
) -> Task<Message> {
    Task::perform(
        async move {
            let _parent_export = parent_export;
            let options = || {
                parent.as_ref().map_or_else(Options::new, |parent| {
                    Options::new().parent_window(parent.as_str())
                })
            };
            let client = Client::session().await?;
            match job {
                Job::Photo {
                    source,
                    id,
                    modified_ns,
                    action,
                } => {
                    let detect = matches!(action, Action::Detect);
                    let input = workers
                        .submit(generation, move |_| {
                            let pixels = if detect {
                                &source.proxy
                            } else {
                                &source.pixels
                            };
                            Image::from_pixels(
                                PixelFormat::Rgba8,
                                pixels.width(),
                                pixels.height(),
                                pixels.width() * 4,
                                pixels.as_raw(),
                            )
                        })
                        .await
                        .into_result()
                        .map_err(|error| Failure::Status(error.to_string()))?
                        .map_err(Error::from)?;
                    if matches!(action, Action::Detect) {
                        let result = client
                            .detect(input, options().max_results(64))
                            .await?
                            .result()
                            .await?;
                        let labels = result
                            .objects
                            .into_iter()
                            .map(|object| object.label)
                            .filter(|label| {
                                !label.is_empty()
                                    && label.len() <= 80
                                    && !label.chars().any(char::is_control)
                            })
                            .collect::<BTreeSet<_>>()
                            .into_iter()
                            .collect();
                        return Ok(Output::Labels(id, modified_ns, labels));
                    }
                    let crop = matches!(action, Action::Copy);
                    let mut cutout = client
                        .remove_background(input, options().crop(crop))
                        .await?
                        .result()
                        .await?;
                    if cutout.subject.width == 0 || cutout.subject.height == 0 {
                        return Err(Failure::Status(
                            "No subject was detected in this photo.".into(),
                        ));
                    }
                    workers
                        .submit(generation, move |_| {
                            let png = cutout.cutout_png().map_err(Error::from)?;
                            match action {
                                Action::Save(path) => Ok(Output::Png(path, png.into())),
                                Action::Copy => {
                                    let pixels = image::load_from_memory_with_format(
                                        &png,
                                        image::ImageFormat::Png,
                                    )
                                    .map_err(|_| {
                                        Failure::Status(
                                            "The AI service returned an invalid PNG.".into(),
                                        )
                                    })?
                                    .into_rgba8();
                                    Ok(Output::Clipboard(iced::clipboard::Image {
                                        size: iced::Size::new(pixels.width(), pixels.height()),
                                        rgba: pixels.into_raw().into(),
                                    }))
                                }
                                _ => unreachable!(),
                            }
                        })
                        .await
                        .into_result()
                        .map_err(|error| Failure::Status(error.to_string()))?
                }
                Job::Search { query, documents } => {
                    let needle = client
                        .embed_text(&[&query], options().query())
                        .await?
                        .result()
                        .await?;
                    let Some(query_vector) = needle.vectors.first() else {
                        return Err(Failure::Status(
                            "The AI service returned no search vector.".into(),
                        ));
                    };
                    let entries: Vec<_> = documents.iter().collect();
                    let mut ranked = Vec::new();
                    for chunk in entries.chunks(256) {
                        let texts: Vec<_> = chunk.iter().map(|(label, _)| label.as_str()).collect();
                        let embedded = client
                            .embed_text(&texts, options().output("fd"))
                            .await?
                            .result()
                            .await?;
                        if embedded.space != needle.space
                            || embedded.dimensions != needle.dimensions
                            || embedded.vectors.len() != chunk.len()
                        {
                            return Err(Failure::Status(
                                "The embedding model changed. Search again.".into(),
                            ));
                        }
                        for ((_, ids), vector) in chunk.iter().zip(&embedded.vectors) {
                            let score = vector
                                .iter()
                                .zip(query_vector)
                                .map(|(a, b)| a * b)
                                .sum::<f32>();
                            if score.is_finite() {
                                ranked.extend(ids.iter().map(|id| (id.clone(), score)));
                            }
                        }
                    }
                    ranked.sort_by(|(a_id, a), (b_id, b)| {
                        b.total_cmp(a).then_with(|| a_id.cmp(b_id))
                    });
                    ranked.truncate(50);
                    Ok(Output::Matches(ranked.into_iter().collect()))
                }
            }
        },
        move |result| Message::AiDone(generation, result),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::{dispatch, loaded};

    #[test]
    fn cancelled_detection_cannot_persist_labels_on_the_next_photo() {
        let (mut app, _sandbox) = loaded();
        let photo = app.library.photos[0].clone();
        let replacement = app.library.photos[1].id.clone();
        dispatch(&mut app, Message::Open(photo.id.clone()));
        let (_, handle) = Task::<Message>::none().abortable();
        app.ai.task = Some(handle.abort_on_drop());
        let generation = app.ai.generation;
        dispatch(&mut app, Message::Open(replacement));
        dispatch(
            &mut app,
            Message::AiDone(
                generation,
                Ok(Output::Labels(
                    photo.id,
                    photo.modified_ns,
                    vec!["tabby cat".into()],
                )),
            ),
        );
        assert!(app.catalog.object_labels.is_empty());
    }

    #[test]
    fn missing_model_offers_settings_and_leaves_the_catalog_untouched() {
        let (mut app, _sandbox) = loaded();
        let (_, handle) = Task::<Message>::none().abortable();
        app.ai.task = Some(handle.abort_on_drop());
        let generation = app.ai.generation;
        dispatch(
            &mut app,
            Message::AiDone(
                generation,
                Err(Error::NotInstalled {
                    installable: true,
                    download_bytes: None,
                }
                .into()),
            ),
        );
        assert!(app.ai.settings_hint.is_some());
        assert!(!app.ai.running());
        assert!(app.catalog.object_labels.is_empty());
    }

    #[test]
    fn cutout_publication_keeps_an_existing_destination() {
        let (mut app, sandbox) = loaded();
        let path = sandbox.path().join("existing.png");
        std::fs::write(&path, b"existing").expect("fixture destination");
        let (_, handle) = Task::<Message>::none().abortable();
        app.ai.task = Some(handle.abort_on_drop());
        let generation = app.ai.generation;
        dispatch(
            &mut app,
            Message::AiDone(
                generation,
                Ok(Output::Png(path.clone(), std::sync::Arc::from(&b"new"[..]))),
            ),
        );
        assert_eq!(
            std::fs::read(path).expect("existing destination"),
            b"existing"
        );
        assert!(matches!(app.notice, Some((_, true))));
    }

    #[test]
    fn detected_objects_are_searchable_after_reopening_the_catalog() {
        let (mut app, _sandbox) = loaded();
        let target = app.library.photos[0].clone();
        dispatch(&mut app, Message::Open(target.id.clone()));
        let (_, handle) = Task::<Message>::none().abortable();
        app.ai.task = Some(handle.abort_on_drop());
        let generation = app.ai.generation;
        dispatch(
            &mut app,
            Message::AiDone(
                generation,
                Ok(Output::Labels(
                    target.id.clone(),
                    target.modified_ns,
                    vec!["Tabby cat".into()],
                )),
            ),
        );
        let (mut reopened, startup) = Photos::new_at(app.paths.clone());
        crate::app::tests::settle(&mut reopened, startup);
        assert!(!reopened.catalog.settings.description_search);
        dispatch(&mut reopened, Message::Search("cat".into()));
        let visible = &reopened.library.visible;
        assert_eq!(visible.len(), 1);
        assert_eq!(reopened.library.photos[visible[0]].id, target.id);
        reopened.library.photos[visible[0]].modified_ns += 1;
        reopened.refresh_projection();
        assert!(reopened.library.visible.is_empty());
    }
}
