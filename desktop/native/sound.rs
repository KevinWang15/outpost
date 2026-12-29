//! Cross-platform alert sound playback using embedded WAV clips.
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use outpost_native_ui::{
    ALERT_APPROVAL_WAV, ALERT_INCIDENT_WAV, ALERT_SPOTLIGHT_WAV, ALERT_WARNING_WAV,
    ATTENTION_BELL_WAV,
};
use outpost_protocol::activity::UrgentAlertStyle;

static LAST_CHIME: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();
static LAST_URGENT_SOUND: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();

/// Minimum gap between consecutive attention chimes so simultaneous alerts
/// produce one clean sound instead of overlapping clips.
const CHIME_COOLDOWN: Duration = Duration::from_millis(350);

/// Shorter cooldown for urgent alerts (independent from the normal bell cooldown so an
/// urgent alert always cuts through right after a turn-finished chime).
const URGENT_COOLDOWN: Duration = Duration::from_millis(150);

/// Play the bundled agent-attention chime asynchronously without blocking the UI thread.
pub fn play_attention_bell() {
    if cfg!(test) || cfg!(feature = "ui-tests") {
        return;
    }
    let guard = LAST_CHIME.get_or_init(|| Mutex::new(None));
    if let Ok(mut last) = guard.lock() {
        let now = Instant::now();
        if last.is_some_and(|prev| now.duration_since(prev) < CHIME_COOLDOWN) {
            return;
        }
        *last = Some(now);
    }
    play_embedded_wav("outpost-attention-bell.wav", ATTENTION_BELL_WAV);
}

/// Play the distinct sound effect paired with an [`UrgentAlertStyle`].
pub fn play_urgent_alert(style: UrgentAlertStyle) {
    if cfg!(test) || cfg!(feature = "ui-tests") {
        return;
    }
    let guard = LAST_URGENT_SOUND.get_or_init(|| Mutex::new(None));
    if let Ok(mut last) = guard.lock() {
        let now = Instant::now();
        if last.is_some_and(|prev| now.duration_since(prev) < URGENT_COOLDOWN) {
            return;
        }
        *last = Some(now);
    }
    let (filename, wav) = urgent_alert_wav(style);
    play_embedded_wav(filename, wav);
}

fn urgent_alert_wav(style: UrgentAlertStyle) -> (&'static str, &'static [u8]) {
    match style {
        UrgentAlertStyle::Incident => ("outpost-alert-incident.wav", ALERT_INCIDENT_WAV),
        UrgentAlertStyle::Approval => ("outpost-alert-approval.wav", ALERT_APPROVAL_WAV),
        UrgentAlertStyle::Warning => ("outpost-alert-warning.wav", ALERT_WARNING_WAV),
        UrgentAlertStyle::Spotlight => ("outpost-alert-spotlight.wav", ALERT_SPOTLIGHT_WAV),
    }
}

/// Play the platform's standard short terminal bell (used by raw BEL `\x07` fallback).
pub fn play_system_bell() {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    if cfg!(test) || cfg!(feature = "ui-tests") {
        return;
    }
    #[cfg(target_os = "macos")]
    unsafe {
        unsafe extern "C" {
            fn NSBeep();
        }
        NSBeep();
    }
    #[cfg(target_os = "windows")]
    unsafe {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn MessageBeep(kind: u32) -> i32;
        }
        MessageBeep(0xffffffff);
    }
}

#[cfg(target_os = "windows")]
fn play_embedded_wav(_filename: &'static str, wav: &'static [u8]) {
    const SND_ASYNC: u32 = 0x0001;
    const SND_NODEFAULT: u32 = 0x0002;
    const SND_MEMORY: u32 = 0x0004;
    #[link(name = "winmm")]
    unsafe extern "system" {
        fn PlaySoundW(psz_sound: *const u8, hmod: isize, fdw_sound: u32) -> i32;
    }
    // `wav` is `'static`, so async playback from memory stays valid for the process lifetime.
    let ok = unsafe {
        PlaySoundW(
            wav.as_ptr(),
            0,
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        )
    };
    if ok == 0 {
        play_system_bell();
    }
}

#[cfg(unix)]
fn cached_wav_path(filename: &'static str, wav: &'static [u8]) -> Option<std::path::PathBuf> {
    let path = std::env::temp_dir().join(filename);
    let needs_write = std::fs::metadata(&path)
        .map(|m| m.len() != wav.len() as u64)
        .unwrap_or(true);
    if needs_write && std::fs::write(&path, wav).is_err() {
        return None;
    }
    Some(path)
}

#[cfg(target_os = "macos")]
fn play_embedded_wav(filename: &'static str, wav: &'static [u8]) {
    let Some(path) = cached_wav_path(filename, wav) else {
        play_system_bell();
        return;
    };
    std::thread::spawn(move || {
        let ok = std::process::Command::new("/usr/bin/afplay")
            .arg(&path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            play_system_bell();
        }
    });
}

#[cfg(all(unix, not(target_os = "macos")))]
fn play_embedded_wav(filename: &'static str, wav: &'static [u8]) {
    let Some(path) = cached_wav_path(filename, wav) else {
        return;
    };
    std::thread::spawn(move || {
        for (cmd, args) in [
            ("pw-play", &[path.to_str().unwrap_or("")][..]),
            ("paplay", &[path.to_str().unwrap_or("")][..]),
            ("aplay", &["-q", path.to_str().unwrap_or("")][..]),
        ] {
            if std::process::Command::new(cmd)
                .args(args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
            {
                break;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_wav_assets_have_valid_riff_wave_headers() {
        for wav in [
            ATTENTION_BELL_WAV,
            ALERT_INCIDENT_WAV,
            ALERT_APPROVAL_WAV,
            ALERT_WARNING_WAV,
            ALERT_SPOTLIGHT_WAV,
        ] {
            assert!(wav.len() > 44);
            assert_eq!(&wav[0..4], b"RIFF");
            assert_eq!(&wav[8..12], b"WAVE");
        }
        for style in UrgentAlertStyle::ALL {
            let (name, wav) = urgent_alert_wav(style);
            assert!(name.ends_with(".wav"));
            assert_eq!(&wav[0..4], b"RIFF");
        }
    }
}
