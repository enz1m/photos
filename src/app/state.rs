use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use enzui_iced_core::blocking_task::{BlockingTaskCancellation, BlockingTaskOwner};
use enzui_iced_core::theme_file::integration::ThemeIntegration;
use enzui_iced_core::virtual_grid::{ResolvedTileGrid, TileProvider};
use enzui_iced_core::virtual_sequence::{ItemProvider, KeyedProvider, SequenceKey};
use enzui_iced_core::zoom_pan::ViewTransform;
use enzui_iced_resources::HandleCache;
use enzui_iced_widgets::file_chooser::ChooserSession;
use enzui_iced_widgets::modal_host::DialogStack;
use enzui_iced_widgets::nav_split::NavSplitState;
use enzui_iced_widgets::scroll_view::ScrollTranslation;
use iced::widget::image::Handle;
use photos_library::catalog::{Catalog, Photo, PhotoId};
use photos_library::edit::EditRecipe;

use crate::platform::Paths;
use crate::services::LoadedPhoto;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Destination {
    Library,
    Favorites,
    Albums,
    Album(u64),
    Imports,
    Source(PathBuf),
    /// Recently Deleted.
    Deleted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Grouping {
    All,
    Months,
    Years,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EditorTab {
    Adjust,
    Crop,
    Resize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Adjustment {
    Exposure,
    Brightness,
    Contrast,
    Saturation,
    Temperature,
    Tint,
    Highlights,
    Shadows,
    Sharpness,
    Monochrome,
}

impl Adjustment {
    pub(crate) fn value(self, recipe: &EditRecipe) -> f32 {
        match self {
            Self::Exposure => recipe.exposure,
            Self::Brightness => recipe.brightness,
            Self::Contrast => recipe.contrast,
            Self::Saturation => recipe.saturation,
            Self::Temperature => recipe.temperature,
            Self::Tint => recipe.tint,
            Self::Highlights => recipe.highlights,
            Self::Shadows => recipe.shadows,
            Self::Sharpness => recipe.sharpness,
            Self::Monochrome => {
                if recipe.monochrome {
                    1.0
                } else {
                    0.0
                }
            }
        }
    }
    pub(crate) fn set(self, recipe: &mut EditRecipe, value: f32) {
        match self {
            Self::Exposure => recipe.exposure = value,
            Self::Brightness => recipe.brightness = value,
            Self::Contrast => recipe.contrast = value,
            Self::Saturation => recipe.saturation = value,
            Self::Temperature => recipe.temperature = value,
            Self::Tint => recipe.tint = value,
            Self::Highlights => recipe.highlights = value,
            Self::Shadows => recipe.shadows = value,
            Self::Sharpness => recipe.sharpness = value,
            Self::Monochrome => recipe.monochrome = value > 0.5,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Dialog {
    Help,
    NewAlbum,
    AddToAlbum,
    Import,
    Export,
    CleanMetadata,
    Cutout,
    DeleteAlbum(u64),
    /// Removes these deleted photos for good.
    DeleteForGood(Vec<PathBuf>),
    RenameAlbum(u64),
    CloseEdits,
    LeaveEdits,
    Settings,
    VideoEdit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PickPurpose {
    ImportDestination,
    Import,
    Source,
    Export,
    Clean,
    Cutout,
    VideoExport,
    RemoteCopy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PickRequest {
    pub purpose: PickPurpose,
    pub generation: u64,
    pub load_generation: u64,
    pub service_generation: u64,
}

pub(crate) struct Streaming {
    pub show_frame: bool,
    pub player: enzui_services::media::VideoService,
    pub status: enzui_services::media::VideoStatus,
    pub presenter: enzui_iced_widgets::video::FramePresenter,
    pub uploading: bool,
    pub pending: Option<Arc<enzui_services::media::Rgba8Frame>>,
    pub last_frame: Option<Arc<enzui_services::media::Rgba8Frame>>,
}

pub(crate) struct VideoEditor {
    pub session: u64,
    pub before: crate::services::video::VideoEdit,
    pub history: Vec<crate::services::video::VideoEdit>,
    pub redo: Vec<crate::services::video::VideoEdit>,
    pub gesture: Option<crate::services::video::VideoEdit>,
    pub loop_range: bool,
    pub previewing: bool,
    pub exporting: bool,
    pub thumbnails: Vec<Handle>,
    pub thumbnail_cancel: Option<BlockingTaskCancellation<Result<Vec<Handle>, String>>>,
    pub playback_mute: bool,
}

pub(crate) struct Viewer {
    pub opened: photos_library::catalog::Photo,
    pub video_editor: Option<VideoEditor>,
    pub video_revision: u64,
    pub stream: Option<Streaming>,
    pub animation: Option<Arc<crate::services::formats::Motion>>,
    pub animation_cancel: Option<
        BlockingTaskCancellation<Result<Option<Arc<crate::services::formats::Motion>>, String>>,
    >,
    pub motion_position: usize,
    pub motion_playing: bool,
    pub motion_request: u64,
    pub motion_busy: bool,
    pub motion_preview: Option<Handle>,
    pub motion_allocation: Option<iced::widget::image::Allocation>,
    pub id: PhotoId,
    pub loaded: Option<Arc<LoadedPhoto>>,
    pub load_cancel: Option<BlockingTaskCancellation<Result<Arc<LoadedPhoto>, String>>>,
    pub preview_cancel: Option<BlockingTaskCancellation<Result<Handle, String>>>,
    pub preview: Option<Handle>,
    pub preview_allocation: Option<iced::widget::image::Allocation>,
    pub original_allocation: Option<iced::widget::image::Allocation>,
    pub before_edit_allocation: Option<iced::widget::image::Allocation>,
    pub original_preview: Option<Handle>,
    pub recipe: EditRecipe,
    pub before_edit: EditRecipe,
    pub before_edit_preview: Option<Handle>,
    pub preview_inflight: Option<u64>,
    pub preview_recipe: Option<EditRecipe>,
    pub preview_inflight_recipe: Option<EditRecipe>,
    pub editing: bool,
    pub tab: EditorTab,
    pub history: Vec<EditRecipe>,
    pub redo: Vec<EditRecipe>,
    pub transform: ViewTransform,
    pub compare: bool,
    pub drawing_crop: bool,
    pub crop_draft: Option<photos_library::edit::Crop>,
    pub crop_aspect: Option<f32>,
    pub info: bool,
    pub preview_generation: u64,
    pub preview_busy: bool,
    pub preview_dirty: bool,
    pub width_input: String,
    pub height_input: String,
    pub lock_aspect: bool,
    pub load_error: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct PhotoIndex {
    pub folder_counts: BTreeMap<PathBuf, usize>,
    pub search: Vec<String>,
    pub by_id: std::collections::HashMap<PhotoId, usize>,
}

pub(super) fn filename_words(name: &str) -> String {
    name.split(['-', '_', '.', ' '])
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

impl PhotoIndex {
    pub fn build(photos: &[Photo]) -> Self {
        let mut index = Self::default();
        for photo in photos {
            index.push(photo);
        }
        index
    }

    pub fn push(&mut self, photo: &Photo) {
        self.by_id.insert(photo.id.clone(), self.search.len());
        let mut text = photo.path.to_string_lossy().to_lowercase();
        if let Some(name) = std::path::Path::new(&text)
            .file_name()
            .and_then(|name| name.to_str())
        {
            let words = filename_words(name);
            if words != name {
                text.push('\0');
                text.push_str(&words);
            }
        }
        if let Some(camera) = &photo.camera {
            text.push('\0');
            text.push_str(&camera.to_lowercase());
        }
        self.search.push(text);
        for folder in photo.path.ancestors().skip(1) {
            if let Some(count) = self.folder_counts.get_mut(folder) {
                *count += 1;
            } else {
                self.folder_counts.insert(folder.to_owned(), 1);
            }
        }
    }
}

#[derive(Debug, Default, Clone)]
pub(crate) struct ScanSnapshot {
    pub photos: Arc<Vec<Photo>>,
    pub index: PhotoIndex,
    pub warnings: Vec<String>,
    pub unavailable: Vec<std::path::PathBuf>,
    pub truncated: bool,
    pub deleted: Vec<crate::services::deleted::Item>,
    pub writable: Vec<PathBuf>,
}

impl From<photos_library::scan::ScanReport> for ScanSnapshot {
    fn from(report: photos_library::scan::ScanReport) -> Self {
        Self {
            index: PhotoIndex::build(&report.photos),
            photos: Arc::new(report.photos),
            warnings: report.warnings,
            unavailable: report.unavailable,
            truncated: report.truncated,
            ..Default::default()
        }
    }
}

pub(super) const THUMBNAIL_BYTES: usize = 48 * 1024 * 1024;

pub(crate) struct Library {
    pub hidden_keys: std::collections::BTreeSet<String>,
    pub photos: Arc<Vec<Photo>>,
    pub index: PhotoIndex,
    pub imported_count: usize,
    pub scan_count: usize,
    pub visible: Vec<usize>,
    pub selection_order: OnceCell<Vec<PhotoId>>,
    pub groups: Vec<photos_library::grouping::PhotoGroup>,
    pub albums: Vec<AlbumTile>,
    pub recipes: BTreeMap<PhotoId, EditRecipe>,
    pub cache: RefCell<HandleCache<String>>,
    pub inflight: BTreeMap<String, (Arc<std::sync::atomic::AtomicBool>, u64)>,
    pub thumbnail_limit: u32,
    pub failed: HashSet<String>,
    pub geometry: Cell<ResolvedTileGrid>,
    pub gallery_layout: RefCell<Option<Rc<crate::view::gallery_scroll::GalleryLayout>>>,
    pub gallery_anchor: Cell<Option<crate::view::gallery_scroll::Anchor>>,
    pub gallery_reflow: Cell<Option<f32>>,
    pub scroll: ScrollTranslation,
    pub scroll_top: f32,
    pub viewport_height: f32,
}

// Discovery and folder merges already enforce unique ids. Materialize
// the complete selection order only for gestures that actually need it.
impl enzui_iced_core::list_selection::SelectionOrder<PhotoId> for Library {
    fn order(&self) -> &[PhotoId] {
        self.selection_order.get_or_init(|| {
            self.visible
                .iter()
                .map(|&i| self.photos[i].id.clone())
                .collect()
        })
    }

    fn index_of(&self, id: &PhotoId) -> Option<usize> {
        let index = self.index.by_id.get(id)?;
        self.visible.iter().position(|i| i == index)
    }
}

/// Sizes a grid thumbnail can be decoded at.
pub(super) const THUMBNAIL_STEPS: [u32; 9] = [64, 96, 128, 176, 224, 288, 352, 448, 512];

impl Library {
    /// The loaded thumbnail, or another size of it until this one is ready.
    pub fn thumbnail(&self, photo: &Photo, recipe: Option<&EditRecipe>) -> Option<Handle> {
        let mut cache = self.cache.borrow_mut();
        std::iter::once(self.thumbnail_limit)
            .chain(THUMBNAIL_STEPS.into_iter().rev())
            .find_map(|limit| cache.get(&crate::services::thumbnail_key(photo, recipe, limit)))
    }

    pub fn cancel_thumbnails(&self) {
        for (cancelled, _) in self.inflight.values() {
            cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

impl Default for Library {
    fn default() -> Self {
        Self {
            photos: Arc::default(),
            index: PhotoIndex::default(),
            imported_count: 0,
            scan_count: 0,
            visible: Vec::new(),
            selection_order: OnceCell::new(),
            groups: Vec::new(),
            albums: Vec::new(),
            hidden_keys: Default::default(),
            recipes: BTreeMap::new(),
            cache: RefCell::new(HandleCache::new(THUMBNAIL_BYTES)),
            inflight: BTreeMap::new(),
            thumbnail_limit: crate::services::THUMBNAIL_LIMIT,
            failed: HashSet::new(),
            geometry: Cell::new(ResolvedTileGrid::default()),
            gallery_layout: RefCell::default(),
            gallery_anchor: Cell::default(),
            gallery_reflow: Cell::default(),
            scroll: ScrollTranslation::default(),
            scroll_top: 0.0,
            viewport_height: 800.0,
        }
    }
}

pub(crate) struct AlbumTile {
    pub id: u64,
    pub name: String,
    pub count: usize,
    pub cover: Option<usize>,
}

impl ItemProvider<Option<Handle>> for Library {
    fn len(&self) -> u64 {
        self.visible.len() as u64
    }
    fn item(&self, index: u64) -> Option<Option<Handle>> {
        let photo = self
            .photos
            .get(*self.visible.get(usize::try_from(index).ok()?)?)?;
        Some(self.thumbnail(photo, self.recipes.get(&photo.id)))
    }
}

impl KeyedProvider<Option<Handle>> for Library {
    fn key(&self, index: u64) -> Option<SequenceKey> {
        self.visible
            .get(usize::try_from(index).ok()?)
            .and_then(|index| self.photos.get(*index))
            .map(|photo| SequenceKey::new(&photo.id.0))
    }
    fn index_of(&self, key: &SequenceKey) -> Option<u64> {
        self.visible
            .iter()
            .position(|index| self.photos[*index].id.0 == key.as_str())
            .map(|index| index as u64)
    }
}
impl TileProvider<Option<Handle>> for Library {
    fn retention_hint(&self) -> Option<usize> {
        Some(0)
    }
}

pub(crate) struct Photos {
    pub(super) native_drops: Vec<super::native_drop::Pending>,
    pub launch: crate::platform::Launch,
    pub instance: enzui_iced_widgets::single_instance::SingleInstance,
    pub opening_file: bool,
    pub after_load: Option<(u64, super::context::PhotoAction)>,
    pub gallery_generation: u64,
    pub context: super::context::Context,
    pub paths: Paths,
    pub canonical_home: Option<PathBuf>,
    pub catalog: Catalog,
    pub cloud: super::cloud::State,
    pub library: Library,
    pub theme: ThemeIntegration,
    pub workers: BlockingTaskOwner,
    pub scanner: BlockingTaskOwner,
    pub scan_cancel: Arc<std::sync::atomic::AtomicBool>,
    pub interactive: BlockingTaskOwner,
    pub thumbnails: BlockingTaskOwner,
    pub thumbnail_store: Arc<crate::services::thumbnail_cache::Cache>,
    pub thumbnail_usage: crate::services::thumbnail_cache::Usage,
    pub video_edit: crate::services::video::VideoEdit,
    pub nav: NavSplitState,
    pub destination: Destination,
    pub grouping: Grouping,
    pub period_filter: Option<(i64, i64, String)>,
    pub query: String,
    pub ai: super::ai::State,
    pub search_open: bool,
    /// Window height, beside `viewport_width`: settings choose a bottom sheet in a small window.
    pub window_height: Cell<f32>,
    pub viewport_width: Cell<f32>,
    pub density: u8,
    pub viewer: Option<Viewer>,
    pub selection: enzui_iced_core::list_selection::ListSelection<PhotoId>,
    pub load_generation: u64,
    pub scanning: bool,
    pub scan_generation: u64,
    pub scan_requested: bool,
    pub busy: bool,
    pub import_generation: u64,
    pub import_progress: Option<crate::services::import::ImportProgress>,
    #[cfg(feature = "center")]
    pub(crate) center: Option<enzui_iced_agent::center::CenterHost<crate::center::CenterCall>>,
    #[cfg(feature = "center")]
    pub(crate) waiting_center_calls: Vec<(
        enzui_iced_agent::center::CenterCall,
        crate::center::CenterCall,
    )>,
    #[cfg(feature = "center")]
    pub(crate) center_loaded: bool,
    #[cfg(feature = "center")]
    pub(crate) center_present_requested: bool,
    #[cfg(feature = "center")]
    pub(crate) background_tasks:
        Option<Arc<enzui_iced_agent::center::task_host::TaskHost<super::Message>>>,
    /// The import's progress notice was closed; the import goes on and its
    /// result is still reported. The next import shows its progress again.
    pub import_progress_hidden: bool,
    pub import_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    pub(super) import_activity: super::import_activity::ImportActivity,
    pub dialog: Option<Dialog>,
    pub dialogs: DialogStack<Dialog>,
    pub dialog_text: String,
    pub shortcuts: enzui_iced_core::EditableShortcutCatalog<()>,
    pub shortcut_capture: Option<String>,
    pub shortcut_feedback: Option<(String, String)>,
    pub settings_page: String,
    pub settings_menu: Option<String>,
    pub folder_menu: super::folders::FolderMenu,
    /// What the action of the shown toast does.
    pub toast_action: Option<super::trash::ToastAction>,
    pub trash: super::trash::Trash,
    pub export_options: crate::services::ExportOptions,
    pub toasts: enzui_iced_widgets::toast_host::ToastHost,
    pub chooser: ChooserSession<PickRequest>,
    pub chooser_generation: u64,
    pub chooser_request: Option<(
        PickRequest,
        enzui_iced_widgets::file_chooser::PortalOperation,
        enzui_iced_widgets::file_chooser::ChooserOptions,
    )>,
    pub chooser_cancel: Option<enzui_iced_core::portal::cancel::PortalCancel>,
    pub parent_exports: enzui_iced_widgets::export_pool::ExportPoolOwner,
    pub window: Option<iced::window::Id>,
    pub notice: Option<(String, bool)>,
    pub revision: u64,
    pub saved_revision: u64,
    pub save_inflight: bool,
    pub persistence_blocked: bool,
    pub catalog_authority:
        Option<Arc<std::sync::Mutex<enzui_iced_core::state_authority::StateAuthority>>>,
    pub overflow_open: bool,
    pub close_requested: bool,
    pub pending_navigation: Option<Box<super::Message>>,
    pub pending_add_folders: std::collections::VecDeque<PathBuf>,
    pub folder: super::folder_browse::FolderBrowse,
    /// Host locations of document-portal files, shown instead of the sandbox path.
    pub display_paths: BTreeMap<PathBuf, PathBuf>,
}

impl Photos {
    pub(crate) fn selected_photo(&self) -> Option<&Photo> {
        let id = &self.viewer.as_ref()?.id;
        self.library.photos.get(*self.library.index.by_id.get(id)?)
    }
}

impl Viewer {
    /// Whether the crop is being drawn now. Behind another tab it waits unchanged.
    pub(crate) fn cropping(&self) -> bool {
        self.drawing_crop && self.tab == EditorTab::Crop
    }

    pub(crate) fn motion(&self) -> Option<&crate::services::formats::Motion> {
        self.animation
            .as_deref()
            .or_else(|| self.loaded.as_ref().and_then(|p| p.motion.as_ref()))
    }
}

pub(crate) type ParentHandoff = enzui_parent_lease::Handoff<
    enzui_iced_core::blocking_task::BlockingTaskSettlement<enzui_iced_wayland::ParentAdoption>,
>;
