//! The Smart tools panel beside the open photo.

use enzui_iced_core::localization::text;
use enzui_iced_core::semantics::{Live, Role, Semantics};
use enzui_iced_widgets::banner::{BannerTone, enz_banner};
use enzui_iced_widgets::button::{ButtonKind, ButtonSize, enz_button};
use enzui_iced_widgets::icon::enz_icon;
use enzui_iced_widgets::pressable::{PressableStyle, enz_pressable};
use enzui_iced_widgets::semantics_container::SemanticsContainer;
use enzui_iced_widgets::spinner::enz_spinner;
use enzui_iced_widgets::text::{TextSize, TextTone, enz_text};
use enzui_iced_widgets::toolbar_icon::enz_toolbar_icon;
use iced::widget::{Column, Space, column, container, row};
use iced::{Alignment, Element, Length};

use crate::app::ai::{Action, Failure, Focus, Phase, Tool, Work};
use crate::app::{Dialog, Message, Photos};

pub(super) const WIDTH: f32 = 300.0;

const TOOLS: [(Tool, &str, &str, &str); 3] = [
    (
        Tool::Subject,
        "person-standing",
        "photos-ai-subject",
        "photos-ai-subject-help",
    ),
    (
        Tool::Objects,
        "scan-eye",
        "photos-ai-find-objects",
        "photos-ai-find-objects-help",
    ),
    (
        Tool::Text,
        "scan-text",
        "photos-ai-find-text",
        "photos-ai-find-text-help",
    ),
];

fn tool_id(tool: Tool) -> &'static str {
    match tool {
        Tool::Subject => "subject",
        Tool::Objects => "objects",
        Tool::Text => "text",
    }
}

fn work_tool(work: Work) -> Option<Tool> {
    match work {
        Work::Tool(tool) => Some(tool),
        Work::Object(_) | Work::Pick => Some(Tool::Objects),
        Work::Export | Work::Search => None,
    }
}

// The tool whose results are shown on the photo.
fn result_tool(app: &Photos) -> Option<Tool> {
    let session = app.ai_session()?;
    match session.focus {
        Focus::Subject => session.subject.is_some().then_some(Tool::Subject),
        Focus::Text => session.lines.is_some().then_some(Tool::Text),
        Focus::None | Focus::Object(_) => session.objects.is_some().then_some(Tool::Objects),
    }
}

// The tool the panel is about: the one running or failing, else the one shown.
fn active_tool(app: &Photos) -> Option<Tool> {
    let pending = if app.ai.running() {
        app.ai.work
    } else {
        app.ai.failure.as_ref().map(|(work, _)| *work)
    };
    pending.and_then(work_tool).or_else(|| result_tool(app))
}

fn tool_tile<'a>(app: &Photos, icon: &'static str, active: bool) -> Element<'a, Message> {
    let palette = &app.theme.theme().palette;
    let accent = palette.accent;
    let soft = palette.accent_soft;
    container(
        enz_icon(icon)
            .size(18.0)
            .tint(if active { iced::Color::WHITE } else { accent }),
    )
    .center_x(Length::Fixed(34.0))
    .center_y(Length::Fixed(34.0))
    .style(move |_| iced::widget::container::Style {
        background: Some(if active { accent } else { soft }.into()),
        border: iced::Border::default().rounded(10.0),
        ..Default::default()
    })
    .into()
}

fn tool_button<'a>(
    app: &'a Photos,
    (tool, icon, title, detail): (Tool, &'static str, &'static str, &'static str),
    compact: bool,
) -> Element<'a, Message> {
    let active = active_tool(app) == Some(tool);
    let running = app.ai.running() && app.ai.work.and_then(work_tool) == Some(tool);
    let content: Element<'_, Message> = if compact {
        row![
            tool_tile(app, icon, active),
            enz_text(text(title))
                .size(TextSize::Footnote)
                .width(Length::Fill),
        ]
        .spacing(8.0)
        .align_y(Alignment::Center)
        .padding(6.0)
        .into()
    } else {
        let trailing: Element<'_, Message> = if running {
            enz_spinner().size(16.0).into()
        } else {
            Space::new().width(16.0).into()
        };
        row![
            tool_tile(app, icon, active),
            column![
                enz_text(text(title)).size(TextSize::Body),
                enz_text(text(detail))
                    .size(TextSize::Footnote)
                    .tone(TextTone::Muted),
            ]
            .spacing(2.0)
            .width(Length::Fill),
            trailing,
        ]
        .spacing(12.0)
        .align_y(Alignment::Center)
        .padding([8.0, 10.0])
        .into()
    };
    enz_pressable(content, Message::Ai(Action::Run(tool)))
        .style(PressableStyle::Row)
        .selected(active)
        .enabled(!app.ai.running())
        .width(Length::Fill)
        .semantics(
            Semantics::new(Role::Button)
                .label(text(title))
                .description(text(detail))
                .selected(active),
        )
        .id(iced::advanced::widget::Id::from(format!(
            "photos-ai-tool-{}",
            tool_id(tool)
        )))
        .into()
}

