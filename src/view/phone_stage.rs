use std::time::Instant;

use iced::advanced::{Widget, layout, mouse, overlay, renderer, widget as widget_advanced};
use iced::{Color, Element, Event, Length, Point, Rectangle, Size, Transformation, Vector, touch};

/// Horizontal gap between the current photo and its neighbour during a swipe.
const PAGE_GAP: f32 = 16.0;
/// Finger travel before locking onto a horizontal or vertical gesture.
const SLOP: f32 = 8.0;
/// Maximum hold before a press is treated as a long-press rather than a drag.
const LONG_PRESS_MS: u64 = 450;
/// Fraction of the stage width that commits a horizontal page change on release.
const COMMIT_WIDTH_FRACTION: f32 = 0.25;
/// Horizontal or downward flick speed (dp/s) that commits on release.
const COMMIT_VELOCITY: f32 = 700.0;
/// Downward drag distance (dp) that dismisses the viewer on release.
const DISMISS_TRAVEL: f32 = 110.0;
/// Open transition duration (ms).
const OPEN_DURATION_MS: u64 = 220;
/// Spring-back duration when a drag is released before committing (ms).
const SPRING_BACK_MS: u64 = 210;
/// Slide-out duration when a horizontal swipe commits (ms).
const COMMIT_SLIDE_MS: u64 = 170;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Axis {
    Undecided,
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingAction {
    Prev,
    Next,
}

#[derive(Debug, Clone, Copy)]
struct Drag {
    finger: touch::Finger,
    start: Point,
    last_pos: Point,
    last_at: Instant,
    vx: f32,
    vy: f32,
    axis: Axis,
    dx: f32,
    dy: f32,
    started_at: Instant,
}

#[derive(Debug, Clone, Copy)]
struct Settle {
    from_x: f32,
    from_y: f32,
    to_x: f32,
    to_y: f32,
    started_at: Instant,
    duration_ms: u64,
    pending: Option<PendingAction>,
}

impl Settle {
    fn progress(&self, now: Instant) -> f32 {
        let elapsed = now.duration_since(self.started_at).as_secs_f32() * 1000.0;
        (elapsed / self.duration_ms.max(1) as f32).clamp(0.0, 1.0)
    }

    fn offset(&self, now: Instant) -> Vector {
        let eased = ease_out_cubic(self.progress(now));
        Vector::new(
            self.from_x + (self.to_x - self.from_x) * eased,
            self.from_y + (self.to_y - self.from_y) * eased,
        )
    }
}

#[derive(Default)]
struct StageState {
    opened_key: Option<String>,
    open_started: Option<Instant>,
    fingers: Vec<(touch::Finger, Point)>,
    drag: Option<Drag>,
    settle: Option<Settle>,
}

fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

/// Pure decision helper for releasing a horizontal swipe.
fn decide_horizontal_release(
    dx: f32,
    vx: f32,
    width: f32,
    has_prev: bool,
    has_next: bool,
) -> Option<PendingAction> {
    let threshold = (width * COMMIT_WIDTH_FRACTION).max(48.0);
    if has_next && (dx <= -threshold || vx <= -COMMIT_VELOCITY) {
        Some(PendingAction::Next)
    } else if has_prev && (dx >= threshold || vx >= COMMIT_VELOCITY) {
        Some(PendingAction::Prev)
    } else {
        None
    }
}

/// Pure decision helper for releasing a downward dismiss drag.
fn decide_vertical_dismiss(dy: f32, vy: f32, can_dismiss: bool) -> bool {
    can_dismiss && (dy >= DISMISS_TRAVEL || vy >= COMMIT_VELOCITY)
}

/// Apply rubber-band resistance when pulling past the first or last photo.
fn apply_edge_resistance(dx: f32, has_prev: bool, has_next: bool) -> f32 {
    if (dx > 0.0 && !has_prev) || (dx < 0.0 && !has_next) {
        dx * 0.25
    } else {
        dx
    }
}

pub(super) struct PhoneStage<'a, Message> {
    children: [Element<'a, Message>; 3],
    has_prev: bool,
    has_next: bool,
    canvas: Color,
    photo_key: String,
    on_prev: Option<Message>,
    on_next: Option<Message>,
    on_dismiss: Option<Message>,
    reduced_motion: bool,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn view<'a, Message: Clone + 'a>(
    current: Element<'a, Message>,
    prev: Option<Element<'a, Message>>,
    next: Option<Element<'a, Message>>,
    canvas: Color,
    photo_key: String,
    on_prev: Option<Message>,
    on_next: Option<Message>,
    on_dismiss: Option<Message>,
    reduced_motion: bool,
) -> Element<'a, Message> {
    let has_prev = prev.is_some();
    let has_next = next.is_some();
    Element::new(PhoneStage {
        children: [
            current,
            prev.unwrap_or_else(|| iced::widget::Space::new().into()),
            next.unwrap_or_else(|| iced::widget::Space::new().into()),
        ],
        has_prev,
        has_next,
        canvas,
        photo_key,
        on_prev,
        on_next,
        on_dismiss,
        reduced_motion,
    })
}

impl<Message: Clone> PhoneStage<'_, Message> {
    fn visual_offset(&self, state: &StageState, now: Instant) -> Vector {
        if let Some(drag) = state.drag {
            match drag.axis {
                Axis::Horizontal => Vector::new(
                    apply_edge_resistance(drag.dx, self.on_prev.is_some(), self.on_next.is_some()),
                    0.0,
                ),
                Axis::Vertical => Vector::new(0.0, drag.dy.max(0.0)),
                Axis::Undecided => Vector::ZERO,
            }
        } else if let Some(settle) = state.settle {
            settle.offset(now)
        } else {
            Vector::ZERO
        }
    }

    fn open_progress(&self, state: &StageState, now: Instant) -> f32 {
        if self.reduced_motion {
            return 1.0;
        }
        let Some(started) = state.open_started else {
            return 1.0;
        };
        let elapsed = now.duration_since(started).as_secs_f32() * 1000.0;
        ease_out_cubic(elapsed / OPEN_DURATION_MS as f32)
    }

    fn begin_spring_back(&self, state: &mut StageState, offset: Vector, now: Instant) {
        if self.reduced_motion || (offset.x.abs() < 0.5 && offset.y.abs() < 0.5) {
            state.settle = None;
            return;
        }
        state.settle = Some(Settle {
            from_x: offset.x,
            from_y: offset.y,
            to_x: 0.0,
            to_y: 0.0,
            started_at: now,
            duration_ms: SPRING_BACK_MS,
            pending: None,
        });
    }

    fn advance_animations(
        &self,
        tree: &mut widget_advanced::Tree,
        shell: &mut iced::advanced::Shell<'_, Message>,
    ) {
        let now = Instant::now();
        let state = tree.state.downcast_mut::<StageState>();
        let mut animating = false;
        if let Some(started) = state.open_started {
            if self.reduced_motion
                || now.duration_since(started).as_millis() >= u128::from(OPEN_DURATION_MS)
            {
                state.open_started = None;
            } else {
                animating = true;
            }
        }
        if let Some(settle) = state.settle {
            if settle.progress(now) >= 1.0 {
                state.settle = None;
                match settle.pending {
                    Some(PendingAction::Prev) => {
                        if let Some(msg) = &self.on_prev {
                            shell.publish(msg.clone());
                        }
                    }
                    Some(PendingAction::Next) => {
                        if let Some(msg) = &self.on_next {
                            shell.publish(msg.clone());
                        }
                    }
                    None => {}
                }
            } else {
                animating = true;
            }
        }
        if animating {
            shell.request_redraw();
        }
    }
}

