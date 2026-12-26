use enzui_iced_core::list_selection::{ClickModifiers, SelectionOrder};
use std::cell::OnceCell;
use std::rc::Rc;

use super::gallery_scroll::tiles;
use enzui_iced_core::localization::text;
use enzui_iced_widgets::button::{ButtonKind, ButtonSize, enz_button};
use enzui_iced_widgets::icon::enz_icon;
use enzui_iced_widgets::image::{EnzImageFit, enz_image_handle};
use enzui_iced_widgets::pressable::{PressableStyle, enz_pressable};
use enzui_iced_widgets::status_page::enz_status_page;
use enzui_iced_widgets::text::{TextSize, TextTone, enz_text};
use enzui_iced_widgets::toolbar_icon::enz_toolbar_icon;
use iced::widget::{Space, column, container, row};
use iced::{Alignment, Element, Length};

use crate::app::trash::Event;
use crate::app::{Destination, Dialog, Grouping, Message, Photos};

/// Round ends on one row. Any rounder, and a second row would cut into the text.
const BAR_RADIUS: f32 = 22.0;

pub(crate) const CONTROLS_INSET: f32 = 20.0;

pub(crate) fn view(
    app: &Photos,
    geometry: enzui_iced_widgets::app_shell::ShellGeometry,
) -> Element<'_, Message> {
    let gallery = gallery(app, geometry);
    if app.shows_deleted()
        || !app.catalog.settings.description_search
        || app.query.trim().is_empty()
        || app.destination == Destination::Albums
    {
        return gallery;
    }
    let control = if app.ai.running() {
        enz_button(text("photos-ai-cancel-search"), Message::AiCancel)
    } else {
        enz_button(
            text("photos-ai-search"),
            Message::Ai(crate::app::ai::Action::Search),
        )
    };
    let mut controls = column![control.kind(ButtonKind::Quiet).size(ButtonSize::Sm)].spacing(4);
    if let Some(hint) = app.ai.settings_hint {
        controls = controls.push(super::ai_settings_hint(hint));
    }
    iced::widget::stack![
        gallery,
        container(super::controls::glass_chrome(controls))
            .align_left(Length::Fill)
            .align_bottom(Length::Fill)
            .padding(CONTROLS_INSET)
    ]
    .into()
}

