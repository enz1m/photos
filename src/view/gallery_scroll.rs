use std::cell::Cell;
use std::rc::Rc;

use enzui_iced_core::virtual_grid::TileGrid;
use enzui_iced_core::virtual_sequence::{
    ItemProvider, KeyedProvider, SequenceKey, VariableHeightModel,
};
use enzui_iced_widgets::text::{TextSize, enz_text};
use enzui_iced_widgets::virtual_list::enz_virtual_list_with_geometry;
use iced::advanced::layout::Measure;
use iced::advanced::widget::{Operation, Tree, operation};
use iced::advanced::{Layout, Shell, Widget, layout, mouse, overlay, renderer};
use iced::widget::{Row, Space, container, image, responsive};
use iced::{Element, Event, Length, Rectangle, Size, Vector};
use photos_library::catalog::GallerySections;

use crate::app::{Destination, Grouping, Message, Photos};

pub(crate) fn top_inset() -> f32 {
    enzui_iced_widgets::title_bar::titlebar_height() + 8.0
}
const HEADER_HEIGHT: f32 = 40.0;
type Tile = Option<image::Handle>;

#[derive(Clone)]
enum RowKind {
    Inset,
    Heading(String),
    Tiles { start: usize, count: usize },
}

#[derive(Clone)]
struct RowItem {
    kind: RowKind,
    tiles: Vec<(u64, Tile)>,
}

struct Rows<'a, P> {
    source: &'a P,
    layout: Rc<GalleryLayout>,
}

#[derive(Clone, Copy, PartialEq)]
struct LayoutKey {
    length: usize,
    columns: usize,
    sections: GallerySections,
    pitch: f32,
}

pub(crate) struct GalleryLayout {
    key: LayoutKey,
    rows: Vec<RowKind>,
    heights: Rc<VariableHeightModel>,
    pub(crate) tile_rows: Vec<(f32, usize, usize)>,
}

/// The tile below the title bar and how far it is scrolled past, kept until
/// the user scrolls away from `offset`.
#[derive(Clone, Copy)]
pub(crate) struct Anchor {
    tile: usize,
    rows: f32,
    pitch: f32,
    offset: f32,
}

impl GalleryLayout {
    fn anchor(&self, offset: f32) -> Option<Anchor> {
        let line = offset + top_inset();
        let row = self
            .tile_rows
            .partition_point(|(y, _, _)| y + self.key.pitch <= line);
        let (y, tile, _) = *self.tile_rows.get(row)?;
        Some(Anchor {
            tile,
            rows: (line - y) / self.key.pitch,
            pitch: self.key.pitch,
            offset,
        })
    }

    fn offset_of(&self, anchor: Anchor, viewport: f32) -> f32 {
        let row = self
            .tile_rows
            .partition_point(|(_, start, _)| *start <= anchor.tile);
        let Some((y, _, _)) = row.checked_sub(1).and_then(|row| self.tile_rows.get(row)) else {
            return 0.0;
        };
        // Above its first tile, a section shows a heading of fixed height.
        let past = if anchor.rows < 0.0 {
            anchor.rows * anchor.pitch
        } else {
            anchor.rows * self.key.pitch
        };
        let end = self.heights.total_height() - viewport;
        (y + past - top_inset()).min(end).max(0.0)
    }

    fn new(app: &Photos, key: LayoutKey) -> Self {
        let rows = plan(app, key.length, key.columns, key.sections);
        let mut y = 0.0;
        let mut tile_rows = Vec::new();
        let heights = VariableHeightModel::new(rows.iter().map(|kind| {
            let height = match kind {
                RowKind::Inset => top_inset(),
                RowKind::Heading(_) => HEADER_HEIGHT,
                RowKind::Tiles { start, count } => {
                    tile_rows.push((y, *start, *count));
                    key.pitch
                }
            };
            y += height;
            height
        }));
        Self {
            key,
            rows,
            heights: Rc::new(heights),
            tile_rows,
        }
    }

    fn for_grid(app: &Photos, key: LayoutKey, viewport: f32) -> Rc<Self> {
        let mut cached = app.library.gallery_layout.borrow_mut();
        if let Some(layout) = cached.as_ref().filter(|layout| layout.key == key) {
            return Rc::clone(layout);
        }
        let layout = Rc::new(Self::new(app, key));
        if let Some(old) = cached.as_ref().filter(|old| old.key.length == key.length) {
            let library = &app.library;
            let scrolled = library.scroll.get().y;
            let anchor = library
                .gallery_anchor
                .get()
                .filter(|anchor| (anchor.offset - scrolled).abs() < 1.0)
                .or_else(|| old.anchor(scrolled));
            if let Some(anchor) = anchor {
                let offset = layout.offset_of(anchor, viewport);
                library
                    .gallery_anchor
                    .set(Some(Anchor { offset, ..anchor }));
                library.gallery_reflow.set(Some(offset));
            }
        }
        *cached = Some(Rc::clone(&layout));
        layout
    }
}

