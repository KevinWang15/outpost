//! Shared PTY setup for managed terminals, SSH wrappers and local Desktop shells.

use portable_pty::{PtyPair, PtySize, native_pty_system};

pub fn open(cols: u16, rows: u16) -> anyhow::Result<PtyPair> {
    #[cfg(windows)]
    {
        // portable-pty chooses its ConPTY implementation on the first open.
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            if let Err(err) = load_conpty() {
                eprintln!("Could not load bundled ConPTY ({err}). Trying the system host.");
            }
        });
    }
    native_pty_system().openpty(PtySize {
        cols,
        rows,
        pixel_width: 0,
        pixel_height: 0,
    })
}

// The inbox Windows console host can silently discard Kitty graphics APCs. Ship
// Microsoft's matching DLL and console host inside each standalone executable.
#[cfg(windows)]
fn load_conpty() -> std::io::Result<()> {
    use conpty_bin_vendored::{CONPTY_DLL, MICROSOFT_LICENSE, OPENCONSOLE_EXE, VERSION};
    use std::{env::consts::ARCH, fs, io, os::windows::ffi::OsStrExt, ptr};
    use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};

    let base =
        directories::BaseDirs::new().ok_or_else(|| io::Error::other("LocalAppData unavailable"))?;
    let dir = base
        .data_local_dir()
        .join("Outpost")
        .join("ConPTY")
        .join(format!("{VERSION}-{ARCH}"));
    fs::create_dir_all(&dir)?;
    // Separate versions let active sessions keep their host during upgrades.
    // Serialize installation when multiple terminals start at once.
    let lock = fs::File::create(dir.join("install.lock"))?;
    lock.lock()?;
    for (name, bytes) in [
        ("LICENSE.txt", MICROSOFT_LICENSE.as_bytes()),
        ("OpenConsole.exe", OPENCONSOLE_EXE),
        ("conpty.dll", CONPTY_DLL),
    ] {
        let path = dir.join(name);
        if fs::read(&path).ok().as_deref() != Some(bytes) {
            fs::write(path, bytes)?;
        }
    }

    // SAFETY: Use the absolute, NUL-terminated path to the verified DLL. Windows
    // reuses this module when portable-pty requests conpty.dll by name. Keep it
    // loaded for the lifetime of portable-pty's cached function pointers.
    let path: Vec<u16> = dir
        .join("conpty.dll")
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let module =
        unsafe { LoadLibraryExW(path.as_ptr(), ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
