#![forbid(unsafe_code)]

mod about;
mod app;
#[cfg(feature = "center")]
mod center;
mod localization;
mod mount_watch;
mod platform;
mod services;
mod view;

fn main() -> iced::Result {
    #[cfg(feature = "center")]
    let mut background = false;
    #[cfg(feature = "center")]
    for flag in std::env::args().skip(1) {
        if flag == "--export-agent-manifest" {
            use std::io::Write;
            let bytes = enzui_iced_agent::center::installed::manifest(
                &center::registry(),
                center::metadata(),
            )
            .expect("valid Photos tool catalog");
            std::io::stdout().write_all(&bytes).expect("write catalog");
            return Ok(());
        }
        if flag == "--agent-background" {
            background = true;
        }
    }
    let raw_args: Vec<std::ffi::OsString> = std::env::args_os()
        .skip(1)
        .filter(|a| a != "--agent-background")
        .collect();
    let launch = platform::Launch::parse(raw_args).unwrap_or_else(|error| {
        eprintln!("{error}\nUsage: enzim-photos [--open] FILE | --add-folder FOLDER | --measure-thumbnails REPORT");
        std::process::exit(2);
    });
    if launch.help {
        println!(
            "Usage: enzim-photos [--open] FILE\n       enzim-photos --add-folder FOLDER\n       enzim-photos --measure-thumbnails REPORT\nLocal file:// URIs and -- before filenames are supported."
        );
        return Ok(());
    }
    if let Some(output) = launch.measure.clone() {
        let paths = platform::Paths::discover();
        let worker = enzui_iced_core::blocking_task::BlockingTaskOwner::new(
            "thumbnail-measurement",
            std::num::NonZeroUsize::MIN,
            std::num::NonZeroUsize::MIN,
        )
        .expect("measurement worker");
        let task = worker.submit(0, move |_| {
            services::thumbnail_cache::measure(&paths, &output).map_err(|e| e.to_string())
        });
        match iced::futures::executor::block_on(task).into_result() {
            Ok(Ok(())) => return Ok(()),
            result => {
                eprintln!("Thumbnail measurement failed: {result:?}");
                std::process::exit(1);
            }
        }
    }

    let mut instance = Some(if launch.add_folder.is_some()
        || std::env::var_os("ENZ_PHOTOS_STATE").is_some()
        || std::env::var_os("ENZ_PHOTOS_LIBRARY").is_some()
    {
        enzui_iced_widgets::single_instance::SingleInstance::standalone()
    } else {
        match enzui_iced_widgets::single_instance::SingleInstance::start("dev.enzim.Photos") {
            enzui_iced_widgets::single_instance::InstanceStart::Forwarded => return Ok(()),
            enzui_iced_widgets::single_instance::InstanceStart::Owner(instance, _) => instance,
        }
    });
    #[cfg(feature = "center")]
    let presented = if background {
        match center::run_background(instance.take().expect("owned instance"), launch.clone()) {
            Ok(Some(app)) => Some(app),
            Ok(None) => return Ok(()),
            Err(error) => {
                eprintln!("enzim-photos: background mode: {error}");
                std::process::exit(1);
            }
        }
    } else {
        None
    };
    #[cfg(feature = "center")]
    let boot = std::sync::Mutex::new(Some((instance, presented)));
    #[cfg(not(feature = "center"))]
    let instance = std::sync::Mutex::new(instance);
    let identity =
        enzui_iced_widgets::app_shell::DesktopApplicationIdentity::new("dev.enzim.Photos")
            .expect("static desktop identity is valid");
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    enzui_iced_core::crash_report::CrashReporter::for_app(
        "enzim-photos",
        env!("CARGO_PKG_VERSION"),
    );
    enzui_iced_widgets::app_setup::run_with_services(
        iced::application(
            move || {
                #[cfg(feature = "center")]
                {
                    let (inst, pres) = boot
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take()
                        .unwrap_or((None, None));
                    if let Some(app) = pres {
                        return (app, iced::Task::none());
                    }
                    let (mut app, task) =
                        app::Photos::new_launch(platform::Paths::discover(), launch.clone());
                    app.instance = inst.unwrap_or_else(
                        enzui_iced_widgets::single_instance::SingleInstance::standalone,
                    );
                    (app, task)
                }
                #[cfg(not(feature = "center"))]
                {
                    let (mut app, task) =
                        app::Photos::new_launch(platform::Paths::discover(), launch.clone());
                    app.instance = instance
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take()
                        .unwrap_or_else(
                            enzui_iced_widgets::single_instance::SingleInstance::standalone,
                        );
                    (app, task)
                }
            },
            app::Photos::update,
            app::Photos::view,
        )
        .title(app::Photos::title)
        .subscription(app::Photos::subscription)
        .theme(app::Photos::theme)
        .exit_on_close_request(false)
        .window(
            identity.window_settings(
                enzui_iced_widgets::app_shell::ShellLayout::FloatingTitlebarSidebar,
            ),
        ),
        enzui_iced_widgets::app_setup::AppServices::default().localizer(localization::catalog()),
    )
}
