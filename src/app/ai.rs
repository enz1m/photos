//! On-device AI for the open photo and the library search.
//!
//! Requests go to the system AI service through `enzui-ai`. Each request
//! reports its phase, can be cancelled, and has a time limit; the service
//! frees its slot when the request ends, is cancelled or the app leaves the
//! bus. A busy service is waited out briefly before the request fails with
//! an explanation.

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use enzui_ai::{Client, Error, Image, Options, PixelFormat, Rect};
use enzui_iced_core::localization::text;
use enzui_iced_core::portal::cancel::PortalCancel;
use enzui_iced_core::portal::parent::ParentHandle;
use enzui_iced_core::user_file::{self, SavePolicy};
use enzui_iced_widgets::portal_parent::{ParentExport, export_parent, export_parent_task};
use iced::{Task, window};
use image::RgbaImage;
use photos_library::catalog::PhotoId;
use photos_library::edit::EditRecipe;

use super::{Message, Photos};
use crate::services::ai_mask::{self, Selection};

/// Longest a request may run once it is allowed to start.
const IMAGE_TIMEOUT: Duration = Duration::from_secs(90);
/// How long a busy service is waited for before giving up.
const BUSY_PATIENCE: Duration = Duration::from_secs(40);
/// Objects with lower detection confidence are not offered.
const MIN_OBJECT_CONFIDENCE: f64 = 0.35;
/// Outlines may extend this fraction beyond the object's detection box.
const OBJECT_MARGIN: f32 = 0.08;
/// Outline reveal animation.
pub(crate) const REVEAL: Duration = Duration::from_millis(1400);

/// A photo tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tool {
    Subject,
    Objects,
    Text,
}

#[derive(Debug, Clone)]
pub(crate) enum Action {
    /// Runs a tool on the open photo.
    Run(Tool),
    /// Selects a found object and refines its outline.
    SelectObject(usize),
    /// Selects whatever is at a normalized point on the photo.
    Pick([f32; 2]),
    /// Copies the selection as a transparent image, selecting the subject first if needed.
    Copy,
    /// Saves the selection as a transparent PNG, selecting the subject first if needed.
    Save(PathBuf),
    /// Copies the recognized text.
    CopyText,
    /// Selects a recognized line, or clears the line selection.
    SelectLine(Option<usize>),
    /// Hides the results on the photo.
    Clear,
    /// Opens or closes the tools panel.
    Panel(bool),
    /// Searches the library by description.
    Search,
}

/// What the open photo's results belong to.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Key {
    pub id: PhotoId,
    pub modified_ns: u128,
    pub recipe: EditRecipe,
}

/// The pixels the tools ran on: the photo as displayed, with its edits.
#[derive(Debug, Clone)]
pub(crate) struct Input(Arc<RgbaImage>);

impl Input {
    pub fn pixels(&self) -> &RgbaImage {
        &self.0
    }
}

/// A found object in normalized image coordinates.
#[derive(Debug, Clone)]
pub(crate) struct Object {
    pub label: String,
    /// x, y, width, height in 0..1.
    pub rect: [f32; 4],
}

const OBJECT_NAMES: [&str; 80] = [
    "person",
    "bicycle",
    "car",
    "motorcycle",
    "airplane",
    "bus",
    "train",
    "truck",
    "boat",
    "traffic-light",
    "fire-hydrant",
    "stop-sign",
    "parking-meter",
    "bench",
    "bird",
    "cat",
    "dog",
    "horse",
    "sheep",
    "cow",
    "elephant",
    "bear",
    "zebra",
    "giraffe",
    "backpack",
    "umbrella",
    "handbag",
    "tie",
    "suitcase",
    "frisbee",
    "skis",
    "snowboard",
    "sports-ball",
    "kite",
    "baseball-bat",
    "baseball-glove",
    "skateboard",
    "surfboard",
    "tennis-racket",
    "bottle",
    "wine-glass",
    "cup",
    "fork",
    "knife",
    "spoon",
    "bowl",
    "banana",
    "apple",
    "sandwich",
    "orange",
    "broccoli",
    "carrot",
    "hot-dog",
    "pizza",
    "donut",
    "cake",
    "chair",
    "couch",
    "potted-plant",
    "bed",
    "dining-table",
    "toilet",
    "tv",
    "laptop",
    "mouse",
    "remote",
    "keyboard",
    "cell-phone",
    "microwave",
    "oven",
    "toaster",
    "sink",
    "refrigerator",
    "book",
    "clock",
    "vase",
    "scissors",
    "teddy-bear",
    "hair-drier",
    "toothbrush",
];

/// An object label as shown: the localized class name, or the label with a
/// capital first letter when the class is not known.
pub(crate) fn display_label(label: &str) -> String {
    let slug = match label.trim().to_lowercase().as_str() {
        "aeroplane" => "airplane".to_owned(),
        "motorbike" => "motorcycle".to_owned(),
        "sofa" => "couch".to_owned(),
        "pottedplant" => "potted-plant".to_owned(),
        "diningtable" => "dining-table".to_owned(),
        "tvmonitor" | "tv monitor" => "tv".to_owned(),
        "hair dryer" => "hair-drier".to_owned(),
        "cellphone" => "cell-phone".to_owned(),
        other => other.replace(' ', "-"),
    };
    if OBJECT_NAMES.contains(&slug.as_str()) {
        return text(&format!("photos-object-{slug}"));
    }
    let mut chars = label.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// A recognized line in normalized image coordinates.
#[derive(Debug, Clone)]
pub(crate) struct Line {
    pub text: String,
    pub rect: [f32; 4],
}

/// What is highlighted on the photo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Focus {
    None,
    Subject,
    Object(usize),
    Text,
}

/// Results for the open photo.
pub(crate) struct Session {
    pub key: Key,
    pub input: Option<Input>,
    pub subject: Option<Selection>,
    pub no_subject: bool,
    pub objects: Option<Vec<Object>>,
    pub object_masks: BTreeMap<usize, Selection>,
    pub lines: Option<Vec<Line>>,
    pub text: iced::widget::text_editor::Content,
    pub selected_line: Option<usize>,
    pub focus: Focus,
}

impl Session {
    fn new(key: Key) -> Self {
        Self {
            key,
            input: None,
            subject: None,
            no_subject: false,
            objects: None,
            object_masks: BTreeMap::new(),
            lines: None,
            text: iced::widget::text_editor::Content::new(),
            selected_line: None,
            focus: Focus::None,
        }
    }

    /// The highlighted selection that can be copied or saved.
    pub fn selection(&self) -> Option<&Selection> {
        match self.focus {
            Focus::Subject => self.subject.as_ref(),
            Focus::Object(index) => self.object_masks.get(&index),
            Focus::None | Focus::Text => None,
        }
    }
}

