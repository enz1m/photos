//! The Smart tools panel beside the open photo.

use enzui_iced_core::localization::text;
use enzui_iced_widgets::button::{ButtonKind, ButtonSize, enz_button};
use enzui_iced_widgets::icon::enz_icon;
use enzui_iced_widgets::pressable::{PressableStyle, enz_pressable};
use enzui_iced_widgets::spinner::enz_spinner;
use enzui_iced_widgets::text::{TextSize, TextTone, enz_text};
use enzui_iced_widgets::toolbar_icon::enz_toolbar_icon;
use iced::widget::{Column, Space, column, container, row};
use iced::{Alignment, Element, Length};

use crate::app::ai::{Action, Failure, Focus, Phase, Tool, Work};
use crate::app::{Dialog, Message, Photos};

pub(super) const WIDTH: f32 = 300.0;

fn tool_row<'a>(
    app: &'a Photos,
    tool: Tool,
    icon: &'static str,
    title: &'static str,
    detail: &'static str,
    active: bool,
) -> Element<'a, Message> {
    let running = app.ai.work == Some(Work::Tool(tool));
    let trailing: Element<'_, Message> = if running {
        enz_spinner().size(16.0).into()
    } else {
        Space::new().width(16.0).into()
    };
    let palette = &app.theme.theme().palette;
    let accent = palette.accent;
    let soft = palette.accent_soft;
    let tile =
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
        });
    enz_pressable(
        row![
            tile,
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
        .into(),
        Message::Ai(Action::Run(tool)),
    )
    .style(PressableStyle::Row)
    .selected(active)
    .enabled(!app.ai.running())
    .width(Length::Fill)
    .aria_label(text(title))
    .id(iced::advanced::widget::Id::from(format!(
        "photos-ai-tool-{}",
        match tool {
            Tool::Subject => "subject",
            Tool::Objects => "objects",
            Tool::Text => "text",
        }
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

fn status<'a>(app: &'a Photos) -> Option<Element<'a, Message>> {
    if let (Some(work), true) = (app.ai.work, app.ai.running()) {
        let phase = app.ai.phase.unwrap_or(Phase::Starting);
        return Some(
            row![
                enz_spinner().size(18.0),
                enz_text(phase_label(phase, work))
                    .size(TextSize::Footnote)
                    .width(Length::Fill),
                enz_button(text("photos-cancel"), Message::AiCancel)
                    .id(iced::advanced::widget::Id::new("photos-ai-cancel"))
                    .kind(ButtonKind::Quiet)
                    .size(ButtonSize::Sm),
            ]
            .spacing(10.0)
            .align_y(Alignment::Center)
            .into(),
        );
    }
    let (work, failure) = app.ai.failure.as_ref()?;
    let mut actions = row![].spacing(8.0);
    let retry = match work {
        Work::Tool(tool) => Some(Message::Ai(Action::Run(*tool))),
        Work::Object(index) => Some(Message::Ai(Action::SelectObject(*index))),
        Work::Pick | Work::Export | Work::Search => None,
    };
    let settings = matches!(failure, Failure::Settings(_) | Failure::Install(_));
    if let Some(retry) = retry.filter(|_| !settings) {
        actions = actions.push(
            enz_button(text("photos-try-again"), retry)
                .id(iced::advanced::widget::Id::new("photos-ai-retry"))
                .kind(ButtonKind::Quiet)
                .size(ButtonSize::Sm),
        );
    }
    if settings {
        actions = actions.push(
            enz_button(text("photos-ai-open-settings"), Message::AiOpenSettings)
                .id(iced::advanced::widget::Id::new("photos-ai-settings"))
                .kind(ButtonKind::Quiet)
                .size(ButtonSize::Sm),
        );
    }
    Some(
        row![
            enz_icon("circle-alert")
                .size(16.0)
                .tint(app.theme.theme().palette.warning),
            column![
                enz_text(failure.message()).size(TextSize::Footnote),
                actions
            ]
            .spacing(6.0)
            .width(Length::Fill),
        ]
        .spacing(10.0)
        .into(),
    )
}

fn section_title<'a>(label: String) -> Element<'a, Message> {
    enz_text(label)
        .size(TextSize::Footnote)
        .tone(TextTone::Muted)
        .into()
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
        .kind(ButtonKind::Quiet)
        .size(ButtonSize::Sm),
    ]
    .spacing(8.0)
    .wrap()
    .into()
}

fn results<'a>(app: &'a Photos) -> Option<Element<'a, Message>> {
    let session = app.ai_session()?;
    let mut content = Column::new().spacing(10.0);
    match session.focus {
        Focus::Subject if session.subject.is_some() => {
            content = content
                .push(section_title(text("photos-ai-subject-selected")))
                .push(selection_actions(app, "subject"));
        }
        Focus::Text => {
            let lines = session.lines.as_deref().unwrap_or_default();
            if lines.is_empty() {
                content = content.push(
                    enz_text(text("photos-ai-no-text"))
                        .size(TextSize::Footnote)
                        .tone(TextTone::Muted),
                );
            } else {
                content = content
                    .push(section_title(enzui_iced_core::localized!(
                        "photos-ai-text-lines",
                        "count" => lines.len()
                    )))
                    .push(
                        enzui_iced_widgets::text_area::enz_text_area(
                            &session.text,
                            Message::AiText,
                        )
                        .read_only(true)
                        .auto_grow(3, 12)
                        .aria_label(text("photos-ai-recognized-text"))
                        .id("photos-ai-text"),
                    )
                    .push(
                        enz_button(
                            if session.selected_line.is_some() {
                                text("photos-ai-copy-line")
                            } else {
                                text("photos-ai-copy-text")
                            },
                            Message::Ai(Action::CopyText),
                        )
                        .id(iced::advanced::widget::Id::new("photos-ai-copy-text"))
                        .icon("copy")
                        .size(ButtonSize::Sm),
                    );
            }
        }
        Focus::None | Focus::Object(_) => {
            let objects = session.objects.as_deref()?;
            if objects.is_empty() {
                content = content.push(
                    enz_text(text("photos-ai-no-objects"))
                        .size(TextSize::Footnote)
                        .tone(TextTone::Muted),
                );
            } else {
                content = content.push(section_title(text("photos-ai-objects-hint")));
                let mut chips = row![].spacing(6.0);
                for (index, object) in objects.iter().enumerate() {
                    let selected = session.focus == Focus::Object(index);
                    chips = chips.push(
                        enz_pressable(
                            container(enz_text(&object.label).size(TextSize::Footnote))
                                .padding([5.0, 10.0])
                                .into(),
                            Message::Ai(Action::SelectObject(index)),
                        )
                        .style(PressableStyle::Chip)
                        .width(Length::Shrink)
                        .selected(selected)
                        .enabled(!app.ai.running())
                        .aria_label(object.label.clone())
                        .id(iced::advanced::widget::Id::from(format!(
                            "photos-ai-object-{index}"
                        ))),
                    );
                }
                content = content.push(chips.wrap().vertical_spacing(6.0)).push(
                    enz_text(text("photos-ai-tap-hint"))
                        .size(TextSize::Footnote)
                        .tone(TextTone::Muted),
                );
                if let Focus::Object(index) = session.focus
                    && session.object_masks.contains_key(&index)
                {
                    content = content.push(selection_actions(app, "object"));
                }
            }
        }
        Focus::Subject => return None,
    }
    if session.focus != Focus::None {
        content = content.push(
            enz_button(text("photos-ai-hide"), Message::Ai(Action::Clear))
                .id(iced::advanced::widget::Id::new("photos-ai-hide"))
                .kind(ButtonKind::Quiet)
                .size(ButtonSize::Sm),
        );
    }
    Some(content.into())
}

