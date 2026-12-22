use enzui_iced_core::localization::text;
use enzui_iced_core::placement::Alignment;
use enzui_iced_widgets::button::enz_button;
use enzui_iced_widgets::menu_button::enz_kebab_menu_button;
use enzui_iced_widgets::preferences_group::enz_preferences_group;
use enzui_iced_widgets::preferences_row::enz_preferences_row;
use enzui_iced_widgets::row_card::enz_row_card;
use enzui_iced_widgets::settings_dialog::{DialogSize, SettingsPage, enz_settings_dialog};
use enzui_iced_widgets::text::{TextSize, TextTone, enz_text};
use enzui_iced_widgets::toolbar_icon::enz_toolbar_icon;
use iced::widget::{Space, column, container, responsive, row};
use iced::{Element, Length};
use photos_library::catalog::{GallerySections, ImportLayout};

use crate::app::{Message, Photos};

pub(super) fn info(id: &str, title: &str, explanation: &str) -> Element<'static, Message> {
    enz_toolbar_icon("info", Message::Ignore)
        .id(iced::widget::Id::from(format!("photos-settings-info-{id}")))
        .aria_label(enzui_iced_core::localized!(
            "enzui-about-dialog-about",
            "name" => title,
        ))
        .tooltip(explanation.to_owned())
        .into_element()
}

pub(super) fn heading<'a>(
    title: &str,
    id: &str,
    explanation: &str,
    action: Option<Element<'a, Message>>,
) -> Element<'a, Message> {
    let mut header = row![
        enz_text(title.to_owned())
            .size(TextSize::Body)
            .weight_rung(enzui_iced_theme::WeightRung::Semibold),
        info(id, title, explanation),
        Space::new().width(Length::Fill),
    ]
    .spacing(4.0)
    .align_y(iced::Alignment::Center);
    if let Some(action) = action {
        header = header.push(action);
    }
    header.into()
}

pub(super) fn choice<'a>(
    app: &Photos,
    key: &'static str,
    title: &'static str,
    current: &str,
    choices: Vec<(String, Message)>,
) -> Element<'a, Message> {
    enz_preferences_row(title)
        .id(iced::widget::Id::from(format!("photos-setting-{key}")))
        .accessory_width(150.0)
        .label_min_width(90.0)
        .value_menu(
            current.to_owned(),
            app.settings_menu.as_deref() == Some(key),
            Message::SettingsMenu(Some(key.into())),
            Message::SettingsMenu(None),
            choices,
        )
        .into_element()
}

fn section<'a>(
    title: &str,
    id: &str,
    explanation: &str,
    body: Element<'a, Message>,
) -> Element<'a, Message> {
    enz_preferences_group(
        column![
            container(heading(title, id, explanation, None)).padding(iced::Padding::ZERO.left(
                enzui_iced_widgets::preferences_row::PreferencesRowTokens::default().padding_x
            )),
            body
        ]
        .spacing(4.0),
    )
    .aria_label(title.to_owned())
    .into_element()
}

/// The folder's name and where it is, such as "Trip to Lisbon" and "Pictures".
fn folder_place(app: &Photos, folder: &std::path::Path) -> (String, Option<String>) {
    let shown = crate::platform::storage::display_source_path(folder, &app.paths.storage.home);
    let Some((place, name)) = shown.rsplit_once('/') else {
        return (shown, None);
    };
    let place = match place {
        "~" => text("photos-folder-in-home"),
        "" => "/".to_owned(),
        _ => place
            .strip_prefix("~/")
            .map_or_else(|| place.to_owned(), |place| place.replace('/', " / ")),
    };
    (name.to_owned(), Some(place))
}

fn folder_row<'a>(app: &'a Photos, folder: &'a std::path::PathBuf) -> Element<'a, Message> {
    let shown = !app.catalog.hidden_folders.contains(folder);
    let (name, place) = folder_place(app, folder);
    let photos = match app.folder_count(folder) {
        _ if !shown => text("photos-folder-hidden"),
        0 if app.scanning => String::new(),
        0 => text("photos-folder-empty"),
        count => enzui_iced_core::localized!("photos-photo-count", "count" => count),
    };
    let detail = [place.unwrap_or_default(), photos]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    let id = photos_library::catalog::PhotoId::for_path(folder).0;
    let menu = &app.folder_menu;
    let menu = enz_kebab_menu_button(
        &menu.model,
        if menu.folder.as_ref() == Some(folder) {
            &menu.state
        } else {
            &menu.closed
        },
        |event| Message::FolderMenu(folder.clone(), event),
    )
    .trigger_icon("ellipsis")
    .alignment(Alignment::End)
    .aria_label(enzui_iced_core::localized!(
        "photos-folder-actions",
        "name" => name.clone(),
    ))
    .menu_id(iced::widget::Id::from(format!("photos-folder-menu-{id}")));
    enz_preferences_row(name)
        .subtitle(detail)
        .icon(if *folder == app.paths.photos {
            "folder-heart"
        } else {
            "folder"
        })
        .switch(shown, |shown| Message::ShowFolder(folder.clone(), shown))
        .id(iced::widget::Id::from(format!("photos-folder-shown-{id}")))
        .trailing(container(menu).padding(iced::Padding::ZERO.right(8.0)))
        .into_element()
}

