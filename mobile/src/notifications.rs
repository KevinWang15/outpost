//! Opt-in, local delivery for events received while the app is still running.
//! The platform gets a category, never session IDs, titles, prompts or credentials.
use outpost_protocol::activity::ActivityState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Request,
    Show { finished: bool, sound: bool },
    Clear,
}

#[derive(Default)]
pub struct Local {
    pub enabled: bool,
    pub denied: bool,
    pub deliver: Option<fn(Command)>,
}

impl Local {
    pub const BIT: u16 = 1 << 12;

    pub fn active(&self) -> bool {
        self.enabled && self.deliver.is_some()
    }

    pub fn set(&mut self, enabled: bool) {
        self.enabled = enabled;
        self.denied = false;
        if let Some(send) = self.deliver {
            send(if enabled {
                Command::Request
            } else {
                Command::Clear
            });
        }
    }

    pub fn show(&self, state: ActivityState, sound: bool) {
        if self.enabled
            && let Some(send) = self.deliver
        {
            send(Command::Show {
                finished: state == ActivityState::Finished,
                sound,
            });
        }
    }

    pub fn clear(&self) {
        if self.enabled
            && let Some(send) = self.deliver
        {
            send(Command::Clear);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_delivery_requires_opt_in_and_stops_immediately() {
        static LOG: std::sync::Mutex<Vec<Command>> = std::sync::Mutex::new(Vec::new());
        let mut service = Local {
            deliver: Some(|c| LOG.lock().unwrap().push(c)),
            ..Default::default()
        };
        service.show(ActivityState::Finished, true);
        service.set(true);
        service.show(ActivityState::Finished, false);
        service.set(false);
        service.show(ActivityState::Finished, true);
        assert_eq!(
            *LOG.lock().unwrap(),
            [
                Command::Request,
                Command::Show {
                    finished: true,
                    sound: false
                },
                Command::Clear
            ]
        );
    }
}