fn phase_label(phase: Phase, work: Work) -> String {
    match phase {
        Phase::Permission => text("photos-ai-phase-permission"),
        Phase::Loading => text("photos-ai-phase-loading"),
        Phase::Waiting => text("photos-ai-phase-waiting"),
        Phase::Starting | Phase::Working => match work {
            Work::Tool(Tool::Subject) => text("photos-ai-phase-subject"),
            Work::Tool(Tool::Objects) => text("photos-ai-phase-objects"),
            Work::Object(_) | Work::Pick => text("photos-ai-phase-outline"),
            Work::Tool(Tool::Text) => text("photos-ai-phase-text"),
            Work::Export | Work::Search => text("photos-ai-phase-working"),
        },
    }
}

// Results are outlined, not filled: their chips and buttons use the fill colour.
fn card<'a>(
    app: &Photos,
    filled: bool,
    content: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    let palette = &app.theme.theme().palette;
    let (fill, line) = (palette.surface_alt, palette.border);
    container(content)
        .padding(12.0)
        .width(Length::Fill)
        .style(move |_| iced::widget::container::Style {
            background: filled.then(|| fill.into()),
            border: iced::Border::default()
                .rounded(12.0)
                .width(if filled { 0.0 } else { 1.0 })
                .color(line),
            ..Default::default()
        })
        .into()
}

fn progress<'a>(app: &'a Photos) -> Option<Element<'a, Message>> {
    let work = app.ai.work.filter(|_| app.ai.running())?;
    let label = phase_label(app.ai.phase.unwrap_or(Phase::Starting), work);
    let content = row![
        enz_spinner().size(18.0),
        enz_text(label.clone())
            .size(TextSize::Footnote)
            .width(Length::Fill),
        enz_button(text("photos-cancel"), Message::AiCancel)
            .id(iced::advanced::widget::Id::new("photos-ai-cancel"))
            .kind(ButtonKind::Quiet)
            .size(ButtonSize::Sm)
            .width(Length::Shrink),
    ]
    .spacing(10.0)
    .align_y(Alignment::Center);
    Some(
        SemanticsContainer::new(
            card(app, true, content),
            Semantics::new(Role::Status)
                .label(label)
                .live(Some(Live::Polite)),
        )
        .into(),
    )
}

fn failure<'a>(app: &'a Photos) -> Option<Element<'a, Message>> {
    if app.ai.running() {
        return None;
    }
    let (work, failure) = app.ai.failure.as_ref()?;
    let settings = matches!(failure, Failure::Settings(_) | Failure::Install(_));
    let retry = match work {
        Work::Tool(tool) => Some(Message::Ai(Action::Run(*tool))),
        Work::Object(index) => Some(Message::Ai(Action::SelectObject(*index))),
        Work::Pick | Work::Export | Work::Search => None,
    };
    let banner = enz_banner(failure.message())
        .tone(BannerTone::Warning)
        .width(Length::Fill)
        .id("photos-ai-failure");
    let banner = if settings {
        banner
            .action_text(text("photos-ai-open-settings"))
            .on_action(Message::AiOpenSettings)
    } else if let Some(retry) = retry {
        banner
            .action_text(text("photos-try-again"))
            .on_action(retry)
    } else {
        banner
    };
    Some(banner.into_element())
}

fn result_card<'a>(
    app: &'a Photos,
    heading: String,
    closable: bool,
    body: Column<'a, Message>,
) -> Element<'a, Message> {
    let mut header = row![
        enz_text(heading)
            .size(TextSize::Footnote)
            .weight(iced::font::Weight::Semibold)
            .width(Length::Fill)
    ]
    .spacing(8.0)
    .align_y(Alignment::Center);
    if closable {
        header = header.push(
            enz_toolbar_icon("x", Message::Ai(Action::Clear))
                .id(iced::advanced::widget::Id::new("photos-ai-hide"))
                .aria_label(text("photos-ai-hide"))
                .tooltip(""),
        );
    }
    card(app, false, column![header, body.spacing(10.0)].spacing(6.0))
}

fn selection_actions<'a>(app: &'a Photos, id: &'static str) -> Element<'a, Message> {
    let idle = !app.ai.running();
    row![
        enz_button(text("photos-ai-copy"), Message::Ai(Action::Copy))
            .id(iced::advanced::widget::Id::from(format!(
                "photos-ai-{id}-copy"
            )))
            .icon("copy")
            .enabled(idle)
            .size(ButtonSize::Sm),
        enz_button(
            text("photos-ai-save-png-short"),
            Message::Dialog(Dialog::Cutout)
        )
        .id(iced::advanced::widget::Id::from(format!(
            "photos-ai-{id}-save"
        )))
        .icon("image-down")
        .enabled(idle)
        .size(ButtonSize::Sm),
    ]
    .spacing(8.0)
    .wrap()
    .into()
}

