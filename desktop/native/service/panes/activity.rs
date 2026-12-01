//! Acknowledging the completion a person saw (shared/terminal/activity.ts): only
//! the one visible when the pane became active or was clicked, never a later turn,
//! once each, and never with a reply that arrives after a reconnect.
use super::protocol::SessionActivity;
use std::collections::{HashSet, VecDeque};

/// At most this many acknowledgements wait, and this many are remembered.
const LIMIT: usize = 32;

#[derive(Default)]
pub struct Activity {
    state: Option<SessionActivity>,
    active: bool,
    awaiting_observation: bool,
    generation: u64,
    pending: HashSet<String>,
    checked: VecDeque<String>,
}

/// A completion to acknowledge, and the generation its reply belongs to.
pub struct Acknowledge {
    pub completion: String,
    pub generation: u64,
}

impl Activity {
    /// The session's activity as the pane now shows it, or None after a disconnect.
    pub fn update(&mut self, state: Option<SessionActivity>) -> Option<Acknowledge> {
        let reset = state.is_none();
        self.state = state;
        if reset {
            self.generation += 1;
            self.pending.clear();
            self.checked.clear();
            self.awaiting_observation = self.active;
            return None;
        }
        if self.awaiting_observation { self.acknowledge() } else { None }
    }

    pub fn set_active(&mut self, active: bool) -> Option<Acknowledge> {
        if self.active == active {
            return None;
        }
        self.active = active;
        if active {
            return self.acknowledge();
        }
        self.awaiting_observation = false;
        None
    }

    /// The person looked at the pane: acknowledge the completion it shows.
    pub fn acknowledge(&mut self) -> Option<Acknowledge> {
        if !self.active {
            return None;
        }
        if self.state.as_ref().is_some_and(|s| s.observation != "current") {
            self.awaiting_observation = true;
            return None;
        }
        self.awaiting_observation = self.state.is_none();
        let token = self.state.as_ref().filter(|s| s.state == "finished")?.completion_id.clone()?;
        if self.checked.contains(&token) || self.pending.contains(&token) || self.pending.len() >= LIMIT {
            return None;
        }
        self.pending.insert(token.clone());
        Some(Acknowledge { completion: token, generation: self.generation })
    }

    /// The server's answer to an acknowledgement: the notice to show when it failed.
    pub fn acknowledged(&mut self, ack: Acknowledge, result: Result<(), String>) -> Option<String> {
        if ack.generation != self.generation {
            return None;
        }
        self.pending.remove(&ack.completion);
        match result {
            Ok(()) => {
                self.checked.push_back(ack.completion);
                if self.checked.len() > LIMIT {
                    self.checked.pop_front();
                }
                None
            }
            Err(reason) => Some(format!("Could not mark this completion as seen: {reason}")),
        }
    }

    /// The connection is gone: late answers are ignored.
    pub fn dispose(&mut self) {
        self.generation += 1;
        self.active = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finished(id: &str, observation: &str) -> SessionActivity {
        SessionActivity {
            state: "finished".into(),
            blocked_kind: None,
            progress: None,
            updated_at: None,
            completion_id: Some(id.into()),
            detail: None,
            observation: observation.into(),
            observed_at: None,
        }
    }

    #[test]
    fn only_the_completion_seen_on_activation_is_acknowledged_once() {
        let mut activity = Activity::default();
        assert!(
            activity.update(Some(finished("a", "current"))).is_none(),
            "a background pane acknowledges nothing"
        );
        let ack = activity.set_active(true).unwrap();
        assert_eq!(ack.completion, "a");
        assert!(activity.acknowledge().is_none(), "while it is pending");
        assert!(activity.acknowledged(ack, Ok(())).is_none());
        assert!(activity.acknowledge().is_none(), "once acknowledged");
        assert!(
            activity.update(Some(finished("b", "current"))).is_none(),
            "a later turn waits for the person"
        );
        activity.update(Some(finished("b", "unavailable")));
        assert!(activity.acknowledge().is_none(), "a click without a reading waits for one");
        assert!(activity.update(Some(finished("b", "current"))).is_some(), "the reading it waited for");
        let stale = Acknowledge { completion: "b".into(), generation: 0 };
        activity.update(None);
        assert!(activity.acknowledged(stale, Err("lost".into())).is_none(), "a reply from before the reset");
        let ack = activity.update(Some(finished("c", "current"))).unwrap();
        assert_eq!(
            activity.acknowledged(ack, Err("lost".into())).unwrap(),
            "Could not mark this completion as seen: lost"
        );
    }
}