fn gallery(
    app: &Photos,
    geometry: enzui_iced_widgets::app_shell::ShellGeometry,
) -> Element<'_, Message> {
    let sp = app.theme.theme().spacing;
    let deleted = app.shows_deleted();
    let count = if deleted {
        app.trash.visible.len()
    } else {
        app.library.visible.len()
    };
    let show_periods = !deleted
        && app.ai.matches.is_none()
        && app.grouping != Grouping::All
        && app.period_filter.is_none();
    let content = if app.destination == Destination::Albums {
        albums(app, geometry)
    } else if count == 0 {
        empty(app)
    } else if deleted {
        deleted_grid(app, geometry)
    } else if show_periods {
        periods(app, geometry)
    } else {
        grid(app, geometry)
    };
    let body: Element<'_, Message> = container(content)
        .id("photos-gallery-pane")
        .padding(iced::Padding {
            top: 0.0,
            right: 0.0,
            bottom: 0.0,
            left: if enzui_iced_widgets::phone::is_phone() {
                4.0
            } else {
                sp.sm()
            },
        })
        .height(Length::Fill)
        .width(Length::Fill)
        .into();
    let body = super::file_target(
        app,
        body,
        match app.destination {
            Destination::Album(id) => Some(id),
            _ => None,
        },
    );
    if show_periods || app.destination == Destination::Albums {
        return body;
    }
    // Phone: two fingers resize the thumbnails (as in Google / Apple Photos), no floating buttons
    let phone = enzui_iced_widgets::phone::is_phone();
    let body = if phone {
        enzui_iced_widgets::pinch::enz_pinch_area(body, Message::Pinch)
    } else {
        body
    };
    let controls: Element<'_, Message> = if count == 0 || deleted {
        Space::new().into()
    } else {
        super::controls::glass_chrome(
            row![
                enz_toolbar_icon("minus", Message::Density(-1))
                    .id(iced::advanced::widget::Id::new("photos-density-smaller"))
                    .aria_label(text("photos-smaller-thumbnails"))
                    .tooltip("")
                    .enabled(app.density > 0),
                enz_toolbar_icon("plus", Message::Density(1))
                    .id(iced::advanced::widget::Id::new("photos-density-larger"))
                    .aria_label(text("photos-larger-thumbnails"))
                    .tooltip("")
                    .enabled(app.density < 7)
            ]
            .spacing(4.0),
        )
    };
    // Recently deleted always says how long photos stay and can be emptied from its bar.
    let bar = !app.selection.is_empty() || (deleted && count > 0);
    let selection: Element<'_, Message> = if !bar {
        Space::new().into()
    } else {
        let bar_bg = app.theme.theme().palette.surface_elevated;
        let bar_border = app.theme.theme().palette.border;
        let bar_radius = app
            .theme
            .theme()
            .radius
            .step(app.theme.theme().shape.button_group)
            .min(BAR_RADIUS);
        let inner = container(
            enzui_iced_widgets::view_that_fits::enz_view_that_fits(vec![
                Box::new(move || {
                    container(bar_actions(app, false))
                        .width(Length::Fill.min(440.0))
                        .into()
                }),
                Box::new(move || bar_actions(app, true)),
            ])
            .id(iced::widget::Id::new("photos-selection-layout")),
        )
        .id("photos-selection-bar")
        .width(Length::Fill)
        .padding(8.0);
        let actions: Element<'_, Message> = if phone {
            container(inner)
                .style(move |_| iced::widget::container::Style {
                    background: Some(iced::Color { a: 0.96, ..bar_bg }.into()),
                    border: iced::Border {
                        color: bar_border,
                        width: 1.0,
                        radius: bar_radius.into(),
                    },
                    ..Default::default()
                })
                .into()
        } else {
            enzui_iced_widgets::glass::enz_glass(inner)
                .style(enzui_iced_theme::MaterialStyle::Regular)
                .radius(bar_radius)
                .into()
        };
        container(
            enzui_iced_widgets::clamp::enz_clamp(
                actions,
                enzui_iced_widgets::clamp::ClampSize::Wide,
            )
            .max_width(540.0)
            .into_element(),
        )
        .center_x(Length::Fill)
        .align_bottom(Length::Fill)
        .padding(iced::Padding {
            top: 12.0,
            right: 12.0,
            bottom: 20.0,
            left: 12.0,
        })
        .into()
    };
    let density: Element<'_, Message> = if !bar && !phone {
        container(
            iced::widget::mouse_area(controls)
                .on_press(Message::Ignore)
                .on_release(Message::Ignore),
        )
        .align_right(Length::Fill)
        .align_bottom(Length::Fill)
        .padding(CONTROLS_INSET)
        .into()
    } else {
        Space::new().into()
    };
    iced::widget::stack![body, selection, density].into()
}

fn bar_actions(app: &Photos, compact: bool) -> Element<'_, Message> {
    if app.shows_deleted() {
        deleted_actions(app, compact)
    } else {
        selection_actions(app, compact)
    }
}

fn deleted_actions(app: &Photos, compact: bool) -> Element<'_, Message> {
    let button = |label: &str, id: &'static str, kind, event| {
        enz_button(text(label), Message::Trash(event))
            .id(iced::advanced::widget::Id::new(id))
            .kind(kind)
            .size(ButtonSize::Sm)
    };
    let removable = |item: &crate::services::deleted::Item| item.days_left.is_some();
    let (lead, actions): (Element<'_, Message>, _) = if app.selection.is_empty() {
        let note = enz_text(text("photos-deleted-note"))
            .size(TextSize::Footnote)
            .tone(TextTone::Muted);
        let all = button(
            "photos-delete-all",
            "photos-deleted-all",
            ButtonKind::Destructive,
            Event::AskRemoveAll,
        )
        .enabled(!app.trash.busy && app.trash.items.iter().any(removable));
        let note = container(note).padding(iced::Padding::ZERO.left(6.0));
        (note.into(), row![all])
    } else {
        let clear = enz_toolbar_icon("x", Message::SelectionMode(false))
            .id(iced::advanced::widget::Id::new("photos-selection-mode"))
            .aria_label(text("photos-clear-selection"))
            .tooltip("");
        let count = selected_count(app.selected_deleted().count());
        let recover = button(
            "photos-recover",
            "photos-deleted-recover",
            ButtonKind::Quiet,
            Event::Recover,
        )
        .icon("archive-restore")
        .enabled(!app.trash.busy);
        let remove = button(
            "photos-delete-now",
            "photos-deleted-remove",
            ButtonKind::Destructive,
            Event::AskRemove,
        )
        .enabled(!app.trash.busy && app.selected_deleted().any(removable));
        (
            row![clear, count]
                .spacing(8.0)
                .align_y(Alignment::Center)
                .into(),
            row![recover, remove],
        )
    };
    let actions = actions.spacing(8.0).align_y(Alignment::Center);
    let lead = container(lead).width(Length::Fill);
    if compact {
        column![lead, container(actions).align_right(Length::Fill)]
            .spacing(8.0)
            .width(Length::Fill)
            .into()
    } else {
        row![lead, actions]
            .spacing(12.0)
            .align_y(Alignment::Center)
            .width(Length::Fill)
            .into()
    }
}

