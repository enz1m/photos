use enzui_iced_core::localization::text;
mod controls;
mod crop_surface;
mod dialogs;
mod editor;
mod gallery;
pub(crate) mod gallery_scroll;
mod media_tile;
mod selection_surface;
mod settings;
mod shell;
mod transfers;
pub(crate) use shell::{SEARCH_TRIGGER_ID, wide_search};
mod video_editor;
mod viewer;
mod viewer_input;

use iced::Element;

use crate::app::{Message, Photos};
mod cloud;

fn ai_settings_hint(hint: &str) -> iced::Element<'_, Message> {
    use enzui_iced_core::localization::text;
    use enzui_iced_widgets::button::{ButtonKind, ButtonSize, enz_button};
    use enzui_iced_widgets::text::{TextSize, enz_text};
    iced::widget::column![
        enz_text(text(hint)).size(TextSize::Footnote),
        enz_button(text("photos-ai-open-settings"), Message::AiOpenSettings)
            .kind(ButtonKind::Quiet)
            .size(ButtonSize::Sm),
    ]
    .spacing(4)
    .into()
}

/// Phone: Library / Favorites / Imports / Albums in a bottom bar (hidden while a photo is open)
fn with_phone_nav<'a>(app: &'a Photos, page: Element<'a, Message>) -> Element<'a, Message> {
    use crate::app::Destination;
    use enzui_iced_widgets::phone::{NavItem, enz_bottom_nav};
    if !enzui_iced_widgets::phone::is_phone() || app.viewer.is_some() || app.cloud.open {
        return page;
    }
    let cur = &app.destination;
    let item = |icon: &'static str, label: &str, dest: Destination, on: bool| {
        NavItem::new(icon, text(label), on, Message::Navigate(dest))
    };
    let nav = enz_bottom_nav(vec![
        item("images", "photos-library", Destination::Library, matches!(cur, Destination::Library | Destination::Source(_))),
        item("heart", "photos-favorites", Destination::Favorites, matches!(cur, Destination::Favorites)),
        item("import", "photos-imports", Destination::Imports, matches!(cur, Destination::Imports)),
        item("album", "photos-albums", Destination::Albums, matches!(cur, Destination::Albums | Destination::Album(_))),
    ]);
    iced::widget::column![iced::widget::container(page).height(iced::Length::Fill), nav].into()
}

pub(crate) fn view(app: &Photos) -> Element<'_, Message> {
    let shell = app
        .context
        .host(with_phone_nav(app, shell::view(app)), Message::Context)
        .id_prefix("photos-menu")
        .into_element();
    let host = app.dialogs.view_with(
        shell,
        |dialog| dialogs::view(app, dialog),
        Message::Modal,
        |dialog, host| {
            let host = host.label(text("photos-photos-dialog"));
            // Use the sheet host so compact Settings reaches the bottom edge.
            match dialog {
                crate::app::Dialog::Settings | crate::app::Dialog::Help
                    if enzui_iced_widgets::settings_dialog::enz_settings_presentation_for(
                        iced::Size::new(app.viewport_width.get(), app.window_height.get()),
                    ) == enzui_iced_widgets::settings_dialog::EnzSettingsPresentation::Sheet =>
                {
                    host.placement(enzui_iced_widgets::modal_host::SurfacePlacement::BottomEdge)
                }
                _ => host,
            }
        },
    );
    let generation = app.chooser_generation;
    let host = app.chooser.view(host, move |event| {
        Message::ChooserFallback(generation, event)
    });
    // Keep overlay notices above the gallery's zoom control.
    let progress = app
        .import_progress
        .filter(|_| !app.import_progress_hidden)
        .map(|progress| {
            let status = if progress.total == 0 {
                "Finding photos and videos…".to_owned()
            } else {
                format!(
                    "Importing media · {} of {}",
                    progress.completed, progress.total
                )
            };
            enzui_iced_widgets::notice_stack::enz_notice_stack(vec![
                enzui_iced_widgets::notice_stack::EnzNotice::new(
                    "photos-import-progress",
                    status,
                    enzui_iced_widgets::toast::ToastTone::Info,
                )
                .action("Cancel import", Message::CancelImport)
                .on_dismiss(Message::HideImportProgress),
            ])
            .into_element()
        });
    let toasts = (!app.toasts.is_empty()).then(|| app.toasts.view().map(Message::Toast));
    let corner = match (progress, toasts) {
        (None, None) => None,
        (progress, toasts) => Some(
            iced::widget::column(progress.into_iter().chain(toasts))
                .spacing(app.theme.theme().spacing.xs())
                .align_x(iced::Alignment::End)
                .into(),
        ),
    };
    let placement = enzui_iced_widgets::toast_host::ToastOverlayPlacement::default();
    enzui_iced_widgets::toast_host::enz_toast_layer(
        host,
        corner,
        if app.viewer.is_some() {
            placement
        } else {
            placement.bottom_inset(GALLERY_ZOOM_CLEARANCE)
        },
    )
}

/// The height of the gallery's bottom zoom control, which notifications float above.
const GALLERY_ZOOM_CLEARANCE: f32 = 60.0;

pub(super) fn file_target<'a>(
    app: &'a Photos,
    content: Element<'a, Message>,
    album: Option<u64>,
) -> Element<'a, Message> {
    let folder = if album.is_none() {
        match &app.destination {
            crate::app::Destination::Source(path) => Some(path.clone()),
            _ => None,
        }
    } else {
        None
    };
    import_target(app, content, album, folder)
}

pub(super) fn folder_target<'a>(
    app: &'a Photos,
    content: Element<'a, Message>,
    path: std::path::PathBuf,
) -> Element<'a, Message> {
    import_target(app, content, None, Some(path))
}

fn import_target<'a>(
    app: &'a Photos,
    content: Element<'a, Message>,
    album: Option<u64>,
    folder: Option<std::path::PathBuf>,
) -> Element<'a, Message> {
    let enabled = !(app.busy
        || app.close_requested
        || app.persistence_blocked
        || app.catalog_authority.is_none()
        || app.dialog.is_some()
        || app.cloud.open
        || app.viewer.as_ref().is_some_and(|viewer| viewer.editing));
    let key = ("photos-import", album, folder.clone());
    let file_folder = folder.clone();
    let content =
        enzui_iced_widgets::file_drop::enz_file_drop_target_with_receipt(content, move |drop| {
            Message::FilesDropped(album, file_folder.clone(), drop)
        })
        .enabled(enabled)
        .copy_only(true)
        .key(key.clone());
    enzui_iced_widgets::file_drop::enz_data_drop_target(
        content,
        crate::services::import::IMAGE_MIME_TYPES
            .iter()
            .copied()
            .map(enzui_iced_widgets::file_drag::MimeType::new),
        move |drop| Message::ImageDropped(album, folder.clone(), drop),
    )
    .enabled(enabled)
    .key((key, "encoded-image"))
    .into()
}
