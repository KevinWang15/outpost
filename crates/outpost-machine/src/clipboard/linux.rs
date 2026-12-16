//! Linux clipboard using `x11rb` with a private Xvfb display or the shared WSLg display.
//!
//! Eliminates `python3`, `python3-gi`, `gir1.2-gtk-3.0`, `xvfb-run`, `xauth`, and `libX11`.
//! Supports full ICCCM selection ownership (`TARGETS`, `TIMESTAMP`, `MULTIPLE`, `image/png`,
//! original MIME, and `INCR` chunking for large images) plus `XFixes` selection-owner watching
//! that forwards text copied by coding tools back to viewers as validated OSC 52.

use super::{encode_clipboard_osc52, ensure_png, X11DisplayEnv, MAX_CLIPBOARD_COPY_BYTES};
use crate::error::{MachineError, MachineResult};
use crate::inline_images::TerminalImage;
use crate::state::{ensure_private_dir, which, StateDir};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc as std_mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;
use uuid::Uuid;
use x11rb::connection::Connection;
use x11rb::errors::ConnectionError;
use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, CreateWindowAux, EventMask,
    PropMode, Property, SelectionNotifyEvent, SelectionRequestEvent, Timestamp, Window,
    WindowClass, SELECTION_NOTIFY_EVENT,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::{DefaultStream, RustConnection};
use x11rb::wrapper::ConnectionExt as _;
use x11rb::CURRENT_TIME;

const INCR_THRESHOLD: usize = 200 * 1024;
const INCR_CHUNK_SIZE: usize = 200 * 1024;

enum WorkerCmd {
    Offer {
        id: String,
        png: Vec<u8>,
        orig_mime: String,
        orig_bytes: Vec<u8>,
        offered_tx: oneshot::Sender<bool>,
        read_tx: oneshot::Sender<bool>,
    },
    Clear {
        id: String,
    },
    Shutdown,
}

pub struct LinuxClipboard {
    x11: X11DisplayEnv,
    cmd_tx: std_mpsc::Sender<WorkerCmd>,
    pasting: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    cleanup: Arc<Mutex<Option<XvfbCleanup>>>,
    /// When sharing WSLg's `:0` display (because `/tmp/.X11-unix` is a read-only mount),
    /// serialize clipboard pastes across sessions via `system-clipboard.lock`.
    shared_state: Option<StateDir>,
}

struct XvfbCleanup {
    child: Child,
    auth_file: PathBuf,
}

impl Drop for XvfbCleanup {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.auth_file);
    }
}

/// Write a valid binary `.Xauthority` entry (`FamilyWild` `0xFFFF`, empty address, empty display
/// number, `MIT-MAGIC-COOKIE-1`, 16-byte random cookie) readable by both `Xvfb` and `x11rb`.
fn write_xauth_file(path: &PathBuf, display_num: Option<&str>, cookie: &[u8; 16]) -> std::io::Result<()> {
    let mut buf = Vec::with_capacity(128);
    let push_entry = |buf: &mut Vec<u8>, family: u16, addr: &[u8], num: &[u8]| {
        buf.extend_from_slice(&family.to_be_bytes());
        buf.extend_from_slice(&(addr.len() as u16).to_be_bytes());
        buf.extend_from_slice(addr);
        buf.extend_from_slice(&(num.len() as u16).to_be_bytes());
        buf.extend_from_slice(num);
        let name = b"MIT-MAGIC-COOKIE-1";
        buf.extend_from_slice(&(name.len() as u16).to_be_bytes());
        buf.extend_from_slice(name);
        buf.extend_from_slice(&(cookie.len() as u16).to_be_bytes());
        buf.extend_from_slice(cookie);
    };
    // FamilyWild (65535) matches any local/abstract unix transport.
    push_entry(&mut buf, 65535, b"", display_num.unwrap_or("").as_bytes());
    if let Some(num) = display_num {
        // Also emit FamilyLocal (256) with hostname so strict libX11 / arboard clients match.
        let host = fs::read_to_string("/etc/hostname")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "localhost".into());
        push_entry(&mut buf, 256, host.as_bytes(), num.as_bytes());
    }
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true).mode(0o600);
    let mut f = opts.open(path)?;
    f.write_all(&buf)?;
    f.sync_all()
}