fn selected_count<'a>(count: usize) -> Element<'a, Message> {
    enz_text(enzui_iced_core::localized!("photos-selected-count", "count" => count))
        .size(TextSize::Body)
        .weight(iced::font::Weight::Semibold)
        .into()
}

fn selection_actions(app: &Photos, compact: bool) -> Element<'_, Message> {
    let clear = enz_toolbar_icon("x", Message::SelectionMode(false))
        .id(iced::advanced::widget::Id::new("photos-selection-mode"))
        .aria_label(text("photos-clear-selection"))
        .tooltip("");
    let selected = app.selection.selected_in_order(app.library.order()).len();
    let count = selected_count(selected);
    let favorite = enz_toolbar_icon("heart", Message::FavoriteSelection)
        .id(iced::advanced::widget::Id::new("photos-selection-favorite"))
        .aria_label(text("photos-favorite-selected-photos"))
        .tooltip("")
        .enabled(selected > 0);
    let album = enz_button(
        text("photos-add-to-album"),
        Message::Dialog(Dialog::AddToAlbum),
    )
    .id(iced::advanced::widget::Id::new("photos-selection-album"))
    .icon("folder-plus")
    .kind(ButtonKind::Quiet)
    .size(enzui_iced_widgets::button::ButtonSize::Sm)
    .enabled(selected > 0);
    let backup = enz_toolbar_icon(
        "cloud-upload",
        Message::Cloud(crate::app::cloud::Event::Backup(None)),
    )
    .id(iced::widget::Id::new("photos-selection-backup"))
    .aria_label("Upload to service…")
    .tooltip("Upload to service…")
    .enabled(selected > 0);
    let delete = enz_toolbar_icon("trash-2", Message::Trash(Event::Delete))
        .id(iced::widget::Id::new("photos-selection-delete"))
        .aria_label(text("photos-delete"))
        .tooltip("")
        .enabled(app.can_delete());
    if compact {
        column![
            row![clear, count]
                .spacing(8.0)
                .align_y(Alignment::Center)
                .width(Length::Fill),
            row![
                Space::new().width(Length::Fill),
                favorite,
                backup,
                delete,
                album
            ]
            .spacing(8.0)
            .align_y(Alignment::Center)
            .width(Length::Fill)
        ]
        .spacing(4.0)
        .width(Length::Fill)
        .into()
    } else {
        row![
            clear,
            count,
            Space::new().width(Length::Fill),
            favorite,
            backup,
            delete,
            album
        ]
        .spacing(8.0)
        .align_y(Alignment::Center)
        .width(Length::Fill)
        .into()
    }
}

impl enzui_iced_core::virtual_sequence::ItemProvider<Option<iced::widget::image::Handle>>
    for Photos
{
    fn len(&self) -> u64 {
        if self.shows_deleted() {
            self.trash.visible.len() as u64
        } else if self.destination == Destination::Albums {
            self.library.albums.len() as u64
        } else {
            self.library.groups.len() as u64
        }
    }
    fn item(&self, index: u64) -> Option<Option<iced::widget::image::Handle>> {
        let index = usize::try_from(index).ok()?;
        if self.shows_deleted() {
            let item = &self.trash.items[*self.trash.visible.get(index)?];
            return Some(self.library.thumbnail_for(&item.photo, item.edit.as_ref()));
        }
        let cover = if self.destination == Destination::Albums {
            self.library.albums.get(index)?.cover
        } else {
            self.library.groups.get(index)?.indices.first().copied()
        };
        let Some(photo) = cover.and_then(|index| self.library.photos.get(index)) else {
            return Some(None);
        };
        let recipe = self.library.recipes.get(&photo.id);
        Some(self.library.thumbnail_for(photo, recipe))
    }
}

