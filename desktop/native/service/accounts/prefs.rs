//! Terminal preferences: font size, sound, scrollback and the local
//! shell. Presentation only; credentials, terminal content and drafts are never kept.
use super::json_store::JsonStore;
use crate::prefs::ImagePasteQuality;
use crate::service::{ServiceError, error::Result, types::Scrollback};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

/// The most scrollback lines a terminal keeps: native grids address rows with
/// signed 32-bit numbers, less the tallest screen (`validScrollback`).
const MAX_SCROLLBACK_LINES: u32 = 0x7fff_ffff - 200;

/// How strongly Desktop notifies the user when an agent needs attention.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NotificationLevel {
    /// Strongest (default): persistent always-on-top floating toasts + sound (if enabled).
    #[default]
    Persistent,
    /// Auto-dismissing floating toasts + sound (if enabled).
    Transient,
    /// No floating toasts; sound + tab/taskbar indicators only.
    Quiet,
    /// Tab indicators only (no floating toasts, no agent alert sound).
    Off,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct Preferences {
    pub font_size: f64,
    pub sound: bool,
    pub image_paste_quality: ImagePasteQuality,
    pub notifications: NotificationLevel,
    pub strong_notifications: bool,
    pub scrollback_lines: u32,
    pub unlimited_scrollback: bool,
    /// The chosen shell profile's id, or null for the first.
    pub local_shell: Option<String>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            font_size: 13.5,
            sound: true,
            image_paste_quality: ImagePasteQuality::Auto,
            notifications: NotificationLevel::Persistent,
            strong_notifications: true,
            scrollback_lines: 10_000,
            unlimited_scrollback: false,
            local_shell: None,
        }
    }
}

impl Preferences {
    fn valid(&self) -> bool {
        self.font_size.is_finite()
            && (10.0..=28.0).contains(&self.font_size)
            && self.scrollback_lines <= MAX_SCROLLBACK_LINES
            && self.local_shell.as_deref().is_none_or(|shell| {
                (1..=32).contains(&shell.len()) && shell.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
            })
    }
}

pub struct Prefs {
    store: JsonStore<Preferences>,
}

impl Prefs {
    pub fn new(path: PathBuf) -> Self {
        Self { store: JsonStore::new(path, Preferences::default()) }
    }

    pub fn get(&self) -> Preferences {
        self.store.read(Preferences::clone)
    }

    pub fn scrollback(&self) -> Scrollback {
        self.store.read(|prefs| match prefs.unlimited_scrollback {
            true => Scrollback::Unlimited,
            false => Scrollback::Lines(prefs.scrollback_lines),
        })
    }

    /// Read the file. Fields it lacks take their defaults; anything else wrong with
    /// it stops the app, saying how to reset it.
    pub async fn load(&self) -> Result<()> {
        let invalid = format!(
            "Invalid terminal preferences. Remove {} to reset settings, then restart Outpost.",
            self.store.path().display()
        );
        self.store
            .load(None, |raw| {
                raw.is_object()
                    .then(|| Preferences::deserialize(raw).ok())
                    .flatten()
                    .filter(Preferences::valid)
                    .ok_or(ServiceError::new(invalid))
            })
            .await
    }

    /// Save new preferences, refusing values the settings cannot hold.
    pub async fn set(&self, prefs: Preferences) -> Result<()> {
        if !prefs.valid() {
            return Err(ServiceError::new("Invalid terminal preferences."));
        }
        self.store.change(|_| prefs).await
    }
}

/// Lines given as a JSON number: a whole number in range (`validScrollback`).
pub fn scrollback_lines(value: f64) -> Option<u32> {
    (value.fract() == 0. && (0.0..=MAX_SCROLLBACK_LINES as f64).contains(&value)).then_some(value as u32)
}

/// The `prefs` event: the preferences and the shells to choose from.
pub fn event(prefs: &Preferences, profiles: &Value) -> Value {
    let mut event = serde_json::to_value(prefs).expect("preferences serialize");
    event["profiles"] = profiles.clone();
    event
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn load_defaults_omitted_fields_and_rejects_invalid_types_or_extra_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preferences.json");
        let missing = Prefs::new(path.clone());
        missing.load().await.unwrap();
        assert_eq!(missing.get(), Preferences::default());

        let valid = json!({
            "fontSize": 15, "sound": false, "scrollbackLines": 25000, "unlimitedScrollback": true, "localShell": "bash",
        });
        std::fs::write(&path, valid.to_string()).unwrap();
        let loaded = Prefs::new(path.clone());
        loaded.load().await.unwrap();
        assert_eq!(
            loaded.get(),
            Preferences {
                font_size: 15.,
                sound: false,
                image_paste_quality: ImagePasteQuality::Auto,
                notifications: NotificationLevel::Persistent,
                strong_notifications: true,
                scrollback_lines: 25000,
                unlimited_scrollback: true,
                local_shell: Some("bash".into())
            }
        );
        assert_eq!(loaded.scrollback(), Scrollback::Unlimited);

        std::fs::write(&path, json!({"fontSize": 13, "sound": true, "localShell": null}).to_string()).unwrap();
        let partial = Prefs::new(path.clone());
        partial.load().await.unwrap();
        assert_eq!(partial.get(), Preferences { font_size: 13., ..Preferences::default() });
        assert_eq!(partial.scrollback(), Scrollback::Lines(10000));

        let mut extra = valid.clone();
        extra["extra"] = json!(true);
        for payload in [
            json!(null),
            json!("string"),
            json!([]),
            json!({"fontSize": 999}),
            json!({"scrollbackLines": -1}),
            json!({"localShell": "../evil"}),
            json!({"sound": "yes"}),
            extra,
        ] {
            std::fs::write(&path, payload.to_string()).unwrap();
            let error = Prefs::new(path.clone()).load().await.unwrap_err();
            assert!(error.message.starts_with("Invalid terminal preferences"), "{payload}: {}", error.message);
        }
    }

    #[test]
    fn scrollback_lines_are_whole_numbers_in_range() {
        assert_eq!(scrollback_lines(25000.), Some(25000));
        assert_eq!(scrollback_lines(1.5), None);
        assert_eq!(scrollback_lines(-1.), None);
        assert_eq!(scrollback_lines(f64::from(MAX_SCROLLBACK_LINES) + 1.), None);
    }
}
