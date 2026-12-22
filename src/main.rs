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

pub(crate) const ADD_FOLDER_ACTION_PREFIX: &str = "add-folder:";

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

    #[cfg(feature = "center")]
    let (instance, presented) = if background {
        let service = match enzui_iced_agent_app::claim_background(center::CENTER_APP_ID) {
            Ok(Some(service)) => service,
            Ok(None) => return Ok(()),
            Err(error) => {
                eprintln!("enzim-photos: background mode: {error}");
                std::process::exit(1);
            }
        };
        let instance = enzui_iced_widgets::single_instance::SingleInstance::from_service(service);
        match center::run_background(instance, launch.clone()) {
            Ok(Some(presented)) => (None, Some(presented)),
            Ok(None) => return Ok(()),
            Err(error) => {
                eprintln!("enzim-photos: background mode: {error}");
                std::process::exit(1);
            }
        }
    } else {
        match claim_gui_instance(&launch) {
            Ok(Some(instance)) => (Some(instance), None),
            Ok(None) => return Ok(()),
            Err(error) => {
                eprintln!("enzim-photos: {error}");
                std::process::exit(1);
            }
        }
    };
    #[cfg(not(feature = "center"))]
    let instance = match claim_gui_instance(&launch) {
        Ok(Some(instance)) => Some(instance),
        Ok(None) => return Ok(()),
        Err(error) => {
            eprintln!("enzim-photos: {error}");
            std::process::exit(1);
        }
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
                    if let Some((mut app, intents)) = pres {
                        let task = app.present_task(intents);
                        return (app, task);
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
        .window(
            identity.window_settings(
                enzui_iced_widgets::app_shell::ShellLayout::FloatingTitlebarSidebar,
            ),
        )
        // `window` replaces every window setting, so this has to follow it.
        .exit_on_close_request(false),
        enzui_iced_widgets::app_setup::AppServices::default().localizer(localization::catalog()),
    )
}

fn has_isolated_storage_override() -> bool {
    std::env::var_os("ENZ_PHOTOS_STATE").is_some()
        || std::env::var_os("ENZ_PHOTOS_LIBRARY").is_some()
}

fn path_to_file_uri(path: &std::path::Path) -> Option<String> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    url::Url::from_file_path(absolute).ok().map(String::from)
}

fn gui_launch_intent(
    launch: &platform::Launch,
) -> Option<enzui_iced_core::activation::ApplicationIntent> {
    if let Some(folder) = launch.add_folder.as_deref() {
        return path_to_file_uri(folder).map(|uri| {
            enzui_iced_core::activation::ApplicationIntent::ActivateAction {
                name: format!("{ADD_FOLDER_ACTION_PREFIX}{uri}"),
            }
        });
    }
    if let Some(file) = launch.file.as_deref() {
        return path_to_file_uri(file)
            .map(|uri| enzui_iced_core::activation::ApplicationIntent::Open(vec![uri]));
    }
    None
}

fn claim_gui_instance(
    launch: &platform::Launch,
) -> Result<Option<enzui_iced_widgets::single_instance::SingleInstance>, String> {
    if has_isolated_storage_override() {
        return Ok(Some(
            enzui_iced_widgets::single_instance::SingleInstance::standalone(),
        ));
    }
    let started = match gui_launch_intent(launch) {
        Some(intent) => enzui_iced_widgets::single_instance::SingleInstance::try_start_with_intent(
            "dev.enzim.Photos",
            &intent,
        ),
        None => enzui_iced_widgets::single_instance::SingleInstance::try_start("dev.enzim.Photos"),
    };
    claim_gui_result(started)
}

fn claim_gui_result(
    started: Result<
        enzui_iced_widgets::single_instance::InstanceStart,
        enzui_iced_core::activation::dbus::ApplicationServiceError,
    >,
) -> Result<Option<enzui_iced_widgets::single_instance::SingleInstance>, String> {
    use enzui_iced_widgets::single_instance::InstanceStart;
    match started {
        Ok(InstanceStart::Forwarded) => Ok(None),
        Ok(InstanceStart::Owner(instance, _)) if instance.is_shared() => Ok(Some(instance)),
        Ok(InstanceStart::Owner(_, _)) => {
            Err("could not establish single-writer ownership".to_owned())
        }
        Err(error) => Err(format!(
            "could not establish single-writer ownership: {error}"
        )),
    }
}

#[cfg(test)]
mod single_writer_tests {
    use super::*;
    use enzui_iced_core::activation::ApplicationIntent;
    use enzui_iced_widgets::single_instance::{InstanceStart, SingleInstance};

    #[test]
    fn unreachable_bus_refuses_to_start_second_writer() {
        let result = claim_gui_result(SingleInstance::try_start_on(
            "dev.enzim.Photos",
            "unix:path=/nonexistent/enzim-photos-single-writer-test.sock",
            &ApplicationIntent::Activate,
        ));
        assert!(result.is_err());
    }

    #[test]
    fn unshared_owner_is_rejected() {
        let result = claim_gui_result(Ok(InstanceStart::Owner(
            SingleInstance::standalone(),
            ApplicationIntent::Activate,
        )));
        assert!(result.is_err());
    }

    #[test]
    fn add_folder_builds_dedicated_action_intent_not_open() {
        let launch = platform::Launch {
            add_folder: Some(std::path::PathBuf::from("/tmp/enzim-photos-folder")),
            ..platform::Launch::default()
        };
        assert_eq!(
            gui_launch_intent(&launch),
            Some(ApplicationIntent::ActivateAction {
                name: "add-folder:file:///tmp/enzim-photos-folder".to_owned()
            })
        );
    }
}