impl enzui_iced_core::virtual_sequence::KeyedProvider<Option<iced::widget::image::Handle>>
    for Photos
{
    fn key(&self, index: u64) -> Option<enzui_iced_core::virtual_sequence::SequenceKey> {
        if self.shows_deleted() {
            let id = self.trash.order().get(usize::try_from(index).ok()?)?;
            return Some(enzui_iced_core::virtual_sequence::SequenceKey::new(&id.0));
        }
        if self.destination == Destination::Albums {
            return self
                .library
                .albums
                .get(usize::try_from(index).ok()?)
                .map(|album| {
                    enzui_iced_core::virtual_sequence::SequenceKey::new(format!(
                        "album-{}",
                        album.id
                    ))
                });
        }
        self.library
            .groups
            .get(usize::try_from(index).ok()?)
            .map(|group| {
                enzui_iced_core::virtual_sequence::SequenceKey::new(group.start.to_string())
            })
    }
    fn index_of(&self, key: &enzui_iced_core::virtual_sequence::SequenceKey) -> Option<u64> {
        if self.shows_deleted() {
            let order = self.trash.order();
            return order
                .iter()
                .position(|id| id.0 == key.as_str())
                .map(|index| index as u64);
        }
        if self.destination == Destination::Albums {
            let id = key.as_str().strip_prefix("album-")?.parse::<u64>().ok()?;
            return self
                .library
                .albums
                .iter()
                .position(|album| album.id == id)
                .map(|index| index as u64);
        }
        let start = key.as_str().parse::<i64>().ok()?;
        self.library
            .groups
            .iter()
            .position(|group| group.start == start)
            .map(|index| index as u64)
    }
}
impl enzui_iced_core::virtual_grid::TileProvider<Option<iced::widget::image::Handle>> for Photos {
    fn retention_hint(&self) -> Option<usize> {
        Some(0)
    }
}

fn periods(
    app: &Photos,
    geometry: enzui_iced_widgets::app_shell::ShellGeometry,
) -> Element<'_, Message> {
    tiles(
        app,
        app,
        geometry,
        enzui_iced_core::virtual_grid::TileGrid::new(280.0, 240.0).with_spacing(16.0, 20.0),
        move |index, cover| {
            let Some(group) = app.library.groups.get(index as usize) else {
                return Space::new().into();
            };
            let image: Element<'_, Message> = if let Some(cover) = cover {
                enz_image_handle(cover.clone())
                    .radius(app.theme.theme().radius.step(app.theme.theme().shape.media))
                    .height(Length::Fixed(180.0))
                    .into()
            } else {
                container(enz_icon("images").size(32.0))
                    .center_x(Length::Fill)
                    .center_y(Length::Fixed(180.0))
                    .into()
            };
            enz_pressable(
                column![
                    image,
                    container(column![
                        enz_text(&group.label).size(TextSize::Headline),
                        enz_text(enzui_iced_core::localized!("photos-photo-count", "count" => group.indices.len()))
                            .tone(TextTone::Muted)
                            .size(TextSize::Footnote)
                    ].spacing(4.0).align_x(iced::Alignment::End))
                        .align_x(iced::Alignment::End)
                        .width(Length::Fill)
                        .padding([6.0, 12.0])
                ]
                .spacing(6.0)
                .into(),
                Message::Period(group.start, group.end, group.label.clone()),
            )
            .style(PressableStyle::Plain)
            .aria_label(format!("Browse {}", group.label))
            .id(iced::advanced::widget::Id::from(format!(
                "photos-period-{}",
                group.start
            )))
            .into()
        },
    )
}

fn tile_grid(app: &Photos, width: f32) -> (f32, enzui_iced_core::virtual_grid::TileGrid) {
    if enzui_iced_widgets::phone::is_phone() {
        // phone (iOS / Google Photos): square tiles edge to edge, 2 px apart; a pinch changes the columns
        let cols = [8.0f32, 7.0, 6.0, 5.0, 4.0, 3.0, 2.0, 1.0][usize::from(app.density.min(7))];
        // the pane's left inset and the scrollbar's hit strip are taken from the width first;
        // the grid then stretches the tiles to fill the row
        let w = (width - 4.0 - 16.0).max(1.0);
        let side = ((w - 2.0 * (cols - 1.0)) / cols).floor().max(40.0);
        return (
            side,
            enzui_iced_core::virtual_grid::TileGrid::new(side, side).with_spacing(2.0, 2.0),
        );
    }
    let side =
        [64.0, 88.0, 112.0, 144.0, 176.0, 224.0, 280.0, 352.0][usize::from(app.density.min(7))];
    (
        side,
        enzui_iced_core::virtual_grid::TileGrid::new(side, side).with_spacing(12.0, 16.0),
    )
}

