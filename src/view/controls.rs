use enzui_iced_theme::Palette;
use enzui_iced_widgets::tab_pill::{
    TabLabelWeight, TabListWidth, TabPillItem, TabPillTokens, TabSelectionStyle, enz_tab_list,
};
use iced::{Element, Length};

use crate::app::{Message, Photos};

pub(crate) fn glass_tabs<'a>(
    app: &Photos,
    labels: &[(&str, &str)],
    selected: usize,
    on_select: impl Fn(usize) -> Message + 'a,
    name: &str,
    stretch: bool,
) -> Element<'a, Message> {
    let cell_minimum = tab_cell_minimum(app, labels);
    let tabs = enz_tab_list(
        labels
            .iter()
            .map(|(key, label)| TabPillItem::new(*label).key(*key)),
        selected,
        on_select,
    )
    // FilledAccent keeps the pinned selection colors when glass supplies its draw-time palette.
    .selection_indicator(TabSelectionStyle::FilledAccent)
    .tokens(neutral_tab_tokens(app))
    .cell_min_width(cell_minimum)
    .label_weight(TabLabelWeight::AlwaysSemibold)
    .width_policy(if stretch {
        TabListWidth::Fill
    } else {
        TabListWidth::Hug
    })
    .aria_label(name)
    .id(iced::advanced::widget::Id::from(format!(
        "photos-tabs-{name}"
    )));
    enzui_iced_widgets::glass::enz_glass(iced::widget::container(tabs).padding(TRACK_INSET).width(
        if stretch {
            Length::Fill
        } else {
            Length::Shrink
        },
    ))
    .style(enzui_iced_theme::MaterialStyle::Regular)
    .radius(
        app.theme
            .theme()
            .radius
            .step(app.theme.theme().shape.button_group),
    )
    .into_element()
}

/// Hover text for an icon button, left out where the icon is familiar.
pub(crate) fn hint<'a>(icon: &str, label: &'a str) -> &'a str {
    match icon {
        "x" | "check" | "heart" | "heart.fill" | "trash-2" | "search" | "settings"
        | "refresh-cw" | "play" | "square" => "",
        _ => label,
    }
}

/// Pick high-contrast ink for controls drawn directly on the media canvas (`palette.image_canvas`),
/// including disabled, hover and pressed states.
pub(crate) fn canvas_ink(canvas: iced::Color) -> iced::Color {
    let luma = 0.2126 * canvas.r + 0.7152 * canvas.g + 0.0722 * canvas.b;
    if luma < 0.5 {
        iced::Color::WHITE
    } else {
        iced::Color::from_rgb8(0x16, 0x17, 0x1B)
    }
}

pub(crate) fn canvas_icon_tokens(
    palette: &Palette,
) -> enzui_iced_widgets::toolbar_icon::ToolbarIconTokens {
    let ink = canvas_ink(palette.image_canvas);
    let base = if ink == iced::Color::WHITE {
        Palette::dark()
    } else {
        Palette::light()
    };
    let mut t = enzui_iced_widgets::toolbar_icon::ToolbarIconTokens::from_palette(&base);
    t.icon_color = ink;
    t.hover_color = ink;
    t.pressed_color = ink;
    t.active_color = ink;
    t.disabled_color = iced::Color { a: 0.38, ..ink };
    t.hover_background = iced::Color { a: 0.14, ..ink };
    t.pressed_background = iced::Color { a: 0.22, ..ink };
    t
}

pub(crate) fn canvas_button_tokens(palette: &Palette) -> enzui_iced_widgets::button::ButtonTokens {
    let ink = canvas_ink(palette.image_canvas);
    let base = if ink == iced::Color::WHITE {
        Palette::dark()
    } else {
        Palette::light()
    };
    let mut t = enzui_iced_widgets::button::ButtonTokens::from_palette(&base);
    t.ghost_fg = ink;
    t.ghost_hover_fg = ink;
    t.ghost_pressed_fg = ink;
    t.ghost_hover_bg = iced::Color { a: 0.14, ..ink };
    t.ghost_pressed_bg = iced::Color { a: 0.22, ..ink };
    t.disabled_fg = iced::Color { a: 0.38, ..ink };
    t
}

pub(crate) fn icon_action_on_canvas<'a>(
    palette: &Palette,
    prefix: &'static str,
    id: &'static str,
    icon: &'static str,
    label: impl Into<String>,
    message: Message,
    enabled: bool,
) -> enzui_iced_widgets::action_bar::ActionItem<'a, Message> {
    if !enzui_iced_widgets::phone::is_phone() {
        return icon_action(prefix, id, icon, label, message, enabled);
    }
    let tokens = canvas_icon_tokens(palette);
    use enzui_iced_core::{
        Action,
        action_overflow::{Descriptor, Presentation},
    };
    enzui_iced_widgets::action_bar::ActionItem::with_inline(
        Descriptor::new(id)
            .with_presentation(Presentation::Compact)
            .with_enabled(enabled),
        Action::new(id, message)
            .with_label(label)
            .with_icon(enzui_iced_core::Icon::named(icon))
            .with_enabled(enabled),
        move |action, _| {
            enzui_iced_widgets::toolbar_icon::enz_toolbar_icon(icon, action.message().clone())
                .tokens(tokens)
                .aria_label(action.label())
                .tooltip(hint(icon, action.label()))
                .enabled(action.is_enabled())
                .id(enzui_iced_core::identity::OwnerId::of_kind(
                    enzui_iced_widgets::action_bar::COMMAND_ID_KIND,
                    prefix,
                )
                .id(id))
                .into_element()
        },
    )
}