impl<P: KeyedProvider<Tile>> ItemProvider<RowItem> for Rows<'_, P> {
    fn len(&self) -> u64 {
        self.layout.rows.len() as u64
    }

    fn item(&self, index: u64) -> Option<RowItem> {
        let kind = self.layout.rows.get(index as usize)?.clone();
        let tiles = if let RowKind::Tiles { start, count } = &kind {
            (*start..*start + *count)
                .filter_map(|index| {
                    self.source
                        .item(index as u64)
                        .map(|tile| (index as u64, tile))
                })
                .collect()
        } else {
            Vec::new()
        };
        Some(RowItem { kind, tiles })
    }
}

impl<P: KeyedProvider<Tile>> KeyedProvider<RowItem> for Rows<'_, P> {
    fn key(&self, index: u64) -> Option<SequenceKey> {
        match self.layout.rows.get(index as usize)? {
            RowKind::Inset => Some(SequenceKey::new("gallery-top-inset")),
            RowKind::Heading(label) => Some(SequenceKey::new(format!("gallery-date-{label}"))),
            RowKind::Tiles { start, .. } => self.source.key(*start as u64),
        }
    }

    fn index_of(&self, key: &SequenceKey) -> Option<u64> {
        (0..self.len()).find(|index| self.key(*index).as_ref() == Some(key))
    }
}

pub(crate) fn section_label(timestamp: i64, sections: GallerySections) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(timestamp, 0).map_or_else(
        || "Undated".into(),
        |date| {
            date.format(if sections == GallerySections::Day {
                "%e %B %Y"
            } else {
                "%B %Y"
            })
            .to_string()
            .trim()
            .to_owned()
        },
    )
}

fn plan(app: &Photos, length: usize, columns: usize, sections: GallerySections) -> Vec<RowKind> {
    let mut rows = vec![RowKind::Inset];
    let mut start = 0;
    while start < length {
        let end = if sections == GallerySections::None {
            length
        } else {
            use chrono::Datelike;
            let timestamp = |i: usize| app.library.photos[app.library.visible[i]].captured_at;
            let period = |i| {
                chrono::DateTime::from_timestamp(timestamp(i), 0).map(|date| {
                    (
                        date.year(),
                        date.month(),
                        if sections == GallerySections::Day {
                            date.day()
                        } else {
                            0
                        },
                    )
                })
            };
            let current = period(start);
            rows.push(RowKind::Heading(section_label(timestamp(start), sections)));
            (start + 1..length)
                .find(|&index| period(index) != current)
                .unwrap_or(length)
        };
        for row in (start..end).step_by(columns) {
            rows.push(RowKind::Tiles {
                start: row,
                count: columns.min(end - row),
            });
        }
        start = end;
    }
    rows
}

pub(crate) fn tiles<'a, P, F>(
    app: &'a Photos,
    source: &'a P,
    shell_geometry: enzui_iced_widgets::app_shell::ShellGeometry,
    grid: TileGrid,
    build: F,
) -> Element<'a, Message>
where
    P: KeyedProvider<Tile> + 'a,
    F: Fn(u64, &Tile) -> Element<'a, Message> + 'a,
{
    let build = Rc::new(build);
    let scrollbar = app.theme.theme().scrollbar.normalized();
    let mut scrollbar_insets = shell_geometry.scrollbar_safe_area();
    scrollbar_insets.top += app.theme.theme().spacing.sm();
    scrollbar_insets.bottom = scrollbar_insets.bottom.max(
        super::gallery::CONTROLS_INSET
            + super::controls::chrome_height()
            + app.theme.theme().spacing.sm(),
    );
    responsive(move |size| {
        let geometry = grid.stretch_for_width((size.width - scrollbar.hit_width).max(1.0));
        app.library.geometry.set(geometry);
        let pitch = geometry.tile_height + geometry.gap_y;
        let sections = if app.grouping == Grouping::All
            && !matches!(app.destination, Destination::Albums | Destination::Deleted)
        {
            app.catalog.settings.sections
        } else {
            GallerySections::None
        };
        let layout = GalleryLayout::for_grid(
            app,
            LayoutKey {
                length: source.len() as usize,
                columns: geometry.columns.max(1),
                sections,
                pitch,
            },
            size.height,
        );
        if let Some(y) = app.library.gallery_reflow.get() {
            app.library.scroll.set(Vector::new(0.0, y));
        }
        let heights = Rc::clone(&layout.heights);
        let source = Rc::new(Rows { source, layout });
        let build = Rc::clone(&build);
        let list =
            enz_virtual_list_with_geometry(source, heights, move |_, item| match &item.kind {
                RowKind::Inset => Space::new().height(top_inset()).into(),
                RowKind::Heading(label) => container(
                    enz_text(label)
                        .size(TextSize::Body)
                        .weight(iced::font::Weight::Semibold),
                )
                .center_y(HEADER_HEIGHT)
                .padding(iced::Padding::ZERO.left(4.0))
                .width(Length::Fill)
                .into(),
                RowKind::Tiles { .. } => {
                    let mut row = Row::new().spacing(geometry.gap_x);
                    for (index, tile) in &item.tiles {
                        row = row.push(
                            container(build(*index, tile))
                                .width(geometry.tile_width)
                                .height(geometry.tile_height),
                        );
                    }
                    container(row).width(Length::Fill).height(pitch).into()
                }
            })
            .viewport_height(size.height)
            .self_scrolling(app.library.scroll.clone())
            .id(iced::widget::Id::new("photos-grid-scroll"))
            .on_scroll(Message::GridScroll)
            .scrollbar_tokens(scrollbar)
            .scrollbar_insets(scrollbar_insets)
            .cache_capacity(0)
            .into_element();
        Element::new(Reflow {
            child: list,
            offset: &app.library.gallery_reflow,
        })
    })
    .into()
}

