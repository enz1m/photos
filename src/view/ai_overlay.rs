//! Draws AI results over the photo: the selected subject or object with a
//! soft scrim and a glowing outline, found objects, and recognized text.
//!
//! The overlay matches the viewer's image size, fit and transform, so its
//! marks stay on the photo at every zoom, pan and display scale. It never
//! captures pointer input; a click without movement on a mark selects it.

use enzui_iced_core::image_space::ImageProjection;
use enzui_iced_core::zoom_pan::{ViewTransform, ViewportGeometry, ZoomRange, clamp_transform};
use iced::advanced::image::Renderer as _;
use iced::mouse;
use iced::widget::canvas::{self, Frame, Geometry, Path, Stroke, Text};
use iced::{Color, ContentFit, Element, Length, Point, Rectangle, Renderer, Size, Theme};

use crate::app::ai::{Action, Focus, REVEAL, Session};
use crate::app::{Message, Photos};

/// A press that moves less than this is a click.
const CLICK_SLOP: f32 = 5.0;

// A canvas draws images above its paths, so the raster scrim gets its own
// layer beneath the marks.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Layer {
    Scrim,
    Marks,
}

struct Overlay<'a> {
    layer: Layer,
    session: &'a Session,
    handle: iced::widget::image::Handle,
    transform: ViewTransform,
    /// Reveal progress, 0..=1; 1 when settled or with reduced motion.
    reveal: f32,
    accent: Color,
    /// Whether found objects are shown.
    objects: bool,
}

pub(super) fn view<'a>(
    app: &'a Photos,
    handle: &iced::widget::image::Handle,
    transform: ViewTransform,
) -> Option<Element<'a, Message>> {
    let session = app.ai_session()?;
    let showing_objects = session.objects.as_ref().is_some_and(|o| !o.is_empty())
        && matches!(session.focus, Focus::None | Focus::Object(_))
        && app.ai.panel;
    let shows_something = session.selection().is_some()
        || showing_objects
        || (session.focus == Focus::Text && session.lines.as_ref().is_some_and(|l| !l.is_empty()));
    if !shows_something {
        return None;
    }
    let reveal = match app.ai.revealed {
        Some(started) if !app.theme.reduced_motion() => {
            (started.elapsed().as_secs_f32() / REVEAL.as_secs_f32()).clamp(0.0, 1.0)
        }
        _ => 1.0,
    };
    let accent = app.theme.theme().palette.accent;
    let layer = |layer| -> Element<'a, Message> {
        canvas::Canvas::new(Overlay {
            layer,
            session,
            handle: handle.clone(),
            transform,
            reveal,
            accent,
            objects: showing_objects,
        })
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    };
    let scrim = (session.focus != Focus::Text && session.selection().is_some())
        .then(|| layer(Layer::Scrim));
    Some(
        iced::widget::Stack::with_children(scrim.into_iter().chain([layer(Layer::Marks)]))
            .width(Length::Fill)
            .height(Length::Fill)
            .into(),
    )
}

fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

// The GPU dash walker joins sampled endpoints with chords, even across gaps.
fn selection_highlight(outline: &Path, reveal: f32) -> Path {
    const DASH: f32 = 24.0;
    const PERIOD: f32 = DASH + 220.0;
    let offset = (1.0 - ease_out(reveal)) * 3.0 * PERIOD % PERIOD;
    Path::new(|builder| {
        let mut phase = offset;
        let mut drawing = false;
        for edge in outline.raw().iter() {
            if !edge.is_edge() {
                phase = offset;
                drawing = false;
                continue;
            }
            let from = edge.from();
            let to = edge.to();
            let length = from.distance_to(to);
            let at = |distance| {
                let p = from.lerp(to, distance / length);
                Point::new(p.x, p.y)
            };
            let mut cursor = 0.0;
            while cursor < length {
                let lit = phase < DASH;
                let boundary = if lit { DASH } else { PERIOD };
                let step = (boundary - phase).min(length - cursor);
                if lit {
                    if !drawing {
                        builder.move_to(at(cursor));
                    }
                    builder.line_to(at(cursor + step));
                }
                drawing = lit;
                cursor += step;
                phase = (phase + step) % PERIOD;
            }
        }
    })
}