/// An action that is always in the overflow menu, by name
pub(crate) fn menu_action<'a>(
    id: &'static str,
    icon: &'static str,
    label: impl Into<String>,
    message: Message,
    enabled: bool,
) -> enzui_iced_widgets::action_bar::ActionItem<'a, Message> {
    use enzui_iced_core::{Action, action_overflow::Descriptor};
    enzui_iced_widgets::action_bar::ActionItem::with_inline(
        Descriptor::new(id).always_overflow().with_enabled(enabled),
        Action::new(id, message)
            .with_label(label)
            .with_icon(enzui_iced_core::Icon::named(icon))
            .with_enabled(enabled),
        |_, _| iced::widget::Space::new().into(),
    )
}

pub(crate) fn icon_action<'a>(
    prefix: &'static str,
    id: &'static str,
    icon: &'static str,
    label: impl Into<String>,
    message: Message,
    enabled: bool,
) -> enzui_iced_widgets::action_bar::ActionItem<'a, Message> {
    use enzui_iced_core::{
        Action,
        action_overflow::{Descriptor, Presentation},
    };
    enzui_iced_widgets::action_bar::ActionItem::with_inline(
        Descriptor::new(id)
            .with_presentation(Presentation::Compact)
            .with_enabled(enabled),
        Action::new(id, message)
            .with_label(label)
            .with_icon(enzui_iced_core::Icon::named(icon))
            .with_enabled(enabled),
        move |action, _| {
            enzui_iced_widgets::toolbar_icon::enz_toolbar_icon(icon, action.message().clone())
                .aria_label(action.label())
                .tooltip(hint(icon, action.label()))
                .enabled(action.is_enabled())
                .id(enzui_iced_core::identity::OwnerId::of_kind(
                    enzui_iced_widgets::action_bar::COMMAND_ID_KIND,
                    prefix,
                )
                .id(id))
                .into_element()
        },
    )
}

pub(crate) fn labeled_action<'a>(
    id: &'static str,
    icon: &'static str,
    label: impl Into<String>,
    message: Message,
    enabled: bool,
) -> enzui_iced_widgets::action_bar::ActionItem<'a, Message> {
    use enzui_iced_core::{Action, action_overflow::Descriptor};
    enzui_iced_widgets::action_bar::ActionItem::command(
        Descriptor::new(id).with_enabled(enabled),
        Action::new(id, message)
            .with_label(label)
            .with_icon(enzui_iced_core::Icon::named(icon))
            .with_enabled(enabled),
    )
}

pub(crate) fn chrome_height() -> f32 {
    enzui_iced_widgets::window_controls::default_control_size() + 8.0
}

pub(crate) fn glass_chrome<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    // Phone: a plain app bar (Material); the glass capsules are the desktop's look
    if enzui_iced_widgets::phone::is_phone() {
        return iced::widget::container(content)
            .height(chrome_height())
            .align_y(iced::Alignment::Center)
            .into();
    }
    floating_chrome(content)
}

/// Glass chrome floating over the photos (a selection bar, the size buttons): glass everywhere
pub(crate) fn floating_chrome<'a>(
    content: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    enzui_iced_widgets::glass::enz_glass(
        iced::widget::container(content)
            .height(chrome_height())
            .align_y(iced::Alignment::Center)
            .padding([0.0, 4.0]),
    )
    .style(enzui_iced_theme::MaterialStyle::Regular)
    .radius(chrome_height() / 2.0)
    .into_element()
}

fn tab_cell_minimum(app: &Photos, labels: &[(&str, &str)]) -> f32 {
    let geometry = TabPillTokens::from_palette(&app.theme.theme().palette);
    let typography = enzui_iced_widgets::text_measure::MeasureTypography::new(
        enzui_iced_widgets::text::TextSize::Body,
    )
    .pin_size_px(geometry.label_size)
    .weight(iced::font::Weight::Semibold);
    labels
        .iter()
        .map(|(_, label)| {
            enzui_iced_widgets::text_measure::enz_text_measure_width(label, typography)
                + 2.0 * geometry.pill_padding_x
        })
        .fold(0.0_f32, f32::max)
}

pub(super) fn glass_tabs_width(app: &Photos, labels: &[(&str, &str)]) -> f32 {
    let geometry = TabPillTokens::from_palette(&app.theme.theme().palette);
    labels.len() as f32 * tab_cell_minimum(app, labels)
        + labels.len().saturating_sub(1) as f32 * geometry.strip_gap
        + 2.0 * TRACK_INSET
}

const TRACK_INSET: f32 = 3.0;

fn neutral_tab_tokens(app: &Photos) -> TabPillTokens {
    let theme = app.theme.theme();
    let palette = &theme.palette;
    let increased_contrast = palette.is_high_contrast()
        || enzui_iced_widgets::theme_lookup::material_policy(&app.theme()).increased_contrast;
    let selected_bg = palette.solid_backdrop(palette.surface_selected);
    let contrast_floor = if increased_contrast { 7.0 } else { 4.5 };

    TabPillTokens {
        selected_bg,
        selected_fg: Palette::brand_text_on_at(selected_bg, palette.text, contrast_floor),
        selected_edge: if increased_contrast {
            palette.text
        } else {
            iced::Color::TRANSPARENT
        },
        // Pinned tab tokens default to 9 px, so follow the surrounding track's shape.
        pill_radius: theme.radius.step(theme.shape.button),
        ..TabPillTokens::from_palette(palette)
    }
}
