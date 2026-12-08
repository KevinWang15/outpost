//! Cross-platform alert sound playback using an embedded WAV chime.
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

static ATTENTION_BELL_WAV: &[u8] = include_bytes!("assets/attention-bell.wav");
static LAST_CHIME: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();

/// Minimum gap between consecutive attention chimes so simultaneous alerts
/// produce one clean sound instead of overlapping clips.
const CHIME_COOLDOWN: Duration = Duration::from_millis(350);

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
    play_embedded_wav();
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
fn play_embedded_wav() {
    const SND_ASYNC: u32 = 0x0001;
    const SND_NODEFAULT: u32 = 0x0002;
    const SND_MEMORY: u32 = 0x0004;
    #[link(name = "winmm")]
    unsafe extern "system" {
        fn PlaySoundW(psz_sound: *const u8, hmod: isize, fdw_sound: u32) -> i32;
    }
    // `ATTENTION_BELL_WAV` is `'static`, so async playback from memory stays valid for the
    // process lifetime.
    let ok = unsafe {
        PlaySoundW(
            ATTENTION_BELL_WAV.as_ptr(),
            0,
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        )
    };
    if ok == 0 {
        play_system_bell();
    }
}

#[cfg(unix)]
fn cached_wav_path() -> Option<&'static std::path::PathBuf> {
    static PATH: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| {
        let path = std::env::temp_dir().join("outpost-attention-bell.wav");
        let needs_write = std::fs::metadata(&path)
            .map(|m| m.len() != ATTENTION_BELL_WAV.len() as u64)
            .unwrap_or(true);
        if needs_write && std::fs::write(&path, ATTENTION_BELL_WAV).is_err() {
            return None;
        }
        Some(path)
    })
    .as_ref()
}

#[cfg(target_os = "macos")]
fn play_embedded_wav() {
    let Some(path) = cached_wav_path().cloned() else {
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
fn play_embedded_wav() {
    let Some(path) = cached_wav_path().cloned() else {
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
    fn embedded_attention_wav_has_valid_riff_wave_header() {
        assert!(ATTENTION_BELL_WAV.len() > 44);
        assert_eq!(&ATTENTION_BELL_WAV[0..4], b"RIFF");
        assert_eq!(&ATTENTION_BELL_WAV[8..12], b"WAVE");
    }
}