impl Overlay<'_> {
    fn projection(&self, renderer: &Renderer, size: Size) -> Option<(ImageProjection, Size)> {
        let measured = renderer.measure_image(&self.handle)?;
        let image = Size::new(measured.width as f32, measured.height as f32);
        let geometry = ViewportGeometry::new(image, size, ContentFit::Contain);
        let transform = clamp_transform(self.transform, geometry, ZoomRange::default());
        ImageProjection::from_geometry(Point::ORIGIN, geometry, transform).map(|p| (p, image))
    }

    fn rect(projection: ImageProjection, image: Size, rect: [f32; 4]) -> Rectangle {
        let a =
            projection.image_to_display(Point::new(rect[0] * image.width, rect[1] * image.height));
        let b = projection.image_to_display(Point::new(
            (rect[0] + rect[2]) * image.width,
            (rect[1] + rect[3]) * image.height,
        ));
        Rectangle::new(a, Size::new(b.x - a.x, b.y - a.y))
    }

    fn draw_scrim(
        &self,
        frame: &mut Frame,
        projection: ImageProjection,
        image: Size,
        selection: &crate::services::ai_mask::Selection,
    ) {
        let appear = ease_out((self.reveal * 2.5).min(1.0));
        let whole = Self::rect(projection, image, [0.0, 0.0, 1.0, 1.0]);
        frame.draw_image(
            whole,
            canvas::Image::new(selection.scrim.clone())
                .filter_method(iced::widget::image::FilterMethod::Linear)
                .opacity(appear),
        );
    }

    fn draw_selection(
        &self,
        frame: &mut Frame,
        projection: ImageProjection,
        image: Size,
        selection: &crate::services::ai_mask::Selection,
    ) {
        let appear = ease_out((self.reveal * 2.5).min(1.0));
        // Edges along the photo's border are not part of the subject's outline.
        let on_border = |p: &[f32; 2]| p.iter().any(|v| *v <= 0.002 || *v >= 0.998);
        let mut builder = canvas::path::Builder::new();
        for contour in selection.contours.iter() {
            let display = |p: &[f32; 2]| {
                projection.image_to_display(Point::new(p[0] * image.width, p[1] * image.height))
            };
            let closed = contour.iter().chain(contour.first());
            let mut previous: Option<&[f32; 2]> = None;
            for point in closed {
                match previous {
                    Some(last) if !(on_border(last) && on_border(point)) => {
                        builder.line_to(display(point));
                    }
                    _ => builder.move_to(display(point)),
                }
                previous = Some(point);
            }
        }
        let outline = builder.build();
        // A soft accent glow under a crisp light edge.
        for (width, alpha) in [(9.0, 0.10), (5.0, 0.22)] {
            frame.stroke(
                &outline,
                Stroke::default()
                    .with_color(Color {
                        a: alpha * appear,
                        ..self.accent
                    })
                    .with_width(width)
                    .with_line_join(canvas::LineJoin::Round),
            );
        }
        frame.stroke(
            &outline,
            Stroke::default()
                .with_color(Color {
                    a: 0.95 * appear,
                    ..Color::WHITE
                })
                .with_width(1.75)
                .with_line_join(canvas::LineJoin::Round),
        );
        // While revealing, a bright highlight travels once around the outline.
        if self.reveal < 1.0 {
            let fade = 1.0 - ease_out(((self.reveal - 0.6) / 0.4).max(0.0));
            frame.stroke(
                &selection_highlight(&outline, self.reveal),
                Stroke::default()
                    .with_color(Color {
                        a: 0.9 * fade,
                        ..self.accent
                    })
                    .with_width(3.5)
                    .with_line_cap(canvas::LineCap::Round),
            );
        }
    }

    fn draw_objects(&self, frame: &mut Frame, projection: ImageProjection, image: Size) {
        let Some(objects) = self.session.objects.as_ref() else {
            return;
        };
        let whole = Self::rect(projection, image, [0.0, 0.0, 1.0, 1.0]);
        let bounds = frame.size();
        let appear = ease_out((self.reveal * 2.0).min(1.0));
        let selected = match self.session.focus {
            Focus::Object(index) => Some(index),
            _ => None,
        };
        for (index, object) in objects.iter().enumerate() {
            if selected.is_some() && selected != Some(index) {
                continue;
            }
            let rect = Self::rect(projection, image, object.rect);
            let outline = self
                .session
                .object_masks
                .get(&index)
                .filter(|_| selected == Some(index));
            let outlined = outline.is_some();
            if !outlined {
                let path = Path::rounded_rectangle(rect.position(), rect.size(), 8.0.into());
                frame.fill(
                    &path,
                    Color {
                        a: 0.08 * appear,
                        ..self.accent
                    },
                );
                frame.stroke(
                    &path,
                    Stroke::default()
                        .with_color(Color {
                            a: 0.9 * appear,
                            ..Color::WHITE
                        })
                        .with_width(1.5),
                );
            }
            // The label sits above the box (or the outline, once there is one),
            // or inside it where the title bar or the photo's edge leaves no room.
            let rect = outline.map_or(rect, |selection| {
                let (x, y, w, h) = selection.bounds;
                let (mw, mh) = selection.matte.dimensions();
                Self::rect(
                    projection,
                    image,
                    [
                        x as f32 / mw.max(1) as f32,
                        y as f32 / mh.max(1) as f32,
                        w as f32 / mw.max(1) as f32,
                        h as f32 / mh.max(1) as f32,
                    ],
                )
            });
            let label = crate::app::ai::display_label(&object.label);
            let width = label.chars().count() as f32 * 7.2 + 18.0;
            let room = (whole.y.max(0.0) + super::gallery_scroll::top_inset()).max(4.0);
            let y = if rect.y - 26.0 >= room {
                rect.y - 26.0
            } else {
                rect.y.max(room) + 6.0
            };
            let x = (rect.x.max(whole.x) + if y > rect.y { 6.0 } else { 0.0 })
                .min(bounds.width - width - 4.0)
                .max(4.0);
            let pill = Rectangle::new(Point::new(x, y), Size::new(width, 22.0));
            frame.fill(
                &Path::rounded_rectangle(pill.position(), pill.size(), 11.0.into()),
                Color {
                    a: 0.92 * appear,
                    ..self.accent
                },
            );
            frame.fill_text(Text {
                content: label,
                position: Point::new(pill.x + 9.0, pill.center_y()),
                color: Color {
                    a: appear,
                    ..Color::WHITE
                },
                size: 12.5.into(),
                align_y: iced::alignment::Vertical::Center,
                max_width: pill.width,
                ..Text::default()
            });
        }
    }

    fn draw_text(&self, frame: &mut Frame, projection: ImageProjection, image: Size) {
        let Some(lines) = self.session.lines.as_ref() else {
            return;
        };
        let whole = Self::rect(projection, image, [0.0, 0.0, 1.0, 1.0]);
        frame.fill_rectangle(
            whole.position(),
            whole.size(),
            Color::from_rgba(0.0, 0.0, 0.0, 0.25),
        );
        for (index, line) in lines.iter().enumerate() {
            let rect = Self::rect(projection, image, line.rect).expand(3.0);
            let path = Path::rounded_rectangle(rect.position(), rect.size(), 4.0.into());
            let chosen = self.session.selected_line == Some(index);
            frame.fill(
                &path,
                Color {
                    a: if chosen { 0.45 } else { 0.18 },
                    ..self.accent
                },
            );
            frame.stroke(
                &path,
                Stroke::default()
                    .with_color(Color {
                        a: if chosen { 1.0 } else { 0.7 },
                        ..Color::WHITE
                    })
                    .with_width(if chosen { 1.75 } else { 1.0 }),
            );
        }
    }
}

