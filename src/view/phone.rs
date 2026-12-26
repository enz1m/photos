//! Phone-only view code.

use enzui_iced_core::localization::text;
use iced::Element;

use crate::app::{Message, Photos};

/// Phone: Library / Favorites / Imports / Albums in a bottom bar (hidden while a photo is open)
pub(super) fn with_phone_nav<'a>(app: &'a Photos, page: Element<'a, Message>) -> Element<'a, Message> {
    use crate::app::Destination;
    use enzui_iced_widgets::phone::{NavItem, enz_nav_pages};
    if !enzui_iced_widgets::phone::is_phone()
        || app.viewer.is_some()
        || app.cloud.open
        || !app.selection.is_empty()
    {
        return page;
    }
    let cur = &app.destination;
    let item = |icon: &'static str, label: &str, dest: Destination, on: bool| {
        NavItem::new(icon, text(label), on, Message::Navigate(dest))
    };
    let items = vec![
        item("images", "photos-library", Destination::Library, matches!(cur, Destination::Library | Destination::Source(_))),
        item("heart", "photos-favorites", Destination::Favorites, matches!(cur, Destination::Favorites)),
        item("import", "photos-imports", Destination::Imports, matches!(cur, Destination::Imports)),
        item("album", "photos-albums", Destination::Albums, matches!(cur, Destination::Albums | Destination::Album(_))),
    ];
    // the sections swipe sideways too
    enz_nav_pages(page, items)
}
