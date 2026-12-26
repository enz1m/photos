use std::collections::VecDeque;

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

#[test]
fn back_closes_drawer_before_navigating_and_keeps_an_edited_album_name() {
    let (mut app, _dir) = loaded();
    app.destination = Destination::Albums;
    app.nav.overlay_open = true;
    let _ = app.phone_back();
    assert!(!app.nav.overlay_open);
    assert_eq!(app.destination, Destination::Albums);
    dispatch(&mut app, Message::Dialog(Dialog::NewAlbum));
    dispatch(&mut app, Message::DialogText("Trips".into()));
    let _ = app.phone_back();
    assert!(app.confirm_name_discard);
    let _ = app.phone_back();
    assert!(!app.confirm_name_discard);
    assert_eq!(app.dialog_text, "Trips");
    assert!(matches!(app.dialog, Some(Dialog::NewAlbum)));
}

#[test]
fn fallback_thumbs_preserve_textures_across_density_changes_within_budget() {
    let (mut app, _dir) = loaded();
    let photo = app.library.photos[0].clone();
    let handle = iced::widget::image::Handle::from_rgba(16, 16, vec![255u8; 16 * 16 * 4]);
    app.library.thumbnail_limit = 256;
    let key = crate::services::thumbnail_key(&photo, None, 256);
    let base = crate::services::photo_key(&photo, None);
    app.library.cache.borrow_mut().insert(key, handle.clone());
    app.library
        .fallback_thumbs
        .borrow_mut()
        .insert(base, handle);

    // Changing thumbnail_limit (as pinch-zooming does) misses exact `cache` but still
    // resolves the prior texture from the bounded fallback cache.
    app.library.thumbnail_limit = 512;
    assert!(app.library.thumbnail_for(&photo, None).is_some());

    // Bounded cache evicts older handles so memory never grows unboundedly.
    let mut small = enzui_iced_resources::HandleCache::new(2048);
    let tile = iced::widget::image::Handle::from_rgba(16, 16, vec![0u8; 16 * 16 * 4]); // 1024 B
    small.insert("a".to_owned(), tile.clone());
    small.insert("b".to_owned(), tile.clone());
    small.insert("c".to_owned(), tile);
    assert!(small.bytes() <= 2048);
    assert!(!small.contains(&"a".to_owned()));
    assert!(small.contains(&"c".to_owned()));
}