pub(super) fn view(app: &Photos, compact: bool) -> Element<'_, Message> {
    let session = app.ai_session();
    let focus = session.map_or(Focus::None, |s| s.focus);
    let objects_shown = session.is_some_and(|s| s.objects.is_some())
        && matches!(focus, Focus::None | Focus::Object(_));
    let mut content = column![
        row![
            enz_text(text("photos-ai-tools"))
                .size(TextSize::Title3)
                .width(Length::Fill),
            enz_toolbar_icon("x", Message::Ai(Action::Panel(false)))
                .id(iced::advanced::widget::Id::new("photos-ai-close"))
                .aria_label(text("photos-ai-close")),
        ]
        .align_y(Alignment::Center),
        enz_text(text("photos-ai-on-device"))
            .size(TextSize::Footnote)
            .tone(TextTone::Muted),
        column![
            tool_row(
                app,
                Tool::Subject,
                "person-standing",
                "photos-ai-subject",
                "photos-ai-subject-help",
                focus == Focus::Subject,
            ),
            tool_row(
                app,
                Tool::Objects,
                "scan-eye",
                "photos-ai-find-objects",
                "photos-ai-find-objects-help",
                objects_shown,
            ),
            tool_row(
                app,
                Tool::Text,
                "scan-text",
                "photos-ai-find-text",
                "photos-ai-find-text-help",
                focus == Focus::Text,
            ),
        ]
        .spacing(2.0),
    ]
    .spacing(12.0);
    if let Some(status) = status(app) {
        content = content.push(container(status).padding(12.0).width(Length::Fill).style({
            let fill = app.theme.theme().palette.surface_alt;
            move |_| iced::widget::container::Style {
                background: Some(fill.into()),
                border: iced::Border::default().rounded(12.0),
                ..Default::default()
            }
        }));
    }
    if let Some(results) = results(app) {
        content = content.push(results);
    }
    let panel = enzui_iced_widgets::scroll_view::enz_scroll_view(container(content).padding(20.0))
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
