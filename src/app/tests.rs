use std::collections::VecDeque;
use std::sync::Arc;

use iced::futures::{StreamExt, executor::block_on};
use image::{Rgba, RgbaImage};

use super::*;

fn fixture() -> (crate::platform::Paths, tempfile::TempDir) {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let paths = crate::platform::Paths {
        photos: sandbox.path().join("Photos"),
        catalog: sandbox.path().join("state/catalog.json"),
        storage: crate::platform::Storage::new(sandbox.path().to_owned(), "", None),
    };
    std::fs::create_dir_all(&paths.photos).expect("photos");
    RgbaImage::from_pixel(12, 8, Rgba([40, 80, 100, 255]))
        .save(paths.photos.join("first.png"))
        .expect("photo");
    RgbaImage::from_pixel(10, 6, Rgba([140, 80, 20, 255]))
        .save(paths.photos.join("second.png"))
        .expect("photo");
    (paths, sandbox)
}

fn app() -> (Photos, tempfile::TempDir) {
    let (paths, sandbox) = fixture();
    let (app, _startup) = Photos::new_at(paths);
    (app, sandbox)
}

#[test]
fn export_notice_uses_the_filename_until_a_portal_location_is_known() {
    let (mut app, sandbox) = app();
    let document = std::path::PathBuf::from("/run/flatpak/doc/token/copy.png");
    dispatch(&mut app, Message::ExportFinished(Ok(document.clone())));
    assert_eq!(app.notice, Some(("Saved copy.png".into(), false)));

    let destination = sandbox.path().join("copy.png");
    app.display_paths
        .insert(document.clone(), destination.clone());
    dispatch(&mut app, Message::ExportFinished(Ok(document)));
    assert_eq!(
        app.notice,
        Some((format!("Saved {}", destination.display()), false))
    );
}

pub(super) fn dispatch(app: &mut Photos, message: Message) {
    let localizer = crate::localization::catalog();
    localizer.select(vec!["en-US".parse().expect("locale")]);
    localizer.scope(|| {
        let task = app.update(message);
        settle(app, task);
    });
}

thread_local! {
    static IMAGE_RENDERER: iced::Renderer = block_on(<iced::Renderer as iced::advanced::renderer::Headless>::new(
        iced::advanced::renderer::Settings::default(), Some("tiny-skia"),
    )).expect("image renderer");
}

pub(super) fn settle(app: &mut Photos, task: iced::Task<Message>) {
    let mut tasks = VecDeque::from([task]);
    let mut outputs = 0;
    while let Some(task) = tasks.pop_front() {
        if let Some(mut stream) = iced_runtime::task::into_stream(task) {
            while let Some(action) = block_on(stream.next()) {
                if let iced_runtime::Action::Image(iced_runtime::image::Action::Allocate(
                    handle,
                    sender,
                )) = action
                {
                    IMAGE_RENDERER.with(|renderer| {
                        let _ = sender.send(iced::advanced::image::Renderer::load_image(
                            renderer, &handle,
                        ));
                    });
                } else if let iced_runtime::Action::Output(message) = action {
                    outputs += 1;
                    assert!(outputs < 200, "dispatcher did not settle");
                    tasks.push_back(app.update(message));
                }
            }
        }
    }
}

pub(super) fn loaded() -> (Photos, tempfile::TempDir) {
    let (paths, sandbox) = fixture();
    let (mut app, startup) = Photos::new_at(paths);
    settle(&mut app, startup);
    assert_eq!(app.library.photos.len(), 2);
    (app, sandbox)
}

#[test]
fn routing_edit_cancel_undo_save_and_export_preserve_original() {
    let (mut app, _sandbox) = loaded();
    let photo = app.library.photos[0].clone();
    let original = std::fs::read(&photo.path).expect("original");
    dispatch(&mut app, Message::Open(photo.id.clone()));
    dispatch(&mut app, Message::BeginEdit);
    dispatch(&mut app, Message::Adjust(Adjustment::Exposure, 1.0));
    assert_eq!(app.viewer.as_ref().expect("viewer").recipe.exposure, 1.0);
    dispatch(&mut app, Message::Undo);
    assert_eq!(app.viewer.as_ref().expect("viewer").recipe.exposure, 0.0);
    dispatch(&mut app, Message::Redo);
    dispatch(&mut app, Message::CancelEdit);
    assert_eq!(app.viewer.as_ref().expect("viewer").recipe.exposure, 0.0);
    dispatch(&mut app, Message::BeginEdit);
    dispatch(&mut app, Message::Rotate);
    dispatch(&mut app, Message::SaveEdit);
    let output = app.paths.photos.join("exported.png");
    dispatch(
        &mut app,
        Message::FolderChosen(PickPurpose::Export, output.clone()),
    );
    let exported = image::open(&output).expect("export");
    assert_eq!(exported.width(), photo.height);
    assert_eq!(exported.height(), photo.width);
    assert_eq!(std::fs::read(&photo.path).expect("source"), original);
    assert_eq!(
        crate::services::persistence::load(&app.paths.catalog)
            .expect("catalog")
            .edits[&photo.id]
            .quarter_turns,
        1
    );
}