impl canvas::Program<Message> for Overlay<'_> {
    /// Where an unmoved primary press started.
    type State = Option<Point>;

    fn update(
        &self,
        state: &mut Self::State,
        event: &iced::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        if self.layer == Layer::Scrim {
            return None;
        }
        match event {
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                *state = cursor.position_in(bounds);
                None
            }
            iced::Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                if let (Some(start), Some(now)) = (*state, cursor.position_in(bounds))
                    && start.distance(now) > CLICK_SLOP
                {
                    *state = None;
                }
                None
            }
            iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                let start = state.take()?;
                let point = cursor.position_in(bounds)?;
                if start.distance(point) > CLICK_SLOP {
                    return None;
                }
                // Marks are hit-tested where they were last drawn.
                let hit = HIT
                    .with(|cell| cell.borrow().clone())
                    .and_then(|marks| marks.at(point, self.session.focus))?;
                Some(canvas::Action::publish(Message::Ai(hit)))
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let Some((projection, image)) = self.projection(renderer, bounds.size()) else {
            return Vec::new();
        };
        if self.layer == Layer::Scrim {
            if let Some(selection) = self.session.selection() {
                frame.with_clip(Rectangle::with_size(bounds.size()), |frame| {
                    self.draw_scrim(frame, projection, image, selection);
                });
            }
            return vec![frame.into_geometry()];
        }
        Marks::remember(self, projection, image);
        frame.with_clip(Rectangle::with_size(bounds.size()), |frame| {
            match self.session.focus {
                Focus::Text => self.draw_text(frame, projection, image),
                _ => {
                    if let Some(selection) = self.session.selection() {
                        self.draw_selection(frame, projection, image, selection);
                    }
                    if self.objects {
                        self.draw_objects(frame, projection, image);
                    }
                }
            }
        });
        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        _state: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if self.layer == Layer::Scrim {
            return mouse::Interaction::default();
        }
        let Some(point) = cursor.position_in(bounds) else {
            return mouse::Interaction::default();
        };
        let over = HIT
            .with(|cell| cell.borrow().clone())
            .and_then(|marks| marks.at(point, self.session.focus))
            .filter(|action| !matches!(action, Action::SelectLine(None)));
        match over {
            Some(Action::Pick(_)) => mouse::Interaction::Crosshair,
            Some(_) => mouse::Interaction::Pointer,
            None => mouse::Interaction::default(),
        }
    }
}

