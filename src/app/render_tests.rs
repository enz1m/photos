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
