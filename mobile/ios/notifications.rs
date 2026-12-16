use outpost_mobile::{notifications::Command, ui::PlatformEvent};
use std::sync::OnceLock;

pub static EVENTS: OnceLock<async_channel::Sender<PlatformEvent>> = OnceLock::new();

#[unsafe(no_mangle)]
extern "C" fn outpost_notifications_denied() {
    if let Some(events) = EVENTS.get() {
        let _ = events.try_send(PlatformEvent::NotificationsDenied);
    }
}

pub fn deliver(command: Command) {
    unsafe extern "C" {
        fn outpost_request_notifications();
        fn outpost_show_notification(finished: bool, sound: bool);
        fn outpost_clear_notifications();
    }
    unsafe {
        match command {
            Command::Request => outpost_request_notifications(),
            Command::Show { finished, sound } => outpost_show_notification(finished, sound),
            Command::Clear => outpost_clear_notifications(),
        }
    }
}