fn muted<'a>(label: String) -> Element<'a, Message> {
    enz_text(label)
        .size(TextSize::Footnote)
        .tone(TextTone::Muted)
        .into()
}

fn results<'a>(app: &'a Photos) -> Option<Element<'a, Message>> {
    let tool = result_tool(app)?;
    if active_tool(app) != Some(tool) {
        return None;
    }
    let session = app.ai_session()?;
    let closable = session.focus != Focus::None;
    let card = match tool {
        Tool::Subject => result_card(
            app,
            text("photos-ai-subject-selected"),
            closable,
            column![selection_actions(app, "subject")],
        ),
        Tool::Text => {
            let lines = session.lines.as_deref().unwrap_or_default();
            if lines.is_empty() {
                return Some(muted(text("photos-ai-no-text")));
            }
            let copy = if session.selected_line.is_some() {
                text("photos-ai-copy-line")
            } else {
                text("photos-ai-copy-text")
            };
            result_card(
                app,
                enzui_iced_core::localized!("photos-ai-text-lines", "count" => lines.len()),
                closable,
                column![
                    // Above the text, which can reach below a small window.
                    enz_button(copy, Message::Ai(Action::CopyText))
                        .id(iced::advanced::widget::Id::new("photos-ai-copy-text"))
                        .icon("copy")
                        .size(ButtonSize::Sm),
                    enzui_iced_widgets::text_area::enz_text_area(&session.text, Message::AiText)
                        .read_only(true)
                        .auto_grow(3, 12)
                        .aria_label(text("photos-ai-recognized-text"))
                        .id("photos-ai-text"),
                ],
            )
        }
        Tool::Objects => {
            let objects = session.objects.as_deref().unwrap_or_default();
            if objects.is_empty() {
                return Some(muted(text("photos-ai-no-objects")));
            }
            let mut chips = row![].spacing(6.0);
            for (index, object) in objects.iter().enumerate() {
                let selected = session.focus == Focus::Object(index);
                let label = crate::app::ai::display_label(&object.label);
                chips = chips.push(
                    enz_pressable(
                        container(enz_text(label.clone()).size(TextSize::Footnote))
                            .padding([5.0, 10.0])
                            .into(),
                        Message::Ai(Action::SelectObject(index)),
                    )
                    .style(PressableStyle::Chip)
                    .width(Length::Shrink)
                    .selected(selected)
                    .enabled(!app.ai.running())
                    .aria_label(label)
                    .id(iced::advanced::widget::Id::from(format!(
                        "photos-ai-object-{index}"
                    ))),
                );
            }
            let mut body = column![
                chips.wrap().vertical_spacing(6.0),
                muted(text("photos-ai-tap-hint")),
            ];
            if let Focus::Object(index) = session.focus
                && session.object_masks.contains_key(&index)
            {
                body = body.push(selection_actions(app, "object"));
            }
            result_card(app, text("photos-ai-objects-hint"), closable, body)
        }
    };
    Some(card)
}

pub(super) fn view(app: &Photos, compact: bool) -> Element<'_, Message> {
    let tools: Element<'_, Message> = if compact {
        row(TOOLS.map(|tool| tool_button(app, tool, true)))
            .spacing(6.0)
            .into()
    } else {
        column(TOOLS.map(|tool| tool_button(app, tool, false)))
            .spacing(2.0)
            .into()
    };
    let mut content = column![
        row![
            enz_text(text("photos-ai-tools"))
                .size(TextSize::Title3)
                .width(Length::Fill),
            enz_toolbar_icon("x", Message::Ai(Action::Panel(false)))
                .id(iced::advanced::widget::Id::new("photos-ai-close"))
                .aria_label(text("photos-ai-close"))
                .tooltip(""),
        ]
        .align_y(Alignment::Center),
    ]
    .spacing(12.0);
    if !compact {
        content = content.push(muted(text("photos-ai-on-device")));
    }
    content = content.push(tools);
    for section in [progress(app), failure(app), results(app)]
        .into_iter()
        .flatten()
    {
        content = content.push(section);
    }
    let padding = if compact { [12.0, 20.0] } else { [20.0, 20.0] };
    let panel =
        enzui_iced_widgets::scroll_view::enz_scroll_view(container(content).padding(padding))
            .into_element();
    container(panel)
        .width(if compact {
            Length::Fill
        } else {
            Length::Fixed(WIDTH)
        })
        .height(if compact {
            Length::Fixed(280.0)
        } else {
            Length::Fill
        })
        .into()
}