fn folders_page(app: &Photos, width: f32) -> Element<'_, Message> {
    let pick = Message::Pick(crate::app::PickPurpose::Source);
    let id = iced::widget::Id::new("photos-add-folder");
    // The heading keeps the line to itself when both don't fit.
    let add: Element<'_, Message> = if width < enzui_iced_theme::text_scale::ui_px(360.0) {
        enz_toolbar_icon("plus", pick)
            .enabled(!app.busy)
            .aria_label(text("photos-add-folder-choose"))
            .tooltip(text("photos-add-folder-choose"))
            .id(id)
            .into_element()
    } else {
        enz_button(text("photos-add-folder-choose"), pick)
            .icon("plus")
            .enabled(!app.busy)
            .id(id)
            .into_element()
    };
    let rows = std::iter::once(&app.paths.photos)
        .chain(
            app.catalog
                .sources
                .iter()
                .filter(|source| **source != app.paths.photos),
        )
        .map(|folder| {
            use std::hash::{BuildHasher as _, BuildHasherDefault, DefaultHasher};
            let key = BuildHasherDefault::<DefaultHasher>::default().hash_one(folder);
            (key, folder_row(app, folder))
        });
    column![
        heading(
            &text("photos-folders-in-library"),
            "folders",
            &text("photos-photos-reads-these-folders-in-place-adding-a-"),
            Some(add),
        ),
        enz_row_card(rows),
        enz_text(text("photos-folders-hide-note"))
            .size(TextSize::Footnote)
            .tone(TextTone::Muted),
    ]
    .spacing(12.0)
    .into()
}