/// Moves the list to the reflowed offset in the same layout pass, so no frame
/// shows the new columns at the old position.
struct Reflow<'a> {
    child: Element<'a, Message>,
    offset: &'a Cell<Option<f32>>,
}

impl Widget<Message, iced::Theme, iced::Renderer> for Reflow<'_> {
    fn diff(&mut self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_mut(&mut self.child));
    }
    fn size(&self) -> Size<Length> {
        self.child.as_widget().size()
    }
    fn layout(&mut self, tree: &mut Tree, renderer: &iced::Renderer, limits: &layout::Limits) {
        layout::frame(limits, self.size(), |limits| {
            self.child
                .as_widget_mut()
                .measure(&mut tree.children[0], renderer, limits)
        })
        .apply(tree);
        if let Some(y) = self.offset.take() {
            let layout = Layout::new(tree.size);
            let mut scroll = operation::scrollable::scroll_to::<()>(
                iced::widget::Id::new("photos-grid-scroll"),
                operation::scrollable::AbsoluteOffset {
                    x: None,
                    y: Some(y),
                },
                operation::Animation::Instant,
            );
            self.operate(tree, layout, &layout.bounds(), renderer, &mut scroll);
        }
    }
    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        let child = layout.children(&tree.children).next().expect("grid list");
        self.child.as_widget_mut().operate(
            &mut tree.children[0],
            child,
            viewport,
            renderer,
            operation,
        );
    }
    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let child = layout.children(&tree.children).next().expect("grid list");
        self.child.as_widget_mut().update(
            &mut tree.children[0],
            event,
            child,
            cursor,
            renderer,
            shell,
            viewport,
        );
        tree.children[0].refresh_frame_interest(self.child.as_widget());
        tree.refresh_frame_child(0);
    }
    fn frame_interest(&self, tree: &Tree) -> bool {
        tree.children.first().is_some_and(Tree::has_frame_interest)
    }
    fn update_frame(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let child = layout.children(&tree.children).next().expect("grid list");
        if tree.children[0].has_frame_interest() {
            self.child.as_widget_mut().update_frame(
                &mut tree.children[0],
                event,
                child,
                cursor,
                renderer,
                shell,
                viewport,
            );
        }
        tree.children[0].refresh_frame_interest(self.child.as_widget());
        tree.refresh_frame_child(0);
    }
    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let child = layout.children(&tree.children).next().expect("grid list");
        self.child.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            child,
            cursor,
            viewport,
        );
    }
    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let child = layout.children(&tree.children).next().expect("grid list");
        self.child.as_widget().mouse_interaction(
            &tree.children[0],
            child,
            cursor,
            viewport,
            renderer,
        )
    }
    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
        window: Size,
    ) -> Vec<overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        let child = layout.children(&tree.children).next().expect("grid list");
        self.child.as_widget_mut().overlay(
            &mut tree.children[0],
            child,
            renderer,
            viewport,
            translation,
            window,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(columns: usize) -> GalleryLayout {
        let pitch = 100.0;
        let tile_rows: Vec<_> = (0..300)
            .step_by(columns)
            .enumerate()
            .map(|(row, start)| (top_inset() + row as f32 * pitch, start, columns))
            .collect();
        let heights = std::iter::once(top_inset()).chain(tile_rows.iter().map(|_| pitch));
        GalleryLayout {
            key: LayoutKey {
                length: 300,
                columns,
                sections: GallerySections::None,
                pitch,
            },
            rows: Vec::new(),
            heights: Rc::new(VariableHeightModel::new(heights)),
            tile_rows,
        }
    }

    #[test]
    fn changing_the_columns_keeps_the_tile_at_the_top() {
        let anchor = layout(3).anchor(1025.0).expect("a visible tile");

        assert_eq!(anchor.tile, 30);
        assert_eq!(layout(5).offset_of(anchor, 400.0), 625.0);
        assert_eq!(layout(3).offset_of(anchor, 400.0), 1025.0);
        let top = layout(3).anchor(0.0).expect("a visible tile");
        assert_eq!(layout(5).offset_of(top, 400.0), 0.0);
    }
}