fn read_only_x11_socket_dir() -> bool {
    std::path::Path::new("/tmp/.X11-unix").exists()
        && unsafe { libc::access(c"/tmp/.X11-unix".as_ptr(), libc::W_OK) } != 0
}

fn spawn_xvfb(
    state: &StateDir,
    path_env: Option<&str>,
) -> Option<(X11DisplayEnv, Option<[u8; 16]>, Option<XvfbCleanup>)> {
    // On WSL2 with WSLg, `/tmp/.X11-unix` is a read-only tmpfs bind-mount so Xvfb cannot create
    // a new Unix display socket. Connect directly to WSLg's `:0` X11 server when present.
    if read_only_x11_socket_dir() {
        // The socket can disappear briefly while WSLg restarts.
        if std::path::Path::new("/tmp/.X11-unix/X0").exists()
            || std::path::Path::new("/mnt/wslg/.X11-unix").is_dir()
        {
            return Some((
                X11DisplayEnv { display: ":0".into(), authority: String::new() },
                None,
                None,
            ));
        }
        return None;
    }
    let xvfb = which("Xvfb", path_env)?;
    let run_dir = state.path("run");
    ensure_private_dir(&run_dir).ok()?;
    let auth_file = run_dir.join(format!("xauth-{}", Uuid::new_v4().simple()));
    let mut cookie = [0u8; 16];
    getrandom::fill(&mut cookie).ok()?;
    write_xauth_file(&auth_file, None, &cookie).ok()?;

    // Create a Unix pipe for `-displayfd` so Xvfb picks a free display and writes its number once ready.
    let mut fds = [-1i32; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        let _ = fs::remove_file(&auth_file);
        return None;
    }
    let (read_fd, write_fd) = (fds[0], fds[1]);
    // Ensure write_fd is NOT CLOEXEC so Xvfb inherits it, while read_fd IS CLOEXEC.
    unsafe {
        libc::fcntl(read_fd, libc::F_SETFD, libc::FD_CLOEXEC);
        libc::fcntl(write_fd, libc::F_SETFD, 0);
    }

    let child_res = Command::new(&xvfb)
        .args([
            "-displayfd",
            &write_fd.to_string(),
            "-screen",
            "0",
            "64x64x24",
            "-nolisten",
            "tcp",
            "-auth",
            &auth_file.to_string_lossy(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    unsafe {
        libc::close(write_fd);
    }
    let mut child = match child_res {
        Ok(c) => c,
        Err(_) => {
            unsafe { libc::close(read_fd) };
            let _ = fs::remove_file(&auth_file);
            return None;
        }
    };

    // Wait up to 4 seconds for Xvfb to write `<display_num>\n` on read_fd.
    let mut num_buf = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut reader: fs::File = unsafe { std::os::fd::FromRawFd::from_raw_fd(read_fd) };
    let mut pfd = libc::pollfd { fd: reader.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    while Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(Instant::now()).as_millis() as i32;
        let rc = unsafe { libc::poll(&mut pfd, 1, rem.min(200)) };
        if rc > 0 {
            let mut b = [0u8; 32];
            match reader.read(&mut b) {
                Ok(0) => break,
                Ok(n) => {
                    num_buf.extend_from_slice(&b[..n]);
                    if num_buf.contains(&b'\n') {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        if child.try_wait().ok().flatten().is_some() {
            break;
        }
    }
    drop(reader);

    let num_str = String::from_utf8_lossy(&num_buf).trim().to_owned();
    if num_str.is_empty() || !num_str.bytes().all(|b| b.is_ascii_digit()) {
        let _ = child.kill();
        let _ = child.wait();
        let _ = fs::remove_file(&auth_file);
        return None;
    }

    // Re-write Xauthority with explicit display number + FamilyWild so every X11 client authenticates.
    let _ = write_xauth_file(&auth_file, Some(&num_str), &cookie);
    let display = format!(":{num_str}");
    let env = X11DisplayEnv { display, authority: auth_file.to_string_lossy().into_owned() };
    Some((env, Some(cookie), Some(XvfbCleanup { child, auth_file })))
}

struct Atoms {
    clipboard: Atom,
    targets: Atom,
    timestamp: Atom,
    multiple: Atom,
    incr: Atom,
    atom: Atom,
    integer: Atom,
    utf8_string: Atom,
    string: Atom,
    png: Atom,
    jpeg: Atom,
    gif: Atom,
    webp: Atom,
    clip_prop: Atom,
}

impl Atoms {
    fn intern_all(conn: &RustConnection) -> Option<Self> {
        let intern = |name: &[u8]| -> Option<Atom> {
            conn.intern_atom(false, name).ok()?.reply().ok().map(|r| r.atom)
        };
        Some(Self {
            clipboard: intern(b"CLIPBOARD")?,
            targets: intern(b"TARGETS")?,
            timestamp: intern(b"TIMESTAMP")?,
            multiple: intern(b"MULTIPLE")?,
            incr: intern(b"INCR")?,
            atom: AtomEnum::ATOM.into(),
            integer: AtomEnum::INTEGER.into(),
            utf8_string: intern(b"UTF8_STRING")?,
            string: AtomEnum::STRING.into(),
            png: intern(b"image/png")?,
            jpeg: intern(b"image/jpeg")?,
            gif: intern(b"image/gif")?,
            webp: intern(b"image/webp")?,
            clip_prop: intern(b"OUTPOST_CLIP_PROP")?,
        })
    }

    fn atom_for_mime(&self, mime: &str) -> Option<Atom> {
        match mime {
            "image/png" => Some(self.png),
            "image/jpeg" => Some(self.jpeg),
            "image/gif" => Some(self.gif),
            "image/webp" => Some(self.webp),
            _ => None,
        }
    }
}

struct ActiveOffer {
    id: String,
    png: Vec<u8>,
    orig_mime: Atom,
    orig_bytes: Vec<u8>,
    read_tx: Option<oneshot::Sender<bool>>,
    expires_at: Instant,
    owned_time: Timestamp,
}

struct IncrSend {
    requestor: Window,
    property: Atom,
    target: Atom,
    data: Vec<u8>,
    offset: usize,
    started_at: Instant,
}

struct IncrRecv {
    data: Vec<u8>,
    started_at: Instant,
}

struct X11Clipboard {
    conn: RustConnection,
    atoms: Atoms,
    win: Window,
}

impl X11Clipboard {
    fn connect(display: &str, cookie: Option<[u8; 16]>) -> Option<Self> {
        let parsed =
            x11rb::reexports::x11rb_protocol::parse_display::parse_display(Some(display)).ok()?;
        let screen = parsed.screen as usize;
        let (stream, _) = parsed
            .connect_instruction()
            .find_map(|addr| DefaultStream::connect(&addr).ok())?;
        let (auth_name, auth_data) = match cookie {
            Some(c) => (b"MIT-MAGIC-COOKIE-1".to_vec(), c.to_vec()),
            None => (Vec::new(), Vec::new()),
        };
        let conn =
            RustConnection::connect_to_stream_with_auth_info(stream, screen, auth_name, auth_data)
                .ok()?;
        let atoms = Atoms::intern_all(&conn)?;
        let win = conn.generate_id().ok()?;
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            win,
            conn.setup().roots.get(screen)?.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .ok()?
        .check()
        .ok()?;
        Some(Self { conn, atoms, win })
    }

    // Copy forwarding is optional. Image pastes also work without XFixes.
    fn watch_copies(&self) {
        if self
            .conn
            .xfixes_query_version(5, 0)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some()
        {
            let _ = self.conn.xfixes_select_selection_input(
                self.win,
                self.atoms.clipboard,
                SelectionEventMask::SET_SELECTION_OWNER,
            );
            let _ = self.conn.flush();
        }
    }
}

fn run_x11_worker(
    display: String,
    cookie: Option<[u8; 16]>,
    cmd_rx: std_mpsc::Receiver<WorkerCmd>,
    ready_tx: oneshot::Sender<()>,
    on_copy: Option<Arc<dyn Fn(Vec<u8>) + Send + Sync>>,
) {
    if cookie.is_some() {
        // The private display also forwards copies, so listen from session startup.
        let Some(x11) = X11Clipboard::connect(&display, cookie) else {
            return;
        };
        if on_copy.is_some() {
            x11.watch_copies();
        }
        let _ = ready_tx.send(());
        let _ = serve_clipboard(x11, &cmd_rx, None, on_copy.as_deref());
    } else {
        // WSLg can restart independently of the terminal. Never monitor the host
        // clipboard. Wait for a paste to connect, including after a disconnect.
        let _ = ready_tx.send(());
        run_shared_clipboard(&cmd_rx, || X11Clipboard::connect(&display, None));
    }
}

fn run_shared_clipboard(
    cmd_rx: &std_mpsc::Receiver<WorkerCmd>,
    connect: impl Fn() -> Option<X11Clipboard>,
) {
    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            WorkerCmd::Shutdown => return,
            WorkerCmd::Clear { .. } => continue,
            offer @ WorkerCmd::Offer { .. } => {
                // Dropping an unserved offer signals the normal file-path fallback.
                if let Some(x11) = connect()
                    && serve_clipboard(x11, cmd_rx, Some(offer), None).is_ok()
                {
                    return;
                }
            }
        }
    }
}

/// Returns normally on shutdown. Connection errors drop all outstanding
/// requests and the shared worker waits for the next paste before retrying.
fn serve_clipboard(
    X11Clipboard { conn, atoms, win }: X11Clipboard,
    cmd_rx: &std_mpsc::Receiver<WorkerCmd>,
    mut first: Option<WorkerCmd>,
    on_copy: Option<&(dyn Fn(Vec<u8>) + Send + Sync)>,
) -> Result<(), ConnectionError> {
    let mut current: Option<ActiveOffer> = None;
    let mut incr_sends: HashMap<(Window, Atom), IncrSend> = HashMap::new();
    let mut incr_recv: Option<IncrRecv> = None;
    let mut pending_copy_utf8 = false;
    let raw_fd = conn.stream().as_raw_fd();

    loop {
        // 1. Drain commands from async callers.
        loop {
            match first.take().map(Ok).unwrap_or_else(|| cmd_rx.try_recv()) {
                Ok(WorkerCmd::Shutdown) | Err(std_mpsc::TryRecvError::Disconnected) => return Ok(()),
                Ok(WorkerCmd::Clear { id }) => {
                    if current.as_ref().is_some_and(|c| c.id == id) {
                        if let Some(mut old) = current.take()
                            && let Some(tx) = old.read_tx.take()
                        {
                            let _ = tx.send(false);
                        }
                        let _ = conn.set_selection_owner(x11rb::NONE, atoms.clipboard, CURRENT_TIME);
                        let _ = conn.flush();
                    }
                }
                Ok(WorkerCmd::Offer {
                    id,
                    png,
                    orig_mime,
                    orig_bytes,
                    offered_tx,
                    read_tx,
                }) => {
                    if let Some(mut old) = current.take()
                        && let Some(tx) = old.read_tx.take()
                    {
                        let _ = tx.send(false);
                    }
                    let owned = conn
                        .set_selection_owner(win, atoms.clipboard, CURRENT_TIME)
                        .is_ok()
                        && conn
                            .get_selection_owner(atoms.clipboard)
                            .ok()
                            .and_then(|c| c.reply().ok())
                            .is_some_and(|r| r.owner == win);
                    let _ = conn.flush();
                    if owned {
                        let orig_atom = atoms.atom_for_mime(&orig_mime).unwrap_or(atoms.png);
                        current = Some(ActiveOffer {
                            id,
                            png,
                            orig_mime: orig_atom,
                            orig_bytes,
                            read_tx: Some(read_tx),
                            expires_at: Instant::now() + Duration::from_secs(30),
                            owned_time: CURRENT_TIME,
                        });
                        let _ = offered_tx.send(true);
                    } else {
                        let _ = offered_tx.send(false);
                        let _ = read_tx.send(false);
                    }
                }
                Err(std_mpsc::TryRecvError::Empty) => break,
            }
        }

        // Expire stale offer or stale INCR transfers.
        if let Some(ref offer) = current
            && Instant::now() >= offer.expires_at
        {
            if let Some(mut old) = current.take()
                && let Some(tx) = old.read_tx.take()
            {
                let _ = tx.send(false);
            }
            let _ = conn.set_selection_owner(x11rb::NONE, atoms.clipboard, CURRENT_TIME);
            let _ = conn.flush();
        }
        incr_sends.retain(|_, s| s.started_at.elapsed() < Duration::from_secs(15));
        if incr_recv.as_ref().is_some_and(|r| r.started_at.elapsed() > Duration::from_secs(10)) {
            incr_recv = None;
        }

        // 2. Poll X11 fd briefly (15 ms) so commands and X11 events stay super responsive.
        let mut pfd = libc::pollfd { fd: raw_fd, events: libc::POLLIN, revents: 0 };
        if unsafe { libc::poll(&mut pfd, 1, 15) } < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error.into());
        }
        // A hung-up socket stays readable forever. Drop this connection and
        // its pending transfers instead of spinning on a permanently ready fd.
        if pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
            return Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe).into());
        }

        // 3. Process all queued X11 events.
        while let Some(event) = conn.poll_for_event()? {
            match event {
                Event::SelectionClear(ev) if ev.selection == atoms.clipboard => {
                    if let Some(mut old) = current.take()
                        && let Some(tx) = old.read_tx.take()
                    {
                        let _ = tx.send(false);
                    }
                }
                Event::SelectionRequest(req) if req.selection == atoms.clipboard => {
                    handle_selection_request(
                        &conn,
                        &atoms,
                        &req,
                        current.as_mut(),
                        &mut incr_sends,
                    );
                    let _ = conn.flush();
                }
                Event::PropertyNotify(ev) => {
                    if ev.state == Property::DELETE {
                        if let Some(mut send) = incr_sends.remove(&(ev.window, ev.atom)) {
                            let end = (send.offset + INCR_CHUNK_SIZE).min(send.data.len());
                            let slice = &send.data[send.offset..end];
                            let _ = conn.change_property8(
                                PropMode::REPLACE,
                                send.requestor,
                                send.property,
                                send.target,
                                slice,
                            );
                            let _ = conn.flush();
                            if !slice.is_empty() {
                                send.offset = end;
                                incr_sends.insert((ev.window, ev.atom), send);
                            }
                        }
                    } else if ev.state == Property::NEW_VALUE
                        && ev.window == win
                        && ev.atom == atoms.clip_prop
                        && let Some(ref mut rec) = incr_recv
                        && let Ok(cookie) = conn.get_property(
                            true,
                            win,
                            atoms.clip_prop,
                            AtomEnum::ANY,
                            0,
                            (MAX_CLIPBOARD_COPY_BYTES / 4) as u32,
                        )
                        && let Ok(reply) = cookie.reply()
                    {
                        if reply.value.is_empty() {
                            let finished = incr_recv.take().unwrap();
                            if let Some(ref cb) = on_copy
                                && let Some(osc) = encode_clipboard_osc52(&finished.data)
                            {
                                cb(osc);
                            }
                        } else if rec.data.len() + reply.value.len() <= MAX_CLIPBOARD_COPY_BYTES {
                            rec.data.extend_from_slice(&reply.value);
                        } else {
                            incr_recv = None;
                        }
                    }
                }
                Event::XfixesSelectionNotify(ev)
                    if ev.selection == atoms.clipboard
                        && ev.owner != win
                        && ev.owner != x11rb::NONE =>
                {
                    if on_copy.is_some() {
                        incr_recv = None;
                        pending_copy_utf8 = true;
                        let _ = conn.convert_selection(
                            win,
                            atoms.clipboard,
                            atoms.utf8_string,
                            atoms.clip_prop,
                            CURRENT_TIME,
                        );
                        let _ = conn.flush();
                    }
                }
                Event::SelectionNotify(ev) if ev.requestor == win && ev.selection == atoms.clipboard => {
                    if ev.property == x11rb::NONE {
                        if pending_copy_utf8 && ev.target == atoms.utf8_string {
                            pending_copy_utf8 = false;
                            let _ = conn.convert_selection(
                                win,
                                atoms.clipboard,
                                atoms.string,
                                atoms.clip_prop,
                                CURRENT_TIME,
                            );
                            let _ = conn.flush();
                        }
                        continue;
                    }
                    pending_copy_utf8 = false;
                    if let Ok(cookie) = conn.get_property(
                        true,
                        win,
                        ev.property,
                        AtomEnum::ANY,
                        0,
                        (MAX_CLIPBOARD_COPY_BYTES / 4) as u32,
                    ) && let Ok(reply) = cookie.reply()
                    {
                        if reply.type_ == atoms.incr {
                            incr_recv = Some(IncrRecv {
                                data: Vec::new(),
                                started_at: Instant::now(),
                            });
                        } else if let Some(ref cb) = on_copy
                            && let Some(osc) = encode_clipboard_osc52(&reply.value)
                        {
                            cb(osc);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

fn serve_target(
    conn: &RustConnection,
    atoms: &Atoms,
    requestor: Window,
    target: Atom,
    property: Atom,
    offer: &mut ActiveOffer,
    incr_sends: &mut HashMap<(Window, Atom), IncrSend>,
) -> bool {
    if target == atoms.targets {
        let mut supported = vec![atoms.targets, atoms.timestamp, atoms.multiple, atoms.png];
        if offer.orig_mime != atoms.png {
            supported.push(offer.orig_mime);
        }
        return conn
            .change_property32(PropMode::REPLACE, requestor, property, atoms.atom, &supported)
            .is_ok();
    }
    if target == atoms.timestamp {
        return conn
            .change_property32(
                PropMode::REPLACE,
                requestor,
                property,
                atoms.integer,
                &[offer.owned_time],
            )
            .is_ok();
    }
    let bytes: Option<&[u8]> = if target == atoms.png {
        Some(&offer.png)
    } else if target == offer.orig_mime {
        Some(&offer.orig_bytes)
    } else {
        None
    };
    let Some(bytes) = bytes else {
        return false;
    };
    let ok = if bytes.len() > INCR_THRESHOLD {
        // ICCCM INCR protocol for large images.
        let _ = conn.change_window_attributes(
            requestor,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        );
        let ok = conn
            .change_property32(
                PropMode::REPLACE,
                requestor,
                property,
                atoms.incr,
                &[bytes.len() as u32],
            )
            .is_ok();
        if ok {
            incr_sends.insert(
                (requestor, property),
                IncrSend {
                    requestor,
                    property,
                    target,
                    data: bytes.to_vec(),
                    offset: 0,
                    started_at: Instant::now(),
                },
            );
        }
        ok
    } else {
        conn.change_property8(PropMode::REPLACE, requestor, property, target, bytes)
            .is_ok()
    };
    if ok && let Some(tx) = offer.read_tx.take() {
        let _ = tx.send(true);
    }
    ok
}

fn handle_selection_request(
    conn: &RustConnection,
    atoms: &Atoms,
    req: &SelectionRequestEvent,
    offer: Option<&mut ActiveOffer>,
    incr_sends: &mut HashMap<(Window, Atom), IncrSend>,
) {
    let prop = if req.property == x11rb::NONE { req.target } else { req.property };
    let mut notify_prop = x11rb::NONE;

    if let Some(offer) = offer {
        if req.target == atoms.multiple && req.property != x11rb::NONE {
            if let Ok(cookie) =
                conn.get_property(false, req.requestor, req.property, AtomEnum::ANY, 0, 1024)
                && let Ok(reply) = cookie.reply()
                && let Some(vals) = reply.value32()
            {
                let mut pairs: Vec<u32> = vals.collect();
                for pair in pairs.as_chunks_mut::<2>().0 {
                    if pair[1] == x11rb::NONE
                        || !serve_target(conn, atoms, req.requestor, pair[0], pair[1], offer, incr_sends)
                    {
                        pair[1] = x11rb::NONE;
                    }
                }
                let _ = conn.change_property32(
                    PropMode::REPLACE,
                    req.requestor,
                    req.property,
                    reply.type_,
                    &pairs,
                );
                notify_prop = req.property;
            }
        } else if serve_target(conn, atoms, req.requestor, req.target, prop, offer, incr_sends) {
            notify_prop = prop;
        }
    }

    let notify = SelectionNotifyEvent {
        response_type: SELECTION_NOTIFY_EVENT,
        sequence: 0,
        time: req.time,
        requestor: req.requestor,
        selection: req.selection,
        target: req.target,
        property: notify_prop,
    };
    let _ = conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify);
}

impl LinuxClipboard {
    pub async fn open(
        state: &StateDir,
        path_env: Option<&str>,
        on_copy: Option<Arc<dyn Fn(Vec<u8>) + Send + Sync>>,
    ) -> Option<Self> {
        let st = state.clone();
        let path_owned = path_env.map(str::to_owned);
        let (x11, cookie, cleanup) =
            tokio::task::spawn_blocking(move || spawn_xvfb(&st, path_owned.as_deref()))
                .await
                .ok()??;

        let is_shared = cookie.is_none();

        let (cmd_tx, cmd_rx) = std_mpsc::channel();
        let (ready_tx, ready_rx) = oneshot::channel();
        let display = x11.display.clone();
        std::thread::Builder::new()
            .name("outpost-x11-clipboard".into())
            .spawn(move || run_x11_worker(display, cookie, cmd_rx, ready_tx, on_copy))
            .ok()?;

        tokio::time::timeout(Duration::from_secs(4), ready_rx)
            .await
            .ok()?
            .ok()?;

        Some(Self {
            x11,
            cmd_tx,
            pasting: Arc::new(AtomicBool::new(false)),
            closed: Arc::new(AtomicBool::new(false)),
            cleanup: Arc::new(Mutex::new(cleanup)),
            shared_state: if is_shared { Some(state.clone()) } else { None },
        })
    }

    pub fn x11_env(&self) -> &X11DisplayEnv {
        &self.x11
    }

    pub async fn paste(
        &self,
        image: &TerminalImage,
        send_key: Box<dyn FnOnce() -> MachineResult<()> + Send>,
    ) -> MachineResult<bool> {
        if self.closed.load(Ordering::SeqCst) {
            return Ok(false);
        }
        if self.pasting.swap(true, Ordering::SeqCst) {
            return Err(MachineError::conflict(
                "The agent is still reading the previous image.",
            ));
        }
        struct ResetFlag(Arc<AtomicBool>);
        impl Drop for ResetFlag {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let _reset = ResetFlag(self.pasting.clone());

        let _shared_guard = if let Some(ref st) = self.shared_state {
            Some(st.lock("system-clipboard", Duration::from_secs(10)).await?)
        } else {
            None
        };

        let img_clone = image.clone();
        let png = match tokio::task::spawn_blocking(move || ensure_png(&img_clone)).await {
            Ok(Ok(bytes)) => bytes,
            _ => return Ok(false),
        };

        let id = Uuid::new_v4().to_string();
        let (offered_tx, offered_rx) = oneshot::channel();
        let (read_tx, read_rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(WorkerCmd::Offer {
                id: id.clone(),
                png,
                orig_mime: image.mime.as_str().to_owned(),
                orig_bytes: image.bytes.clone(),
                offered_tx,
                read_tx,
            })
            .is_err()
        {
            return Ok(false);
        }

        let offered = tokio::time::timeout(Duration::from_secs(4), offered_rx)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or(false);
        if !offered {
            let _ = self.cmd_tx.send(WorkerCmd::Clear { id });
            return Ok(false);
        }

        let send_res = tokio::task::spawn_blocking(send_key)
            .await
            .map_err(|e| MachineError::internal(e.to_string()))?;
        if let Err(err) = send_res {
            let _ = self.cmd_tx.send(WorkerCmd::Clear { id });
            return Err(err);
        }

        let read = tokio::time::timeout(Duration::from_secs(8), read_rx)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or(false);
        if !read {
            let _ = self.cmd_tx.send(WorkerCmd::Clear { id });
        }
        Ok(read)
    }

    pub fn close(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            let _ = self.cmd_tx.send(WorkerCmd::Shutdown);
            if let Ok(mut guard) = self.cleanup.lock() {
                guard.take();
            }
        }
    }
}

impl Drop for LinuxClipboard {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::timeout;

    #[tokio::test]
    async fn shared_clipboard_recovers_after_display_restart() {
        // Exercise the shared-display lifecycle on disposable servers only.
        // Never claim the desktop clipboard, even when running under WSLg.
        if which("Xvfb", None).is_none() || read_only_x11_socket_dir() {
            eprintln!("skipping clipboard restart test: requires a private Xvfb display");
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let state = StateDir::from_path(temp.path().join(".outpost"));
        state.ensure_private().unwrap();
        let (display_tx, display_rx) = std_mpsc::channel();
        let start_display = || {
            let (env, cookie, cleanup) = spawn_xvfb(&state, None).unwrap();
            let cookie = cookie.expect("test requires a private display");
            let x11 = X11Clipboard::connect(&env.display, Some(cookie)).unwrap();
            display_tx.send(x11).unwrap();
            cleanup.unwrap()
        };
        let (tx, rx) = std_mpsc::channel();
        let worker = std::thread::spawn(move || {
            run_shared_clipboard(&rx, || display_rx.try_recv().ok());
        });
        let offer = || {
            let (offered_tx, offered) = oneshot::channel();
            let (read_tx, read) = oneshot::channel();
            tx.send(WorkerCmd::Offer {
                id: Uuid::new_v4().to_string(),
                png: vec![1],
                orig_mime: "image/png".into(),
                orig_bytes: vec![1],
                offered_tx,
                read_tx,
            })
            .unwrap();
            (offered, read)
        };

        let limit = Duration::from_secs(2);
        let display = start_display();
        let (offered, read) = offer();
        assert!(timeout(limit, offered).await.unwrap().unwrap());
        drop(display);
        // A lost display must promptly release the in-flight paste.
        assert!(timeout(limit, read).await.unwrap().is_err());
        let (offline, _) = offer();
        assert!(timeout(limit, offline).await.unwrap().is_err());

        let _replacement = start_display();
        let (recovered, _) = offer();
        assert!(timeout(limit, recovered).await.unwrap().unwrap());
        tx.send(WorkerCmd::Shutdown).unwrap();
        worker.join().unwrap();
    }
}
