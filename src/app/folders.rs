//! The library's folders: which ones show their photos, and removing one.

use std::path::PathBuf;

use enzui_iced_core::localization::text;
use enzui_iced_core::menu_model::{MenuEntryModel, MenuModel, MenuState};
use enzui_iced_widgets::menu_button::{MenuButtonEvent, apply_event};
use iced::Task;

use super::{Destination, Message, Photos};

/// The folder menu that is open on the Folders page, if any. One model serves
/// every row, since only one menu is open at a time.
#[derive(Debug)]
pub(crate) struct FolderMenu {
    pub model: MenuModel,
    pub state: MenuState,
    pub closed: MenuState,
    pub folder: Option<PathBuf>,
}

impl Default for FolderMenu {
    fn default() -> Self {
        Self {
            model: menu(true),
            state: MenuState::closed(),
            closed: MenuState::closed(),
            folder: None,
        }
    }
}

fn menu(removable: bool) -> MenuModel {
    let mut entries =
        vec![MenuEntryModel::command("open", text("photos-open-folder")).icon("folder-open")];
    if removable {
        entries
            .push(MenuEntryModel::command("remove", text("photos-remove-folder")).icon("trash-2"));
    }
    MenuModel::new(entries)
}

/// What Undo restores after a folder was removed.
#[derive(Debug)]
pub(crate) struct RemovedFolder {
    path: PathBuf,
    index: usize,
    hidden: bool,
    import_destination: bool,
}

impl Photos {
    pub(super) fn open_folders_page(&mut self) -> Task<Message> {
        self.settings_page = "folders".into();
        self.settings_page_open = true;
        self.open_dialog(super::Dialog::Settings)
    }

    pub(super) fn folder_menu_event(
        &mut self,
        folder: PathBuf,
        event: &MenuButtonEvent,
    ) -> Task<Message> {
        let menu_state = &mut self.folder_menu;
        if menu_state.folder.as_ref() != Some(&folder) {
            // A row's own dismissal arrives after another row has opened.
            if !matches!(event, MenuButtonEvent::Open(_)) {
                return Task::none();
            }
            menu_state.state = MenuState::closed();
            menu_state.model = menu(folder != self.paths.photos);
            menu_state.folder = Some(folder.clone());
        }
        let command = apply_event(&mut menu_state.model, &mut menu_state.state, event);
        match command.as_ref().map(|id| id.as_str()) {
            Some("open") => self.open_folder(folder),
            Some("remove") => self.remove_folder(folder),
            _ => Task::none(),
        }
    }

    /// Hides or shows a folder's photos; the folder stays in the library.
    pub(super) fn show_folder(&mut self, folder: PathBuf, shown: bool) -> Task<Message> {
        if shown {
            self.catalog.hidden_folders.remove(&folder);
        } else {
            if self.destination == Destination::Source(folder.clone()) {
                self.destination = Destination::Library;
            }
            self.catalog.hidden_folders.insert(folder);
        }
        Task::batch([self.changed(), self.scan()])
    }

    pub(super) fn remove_folder(&mut self, folder: PathBuf) -> Task<Message> {
        let Some(index) = self
            .catalog
            .sources
            .iter()
            .position(|source| source == &folder)
        else {
            return Task::none();
        };
        self.catalog.sources.remove(index);
        let import_destination = self.catalog.settings.import_destination.as_ref() == Some(&folder);
        if import_destination {
            self.catalog.settings.import_destination = None;
        }
        if self.destination == Destination::Source(folder.clone()) {
            self.destination = Destination::Library;
        }
        let name = folder
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        self.toasts.push(
            enzui_iced_widgets::toast_host::ToastSpec::new(enzui_iced_core::localized!(
                "photos-folder-removed",
                "name" => name,
            ))
            .tone(enzui_iced_widgets::toast::ToastTone::Success)
            .action_label(text("photos-undo"))
            .duration(std::time::Duration::from_secs(8))
            .coalesce_key("photos-status"),
        );
        self.removed_folder = Some(RemovedFolder {
            hidden: self.catalog.hidden_folders.remove(&folder),
            path: folder,
            index,
            import_destination,
        });
        Task::batch([self.changed(), self.scan()])
    }

    pub(super) fn restore_folder(&mut self) -> Task<Message> {
        let Some(removed) = self.removed_folder.take() else {
            return Task::none();
        };
        if self.catalog.sources.contains(&removed.path) {
            return Task::none();
        }
        let index = removed.index.min(self.catalog.sources.len());
        self.catalog.sources.insert(index, removed.path.clone());
        if removed.hidden {
            self.catalog.hidden_folders.insert(removed.path.clone());
        }
        if removed.import_destination {
            self.catalog.settings.import_destination = Some(removed.path);
        }
        Task::batch([self.changed(), self.scan()])
    }

    pub(super) fn open_folder(&mut self, folder: PathBuf) -> Task<Message> {
        let generation = self.load_generation;
        let work = self.workers.submit(generation, move |_| {
            std::process::Command::new("xdg-open")
                .arg(folder)
                .status()
                .map_err(|e| e.to_string())
                .and_then(|status| {
                    if status.success() {
                        Ok(())
                    } else {
                        Err("Could not open the folder".to_owned())
                    }
                })
        });
        Task::perform(work, move |settled| {
            Message::FolderOpened(
                generation,
                settled
                    .into_result()
                    .map_err(|e| e.to_string())
                    .and_then(|r| r),
            )
        })
    }
}
