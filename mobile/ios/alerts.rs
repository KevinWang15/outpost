//! Preferences live outside the login. The system plays the shared WAV asynchronously.
use objc2_foundation::{NSString, NSURL, NSUserDefaults};
use std::{ffi::c_void, sync::OnceLock};

pub fn settings(update: Option<u16>) -> u16 {
    let defaults = NSUserDefaults::standardUserDefaults();
    let key = NSString::from_str("OutpostForegroundAlerts");
    if let Some(bits) = update {
        defaults.setInteger_forKey(bits as isize, &key);
    }
    defaults.integerForKey(&key) as u16
}

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioServicesCreateSystemSoundID(url: *const c_void, id: *mut u32) -> i32;
    fn AudioServicesPlaySystemSound(id: u32);
}

pub fn chime() {
    static SOUND: OnceLock<Option<u32>> = OnceLock::new();
    let sound = SOUND.get_or_init(|| {
        let path = std::env::temp_dir().join("outpost-foreground-bell.wav");
        std::fs::write(&path, outpost_native_ui::ATTENTION_BELL_WAV).ok()?;
        let url = NSURL::fileURLWithPath(&NSString::from_str(path.to_str()?));
        let mut id = 0;
        // NSURL is toll-free bridged to CFURL. Hold the sound for the app lifetime.
        let result =
            unsafe { AudioServicesCreateSystemSoundID(std::ptr::from_ref(&*url).cast(), &mut id) };
        (result == 0).then_some(id)
    });
    if let Some(id) = sound {
        unsafe { AudioServicesPlaySystemSound(*id) }
    }
}
