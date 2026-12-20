use enzui_iced_core::localization::{CatalogBuilder, Localizer, preferred_locales};

include!(concat!(env!("OUT_DIR"), "/embedded_locales.rs"));

pub(crate) fn catalog() -> Localizer {
    let mut catalog = CatalogBuilder::new();
    for (locale, resource) in EMBEDDED_LOCALES {
        if locale == "en-US" {
            catalog
                .add_resource(locale, resource)
                .expect("valid English catalog");
        } else if let Err(error) = catalog.add_resource(locale, resource) {
            eprintln!("warning: skipping invalid locale {locale:?}: {error}");
        }
    }
    Localizer::new(
        catalog.build(),
        preferred_locales(),
        "en-US".parse().expect("valid locale"),
    )
}
