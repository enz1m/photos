//! Phone-only reducer code: the Back key and the pinch on the grid.

use iced::Task;

use super::{Destination, Message, Photos};

impl Photos {
    /// Phone: a two-finger pinch on the grid (spread: larger thumbnails)
    pub(super) fn phone_pinch(
        &mut self,
        event: enzui_iced_widgets::pinch::PinchEvent,
    ) -> Task<Message> {
        use enzui_iced_widgets::pinch::PinchEvent;
        thread_local! {
            static LAST: std::cell::Cell<Option<f32>> = const { std::cell::Cell::new(None) };
        }
        match event {
            PinchEvent::Start => LAST.set(Some(1.0)),
            PinchEvent::End => LAST.set(None),
            PinchEvent::Change { scale, .. } => {
                let Some(last) = LAST.get() else { return Task::none() };
                let step = if scale >= last * 1.3 {
                    1
                } else if scale <= last / 1.3 {
                    -1
                } else {
                    return Task::none();
                };
                LAST.set(Some(scale));
                return self.update(Message::Density(step));
            }
        }
        Task::none()
    }

    /// Phone Back: the top thing closes (a dialog, the photo, selection, search, a month filter),
    /// then a section goes back to Library; at Library nothing happens and the system leaves the app
    pub(super) fn phone_back(&mut self) -> Task<Message> {
        // the in-app file chooser (Import…) closes first, as its Cancel
        if self.chooser.is_fallback_open() {
            return self.update(Message::ChooserFallback(
                self.chooser_generation,
                enzui_iced_widgets::file_chooser::fallback::FallbackEvent::Cancel,
            ));
        }
        // a context menu or the overflow menu closes first
        if self.context.is_open() {
            self.context.close();
            return Task::none();
        }
        if self.overflow_open {
            return self.update(Message::CloseOverflow);
        }
        if let Some(dialog) = &self.dialog {
            let original = match dialog {
                super::Dialog::NewAlbum => Some(""),
                super::Dialog::RenameAlbum(id) => self.catalog.albums.iter()
                    .find(|album| album.id == *id).map(|album| album.name.as_str()),
                _ => None,
            };
            if original.is_some_and(|name| name != self.dialog_text) {
                self.confirm_name_discard = !self.confirm_name_discard;
                return Task::none();
            }
            // a settings dropdown closes first
            if self.settings_menu.is_some() {
                return self.update(Message::SettingsMenu(None));
            }
            return self.update(Message::DismissDialog);
        }
        if self.nav.overlay_open {
            self.nav.dismiss_overlay();
            return Task::none();
        }
        // the video editor closes (cancelling its edits) before the viewer
        if self
            .viewer
            .as_ref()
            .is_some_and(|viewer| viewer.video_editor.is_some())
        {
            return self.update(Message::VideoClose(true));
        }
        if self.search_open {
            return self.update(Message::CloseSearch);
        }
        // the cloud page walks back like Escape (search, a photo, an album, selection, then
        // closes); a cloud video in the player goes back through Back below
        if self.cloud.open && self.viewer.is_none() {
            use super::cloud::Event;
            let back = if self.cloud.busy && self.cloud.cancellable() {
                Event::Cancel
            } else {
                Event::Back
            };
            return self.update(Message::Cloud(back));
        }
        let at_root = self.viewer.is_none()
            && !self.cloud.open
            && self.period_filter.is_none()
            && self.selection.mode() != enzui_iced_core::list_selection::SelectionMode::Selection;
        if !at_root {
            let back = super::shortcuts::back_message(self);
            return self.update(back);
        }
        match self.destination {
            Destination::Library => Task::none(),
            Destination::Album(_) => self.update(Message::Navigate(Destination::Albums)),
            _ => self.update(Message::Navigate(Destination::Library)),
        }
    }
}
