use super::*;

pub(super) fn simulator(
    app: &Photos,
    width: f32,
    height: f32,
) -> iced_test::Simulator<'_, Message> {
    app.viewport_width.set(width);
    let localizer = crate::localization::catalog();
    localizer.select(vec!["en-US".parse().expect("locale")]);
    iced_test::Simulator::with_size(
        iced::Settings::default(),
        iced::Size::new(width, height),
        localizer.view(|| app.view()),
    )
}

#[test]
fn viewer_focused_arrows_and_image_menu_keep_navigation_and_copy_ownership() {
    use super::tests::dispatch;
    use iced::keyboard::key::Named;
    let (mut app, _sandbox) = super::tests::loaded();
    let first = app.library.photos[app.library.visible[0]].id.clone();
    let second = app.library.photos[app.library.visible[1]].id.clone();
    dispatch(&mut app, Message::Open(first.clone()));
    let owner = app.viewer_owner().expect("viewer owner");
    let mut ui = simulator(&app, 960.0, 720.0);
    ui.click(iced::widget::Id::new("photos-viewer"))
        .expect("focus image");
    assert_eq!(ui.tap_key(Named::ArrowRight), iced::event::Status::Captured);
    let messages: Vec<_> = ui.into_messages().collect();
    assert!(messages.iter().any(|m| matches!(m, Message::Next(1))));
    assert!(!messages.iter().any(|m| matches!(m, Message::Transform(_))));
    for message in messages {
        dispatch(&mut app, message);
    }
    assert_eq!(app.viewer.as_ref().expect("next photo").id, second);
    let generation = app.load_generation;
    dispatch(&mut app, Message::Next(1));
    assert_eq!(
        app.load_generation, generation,
        "the last photo must keep its zoom and load"
    );
    let stale = app.update(Message::ViewerCommand(owner, Box::new(Message::SaveCopy)));
    drop(stale);
    assert!(app.dialog.is_none());
    assert!(app.chooser_request.is_none());
    let selection = app.selection.mode();
    let mut ui = simulator(&app, 960.0, 720.0);
    let bounds = ui
        .find(iced::widget::Id::new("photos-viewer"))
        .expect("image")
        .visible_bounds()
        .expect("visible image");
    ui.point_at(bounds.center());
    ui.simulate([
        iced::Event::Mouse(iced::mouse::Event::ButtonPressed(
            iced::mouse::Button::Right,
        )),
        iced::Event::Mouse(iced::mouse::Event::ButtonReleased(
            iced::mouse::Button::Right,
        )),
    ]);
    for message in ui.into_messages() {
        dispatch(&mut app, message);
    }
    assert!(app.context.is_open());
    assert_eq!(app.selection.mode(), selection);
    let mut ui = simulator(&app, 960.0, 720.0);
    ui.draw(&app.theme());
    assert!(ui.find("Copy image").is_ok());
    assert!(ui.find("Save copy…").is_ok());
    assert!(ui.find("Photo information").is_ok());
    ui.click("Save copy…").expect("save copy menu action");
    for message in ui.into_messages() {
        let task = app.update(message);
        drop(task);
    }
    assert!(app.dialog.is_none());
    assert_eq!(
        app.chooser_request
            .as_ref()
            .expect("file chooser")
            .0
            .purpose,
        super::PickPurpose::Export
    );
    assert_eq!(app.viewer.as_ref().expect("same source").id, second);
}

#[test]
fn gallery_marquee_starts_on_empty_space_and_preserves_tile_gestures() {
    let (app, _sandbox) = super::tests::loaded();
    let id = &app.library.photos[app.library.visible[0]].id;
    for starts_on_tile in [false, true] {
        let mut ui = simulator(&app, 960.0, 720.0);
        let tile = ui
            .find(iced::widget::Id::from(format!("photos-tile-{}", id.0)))
            .expect("photo tile")
            .visible_bounds()
            .expect("visible tile");
        let start = if starts_on_tile {
            tile.center()
        } else {
            iced::Point::new(tile.x + 8.0, tile.y + tile.height + 6.0)
        };
        ui.point_at(start);
        ui.simulate([iced::Event::Mouse(iced::mouse::Event::ButtonPressed(
            iced::mouse::Button::Left,
        ))]);
        let end = iced::Point::new(tile.x + tile.width - 8.0, tile.y + 8.0);
        ui.point_at(end);
        ui.simulate([iced::Event::Mouse(iced::mouse::Event::CursorMoved {
            position: end,
        })]);
        ui.simulate([iced::Event::Mouse(iced::mouse::Event::ButtonReleased(
            iced::mouse::Button::Left,
        ))]);
        let selections: Vec<_> = ui
            .into_messages()
            .filter_map(|message| match message {
                Message::DragSelection(_, ids) => Some(ids),
                _ => None,
            })
            .collect();
        if starts_on_tile {
            assert!(
                selections.is_empty(),
                "tile drag must reach its native source"
            );
        } else {
            assert!(
                selections.iter().any(|ids| ids.contains(id)),
                "empty-space marquee selects covered photos"
            );
        }
    }
}

#[test]
fn gallery_reuses_geometry_then_rebuilds_after_resize_and_projection_change() {
    use std::rc::Rc;

    fn layout(app: &Photos, width: f32) -> Rc<crate::view::gallery_scroll::GalleryLayout> {
        drop(simulator(app, width, 720.0));
        app.library
            .gallery_layout
            .borrow()
            .clone()
            .expect("gallery layout")
    }

    let (mut app, _sandbox) = super::tests::loaded();
    app.catalog.settings.sections = photos_library::catalog::GallerySections::Month;

    let first = layout(&app, 1200.0);
    assert!(Rc::ptr_eq(&first, &layout(&app, 1200.0)));
    let wide_column_count = app.library.geometry.get().columns;
    let narrow = layout(&app, 450.0);
    assert!(app.library.geometry.get().columns < wide_column_count);
    assert!(!Rc::ptr_eq(&first, &narrow));

    app.catalog.settings.oldest_first = !app.catalog.settings.oldest_first;
    app.refresh_projection();
    let reversed = layout(&app, 450.0);
    assert!(!Rc::ptr_eq(&narrow, &reversed));
    assert_eq!(narrow.tile_rows, reversed.tile_rows);

    let matching = &app.library.photos[app.library.visible[0]];
    app.query = matching.name.clone();
    app.refresh_projection();
    assert!(app.library.gallery_layout.borrow().is_none());
    let filtered = layout(&app, 450.0);
    assert_eq!(filtered.tile_rows.iter().map(|row| row.2).sum::<usize>(), 1);
    assert!(!Rc::ptr_eq(&reversed, &filtered));
}