pub(crate) fn view(app: &Photos) -> Element<'_, Message> {
    responsive(move |size| {
        let prefs = &app.catalog.settings;
        let sections = choice(app, "sections", "Date separators", match prefs.sections { GallerySections::None => "None", GallerySections::Month => "Months", GallerySections::Day => "Days" }, vec![
            ("None".into(), Message::GallerySections(GallerySections::None)),
            ("Months".into(), Message::GallerySections(GallerySections::Month)),
            ("Days".into(), Message::GallerySections(GallerySections::Day)),
        ]);
        let sorting = choice(app, "sort", "Photo order", if prefs.oldest_first { "Oldest first" } else { "Newest first" }, vec![
            ("Newest first".into(), Message::OldestFirst(false)), ("Oldest first".into(), Message::OldestFirst(true)),
        ]);
        let cache_label = if prefs.thumbnail_cache_mb == 0 { "Off".into() } else { format!("{} MB", prefs.thumbnail_cache_mb) };
        let cache = choice(app, "thumbnail-cache", "Cache limit", &cache_label, [0, 10, 30, 50, 100, 250, 500].into_iter().map(|mb| (if mb == 0 { "Off".into() } else { format!("{mb} MB") }, Message::ThumbnailCacheLimit(mb))).collect());
        let usage = enz_preferences_row(format!("{:.1} MB · {} previews", app.thumbnail_usage.bytes as f64 / 1_000_000.0, app.thumbnail_usage.entries))
            .control(enz_toolbar_icon("trash-2", Message::ClearThumbnailCache).aria_label(text("photos-clear-cache")).tooltip(text("photos-clear-thumbnail-cache")).id(iced::widget::Id::new("photos-clear-thumbnail-cache")))
            .accessory_width(32.0).label_min_width(100.0).id(iced::widget::Id::new("photos-cache-usage"));
        let general = column![
            section("Library", "library", "Date separators group photo rows. Sorting changes their chronological order.", column![sections, sorting].into()),
            section(&text("photos-ai-title"), "local-ai", &text("photos-ai-search-help"),
                enz_preferences_row(text("photos-ai-search")).switch(prefs.description_search, Message::DescriptionSearch)
                    .id(iced::widget::Id::new("photos-setting-description-search")).into()),
            section("Previews", "previews", "Local thumbnail previews are saved on disk between launches. Clearing this cache never removes photos. Recent remote thumbnails are kept separately in memory.", column![cache, usage].into()),
            section("Display", "display", "Full thumbnails fit the whole photo inside each tile. The information panel setting is remembered when reopening Photos.", column![
                enz_preferences_row("Show full thumbnails").switch(prefs.contain_thumbnails, Message::ContainThumbnails).id(iced::widget::Id::new("photos-setting-contain")),
                enz_preferences_row("Show names on hover").switch(prefs.show_names, Message::ShowNames).id(iced::widget::Id::new("photos-setting-names")),
                enz_preferences_row("Show photo information").switch(app.catalog.viewer_info, |_| Message::ToggleInfo).id(iced::widget::Id::new("photos-setting-info")),
            ].into()),
        ].spacing(8.0);
        let mut folders = vec![app.paths.photos.clone()];
        for folder in &app.catalog.sources { if !folders.contains(folder) { folders.push(folder.clone()); } }
        if !folders.iter().any(|path| path == app.import_destination()) { folders.push(app.import_destination().to_owned()); }
        let label = |path: &std::path::Path| {
            if path == app.paths.photos { return app.paths.storage.label(path); }
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if folders.iter().filter(|folder| *folder != &app.paths.photos && folder.file_name() == path.file_name()).count() > 1 { format!("{name} · {}", path.parent().unwrap_or(path).display()) } else { name.into_owned() }
        };
        let destination = choice(app, "destination", "Import into", &label(app.import_destination()), folders.iter().map(|folder| (label(folder), Message::ImportDestination(folder.clone()))).collect());
        let layout = choice(app, "layout", "Folder layout", match prefs.import_layout { ImportLayout::Flat => "One folder", ImportLayout::PerImport => "Per import", ImportLayout::YearMonth => "Year / month" }, vec![
            ("One folder".into(), Message::ImportLayout(ImportLayout::Flat)), ("Per import".into(), Message::ImportLayout(ImportLayout::PerImport)), ("Year / month".into(), Message::ImportLayout(ImportLayout::YearMonth)),
        ]);
        let example = match prefs.import_layout { ImportLayout::Flat => "Photos / IMG_0001.jpg", ImportLayout::PerImport => "Photos / 2026-10-09 143000 Camera / IMG_0001.jpg", ImportLayout::YearMonth => "Photos / 2026 / 10 / IMG_0001.jpg" };
        let import_help = format!("Imports create new copies and never replace originals. Add destination folders on the Folders page. Current destination: {}. Example layout: {example}. Year/month uses the capture date, falling back to the file date.", app.import_destination().display());
        let import = section("Import copies", "import-copies", &import_help, column![destination, layout].into());
        let shortcuts = column![
            container(heading("Keyboard shortcuts", "shortcuts", "Click a shortcut to record a replacement. Escape cancels recording; Backspace restores its default. Reset all shortcuts restores every default.", None))
                .padding(iced::Padding::ZERO.left(enzui_iced_widgets::preferences_row::PreferencesRowTokens::default().padding_x)),
            enzui_iced_widgets::editable_shortcuts::enz_editable_shortcuts(&app.shortcuts, app.shortcut_capture.as_deref(), Message::Shortcut)
                .heading(false)
                .feedback(app.shortcut_feedback.as_ref().map(|(action, reason)| (action.as_str(), reason.as_str()))).into_element(),
        ].spacing(8.0);
        let selected = match app.settings_page.as_str() {
            "folders" | "imports" | "shortcuts" | "services" | "about" => app.settings_page.as_str(),
            _ => "gallery",
        };
        let builder = enz_settings_dialog(true, size)
            .title(text("photos-photos-settings"))
            .page_id_prefix("photos-settings-dialog")
            .size(DialogSize::Small)
            .page(SettingsPage::new("gallery", "General"), general)
            .page(SettingsPage::new("folders", text("photos-folders")), folders_page(app, size.width))
            .page(SettingsPage::new("imports", "Imports"), import)
            .page(SettingsPage::new("shortcuts", "Shortcuts"), shortcuts)
            .page_lazy(SettingsPage::new("services", enzui_iced_core::localization::text("photos-services")), move || super::cloud::settings(app))
            .page_lazy(enzui_iced_widgets::about_dialog::about_page(), || crate::about::INFO.page(Message::AboutLink))
            .selected(selected)
            .on_select(Message::SettingsPage)
            .stacked_navigation(app.settings_page_open, Message::SettingsBack)
            .on_done(Message::DismissDialog);
        let shortcuts_shown = selected == "shortcuts"
            && (app.settings_page_open
                || builder.resolved_nav() != enzui_iced_widgets::settings_dialog::SettingsNav::Stacked);
        let builder = if shortcuts_shown {
            builder.action(enzui_iced_widgets::editable_shortcuts::editable_shortcuts_reset_all_action(|| {
                Message::Shortcut(enzui_iced_widgets::editable_shortcuts::EditableShortcutsEvent::ResetAll)
            }))
        } else {
            builder
        };
        let sheet = builder.host_placement() == enzui_iced_widgets::modal_host::SurfacePlacement::BottomEdge;
        let surface = builder.into_presented_surface(Some(Box::new(|| Message::DismissDialog)));
        if sheet {
            return container(surface).center_x(Length::Fill).align_bottom(Length::Fill);
        }
        container(surface).center_x(Length::Fill).center_y(Length::Fill)
    }).into()
}