/// Clickable marks in display coordinates from the last draw.
#[derive(Clone, Default)]
struct Marks {
    objects: Vec<(usize, Rectangle, f32)>,
    lines: Vec<Rectangle>,
    /// Maps a click elsewhere on the photo to a normalized point to select.
    pick: Option<(ImageProjection, Size)>,
}

thread_local! {
    static HIT: std::cell::RefCell<Option<Marks>> = const { std::cell::RefCell::new(None) };
}

impl Marks {
    fn remember(overlay: &Overlay<'_>, projection: ImageProjection, image: Size) {
        let mut marks = Marks {
            pick: overlay.objects.then_some((projection, image)),
            ..Marks::default()
        };
        if overlay.objects
            && let Some(objects) = overlay.session.objects.as_ref()
        {
            marks.objects = objects
                .iter()
                .enumerate()
                .map(|(index, object)| {
                    (
                        index,
                        Overlay::rect(projection, image, object.rect),
                        object.rect[2] * object.rect[3],
                    )
                })
                .collect();
        }
        if let Some(lines) = overlay.session.lines.as_ref() {
            marks.lines = lines
                .iter()
                .map(|line| Overlay::rect(projection, image, line.rect).expand(4.0))
                .collect();
        }
        HIT.with(|cell| *cell.borrow_mut() = Some(marks));
    }

    fn at(&self, point: Point, focus: Focus) -> Option<Action> {
        if focus == Focus::Text {
            return Some(Action::SelectLine(
                self.lines.iter().position(|rect| rect.contains(point)),
            ));
        }
        // The smallest box under the pointer wins, so nested objects stay reachable.
        let object = self
            .objects
            .iter()
            .filter(|(_, rect, _)| rect.contains(point))
            .min_by(|a, b| a.2.total_cmp(&b.2))
            .map(|(index, _, _)| Action::SelectObject(*index));
        object.or_else(|| {
            let (projection, image) = self.pick?;
            let at = projection.display_to_image(point);
            let normalized = [at.x / image.width, at.y / image.height];
            normalized
                .iter()
                .all(|v| (0.0..1.0).contains(v))
                .then_some(Action::Pick(normalized))
        })
    }
}

#[test]
fn highlight_follows_corners_and_skips_gaps() {
    let path = Path::new(|p| {
        p.move_to(Point::ORIGIN);
        p.line_to(Point::new(12.0, 0.0));
        p.line_to(Point::new(12.0, 30.0));
        p.move_to(Point::new(100.0, 0.0));
        p.line_to(Point::new(140.0, 0.0));
    });
    let highlight = selection_highlight(&path, 0.0);
    let edges: Vec<_> = highlight
        .raw()
        .iter()
        .filter(|e| e.is_edge())
        .map(|e| (e.from().to_tuple(), e.to().to_tuple()))
        .collect();
    assert_eq!(
        edges,
        [
            ((0.0, 0.0), (12.0, 0.0)),
            ((12.0, 0.0), (12.0, 12.0)),
            ((100.0, 0.0), (124.0, 0.0)),
        ]
    );
}
