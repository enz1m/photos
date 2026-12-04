use enzui_iced_core::localization::{CatalogBuilder, Localizer, preferred_locales};

pub(crate) fn catalog() -> Localizer {
    let mut catalog = CatalogBuilder::new();
    for (locale, resource) in [
        ("en-US", include_str!("../assets/locales/en-US.ftl")),
        ("en-GB", include_str!("../assets/locales/en-GB.ftl")),
        ("ar", include_str!("../assets/locales/ar.ftl")),
        ("de", include_str!("../assets/locales/de.ftl")),
        ("es", include_str!("../assets/locales/es.ftl")),
        ("fr", include_str!("../assets/locales/fr.ftl")),
        ("hu", include_str!("../assets/locales/hu.ftl")),
        ("it", include_str!("../assets/locales/it.ftl")),
        ("nl", include_str!("../assets/locales/nl.ftl")),
        ("pl", include_str!("../assets/locales/pl.ftl")),
        ("pt-BR", include_str!("../assets/locales/pt-BR.ftl")),
        ("sv", include_str!("../assets/locales/sv.ftl")),
    ] {
        catalog
            .add_resource(locale, resource)
            .expect("valid Photos catalog");
    }
    Localizer::new(
        catalog.build(),
        preferred_locales(),
        "en-US".parse().expect("valid locale"),
    )
}

#[cfg(test)]
#[test]
fn local_ai_messages_resolve_in_the_active_locale() {
    let localizer = catalog();
    localizer.select(vec!["de".parse().expect("locale")]);
    localizer.scope(|| {
        use enzui_iced_core::localization::text;
        assert_eq!(text("photos-ai-search"), "Nach Beschreibung suchen");
        assert_eq!(text("photos-ai-copy-subject"), "Motiv kopieren");
        assert_eq!(text("photos-ai-save-png"), "PNG speichern");
        let lines = enzui_iced_core::localized!("photos-ai-text-lines", "count" => 3);
        assert!(
            lines.contains("Textzeilen") && lines.contains('3'),
            "{lines}"
        );
    });
}
