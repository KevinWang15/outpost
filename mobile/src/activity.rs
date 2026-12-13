//! Foreground notification policy and reconciliation, with no GPUI dependencies.
use outpost_client::activity::Status;
use outpost_protocol::activity::ActivityState;
use std::collections::{HashMap, VecDeque};

#[derive(Clone, Copy, Default)]
pub struct Preferences {
    pub muted: bool,
    pub sound: bool,
    pub completions: bool,
}

impl Preferences {
    // A missing preference reads as zero. Only actionable interruptions are on by default.
    pub fn load(bits: u8) -> Self {
        Self {
            muted: bits & 1 != 0,
            sound: bits & 2 != 0,
            completions: bits & 4 != 0,
        }
    }

    pub fn bits(self) -> u8 {
        self.muted as u8 | ((self.sound as u8) << 1) | ((self.completions as u8) << 2)
    }

    pub fn notify(self, state: ActivityState) -> bool {
        !self.muted
            && state.needs_attention()
            && (state != ActivityState::Finished || self.completions)
    }
}

#[derive(Clone, Debug)]
pub struct Alert {
    pub key: String,
    pub title: String,
    pub machine: String,
    pub status: Status,
    pub occurrence: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Presentation {
    Silent,
    List,
    Banner,
}

#[derive(Default)]
pub struct Activity {
    pub preferences: Preferences,
    pub needs_only: bool,
    pub statuses: HashMap<String, Status>,
    // Track live changes during an in-flight catalogue request. A slow snapshot
    // must not undo a transition received after the request started.
    revision: u64,
    updated: HashMap<String, (u64, i64)>,
    queue: VecDeque<Alert>,
}

impl Activity {
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn snapshot(&mut self, revision: u64, mut rows: HashMap<String, Status>) {
        self.updated.retain(|key, (version, _)| {
            if *version > revision
                && let Some(status) = self.statuses.get(key)
            {
                rows.insert(key.clone(), *status);
            }
            rows.contains_key(key)
        });
        self.statuses = rows;
        self.queue.retain(|item| {
            self.statuses.get(&item.key).is_some_and(|s| {
                s.state == item.status.state && s.blocked_kind == item.status.blocked_kind
            })
        });
    }

    pub fn needs(&self, key: &str) -> bool {
        self.statuses.get(key).is_some_and(|s| s.needs_attention())
    }

    /// Updating status, showing an alert and observing a turn are separate actions.
    pub fn transition(&mut self, item: Alert, time: i64, presentation: Presentation) -> bool {
        if self
            .updated
            .get(&item.key)
            .is_some_and(|(_, last)| *last > time)
        {
            return false;
        }
        self.revision += 1;
        self.updated.insert(item.key.clone(), (self.revision, time));
        self.statuses.insert(item.key.clone(), item.status);
        self.dismiss(&item.key);
        if presentation == Presentation::Silent || !self.preferences.notify(item.status.state) {
            return false;
        }
        if presentation == Presentation::Banner {
            if self.queue.len() == 5 {
                self.queue.pop_front();
            }
            self.queue.push_back(item);
        }
        true
    }

    pub fn current(&self) -> Option<&Alert> {
        self.queue.front()
    }

    pub fn dismiss(&mut self, key: &str) {
        self.queue.retain(|item| item.key != key);
    }

    pub fn clear_alerts(&mut self) {
        self.queue.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ActivityState::*;
    fn item(key: &str, state: ActivityState) -> Alert {
        Alert {
            key: key.into(),
            title: "Demo".into(),
            machine: "Box".into(),
            status: Status {
                state,
                blocked_kind: None,
                progress: None,
            },
            occurrence: None,
        }
    }

    #[test]
    fn updates_survive_slow_refresh_and_resolving_one_leaves_the_next() {
        let mut a = Activity::default();
        let rev = a.revision();
        assert!(a.transition(item("a", Waiting), 3, Presentation::Banner));
        assert!(a.transition(item("b", Error), 4, Presentation::Banner));
        a.snapshot(rev, HashMap::new());
        assert!(a.needs("a"));
        assert!(!a.transition(item("a", Idle), 2, Presentation::Banner));
        assert_eq!(a.current().unwrap().key, "a");
        assert!(!a.transition(item("a", Working), 5, Presentation::Banner));
        assert!(!a.needs("a"));
        assert_eq!(a.current().unwrap().key, "b");
        a.dismiss("b");
        assert!(a.needs("b"));
        assert!(a.current().is_none());
    }

    #[test]
    fn list_updates_do_not_queue_banners_to_replay_when_entering_a_terminal() {
        let mut a = Activity::default();
        assert!(a.transition(item("a", Waiting), 1, Presentation::List));
        assert!(a.current().is_none());
        assert!(a.needs("a"));
        a.snapshot(a.revision(), HashMap::new());
        assert!(!a.needs("a"));
    }

    #[test]
    fn silencing_or_viewing_an_alert_does_not_mark_a_completion_seen() {
        let mut a = Activity::default();
        assert!(!a.transition(item("a", Finished), 1, Presentation::Banner));
        assert!(a.needs("a"));
        a.preferences.completions = true;
        assert!(a.transition(item("a", Finished), 2, Presentation::Banner));
        assert!(!a.transition(item("a", Waiting), 3, Presentation::Silent));
        assert!(a.current().is_none());
        a.preferences.muted = true;
        assert!(!a.transition(item("a", Error), 4, Presentation::Banner));
        assert!(a.needs("a"));
        for bits in 0..8 {
            assert_eq!(Preferences::load(bits).bits(), bits);
        }
    }
}