fn deleted_grid(
    app: &Photos,
    geometry: enzui_iced_widgets::app_shell::ShellGeometry,
) -> Element<'_, Message> {
    let (side, grid) = tile_grid(app, geometry.content_width);
    tiles(app, app, geometry, grid, move |index, thumbnail| {
        let Some(item) = app
            .trash
            .visible
            .get(index as usize)
            .map(|index| &app.trash.items[*index])
        else {
            return Space::new().into();
        };
        let id = &item.photo.id;
        let select = Message::Trash(Event::Clicked(id.clone(), ClickModifiers::TOGGLE));
        let tile = super::media_tile::view(
            app,
            super::media_tile::Tile {
                // Nothing may take a deleted photo from here but Recover.
                paths: Rc::default(),
                key: id.0.clone(),
                label: item.photo.name.clone(),
                thumbnail: thumbnail.clone(),
                loading: false,
                side,
                selected: app.selection.contains(id),
                video: photos_library::scan::is_video_path(&item.photo.path),
                note: Some(item.days_left.map_or_else(
                    || text("photos-deleted-kept"),
                    // The last day counts until the photo is gone.
                    |days| enzui_iced_core::localized!("photos-days-left", "count" => days.max(1)),
                )),
                open: select.clone(),
                select,
            },
            move |m| {
                Message::Trash(Event::Clicked(
                    id.clone(),
                    ClickModifiers {
                        toggle: m.control(),
                        range: m.shift(),
                    },
                ))
            },
        );
        enzui_iced_widgets::context_target::enz_context_target(tile, move |at| {
            Message::OpenContext(crate::app::context::Target::Deleted(id.clone()), at)
        })
        .id(iced::advanced::widget::Id::from(format!(
            "photos-context-{}",
            id.0
        )))
        .label(format!("Actions for {}", item.photo.name))
        .into()
    })
}

fn grid(
    app: &Photos,
    geometry: enzui_iced_widgets::app_shell::ShellGeometry,
) -> Element<'_, Message> {
    let (side, grid) = tile_grid(app, geometry.content_width);
    let source = &app.library;
    let selected_paths = OnceCell::new();
    let grid = tiles(app, source, geometry, grid, move |index, thumbnail| {
        let Some(photo) = app
            .library
            .visible
            .get(index as usize)
            .and_then(|index| app.library.photos.get(*index))
        else {
            return Space::new().into();
        };
        let thumbnail = thumbnail.clone();
        let selected = app.selection.contains(&photo.id);
        let tile = super::media_tile::view(
            app,
            super::media_tile::Tile {
                paths: if selected {
                    Rc::clone(selected_paths.get_or_init(|| {
                        app.library
                            .photos
                            .iter()
                            .filter(|photo| app.selection.contains(&photo.id))
                            .map(|photo| photo.path.as_path())
                            .collect()
                    }))
                } else {
                    [photo.path.as_path()].into()
                },
                key: photo.id.0.clone(),
                label: photo.name.clone(),
                thumbnail,
                loading: false,
                side,
                selected,
                video: photos_library::scan::is_video_path(&photo.path),
                note: None,
                open: Message::Open(photo.id.clone()),
                select: Message::TileClicked(
                    photo.id.clone(),
                    enzui_iced_core::list_selection::ClickModifiers::TOGGLE,
                ),
            },
            move |m| {
                Message::TileClicked(
                    photo.id.clone(),
                    enzui_iced_core::list_selection::ClickModifiers {
                        toggle: m.control(),
                        range: m.shift(),
                    },
                )
            },
        );
        enzui_iced_widgets::context_target::enz_context_target(tile, move |at| {
            Message::OpenContext(crate::app::context::Target::Photo(photo.id.clone()), at)
        })
        .id(iced::advanced::widget::Id::from(format!(
            "photos-context-{}",
            photo.id.0
        )))
        .label(format!("Actions for {}", photo.name))
        .into()
    });
    enzui_iced_widgets::drag_autoscroll_host::enz_drag_autoscroll_host(
        super::selection_surface::surface(app, grid),
        iced::widget::Id::new("photos-grid-scroll"),
        enzui_iced_core::drag_autoscroll::AutoScroll::new(32.0, 480.0),
    )
    .on_scrolled(Message::AutoScrolled)
    .width(Length::Fill)
    .height(Length::Fill)
    .into_element()
}