fn exits(task: iced::Task<Message>) -> bool {
    let Some(mut stream) = iced_runtime::task::into_stream(task) else {
        return false;
    };
    while let Some(action) = block_on(stream.next()) {
        if matches!(action, iced_runtime::Action::Exit) {
            return true;
        }
    }
    false
}

#[test]
fn routing_close_preserves_edits_during_persistence_success_and_failure() {
    let (mut app, _sandbox) = loaded();
    let id = app.library.photos[0].id.clone();
    dispatch(&mut app, Message::Open(id.clone()));
    dispatch(&mut app, Message::BeginEdit);
    dispatch(&mut app, Message::Rotate);
    dispatch(&mut app, Message::CloseRequested);
    assert!(matches!(app.dialog, Some(Dialog::CloseEdits)));
    assert!(!app.close_requested);
    dispatch(&mut app, Message::DismissDialog);
    assert!(app.viewer.as_ref().expect("viewer").editing);
    let save = app.update(Message::SaveEdit);
    assert!(!exits(app.update(Message::CloseRequested)));
    assert!(app.close_requested);
    settle(&mut app, save);
    assert_eq!(app.saved_revision, app.revision);
    let saved = crate::services::persistence::load(&app.paths.catalog).expect("saved");
    assert_eq!(saved.edits[&id].quarter_turns, 1);
    assert!(exits(app.update(Message::CloseRequested)));

    let (mut app, _sandbox) = loaded();
    app.revision = 1;
    app.save_inflight = true;
    assert!(!exits(app.update(Message::CloseRequested)));
    assert!(!exits(app.update(Message::PersistenceFinished(
        1,
        Err("disk full".into())
    ))));
    assert!(!app.close_requested);
    assert_ne!(app.saved_revision, app.revision);
    assert!(app.notice.as_ref().expect("notice").1);
}

#[test]
fn routing_navigation_requires_edit_decision_and_cancel_keeps_the_session() {
    let (mut app, _sandbox) = loaded();
    let id = app.library.photos[0].id.clone();
    dispatch(&mut app, Message::Open(id.clone()));
    dispatch(&mut app, Message::BeginEdit);
    dispatch(&mut app, Message::Rotate);
    dispatch(&mut app, Message::BeginEdit);
    assert_eq!(
        app.viewer
            .as_ref()
            .expect("viewer")
            .before_edit
            .quarter_turns,
        0
    );
    assert_eq!(app.viewer.as_ref().expect("viewer").history.len(), 1);
    let other = app.library.photos[1].path.clone();
    dispatch(&mut app, Message::OpenExternal(other));
    assert!(matches!(app.dialog, Some(Dialog::LeaveEdits)));
    assert_eq!(app.viewer.as_ref().expect("viewer").id, id);
    dispatch(&mut app, Message::DismissDialog);
    dispatch(&mut app, Message::Navigate(Destination::Favorites));
    assert!(matches!(app.dialog, Some(Dialog::LeaveEdits)));
    assert_eq!(app.destination, Destination::Library);
    assert_eq!(app.viewer.as_ref().expect("viewer").recipe.quarter_turns, 1);
    dispatch(&mut app, Message::DismissDialog);
    assert!(app.pending_navigation.is_none());
    assert!(app.viewer.as_ref().expect("viewer").editing);
    let escape = crate::app::shortcuts::catalog(&app)
        .into_iter()
        .find(|binding| binding.id() == "photos-back")
        .expect("back binding");
    dispatch(&mut app, escape.command().clone());
    assert!(matches!(app.dialog, Some(Dialog::LeaveEdits)));
    dispatch(&mut app, Message::DismissDialog);
    dispatch(&mut app, Message::Back);
    dispatch(&mut app, Message::SaveAndContinue);
    assert!(app.viewer.is_none());
    assert_eq!(
        crate::services::persistence::load(&app.paths.catalog)
            .expect("saved")
            .edits[&id]
            .quarter_turns,
        1
    );
    dispatch(&mut app, Message::Open(id.clone()));
    dispatch(&mut app, Message::BeginEdit);
    dispatch(&mut app, Message::Rotate);
    dispatch(&mut app, Message::Back);
    dispatch(&mut app, Message::DiscardAndContinue);
    assert!(app.viewer.is_none());
    assert_eq!(app.catalog.edits[&id].quarter_turns, 1);
    dispatch(&mut app, Message::Open(id));
    dispatch(&mut app, Message::Undo);
    dispatch(&mut app, Message::CancelEdit);
    assert_eq!(app.viewer.as_ref().expect("viewer").recipe.quarter_turns, 1);
}