/// A request's progress, shown in the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Starting,
    Permission,
    Loading,
    Working,
    Waiting,
}

/// What is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Work {
    Tool(Tool),
    Object(usize),
    Pick,
    Export,
    Search,
}

impl Work {
    fn settings_uri(self) -> &'static str {
        match self {
            Self::Object(_) | Self::Pick => "enzui-settings:section/ai/object-selection",
            Self::Tool(Tool::Subject) => "enzui-settings:section/ai/background-removal",
            Self::Tool(Tool::Objects) => "enzui-settings:section/ai/object-detection",
            Self::Tool(Tool::Text) => "enzui-settings:section/ai/ocr",
            Self::Search => "enzui-settings:section/ai/embeddings",
            Self::Export => "enzui-settings:ai/services",
        }
    }
}

/// Why a request did not finish.
#[derive(Debug, Clone)]
pub(crate) enum Failure {
    /// Fixable in Settings: the message id.
    Settings(&'static str),
    /// A model of this many bytes can be downloaded in Settings.
    Install(u64),
    /// A message id.
    Message(&'static str),
    /// The service stayed busy, most likely for lack of free memory.
    Busy,
    /// The service failed.
    Service(String),
    /// A local failure, already localized.
    Status(String),
    Cancelled,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        match error {
            Error::NotInstalled {
                installable: true,
                download_bytes: Some(bytes),
            } => Self::Install(bytes),
            Error::NotInstalled { .. } => Self::Settings("photos-ai-model-missing"),
            Error::Disabled => Self::Settings("photos-ai-disabled"),
            Error::Unavailable => Self::Settings("photos-ai-unavailable"),
            Error::Busy { .. } => Self::Busy,
            Error::Denied => Self::Message("photos-ai-denied"),
            Error::Cancelled => Self::Cancelled,
            Error::TooLarge(_) => Self::Message("photos-ai-too-large"),
            error => Self::Service(error.to_string()),
        }
    }
}

impl Failure {
    /// The localized explanation.
    pub fn message(&self) -> String {
        match self {
            Self::Settings(id) | Self::Message(id) => text(id),
            Self::Install(bytes) => enzui_iced_core::localized!(
                "photos-ai-model-download",
                "size" => format!("{:.0} MB", (*bytes as f64 / 1_000_000.0).max(1.0)),
            ),
            Self::Busy => text("photos-ai-busy"),
            Self::Service(error) => {
                enzui_iced_core::localized!("photos-ai-failed", "error" => error.clone())
            }
            Self::Status(message) => message.clone(),
            Self::Cancelled => String::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum Output {
    Subject(Key, Input, Option<Selection>),
    Objects(Key, Input, Vec<Object>),
    ObjectOutline(Key, usize, Option<Selection>),
    Picked(Key, Option<Selection>),
    Text(Key, Input, Vec<Line>),
    Clipboard(iced::clipboard::Image),
    Png(PathBuf, Arc<[u8]>),
    Saved(PathBuf),
    Matches(BTreeMap<PhotoId, f32>),
}

/// What to do once the subject is selected.
#[derive(Debug, Clone)]
enum FollowUp {
    Copy,
    Save(PathBuf),
}

#[derive(Default)]
pub(crate) struct State {
    generation: u64,
    task: Option<iced::task::Handle>,
    pub work: Option<Work>,
    pub phase: Option<Phase>,
    pub failure: Option<(Work, Failure)>,
    pub settings_hint: Option<&'static str>,
    pub matches: Option<BTreeMap<PhotoId, f32>>,
    pub session: Option<Session>,
    pub panel: bool,
    /// When the current outline started revealing.
    pub revealed: Option<Instant>,
    follow_up: Option<FollowUp>,
}

impl State {
    pub fn running(&self) -> bool {
        self.task.is_some()
    }

    /// Stops the running request. Dropping the task cancels it in the service.
    pub fn cancel(&mut self) {
        self.task = None;
        self.work = None;
        self.phase = None;
        self.follow_up = None;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Forgets the open photo's results.
    pub fn retire(&mut self) {
        self.cancel();
        self.session = None;
        self.failure = None;
        self.revealed = None;
    }

    /// The session for `key`, if it is current.
    pub fn session_for(&self, key: &Key) -> Option<&Session> {
        self.session.as_ref().filter(|session| &session.key == key)
    }

    /// Whether the outline reveal is still animating.
    pub fn animating(&self, now: Instant) -> bool {
        self.revealed
            .is_some_and(|started| now.saturating_duration_since(started) < REVEAL)
    }
}

/// What to outline.
#[derive(Debug, Clone, Copy)]
enum Target {
    /// A found object and its normalized box.
    Object(usize, [f32; 4]),
    /// A normalized point on the photo.
    Point([f32; 2]),
}

enum Job {
    Tool {
        tool: Tool,
        key: Key,
        source: Arc<crate::services::LoadedPhoto>,
        input: Option<Input>,
    },
    Outline {
        key: Key,
        target: Target,
        input: Input,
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
        let uri = self
            .ai
            .failure
            .as_ref()
            .map_or("enzui-settings:ai/services", |(work, _)| {
                work.settings_uri()
            });
        let workers = self.workers.dispatcher();
        window::request_activation_token(window).then(move |token| {
            let token = token.ok().map(window::ActivationToken::into_raw);
            let work = workers.submit(0, move |_| {
                ApplicationService::activate_installed(
                    "dev.enzui.Settings",
                    &ApplicationIntent::Open(vec![uri.into()]),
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
                    && viewer.video_editor.is_none()
                    && viewer.stream.is_none()
                    && viewer
                        .loaded
                        .as_ref()
                        .is_some_and(|source| source.video_info.is_none())
            })
    }

    /// The key of the open photo as displayed.
    pub(crate) fn ai_key(&self) -> Option<Key> {
        let viewer = self.viewer.as_ref()?;
        let photo = self.selected_photo()?;
        Some(Key {
            id: photo.id.clone(),
            modified_ns: photo.modified_ns,
            recipe: viewer.recipe.clone(),
        })
    }

    /// The current photo's session, if its results still match what is shown.
    pub(crate) fn ai_session(&self) -> Option<&Session> {
        self.ai_key().and_then(|key| self.ai.session_for(&key))
    }

    fn ai_session_mut(&mut self) -> Option<&mut Session> {
        let key = self.ai_key()?;
        self.ai
            .session
            .as_mut()
            .filter(|session| session.key == key)
    }

    fn ensure_session(&mut self, key: &Key) {
        if self.ai.session.as_ref().is_none_or(|s| &s.key != key) {
            self.ai.session = Some(Session::new(key.clone()));
        }
    }

    pub(crate) fn start_ai(&mut self, action: Action) -> Task<Message> {
        if self.close_requested {
            return Task::none();
        }
        match action {
            Action::Panel(open) => {
                self.ai.panel = open;
                if open && let Some(viewer) = self.viewer.as_mut() {
                    viewer.info = false;
                }
                return Task::none();
            }
            Action::Clear => {
                if let Some(session) = self.ai_session_mut() {
                    session.focus = Focus::None;
                    session.selected_line = None;
                }
                self.ai.revealed = None;
                return Task::none();
            }
            Action::SelectLine(line) => {
                if let Some(session) = self.ai_session_mut() {
                    session.selected_line =
                        line.filter(|i| session.lines.as_ref().is_some_and(|l| *i < l.len()));
                    session.focus = Focus::Text;
                }
                return Task::none();
            }
            Action::CopyText => {
                let Some(session) = self.ai_session() else {
                    return Task::none();
                };
                let Some(lines) = session.lines.as_ref() else {
                    return Task::none();
                };
                let selected = session.text.selection().filter(|s| !s.trim().is_empty());
                let copied = selected.unwrap_or_else(|| match session.selected_line {
                    Some(index) => lines.get(index).map(|l| l.text.clone()).unwrap_or_default(),
                    None => lines
                        .iter()
                        .map(|l| l.text.as_str())
                        .collect::<Vec<_>>()
                        .join("\n"),
                });
                if copied.is_empty() {
                    return Task::none();
                }
                return iced::clipboard::write(copied).map(|result| {
                    Message::AiCopied(
                        "photos-ai-text-copied",
                        result.map_err(crate::services::clipboard_error),
                    )
                });
            }
            _ => {}
        }
        if self.ai.running() || self.busy {
            return Task::none();
        }
        let (work, job) = match action {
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
                for photo in self.library.photos.iter() {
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
                    self.notice(text("photos-ai-detect-first"), false);
                    return Task::none();
                }
                (
                    Work::Search,
                    Job::Search {
                        query: query.to_owned(),
                        documents,
                    },
                )
            }
            _ if !self.photo_ai_available() => return Task::none(),
            Action::Copy | Action::Save(_) => {
                let selection = self.ai_session().and_then(|session| {
                    Some((session.selection()?.clone(), session.input.clone()?))
                });
                let follow_up = match action {
                    Action::Save(path) => FollowUp::Save(path),
                    _ => FollowUp::Copy,
                };
                if let Some((selection, input)) = selection {
                    return self.export_selection(selection, input, follow_up);
                }
                let task = self.start_ai(Action::Run(Tool::Subject));
                if self.ai.running() {
                    self.ai.follow_up = Some(follow_up);
                }
                return task;
            }
            Action::SelectObject(index) => {
                let Some(session) = self.ai_session_mut() else {
                    return Task::none();
                };
                let Some(object) = session.objects.as_ref().and_then(|o| o.get(index)) else {
                    return Task::none();
                };
                let rect = object.rect;
                session.focus = Focus::Object(index);
                if session.object_masks.contains_key(&index) {
                    self.ai.revealed = Some(Instant::now());
                    return Task::none();
                }
                let Some(input) = session.input.clone() else {
                    return Task::none();
                };
                let key = session.key.clone();
                (
                    Work::Object(index),
                    Job::Outline {
                        key,
                        target: Target::Object(index, rect),
                        input,
                    },
                )
            }
            Action::Pick(point) => {
                let Some(session) = self.ai_session() else {
                    return Task::none();
                };
                let Some(input) = session.input.clone() else {
                    return Task::none();
                };
                (
                    Work::Pick,
                    Job::Outline {
                        key: session.key.clone(),
                        target: Target::Point(point),
                        input,
                    },
                )
            }
            Action::Run(tool) => {
                let Some(key) = self.ai_key() else {
                    return Task::none();
                };
                let Some(source) = self.viewer.as_ref().and_then(|v| v.loaded.clone()) else {
                    return Task::none();
                };
                self.ensure_session(&key);
                let session = self.ai.session.as_mut().expect("session");
                // Results already on hand are shown again instead of recomputed.
                match tool {
                    Tool::Subject if session.subject.is_some() => {
                        session.focus = Focus::Subject;
                        self.ai.revealed = Some(Instant::now());
                        return Task::none();
                    }
                    Tool::Objects if session.objects.is_some() => {
                        session.focus = Focus::None;
                        self.ai.revealed = Some(Instant::now());
                        return Task::none();
                    }
                    Tool::Text if session.lines.is_some() => {
                        session.focus = Focus::Text;
                        return Task::none();
                    }
                    _ => {}
                }
                let input = session.input.clone();
                (
                    Work::Tool(tool),
                    Job::Tool {
                        tool,
                        key,
                        source,
                        input,
                    },
                )
            }
            Action::Panel(_) | Action::Clear | Action::SelectLine(_) | Action::CopyText => {
                return Task::none();
            }
        };
        let Some(window) = self.window else {
            return Task::none();
        };
        self.ai.settings_hint = None;
        self.ai.failure = None;
        self.ai.cancel();
        self.ai.work = Some(work);
        self.ai.phase = Some(Phase::Starting);
        if !matches!(work, Work::Search) {
            self.ai.panel = true;
            if let Some(viewer) = self.viewer.as_mut() {
                viewer.info = false;
            }
        }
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

    fn export_selection(
        &mut self,
        selection: Selection,
        input: Input,
        follow_up: FollowUp,
    ) -> Task<Message> {
        if self.ai.running() {
            return Task::none();
        }
        self.ai.cancel();
        self.ai.work = Some(Work::Export);
        self.ai.phase = Some(Phase::Working);
        let generation = self.ai.generation;
        let work = self.workers.submit(generation, move |context| {
            if context.is_cancelled() {
                return Err(Failure::Cancelled);
            }
            match follow_up {
                FollowUp::Copy => {
                    let image = ai_mask::cutout(input.pixels(), &selection);
                    Ok(Output::Clipboard(iced::clipboard::Image {
                        size: iced::Size::new(image.width(), image.height()),
                        rgba: image.into_raw().into(),
                    }))
                }
                FollowUp::Save(path) => ai_mask::cutout_png(input.pixels(), &selection)
                    .map(|png| Output::Png(path, png.into()))
                    .map_err(|_| Failure::Message("photos-ai-invalid-png")),
            }
        });
        let (task, handle) = Task::perform(work, move |settled| {
            Message::AiDone(
                generation,
                settled
                    .into_result()
                    .map_err(|error| Failure::Status(error.to_string()))
                    .and_then(|result| result),
            )
        })
        .abortable();
        self.ai.task = Some(handle.abort_on_drop());
        task
    }

    pub(crate) fn ai_progress(&mut self, generation: u64, phase: Phase) {
        if self.ai.generation == generation && self.ai.running() {
            self.ai.phase = Some(phase);
        }
    }

    pub(crate) fn ai_text_action(&mut self, action: iced::widget::text_editor::Action) {
        // The recognized text can be selected and copied, not edited.
        if action.is_edit() {
            return;
        }
        if let Some(session) = self.ai_session_mut() {
            session.text.perform(action);
        }
    }

    pub(crate) fn finish_ai(
        &mut self,
        generation: u64,
        result: Result<Output, Failure>,
    ) -> Task<Message> {
        if self.ai.generation != generation || !self.ai.running() {
            return Task::none();
        }
        let work = self.ai.work.take();
        self.ai.task = None;
        self.ai.phase = None;
        let follow_up = self.ai.follow_up.take();
        let current = self.ai_key();
        match result {
            Ok(Output::Subject(key, input, selection)) if current.as_ref() == Some(&key) => {
                self.ensure_session(&key);
                let session = self.ai.session.as_mut().expect("session");
                session.input = Some(input.clone());
                session.no_subject = selection.is_none();
                session.subject = selection.clone();
                session.focus = if selection.is_some() {
                    Focus::Subject
                } else {
                    Focus::None
                };
                self.ai.revealed = selection.is_some().then(Instant::now);
                match (selection, follow_up) {
                    (Some(selection), Some(follow_up)) => {
                        return self.export_selection(selection, input, follow_up);
                    }
                    (None, _) => {
                        self.ai.failure = Some((
                            Work::Tool(Tool::Subject),
                            Failure::Message("photos-ai-no-subject"),
                        ));
                    }
                    _ => {}
                }
            }
            Ok(Output::Objects(key, input, objects)) if current.as_ref() == Some(&key) => {
                self.ensure_session(&key);
                let labels: Vec<String> = objects
                    .iter()
                    .map(|object| object.label.clone())
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect();
                let session = self.ai.session.as_mut().expect("session");
                session.input = Some(input);
                session.objects = Some(objects);
                session.object_masks.clear();
                session.focus = Focus::None;
                self.ai.revealed = Some(Instant::now());
                // Labels feed the library's description search.
                if self.catalog_authority.is_some() {
                    self.catalog.object_labels.insert(
                        key.id,
                        photos_library::catalog::ObjectLabels {
                            modified_ns: key.modified_ns,
                            labels,
                        },
                    );
                    self.refresh_projection();
                    return self.changed();
                }
            }
            Ok(Output::ObjectOutline(key, index, selection)) if current.as_ref() == Some(&key) => {
                if let Some(session) = self.ai.session.as_mut().filter(|s| s.key == key) {
                    match selection {
                        Some(selection) => {
                            session.object_masks.insert(index, selection);
                            if session.focus == Focus::Object(index) {
                                self.ai.revealed = Some(Instant::now());
                            }
                        }
                        None => {
                            self.ai.failure = Some((
                                Work::Object(index),
                                Failure::Message("photos-ai-no-outline"),
                            ));
                        }
                    }
                }
            }
            Ok(Output::Picked(key, selection)) if current.as_ref() == Some(&key) => {
                let picked = text("photos-ai-picked");
                if let Some(session) = self.ai.session.as_mut().filter(|s| s.key == key) {
                    match selection {
                        Some(selection) => {
                            let (w, h) = selection.matte.dimensions();
                            let (x, y, bw, bh) = selection.bounds;
                            let rect = [
                                x as f32 / w.max(1) as f32,
                                y as f32 / h.max(1) as f32,
                                bw as f32 / w.max(1) as f32,
                                bh as f32 / h.max(1) as f32,
                            ];
                            let objects = session.objects.get_or_insert_with(Vec::new);
                            objects.push(Object {
                                label: picked,
                                rect,
                            });
                            let index = objects.len() - 1;
                            session.object_masks.insert(index, selection);
                            session.focus = Focus::Object(index);
                            self.ai.revealed = Some(Instant::now());
                        }
                        None => {
                            self.ai.failure =
                                Some((Work::Pick, Failure::Message("photos-ai-no-outline")));
                        }
                    }
                }
            }
            Ok(Output::Text(key, input, lines)) if current.as_ref() == Some(&key) => {
                self.ensure_session(&key);
                let session = self.ai.session.as_mut().expect("session");
                session.input = Some(input);
                session.text = iced::widget::text_editor::Content::with_text(
                    &lines
                        .iter()
                        .map(|line| line.text.as_str())
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
                session.lines = Some(lines);
                session.selected_line = None;
                session.focus = Focus::Text;
            }
            Ok(
                Output::Subject(..)
                | Output::Objects(..)
                | Output::ObjectOutline(..)
                | Output::Picked(..)
                | Output::Text(..),
            ) => {}
            Ok(Output::Clipboard(image)) => {
                return iced::clipboard::write(image).map(|result| {
                    Message::AiCopied(
                        "photos-ai-subject-copied",
                        result.map_err(crate::services::clipboard_error),
                    )
                });
            }
            Ok(Output::Png(path, png)) => {
                self.ai.work = Some(Work::Export);
                self.ai.phase = Some(Phase::Working);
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
            Ok(Output::Saved(path)) => self.notice(
                enzui_iced_core::localized!(
                    "photos-ai-saved",
                    "path" => path.to_string_lossy(),
                ),
                false,
            ),
            Ok(Output::Matches(matches)) => {
                self.ai.matches = Some(matches);
                self.refresh_projection();
                return Task::batch([self.reset_gallery_scroll(), self.schedule_thumbnails()]);
            }
            Err(Failure::Cancelled) => {}
            Err(failure) => {
                let work = work.unwrap_or(Work::Export);
                match &failure {
                    Failure::Settings(hint) => self.ai.settings_hint = Some(*hint),
                    Failure::Install(_) => self.ai.settings_hint = Some("photos-ai-model-missing"),
                    _ => {}
                }
                if matches!(work, Work::Search | Work::Export) {
                    self.notice(failure.message(), true);
                } else {
                    self.ai.failure = Some((work, failure));
                }
            }
        }
        Task::none()
    }
}

fn parent_failed(generation: u64) -> Task<Message> {
    Task::done(Message::AiDone(
        generation,
        Err(Failure::Message("photos-ai-prompt-failed")),
    ))
}

/// Normalizes a rectangle in `width`×`height` pixels.
fn normalized(rect: Rect, width: u32, height: u32) -> [f32; 4] {
    let (w, h) = (width.max(1) as f32, height.max(1) as f32);
    let x = (rect.x.max(0) as f32 / w).clamp(0.0, 1.0);
    let y = (rect.y.max(0) as f32 / h).clamp(0.0, 1.0);
    [
        x,
        y,
        (rect.width.max(0) as f32 / w).clamp(0.0, 1.0 - x),
        (rect.height.max(0) as f32 / h).clamp(0.0, 1.0 - y),
    ]
}

/// The pixel region for a normalized object box, widened by `margin` of its size.
pub(crate) fn object_region(
    rect: [f32; 4],
    width: u32,
    height: u32,
    margin: f32,
) -> (u32, u32, u32, u32) {
    let [x, y, w, h] = rect;
    let (mx, my) = (w * margin, h * margin);
    let x0 = ((x - mx).max(0.0) * width as f32).floor() as u32;
    let y0 = ((y - my).max(0.0) * height as f32).floor() as u32;
    let x1 = ((x + w + mx).min(1.0) * width as f32).ceil() as u32;
    let y1 = ((y + h + my).min(1.0) * height as f32).ceil() as u32;
    let x0 = x0.min(width.saturating_sub(1));
    let y0 = y0.min(height.saturating_sub(1));
    (
        x0,
        y0,
        x1.clamp(x0 + 1, width.max(x0 + 1)) - x0,
        y1.clamp(y0 + 1, height.max(y0 + 1)) - y0,
    )
}

fn overlap(a: [f32; 4], b: [f32; 4]) -> f32 {
    let w = (a[0] + a[2]).min(b[0] + b[2]) - a[0].max(b[0]);
    let h = (a[1] + a[3]).min(b[1] + b[3]) - a[1].max(b[1]);
    let inter = w.max(0.0) * h.max(0.0);
    let union = a[2] * a[3] + b[2] * b[3] - inter;
    if union > 0.0 { inter / union } else { 0.0 }
}

/// One entry per object: detectors can report one box under several labels.
/// The most confident label wins; on a near tie a label not yet shown wins.
fn distinct(mut found: Vec<(Object, f64)>) -> Vec<Object> {
    found.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut kept: Vec<(Object, f64)> = Vec::new();
    for (object, confidence) in found {
        match kept
            .iter()
            .position(|(other, _)| overlap(other.rect, object.rect) > 0.7)
        {
            None => kept.push((object, confidence)),
            Some(i) => {
                let tie = (kept[i].1 - confidence).abs() < 0.02;
                let shown = |label: &str| {
                    kept.iter()
                        .enumerate()
                        .any(|(j, (o, _))| j != i && o.label == label)
                };
                if tie && shown(&kept[i].0.label) && !shown(&object.label) {
                    kept[i] = (object, confidence);
                }
            }
        }
    }
    kept.into_iter().map(|(object, _)| object).collect()
}

/// Adds the segmentation prompt for `target` in `width`×`height` pixels.
fn prompt(options: Options, target: Target, width: u32, height: u32) -> Options {
    match target {
        Target::Object(_, rect) => {
            let (x, y, w, h) = object_region(rect, width, height, 0.0);
            options.boxes(&[Rect {
                x: x as i32,
                y: y as i32,
                width: w as i32,
                height: h as i32,
            }])
        }
        Target::Point([x, y]) => options.points(&[(
            ((x * width as f32) as i32).clamp(0, width as i32 - 1),
            ((y * height as f32) as i32).clamp(0, height as i32 - 1),
        )]),
    }
}

fn image_of(pixels: &RgbaImage) -> Result<Image, Error> {
    Image::from_pixels(
        PixelFormat::Rgba8,
        pixels.width(),
        pixels.height(),
        pixels.width() * 4,
        pixels.as_raw(),
    )
    .map_err(Error::from)
}

type Progress = iced::futures::channel::mpsc::Sender<Message>;

fn report(progress: &mut Progress, generation: u64, phase: Phase) {
    let _ = progress.try_send(Message::AiProgress(generation, phase));
}

/// Waits for a request's result, reporting its phases.
async fn finish<T>(
    mut pending: enzui_ai::Pending<T>,
    progress: &mut Progress,
    generation: u64,
) -> Result<T, Error> {
    loop {
        match pending.next_event().await {
            enzui_ai::Event::Progress(update) => {
                let phase = match update.phase.as_str() {
                    "consent" => Phase::Permission,
                    "loading" => Phase::Loading,
                    "running" => Phase::Working,
                    _ => continue,
                };
                report(progress, generation, phase);
            }
            enzui_ai::Event::Done(result) => return result,
        }
    }
}

/// Retries a refused request while the service is briefly busy.
async fn patiently<T, F, Fut>(
    progress: &mut Progress,
    generation: u64,
    mut attempt: F,
) -> Result<T, Failure>
where
    F: FnMut(Progress) -> Fut,
    Fut: std::future::Future<Output = Result<T, Error>>,
{
    let started = Instant::now();
    loop {
        match attempt(progress.clone()).await {
            Err(Error::Busy { retry_after }) => {
                let pause = retry_after.clamp(Duration::from_millis(500), Duration::from_secs(5));
                if started.elapsed() + pause > BUSY_PATIENCE {
                    return Err(Failure::Busy);
                }
                report(progress, generation, Phase::Waiting);
                tokio::time::sleep(pause).await;
            }
            result => return result.map_err(Failure::from),
        }
    }
}

async fn render_input(
    workers: &enzui_iced_core::blocking_task::BlockingTaskDispatcher,
    generation: u64,
    source: Arc<crate::services::LoadedPhoto>,
    recipe: EditRecipe,
) -> Result<Input, Failure> {
    workers
        .submit(generation, move |context| {
            let original = source
                .pixels
                .full(|| context.is_cancelled())
                .map_err(|error| Failure::Status(error.to_string()))?;
            if recipe == EditRecipe::default() {
                Ok(Input(Arc::new(original.into_owned())))
            } else {
                recipe
                    .apply(&original)
                    .map(|pixels| Input(Arc::new(pixels)))
                    .map_err(|error| Failure::Status(error.to_string()))
            }
        })
        .await
        .into_result()
        .map_err(|error| Failure::Status(error.to_string()))?
}

/// A smaller copy for detection, which works on a fixed low resolution.
fn proxy(pixels: &RgbaImage) -> RgbaImage {
    let longest = pixels.width().max(pixels.height());
    if longest <= 1280 {
        return pixels.clone();
    }
    let scale = 1280.0 / longest as f32;
    image::imageops::resize(
        pixels,
        ((pixels.width() as f32 * scale).round() as u32).max(1),
        ((pixels.height() as f32 * scale).round() as u32).max(1),
        image::imageops::FilterType::Triangle,
    )
}

fn run_job(
    generation: u64,
    workers: enzui_iced_core::blocking_task::BlockingTaskDispatcher,
    job: Job,
    parent: Option<ParentHandle>,
    parent_export: Option<enzui_iced_wayland::ParentExport>,
) -> Task<Message> {
    Task::stream(iced::stream::channel(
        16,
        async move |mut progress: Progress| {
            let _parent_export = parent_export;
            let result = run(generation, &workers, job, parent, &mut progress).await;
            let _ = progress.try_send(Message::AiDone(generation, result));
        },
    ))
}

async fn run(
    generation: u64,
    workers: &enzui_iced_core::blocking_task::BlockingTaskDispatcher,
    job: Job,
    parent: Option<ParentHandle>,
    progress: &mut Progress,
) -> Result<Output, Failure> {
    let options = || {
        parent
            .as_ref()
            .map_or_else(Options::new, |parent| {
                Options::new().parent_window(parent.as_str())
            })
            .timeout(IMAGE_TIMEOUT)
    };
    let client = Client::session().await?;
    match job {
        Job::Tool {
            tool,
            key,
            source,
            input,
        } => {
            let input = match input {
                Some(input) => input,
                None => render_input(workers, generation, source, key.recipe.clone()).await?,
            };
            match tool {
                Tool::Subject => {
                    let pixels = input.0.clone();
                    let matte = patiently(progress, generation, |mut progress| {
                        let client = &client;
                        let pixels = pixels.clone();
                        let options = options().output("mask");
                        async move {
                            let image = image_of(&pixels)?;
                            let mut cutout = finish(
                                client.remove_background(image, options).await?,
                                &mut progress,
                                generation,
                            )
                            .await?;
                            Ok(cutout.mask_png())
                        }
                    })
                    .await?
                    .map_err(|_| Failure::Message("photos-ai-invalid-png"))?;
                    let (width, height) = input.0.dimensions();
                    let selection = workers
                        .submit(generation, move |_| {
                            ai_mask::decode_matte(&matte, width, height, None)
                                .map(ai_mask::selection)
                                .map_err(|_| Failure::Message("photos-ai-invalid-png"))
                        })
                        .await
                        .into_result()
                        .map_err(|error| Failure::Status(error.to_string()))??;
                    Ok(Output::Subject(key, input, selection))
                }
                Tool::Objects => {
                    let small = Arc::new(proxy(input.pixels()));
                    let found = patiently(progress, generation, |mut progress| {
                        let client = &client;
                        let small = small.clone();
                        let options = options().max_results(32);
                        async move {
                            let image = image_of(&small)?;
                            finish(
                                client.detect(image, options).await?,
                                &mut progress,
                                generation,
                            )
                            .await
                        }
                    })
                    .await?;
                    let (width, height) = small.dimensions();
                    let found: Vec<(Object, f64)> = found
                        .objects
                        .into_iter()
                        .filter(|object| {
                            object.confidence >= MIN_OBJECT_CONFIDENCE
                                && !object.label.is_empty()
                                && object.label.len() <= 80
                                && !object.label.chars().any(char::is_control)
                                && object.rect.width > 0
                                && object.rect.height > 0
                        })
                        .map(|object| {
                            (
                                Object {
                                    label: object.label,
                                    rect: normalized(object.rect, width, height),
                                },
                                object.confidence,
                            )
                        })
                        .collect();
                    let mut objects = distinct(found);
                    // Largest objects first: they are usually what the photo is about.
                    objects.sort_by(|a, b| {
                        (b.rect[2] * b.rect[3]).total_cmp(&(a.rect[2] * a.rect[3]))
                    });
                    objects.truncate(12);
                    Ok(Output::Objects(key, input, objects))
                }
                Tool::Text => {
                    let pixels = input.0.clone();
                    let page = patiently(progress, generation, |mut progress| {
                        let client = &client;
                        let pixels = pixels.clone();
                        let options = options();
                        async move {
                            let image = image_of(&pixels)?;
                            finish(client.ocr(image, options).await?, &mut progress, generation)
                                .await
                        }
                    })
                    .await?;
                    let (width, height) = (page.width.max(1), page.height.max(1));
                    let lines = page
                        .lines
                        .into_iter()
                        .filter(|line| !line.text.trim().is_empty())
                        .map(|line| Line {
                            rect: normalized(line.rect, width, height),
                            text: line.text.chars().filter(|c| !c.is_control()).collect(),
                        })
                        .collect();
                    Ok(Output::Text(key, input, lines))
                }
            }
        }
        Job::Outline { key, target, input } => {
            let (width, height) = input.0.dimensions();
            let pixels = input.0.clone();
            let mask = patiently(progress, generation, |mut progress| {
                let client = &client;
                let pixels = pixels.clone();
                let options = prompt(options(), target, width, height);
                async move {
                    let image = image_of(&pixels)?;
                    let mut selection = finish(
                        client.segment(image, options).await?,
                        &mut progress,
                        generation,
                    )
                    .await?;
                    Ok(selection.mask_png())
                }
            })
            .await?
            .map_err(|_| Failure::Message("photos-ai-invalid-png"))?;
            let selection = workers
                .submit(generation, move |_| {
                    let mut matte = ai_mask::decode_matte(&mask, width, height, None)
                        .map_err(|_| Failure::Message("photos-ai-invalid-png"))?;
                    if let Target::Object(_, rect) = target {
                        // Keep stray pixels of neighbouring objects out of the selection.
                        ai_mask::restrict(
                            &mut matte,
                            object_region(rect, width, height, OBJECT_MARGIN),
                        );
                    }
                    Ok::<_, Failure>(ai_mask::selection(matte))
                })
                .await
                .into_result()
                .map_err(|error| Failure::Status(error.to_string()))??;
            Ok(match target {
                Target::Object(index, _) => Output::ObjectOutline(key, index, selection),
                Target::Point(_) => Output::Picked(key, selection),
            })
        }
        Job::Search { query, documents } => {
            let needle = patiently(progress, generation, |mut progress| {
                let client = &client;
                let query = query.clone();
                let options = options().query();
                async move {
                    finish(
                        client.embed_text(&[&query], options).await?,
                        &mut progress,
                        generation,
                    )
                    .await
                }
            })
            .await?;
            let Some(query_vector) = needle.vectors.first() else {
                return Err(Failure::Message("photos-ai-missing-vector"));
            };
            let entries: Vec<_> = documents.iter().collect();
            let mut ranked = Vec::new();
            for chunk in entries.chunks(256) {
                let texts: Vec<_> = chunk.iter().map(|(label, _)| label.as_str()).collect();
                let embedded = patiently(progress, generation, |mut progress| {
                    let client = &client;
                    let texts = texts.clone();
                    let options = options().output("fd");
                    async move {
                        finish(
                            client.embed_text(&texts, options).await?,
                            &mut progress,
                            generation,
                        )
                        .await
                    }
                })
                .await?;
                if embedded.space != needle.space
                    || embedded.dimensions != needle.dimensions
                    || embedded.vectors.len() != chunk.len()
                {
                    return Err(Failure::Message("photos-ai-model-changed"));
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
            ranked.sort_by(|(a_id, a), (b_id, b)| b.total_cmp(a).then_with(|| a_id.cmp(b_id)));
            ranked.truncate(50);
            Ok(Output::Matches(ranked.into_iter().collect()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::{dispatch, loaded};

    fn running(app: &mut Photos, work: Work) -> u64 {
        let (_, handle) = Task::<Message>::none().abortable();
        app.ai.task = Some(handle.abort_on_drop());
        app.ai.work = Some(work);
        app.ai.generation
    }

    #[test]
    fn results_for_a_photo_that_is_no_longer_open_are_dropped() {
        let (mut app, _sandbox) = loaded();
        let photo = app.library.photos[0].clone();
        let replacement = app.library.photos[1].id.clone();
        dispatch(&mut app, Message::Open(photo.id.clone()));
        let key = app.ai_key().expect("key");
        let generation = running(&mut app, Work::Tool(Tool::Objects));
        dispatch(&mut app, Message::Open(replacement));
        let input = Input(Arc::new(RgbaImage::new(4, 4)));
        let object = Object {
            label: "tabby cat".into(),
            rect: [0.1, 0.1, 0.5, 0.5],
        };
        dispatch(
            &mut app,
            Message::AiDone(generation, Ok(Output::Objects(key, input, vec![object]))),
        );
        assert!(app.catalog.object_labels.is_empty());
        assert!(app.ai_session().is_none());
    }

    #[test]
    fn copy_shortcut_takes_the_shown_selection_and_otherwise_the_photo() {
        let (mut app, _sandbox) = loaded();
        let photo = app.library.photos[0].id.clone();
        dispatch(&mut app, Message::Open(photo));
        assert!(app.photo_ai_available());
        let copy = |app: &Photos| {
            crate::app::shortcuts::catalog(app)
                .into_iter()
                .find(|binding| binding.id() == "photos-copy-image")
                .map(|binding| binding.command().clone())
                .expect("copy shortcut")
        };
        assert!(matches!(copy(&app), Message::CopyImage));
        let key = app.ai_key().expect("key");
        app.ensure_session(&key);
        let mut matte = image::GrayImage::new(8, 8);
        for (x, y, pixel) in matte.enumerate_pixels_mut() {
            pixel.0 = [if (2..6).contains(&x) && (2..6).contains(&y) {
                255
            } else {
                0
            }];
        }
        let session = app.ai.session.as_mut().expect("session");
        session.subject = ai_mask::selection(matte);
        session.input = Some(Input(Arc::new(RgbaImage::new(8, 8))));
        assert!(matches!(copy(&app), Message::CopyImage));
        app.ai.session.as_mut().expect("session").focus = Focus::Subject;
        assert!(matches!(copy(&app), Message::Ai(Action::Copy)));
        dispatch(&mut app, Message::Ai(Action::Clear));
        assert!(matches!(copy(&app), Message::CopyImage));
    }

    #[test]
    fn object_names_are_localized_with_detector_spellings() {
        let localizer = crate::localization::catalog();
        localizer.select(vec!["de".parse().expect("locale")]);
        localizer.scope(|| {
            assert_eq!(display_label("dog"), "Hund");
            assert_eq!(display_label("motorbike"), "Motorrad");
            assert_eq!(display_label("tvmonitor"), "Fernseher");
            assert_eq!(display_label("traffic light"), "Ampel");
            assert_eq!(display_label("tabby cat"), "Tabby cat");
        });
        for locale in [
            "en-US", "en-GB", "ar", "de", "es", "fr", "hu", "it", "nl", "pl", "pt-BR", "sv",
        ] {
            localizer.select(vec![locale.parse().expect("locale")]);
            localizer.scope(|| {
                for name in OBJECT_NAMES {
                    let shown = display_label(&name.replace('-', " "));
                    assert!(
                        !shown.is_empty() && !shown.starts_with("photos-object-"),
                        "{locale}: {name} resolved to {shown}"
                    );
                }
            });
        }
    }

    #[test]
    fn outline_download_opens_object_selection_settings() {
        for work in [Work::Pick, Work::Object(0)] {
            assert_eq!(
                work.settings_uri(),
                "enzui-settings:section/ai/object-selection"
            );
        }
        assert_eq!(
            Work::Tool(Tool::Objects).settings_uri(),
            "enzui-settings:section/ai/object-detection"
        );
    }

    #[test]
    fn missing_model_offers_settings_and_frees_the_tools() {
        let (mut app, _sandbox) = loaded();
        let generation = running(&mut app, Work::Tool(Tool::Subject));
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
        assert!(app.ai.work.is_none());
        assert!(matches!(
            app.ai.failure,
            Some((Work::Tool(Tool::Subject), Failure::Settings(_)))
        ));
    }

    #[test]
    fn a_busy_service_leaves_photos_ready_for_the_next_request() {
        let (mut app, _sandbox) = loaded();
        let photo = app.library.photos[0].id.clone();
        dispatch(&mut app, Message::Open(photo));
        let generation = running(&mut app, Work::Tool(Tool::Objects));
        dispatch(&mut app, Message::AiDone(generation, Err(Failure::Busy)));
        assert!(!app.ai.running());
        assert!(matches!(app.ai.failure, Some((_, Failure::Busy))));
        // Cancelling a request that is waiting also frees the tools at once.
        let generation = running(&mut app, Work::Tool(Tool::Subject));
        dispatch(&mut app, Message::AiProgress(generation, Phase::Waiting));
        assert_eq!(app.ai.phase, Some(Phase::Waiting));
        dispatch(&mut app, Message::AiCancel);
        assert!(!app.ai.running());
        assert!(app.ai.phase.is_none());
        dispatch(
            &mut app,
            Message::AiDone(generation, Ok(Output::Saved(PathBuf::from("late.png")))),
        );
        assert!(
            app.notice.is_none(),
            "a cancelled request's late result is ignored"
        );
    }

    #[test]
    fn cutout_publication_keeps_an_existing_destination() {
        let (mut app, sandbox) = loaded();
        let path = sandbox.path().join("existing.png");
        std::fs::write(&path, b"existing").expect("fixture destination");
        let generation = running(&mut app, Work::Export);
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
    fn found_objects_are_searchable_after_reopening_the_catalog() {
        let (mut app, _sandbox) = loaded();
        let target = app.library.photos[0].clone();
        dispatch(&mut app, Message::Open(target.id.clone()));
        let key = app.ai_key().expect("key");
        let generation = running(&mut app, Work::Tool(Tool::Objects));
        let input = Input(Arc::new(RgbaImage::new(4, 4)));
        let object = Object {
            label: "Tabby cat".into(),
            rect: [0.1, 0.1, 0.5, 0.5],
        };
        dispatch(
            &mut app,
            Message::AiDone(generation, Ok(Output::Objects(key, input, vec![object]))),
        );
        assert_eq!(
            app.ai_session()
                .and_then(|s| s.objects.as_ref())
                .map(Vec::len),
            Some(1)
        );
        let (mut reopened, startup) = Photos::new_at(app.paths.clone());
        crate::app::tests::settle(&mut reopened, startup);
        assert!(!reopened.catalog.settings.description_search);
        dispatch(&mut reopened, Message::Search("cat".into()));
        let visible = &reopened.library.visible;
        assert_eq!(visible.len(), 1);
        assert_eq!(reopened.library.photos[visible[0]].id, target.id);
        std::sync::Arc::make_mut(&mut reopened.library.photos)[visible[0]].modified_ns += 1;
        reopened.refresh_projection();
        assert!(reopened.library.visible.is_empty());
    }

    #[test]
    fn escape_cancels_then_hides_results_before_leaving_the_photo() {
        let (mut app, _sandbox) = loaded();
        let photo = app.library.photos[0].id.clone();
        dispatch(&mut app, Message::Open(photo));
        let key = app.ai_key().expect("key");
        let escape = iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
            key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
            modified_key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
            physical_key: iced::keyboard::key::Physical::Code(iced::keyboard::key::Code::Escape),
            location: iced::keyboard::Location::Standard,
            modifiers: iced::keyboard::Modifiers::empty(),
            text: None,
            repeat: false,
        });
        let window = iced::window::Id::unique();
        let press = |app: &mut Photos| {
            dispatch(
                app,
                Message::Event(escape.clone(), iced::event::Status::Ignored, window),
            );
        };

        running(&mut app, Work::Tool(Tool::Subject));
        press(&mut app);
        assert!(!app.ai.running());
        assert!(app.viewer.is_some());

        let matte =
            image::GrayImage::from_fn(40, 40, |x, _| image::Luma([if x < 20 { 255 } else { 0 }]));
        let generation = running(&mut app, Work::Tool(Tool::Subject));
        let input = Input(Arc::new(RgbaImage::new(40, 40)));
        dispatch(
            &mut app,
            Message::AiDone(
                generation,
                Ok(Output::Subject(key, input, ai_mask::selection(matte))),
            ),
        );
        assert_eq!(app.ai_session().expect("session").focus, Focus::Subject);
        press(&mut app);
        assert_eq!(app.ai_session().expect("session").focus, Focus::None);
        assert!(app.viewer.is_some());

        press(&mut app);
        assert!(app.viewer.is_none());
    }

    #[test]
    fn a_found_subject_is_selected_and_recognized_text_is_read_only() {
        let (mut app, _sandbox) = loaded();
        let photo = app.library.photos[0].id.clone();
        dispatch(&mut app, Message::Open(photo));
        let key = app.ai_key().expect("key");
        let matte = image::GrayImage::from_fn(40, 40, |x, y| {
            image::Luma([if (10..30).contains(&x) && (10..30).contains(&y) {
                255
            } else {
                0
            }])
        });
        let selection = ai_mask::selection(matte);
        let input = Input(Arc::new(RgbaImage::new(40, 40)));
        let generation = running(&mut app, Work::Tool(Tool::Subject));
        dispatch(
            &mut app,
            Message::AiDone(
                generation,
                Ok(Output::Subject(key.clone(), input.clone(), selection)),
            ),
        );
        let session = app.ai_session().expect("session");
        assert_eq!(session.focus, Focus::Subject);
        assert_eq!(
            session.selection().map(|s| s.bounds),
            Some((10, 10, 20, 20))
        );
        assert!(app.ai.animating(Instant::now()));

        let generation = running(&mut app, Work::Tool(Tool::Text));
        let lines = vec![Line {
            text: "Exit".into(),
            rect: [0.1, 0.1, 0.2, 0.05],
        }];
        dispatch(
            &mut app,
            Message::AiDone(generation, Ok(Output::Text(key, input, lines))),
        );
        dispatch(
            &mut app,
            Message::AiText(iced::widget::text_editor::Action::Edit(
                iced::widget::text_editor::Edit::Insert('x'),
            )),
        );
        let session = app.ai_session().expect("session");
        assert_eq!(session.text.text().trim_end(), "Exit");
        assert_eq!(session.focus, Focus::Text);
        assert!(session.subject.is_some(), "earlier results stay available");
    }

    #[test]
    fn one_box_reported_under_two_labels_is_one_object() {
        let object = |label: &str, rect| Object {
            label: label.into(),
            rect,
        };
        let dog = [0.4, 0.15, 0.16, 0.5];
        let cat = [0.51, 0.28, 0.12, 0.46];
        let kept = distinct(vec![
            (object("dog", dog), 0.92),
            (object("dog", cat), 0.56),
            (object("cat", [0.511, 0.281, 0.12, 0.46]), 0.56),
        ]);
        let labels: Vec<_> = kept.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["dog", "cat"]);
        let kept = distinct(vec![(object("dog", cat), 0.9), (object("cat", cat), 0.5)]);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].label, "dog", "a clearly more confident label wins");
    }

    #[test]
    fn object_regions_widen_the_box_within_the_photo() {
        assert_eq!(
            object_region([0.0, 0.0, 1.0, 1.0], 100, 50, OBJECT_MARGIN),
            (0, 0, 100, 50)
        );
        assert_eq!(
            object_region([0.4, 0.4, 0.2, 0.2], 1000, 1000, 0.0),
            (400, 400, 200, 200)
        );
        let (x, y, w, h) = object_region([0.4, 0.4, 0.2, 0.2], 1000, 1000, OBJECT_MARGIN);
        assert_eq!((x, y), (384, 384));
        assert_eq!((w, h), (232, 232));
        let r = normalized(
            Rect {
                x: -5,
                y: 10,
                width: 500,
                height: 20,
            },
            100,
            100,
        );
        assert_eq!(r, [0.0, 0.1, 1.0, 0.2]);
    }
}