fn empty(app: &Photos) -> Element<'_, Message> {
    let deleted_heading = text("photos-deleted-empty");
    let (heading, body) = if !app.query.is_empty() {
        ("No matching photos", text("photos-ai-no-search-results"))
    } else {
        match app.destination {
            Destination::Favorites => (
                "Your favorites, all together",
                "Open a photo and choose the heart to keep it here.".into(),
            ),
            Destination::Album(_) => (
                "This album is ready for photos",
                "Open any photo and use Add to album to collect it here.".into(),
            ),
            Destination::Deleted => (deleted_heading.as_str(), text("photos-deleted-note")),
            Destination::Imports => {
                let watched = app
                    .paths
                    .photos
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("Photos");
                (
                    "Bring your photos home",
                    format!("Import a folder to copy its photos into your {watched} folder."),
                )
            }
            _ => {
                let watched = app
                    .paths
                    .photos
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("Photos");
                (
                    "A home for your photos",
                    format!(
                        "Photos reads your {watched} folder. Import pictures or add a folder to get started."
                    ),
                )
            }
        }
    };
    let mut page = enz_status_page(heading)
        .icon(if app.shows_deleted() {
            "trash-2"
        } else {
            "images"
        })
        .description(body)
        .id_prefix("photos-empty");
    if !app.shows_deleted() {
        page = page.primary_action(
            enzui_iced_core::Action::new("photos-empty-import", Message::Dialog(Dialog::Import))
                .with_label(text("photos-import")),
        );
    }
    empty_page(app, page.into_element())
}

fn empty_page<'a>(app: &Photos, page: Element<'a, Message>) -> Element<'a, Message> {
    container(page)
        .padding([0.0, app.theme.theme().spacing.lg()])
        .center(Length::Fill)
        .into()
}

fn albums(
    app: &Photos,
    geometry: enzui_iced_widgets::app_shell::ShellGeometry,
) -> Element<'_, Message> {
    if app.library.albums.is_empty() {
        let searching = !app.query.trim().is_empty();
        let (title, description) = if searching {
            ("No matching albums", "Try another name.")
        } else {
            (
                "No albums yet",
                "Create an album to collect your favorite moments.",
            )
        };
        let mut page = enz_status_page(title)
            .icon("album")
            .description(description);
        if !searching && enzui_iced_widgets::phone::is_phone() {
            // the desktop sidebar's "New album" (a phone has no sidebar)
            page = page.primary_action(
                enzui_iced_core::action::Action::new(
                    "photos-new-album-empty",
                    Message::Dialog(crate::app::Dialog::NewAlbum),
                )
                .with_label("New album"),
            );
        }
        return empty_page(app, page.into_element());
    }
    tiles(
        app,
        app,
        geometry,
        enzui_iced_core::virtual_grid::TileGrid::new(240.0, 238.0).with_spacing(16.0, 20.0),
        move |index, cover| {
            let Some(album) = app.library.albums.get(index as usize) else {
                return Space::new().into();
            };
            let image: Element<'_, Message> = if let Some(handle) = cover {
                enz_image_handle(handle.clone())
                    .fit(EnzImageFit::Cover)
                    .radius(app.theme.theme().radius.step(app.theme.theme().shape.media))
                    .height(Length::Fixed(180.0))
                    .into()
            } else {
                container(enz_icon("album").size(40.0))
                    .center_x(Length::Fill)
                    .center_y(Length::Fixed(180.0))
                    .into()
            };
            enz_pressable(
                column![
                    image,
                    enz_text(&album.name).size(TextSize::Headline).lines(1),
                    enz_text(
                        enzui_iced_core::localized!("photos-photo-count", "count" => album.count)
                    )
                    .tone(TextTone::Muted)
                    .size(TextSize::Footnote)
                ]
                .spacing(6.0)
                .into(),
                Message::Navigate(Destination::Album(album.id)),
            )
            .style(PressableStyle::Plain)
            .aria_label(format!("Open album {}", album.name))
            .id(iced::advanced::widget::Id::from(format!(
                "photos-album-{}",
                album.id
            )))
            .into()
        },
    )
}