#[cfg(unix)]
#[test]
fn routing_catalog_loading_or_damage_cannot_silently_discard_user_choices() {
    let (mut app, _sandbox) = app();
    dispatch(&mut app, Message::DialogText("too soon".into()));
    dispatch(&mut app, Message::CreateAlbum);
    assert!(app.catalog.albums.is_empty());
    assert!(app.notice.as_ref().expect("loading notice").1);
    dispatch(
        &mut app,
        Message::CatalogLoaded(Err("damaged catalog".into())),
    );
    dispatch(&mut app, Message::CreateAlbum);
    assert!(app.catalog.albums.is_empty());
    let photo = app.library.photos[0].id.clone();
    dispatch(&mut app, Message::Favorite(photo));
    assert!(app.catalog.favorites.is_empty());
    assert_eq!(app.revision, 0);
}

#[test]
fn routing_crop_draft_requires_confirmation_and_supports_cancel_undo_redo() {
    let (mut app, _sandbox) = loaded();
    let id = app.library.photos[0].id.clone();
    dispatch(&mut app, Message::Open(id));
    dispatch(&mut app, Message::BeginEdit);
    dispatch(&mut app, Message::CropPreset(1));
    let viewer = app.viewer.as_ref().expect("viewer");
    assert!(viewer.drawing_crop && viewer.crop_draft.is_some());
    assert!(viewer.recipe.crop.is_none() && viewer.history.is_empty());
    let draft = photos_library::edit::Crop {
        x: 0.1,
        y: 0.2,
        width: 0.5,
        height: 0.6,
    };
    dispatch(&mut app, Message::CropRegion(draft));
    assert_eq!(app.viewer.as_ref().expect("viewer").crop_draft, Some(draft));
    dispatch(&mut app, Message::CancelCrop);
    assert!(app.viewer.as_ref().expect("viewer").recipe.crop.is_none());
    dispatch(&mut app, Message::DrawCrop);
    dispatch(&mut app, Message::CropRegion(draft));
    dispatch(&mut app, Message::ApplyCrop);
    assert_eq!(
        app.viewer.as_ref().expect("viewer").recipe.crop,
        Some(draft)
    );
    assert_eq!(app.viewer.as_ref().expect("viewer").history.len(), 1);
    dispatch(&mut app, Message::Undo);
    assert!(app.viewer.as_ref().expect("viewer").recipe.crop.is_none());
    dispatch(&mut app, Message::Redo);
    assert_eq!(
        app.viewer.as_ref().expect("viewer").recipe.crop,
        Some(draft)
    );
    dispatch(&mut app, Message::Undo);
    dispatch(&mut app, Message::Rotate);
    assert!(app.viewer.as_ref().expect("viewer").redo.is_empty());
}

fn folder_fixture(storage: Option<&str>) -> (Photos, tempfile::TempDir, Vec<std::path::PathBuf>) {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let folder = sandbox.path().join("qa");
    std::fs::create_dir(&folder).expect("folder");
    let files: Vec<_> = ["photo1.png", "photo2.png", "photo10.png"]
        .iter()
        .map(|name| {
            let path = folder.join(name);
            RgbaImage::from_pixel(6, 4, Rgba([90, 30, 10, 255]))
                .save(&path)
                .expect("sibling");
            std::fs::canonicalize(path).expect("canonical")
        })
        .collect();
    let paths = crate::platform::Paths {
        photos: sandbox.path().join("Pictures/Photos"),
        catalog: sandbox.path().join("state/catalog.json"),
        storage: crate::platform::Storage::new(
            sandbox.path().to_owned(),
            crate::platform::DEFAULT_USER_DIRS,
            storage,
        ),
    };
    let (app, _startup) = Photos::new_launch(
        paths,
        crate::platform::Launch {
            file: Some(files[1].clone()),
            ..Default::default()
        },
    );
    (app, sandbox, files)
}