impl<Message: Clone> Widget<Message, iced::Theme, iced::Renderer> for PhoneStage<'_, Message> {
    fn tag(&self) -> widget_advanced::tree::Tag {
        widget_advanced::tree::Tag::of::<StageState>()
    }

    fn state(&self) -> widget_advanced::tree::State {
        let state = StageState {
            opened_key: Some(self.photo_key.clone()),
            open_started: (!self.reduced_motion).then(Instant::now),
            ..Default::default()
        };
        widget_advanced::tree::State::new(state)
    }

    fn diff(&mut self, tree: &mut widget_advanced::Tree) {
        let state = tree.state.downcast_mut::<StageState>();
        if state.opened_key.as_deref() != Some(self.photo_key.as_str()) {
            state.opened_key = Some(self.photo_key.clone());
            // When switching to another photo via swipe, clear any completed commit settle.
            if state.settle.is_some_and(|s| s.pending.is_some()) {
                state.settle = None;
            }
        }
        tree.diff_children(&mut self.children);
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        tree: &mut widget_advanced::Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) {
        let size = limits.resolve(Length::Fill, Length::Fill, Size::ZERO);
        let child_limits = layout::Limits::new(size, size);
        tree.size = size;
        for (child, child_tree) in self.children.iter_mut().zip(tree.children.iter_mut()) {
            child
                .as_widget_mut()
                .layout(child_tree, renderer, &child_limits);
            child_tree.translation = Vector::ZERO;
        }
    }

    fn frame_interest(&self, _tree: &widget_advanced::Tree) -> bool {
        // Stay subscribed while mounted so a gesture release (which does not rebuild
        // the view tree) immediately receives RedrawRequested frames for spring-back.
        // When idle, update_frame does nothing and requests no redraws.
        true
    }

    fn update_frame(
        &mut self,
        tree: &mut widget_advanced::Tree,
        event: &Event,
        layout: layout::Layout,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        shell: &mut iced::advanced::Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        self.advance_animations(tree, shell);
        if let Some(child_layout) = layout.children(&tree.children).next() {
            self.children[0].as_widget_mut().update_frame(
                &mut tree.children[0],
                event,
                child_layout,
                cursor,
                renderer,
                shell,
                viewport,
            );
        }
    }

    fn update(
        &mut self,
        tree: &mut widget_advanced::Tree,
        event: &Event,
        layout: layout::Layout,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        shell: &mut iced::advanced::Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let Some(child_layout) = layout.children(&tree.children).next() else {
            return;
        };
        let state = tree.state.downcast_mut::<StageState>();
        let now = Instant::now();

        match event {
            Event::Window(iced::window::Event::RedrawRequested(_)) => {
                self.advance_animations(tree, shell);
                return;
            }
            Event::Touch(touch::Event::FingerPressed { id, position }) => {
                if !bounds.contains(*position) {
                    return;
                }
                state.fingers.retain(|(f, _)| f != id);
                state.fingers.push((*id, *position));
                if state.fingers.len() == 1 {
                    // Interrupt any spring-back smoothly if the user catches the photo.
                    let carry = state.settle.take().map_or(Vector::ZERO, |s| s.offset(now));
                    let start = Point::new(position.x - carry.x, position.y - carry.y);
                    state.drag = Some(Drag {
                        finger: *id,
                        start,
                        last_pos: *position,
                        last_at: now,
                        vx: 0.0,
                        vy: 0.0,
                        axis: Axis::Undecided,
                        dx: carry.x,
                        dy: carry.y,
                        started_at: now,
                    });
                } else {
                    // Two or more fingers: cancel single-finger drag so pinch works uninterrupted.
                    if state.drag.take().is_some() {
                        state.settle = None;
                        shell.request_redraw();
                    }
                }
            }
            Event::Touch(touch::Event::FingerMoved { id, position }) => {
                if let Some(entry) = state.fingers.iter_mut().find(|(f, _)| f == id) {
                    entry.1 = *position;
                }
                if state.fingers.len() == 1
                    && let Some(mut drag) = state.drag
                    && drag.finger == *id
                {
                    let dt = now.duration_since(drag.last_at).as_secs_f32();
                    if dt > 0.001 {
                        let inst_vx = (position.x - drag.last_pos.x) / dt;
                        let inst_vy = (position.y - drag.last_pos.y) / dt;
                        drag.vx = drag.vx * 0.4 + inst_vx * 0.6;
                        drag.vy = drag.vy * 0.4 + inst_vy * 0.6;
                    }
                    drag.last_pos = *position;
                    drag.last_at = now;
                    drag.dx = position.x - drag.start.x;
                    drag.dy = position.y - drag.start.y;

                    match drag.axis {
                        Axis::Horizontal | Axis::Vertical => {
                            state.drag = Some(drag);
                            shell.request_redraw();
                            shell.capture_event();
                            return;
                        }
                        Axis::Undecided => {
                            let within_press = now.duration_since(drag.started_at).as_millis()
                                <= u128::from(LONG_PRESS_MS);
                            if within_press
                                && drag.dx.abs() > SLOP
                                && drag.dx.abs() > drag.dy.abs() * 1.25
                            {
                                drag.axis = Axis::Horizontal;
                                state.drag = Some(drag);
                                let lost = Event::Touch(touch::Event::FingerLost {
                                    id: *id,
                                    position: *position,
                                });
                                self.children[0].as_widget_mut().update(
                                    &mut tree.children[0],
                                    &lost,
                                    child_layout,
                                    cursor,
                                    renderer,
                                    shell,
                                    viewport,
                                );
                                shell.request_redraw();
                                shell.capture_event();
                                return;
                            } else if within_press
                                && self.on_dismiss.is_some()
                                && drag.dy > SLOP
                                && drag.dy > drag.dx.abs() * 1.25
                            {
                                drag.axis = Axis::Vertical;
                                state.drag = Some(drag);
                                let lost = Event::Touch(touch::Event::FingerLost {
                                    id: *id,
                                    position: *position,
                                });
                                self.children[0].as_widget_mut().update(
                                    &mut tree.children[0],
                                    &lost,
                                    child_layout,
                                    cursor,
                                    renderer,
                                    shell,
                                    viewport,
                                );
                                shell.request_redraw();
                                shell.capture_event();
                                return;
                            }
                            state.drag = Some(drag);
                        }
                    }
                }
            }
            Event::Touch(touch::Event::FingerLifted { id, position }) => {
                state.fingers.retain(|(f, _)| f != id);
                if let Some(drag) = state.drag
                    && drag.finger == *id
                {
                    state.drag = None;
                    let dx = position.x - drag.start.x;
                    let dy = position.y - drag.start.y;
                    match drag.axis {
                        Axis::Horizontal => {
                            let visual_x = apply_edge_resistance(
                                dx,
                                self.on_prev.is_some(),
                                self.on_next.is_some(),
                            );
                            if let Some(action) = decide_horizontal_release(
                                dx,
                                drag.vx,
                                bounds.width,
                                self.on_prev.is_some(),
                                self.on_next.is_some(),
                            ) {
                                if self.reduced_motion {
                                    let msg = match action {
                                        PendingAction::Prev => self.on_prev.clone(),
                                        PendingAction::Next => self.on_next.clone(),
                                    };
                                    if let Some(msg) = msg {
                                        shell.publish(msg);
                                    }
                                } else {
                                    let target_x = match action {
                                        PendingAction::Next => -(bounds.width + PAGE_GAP),
                                        PendingAction::Prev => bounds.width + PAGE_GAP,
                                    };
                                    state.settle = Some(Settle {
                                        from_x: visual_x,
                                        from_y: 0.0,
                                        to_x: target_x,
                                        to_y: 0.0,
                                        started_at: now,
                                        duration_ms: COMMIT_SLIDE_MS,
                                        pending: Some(action),
                                    });
                                }
                            } else {
                                self.begin_spring_back(state, Vector::new(visual_x, 0.0), now);
                            }
                            shell.request_redraw();
                            shell.capture_event();
                            return;
                        }
                        Axis::Vertical => {
                            if decide_vertical_dismiss(dy, drag.vy, self.on_dismiss.is_some()) {
                                if let Some(msg) = &self.on_dismiss {
                                    shell.publish(msg.clone());
                                }
                            } else {
                                self.begin_spring_back(state, Vector::new(0.0, dy.max(0.0)), now);
                            }
                            shell.request_redraw();
                            shell.capture_event();
                            return;
                        }
                        Axis::Undecided => {}
                    }
                }
            }
            Event::Touch(touch::Event::FingerLost { id, .. }) => {
                state.fingers.retain(|(f, _)| f != id);
                if let Some(drag) = state.drag
                    && drag.finger == *id
                {
                    let offset = self.visual_offset(state, now);
                    state.drag = None;
                    if drag.axis != Axis::Undecided {
                        self.begin_spring_back(state, offset, now);
                        shell.request_redraw();
                        return;
                    }
                }
            }
            _ => {}
        }

        self.children[0].as_widget_mut().update(
            &mut tree.children[0],
            event,
            child_layout,
            cursor,
            renderer,
            shell,
            viewport,
        );
    }

    fn draw(
        &self,
        tree: &widget_advanced::Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: layout::Layout,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;
        let bounds = layout.bounds();
        let now = Instant::now();
        let state = tree.state.downcast_ref::<StageState>();
        let offset = self.visual_offset(state, now);
        let open_t = self.open_progress(state, now);

        // Dark canvas backdrop: fades in on open and fades out as the user pulls down to dismiss.
        let vertical_fade = if offset.y > 0.0 {
            1.0 - (offset.y / 320.0).clamp(0.0, 0.82)
        } else {
            1.0
        };
        let bg_alpha = (self.canvas.a * open_t * vertical_fade).clamp(0.0, 1.0);
        renderer.fill_quad(
            renderer::Quad {
                bounds,
                ..renderer::Quad::default()
            },
            Color {
                a: bg_alpha,
                ..self.canvas
            },
        );

        let mut layouts = layout.children(&tree.children);
        let Some(current_layout) = layouts.next() else {
            return;
        };
        let prev_layout = layouts.next();
        let next_layout = layouts.next();

        let idle = offset == Vector::ZERO && open_t >= 0.999;
        if idle {
            self.children[0].as_widget().draw(
                &tree.children[0],
                renderer,
                theme,
                style,
                current_layout,
                cursor,
                viewport,
            );
            return;
        }

        renderer.with_layer(bounds, |renderer| {
            // Draw adjacent photo continuously when swiping sideways.
            if offset.x > 0.5
                && self.has_prev
                && let Some(prev_layout) = prev_layout
            {
                let prev_x = offset.x - bounds.width - PAGE_GAP;
                renderer.with_translation(Vector::new(prev_x, 0.0), |renderer| {
                    self.children[1].as_widget().draw(
                        &tree.children[1],
                        renderer,
                        theme,
                        style,
                        prev_layout,
                        mouse::Cursor::Unavailable,
                        viewport,
                    );
                });
            } else if offset.x < -0.5
                && self.has_next
                && let Some(next_layout) = next_layout
            {
                let next_x = offset.x + bounds.width + PAGE_GAP;
                renderer.with_translation(Vector::new(next_x, 0.0), |renderer| {
                    self.children[2].as_widget().draw(
                        &tree.children[2],
                        renderer,
                        theme,
                        style,
                        next_layout,
                        mouse::Cursor::Unavailable,
                        viewport,
                    );
                });
            }

            // Compute scale for open transition (0.88 -> 1.0) or vertical dismiss drag (1.0 -> 0.84).
            let open_scale = 0.88 + 0.12 * open_t;
            let dismiss_scale = if offset.y > 0.0 {
                1.0 - (offset.y / 600.0).clamp(0.0, 0.16)
            } else {
                1.0
            };
            let scale = open_scale * dismiss_scale;

            if (scale - 1.0).abs() > 0.001 {
                let cx = bounds.x + bounds.width * 0.5;
                let cy = bounds.y + bounds.height * 0.5;
                let transform = Transformation::translate(cx + offset.x, cy + offset.y)
                    * Transformation::scale(scale)
                    * Transformation::translate(-cx, -cy);
                renderer.with_transformation(transform, |renderer| {
                    self.children[0].as_widget().draw(
                        &tree.children[0],
                        renderer,
                        theme,
                        style,
                        current_layout,
                        mouse::Cursor::Unavailable,
                        viewport,
                    );
                });
            } else {
                renderer.with_translation(offset, |renderer| {
                    self.children[0].as_widget().draw(
                        &tree.children[0],
                        renderer,
                        theme,
                        style,
                        current_layout,
                        mouse::Cursor::Unavailable,
                        viewport,
                    );
                });
            }
        });
    }

    fn mouse_interaction(
        &self,
        tree: &widget_advanced::Tree,
        layout: layout::Layout,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        layout
            .children(&tree.children)
            .next()
            .map_or(mouse::Interaction::None, |l| {
                self.children[0].as_widget().mouse_interaction(
                    &tree.children[0],
                    l,
                    cursor,
                    viewport,
                    renderer,
                )
            })
    }

    fn operate(
        &mut self,
        tree: &mut widget_advanced::Tree,
        layout: layout::Layout,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
        operation: &mut dyn widget_advanced::Operation,
    ) {
        if let Some(child_layout) = layout.children(&tree.children).next() {
            self.children[0].as_widget_mut().operate(
                &mut tree.children[0],
                child_layout,
                viewport,
                renderer,
                operation,
            );
        }
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut widget_advanced::Tree,
        layout: layout::Layout,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
        window: Size,
    ) -> Vec<overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        layout
            .children(&tree.children)
            .next()
            .map_or_else(Vec::new, |l| {
                self.children[0].as_widget_mut().overlay(
                    &mut tree.children[0],
                    l,
                    renderer,
                    viewport,
                    translation,
                    window,
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn horizontal_release_commits_on_distance_or_velocity() {
        // 25% of 360 dp = 90 dp
        assert_eq!(
            decide_horizontal_release(-95.0, 0.0, 360.0, true, true),
            Some(PendingAction::Next)
        );
        assert_eq!(
            decide_horizontal_release(95.0, 0.0, 360.0, true, true),
            Some(PendingAction::Prev)
        );
        // Short fast flick commits via velocity
        assert_eq!(
            decide_horizontal_release(-30.0, -750.0, 360.0, true, true),
            Some(PendingAction::Next)
        );
        // Short slow drag springs back (None)
        assert_eq!(
            decide_horizontal_release(-40.0, -100.0, 360.0, true, true),
            None
        );
        // Boundary photo cannot commit past end
        assert_eq!(
            decide_horizontal_release(-200.0, -900.0, 360.0, true, false),
            None
        );
        assert_eq!(
            decide_horizontal_release(200.0, 900.0, 360.0, false, true),
            None
        );
    }

    #[test]
    fn vertical_dismiss_requires_threshold_or_flick() {
        assert!(decide_vertical_dismiss(115.0, 0.0, true));
        assert!(decide_vertical_dismiss(40.0, 750.0, true));
        assert!(!decide_vertical_dismiss(60.0, 120.0, true));
        assert!(!decide_vertical_dismiss(180.0, 900.0, false));
    }

    #[test]
    fn edge_resistance_dampens_pull_past_boundary() {
        assert_eq!(apply_edge_resistance(80.0, false, true), 20.0);
        assert_eq!(apply_edge_resistance(-80.0, true, false), -20.0);
        assert_eq!(apply_edge_resistance(-80.0, true, true), -80.0);
    }

    #[test]
    fn settle_interpolates_smoothly_to_target() {
        let start = Instant::now();
        let settle = Settle {
            from_x: 0.0,
            from_y: 80.0,
            to_x: 0.0,
            to_y: 0.0,
            started_at: start,
            duration_ms: 200,
            pending: None,
        };
        assert_eq!(settle.offset(start), Vector::new(0.0, 80.0));
        let mid = settle.offset(start + std::time::Duration::from_millis(100));
        assert!(mid.y > 0.0 && mid.y < 80.0);
        let end = settle.offset(start + std::time::Duration::from_millis(220));
        assert_eq!(end, Vector::ZERO);
    }
}
