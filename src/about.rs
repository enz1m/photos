use enzui_iced_widgets::about_dialog::AppAbout;

pub(crate) const INFO: AppAbout = AppAbout {
    name: "Photos",
    icon: include_bytes!("../assets/dev.enzim.Photos.svg"),
    description: "Browse, organize and edit your photos.",
    version: env!("CARGO_PKG_VERSION"),
    license: env!("CARGO_PKG_LICENSE"),
    repository: env!("CARGO_PKG_REPOSITORY"),
};