fn open_direct(app: &mut Photos, path: &std::path::Path) {
    let photo = photos_library::scan::inspect_file(path).expect("inspect");
    let media = Arc::new(crate::services::load_photo(path, || false).expect("load"));
    dispatch(app, Message::FileOpened(0, Ok((photo, media))));
}

#[test]
fn folder_browse_in_flatpak_explains_unreadable_folders_and_keeps_writes_persistent() {
    let info = "[Application]\nname=dev.enzim.Photos\n[Context]\nfilesystems=xdg-pictures;xdg-videos:ro;\n";
    let (mut app, sandbox, files) = folder_fixture(Some(info));
    open_direct(&mut app, &files[1]);
    assert!(app.folder_unavailable());
    assert_eq!(app.viewer_neighbours(), (false, false));
    dispatch(&mut app, Message::Next(1));
    assert_eq!(app.selected_photo().expect("viewer").path, files[1]);
    assert!(
        app.notice
            .as_ref()
            .is_some_and(|(text, error)| !error && text.contains("Pictures and Videos"))
    );
    let lost = sandbox.path().join("Photos/photo2-edited.png");
    dispatch(
        &mut app,
        Message::FolderChosen(PickPurpose::Export, lost.clone()),
    );
    assert!(!lost.exists());
    assert!(
        app.notice
            .as_ref()
            .is_some_and(|(text, error)| *error && text.contains("lost when Photos closes"))
    );
    let videos = sandbox.path().join("Videos");
    dispatch(
        &mut app,
        Message::FolderChosen(PickPurpose::ImportDestination, videos),
    );
    assert_eq!(app.catalog.settings.import_destination, None);
    let kept = sandbox.path().join("Pictures/photo2-edited.png");
    std::fs::create_dir_all(kept.parent().expect("parent")).expect("pictures");
    dispatch(
        &mut app,
        Message::FolderChosen(PickPurpose::Export, kept.clone()),
    );
    assert!(image::open(&kept).is_ok());
}

#[test]
fn notices_auto_dismiss_for_both_success_and_error() {
    let (paths, _sandbox) = fixture();
    let (mut app, _) = Photos::new_at(paths);
    app.notice("Source folder added. Photos are read in place.", false);
    assert!(app.toasts.next_expiry().is_some());
    let after_success = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let _ = app.update(Message::Toast(
        enzui_iced_widgets::toast_host::ToastEvent::Tick(after_success),
    ));
    assert!(app.toasts.is_empty());
    assert!(app.notice.is_none());

    app.notice("Cannot access that folder.", true);
    assert!(app.toasts.next_expiry().is_some());
    let after_error = std::time::Instant::now() + std::time::Duration::from_secs(7);
    let _ = app.update(Message::Toast(
        enzui_iced_widgets::toast_host::ToastEvent::Tick(after_error),
    ));
    assert!(app.toasts.is_empty());
    assert!(app.notice.is_none());
}

#[test]
fn hidden_folders_stay_out_of_the_library() {
    let (mut app, sandbox) = app();
    let home = app.paths.photos.clone();
    let hidden = home.join("Receipts");
    let shown = hidden.join("Travel");
    let other = sandbox.path().join("Camera");
    for (folder, name) in [
        (&hidden, "receipt.png"),
        (&shown, "beach.png"),
        (&other, "camera.png"),
    ] {
        std::fs::create_dir_all(folder).expect("folder");
        std::fs::copy(home.join("first.png"), folder.join(name)).expect("photo");
    }
    app.catalog.sources = vec![hidden.clone(), shown, other.clone()];
    let _ = app.show_folder(hidden, false);
    let _ = app.show_folder(other, false);

    let saved = serde_json::to_string(&app.catalog).expect("catalog");
    let catalog: photos_library::catalog::Catalog = serde_json::from_str(&saved).expect("catalog");
    let skip: Vec<_> = catalog.hidden_folders.iter().cloned().collect();
    let found = crate::services::discovery(
        &home,
        &crate::services::roots(&home, &catalog),
        &skip,
        &[],
        || false,
        |_| {},
    );
    let mut names: Vec<_> = found
        .photos
        .iter()
        .filter_map(|photo| photo.path.file_name()?.to_str())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["beach.png", "first.png", "second.png"]);
}
