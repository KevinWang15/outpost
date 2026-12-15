//! A session's files and transfers: listing, previewing, saving and removing its
//! files (shared/sessionFileCache.ts and the file requests of socket.ts), reading
//! inline images, pasting clipboard images, and uploading files dropped on a pane
//! (shared/terminal/uploads.ts).
use super::{
    Answer, Guard, Link, Work,
    protocol::{
        FILE_CHUNK, IMAGE_MEDIA_TYPES, MAX_IMAGE_BYTES, MAX_SESSION_FILES, MAX_UPLOAD_BYTES,
        REQUEST_TIMEOUT, SessionFile, image_problem, inline_image_id, integer, parse_session_file,
        preview_kind_of, preview_limit_of, shell_word, upload_problem, uuid,
    },
};
use crate::{ServiceError, ServiceEvent};
use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use futures_util::{
    FutureExt,
    future::{Shared, join_all},
    stream::{FuturesOrdered, StreamExt},
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use web_time::Instant;
use tokio::io::{AsyncWrite, AsyncWriteExt};
#[cfg(not(target_family = "wasm"))]
use {std::path::Path, tokio::io::AsyncReadExt};
#[cfg(target_family = "wasm")]
use crate::browser::files::{Download, Source};

/// Why work stopped when nobody gave a reason, as an `AbortSignal` says it.
pub const ABORTED: &str = "This operation was aborted";
const TIMED_OUT: &str = "The operation was aborted due to timeout";
const CHANGED: &str = "The terminal connection changed.";
const IMAGE_UNAVAILABLE: &str = "This image is no longer available.";
const RECONNECTED: &str = "The terminal reconnected during the upload. Upload the file again.";
/// The service allows four reads at once: keep one free.
const READ_LANES: usize = 3;
/// Uploads keep this many chunks in flight, within the server's eight requests.
const UPLOAD_WINDOW: usize = 4;
/// Total bytes retained for previews.
const CACHE_LIMIT: usize = 64 * 1024 * 1024;

/// A way to stop work that checks it between steps, with the reason it stopped.
#[derive(Clone, Default)]
pub struct Abort(Arc<OnceLock<String>>);

impl Abort {
    pub fn abort(&self, reason: &str) {
        let _ = self.0.set(reason.into());
    }
    pub fn aborted(&self) -> bool {
        self.0.get().is_some()
    }
    fn check(&self) -> Result<(), ServiceError> {
        self.0.get().map_or(Ok(()), |reason| Err(ServiceError::new(reason.clone())))
    }
}

type Loaded = Result<Arc<Vec<u8>>, ServiceError>;
type Load = Shared<futures_util::future::BoxFuture<'static, Loaded>>;

struct Entry {
    id: String,
    serial: u64,
    abort: Abort,
    load: Load,
    bytes: usize,
}

#[derive(Default)]
struct CacheState {
    /// Least recently used first.
    entries: Vec<Entry>,
    serial: u64,
}

impl CacheState {
    fn cached(&mut self, id: &str) -> Option<Load> {
        let index = self.entries.iter().position(|entry| entry.id == id)?;
        let entry = self.entries.remove(index);
        let load = entry.load.clone();
        self.entries.push(entry);
        Some(load)
    }
}

/// A connection's bounded cache of its session's files, which never change. Reads
/// of the same file are shared and reads go one at a time; a failed read is
/// forgotten so the next request can retry (`SessionFileCache`).
pub struct FileCache {
    link: Link,
    state: Mutex<CacheState>,
    // Previews and saves share the machine's limited read lanes.
    reads: tokio::sync::Mutex<()>,
}

impl FileCache {
    pub fn new(link: Link) -> Arc<Self> {
        Arc::new(Self { link, state: Mutex::default(), reads: tokio::sync::Mutex::default() })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, CacheState> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn read(self: &Arc<Self>, file: SessionFile) -> Load {
        let mut state = self.state();
        if let Some(load) = state.cached(&file.id) {
            return load;
        }
        state.serial += 1;
        let serial = state.serial;
        let abort = Abort::default();
        let (cache, id) = (self.clone(), file.id.clone());
        let task = crate::runtime::spawn({
            let abort = abort.clone();
            async move {
                let _reading = cache.reads.lock().await;
                let read = async {
                    abort.check()?;
                    let mut bytes = Vec::new();
                    read_file(&cache.link, &file, &abort, &mut bytes).await?;
                    abort.check()?;
                    Ok(bytes)
                };
                let read = read.await;
                cache.settle(serial, read)
            }
        });
        let load =
            async move { task.await.unwrap_or_else(|_| Err(ServiceError::new(ABORTED))) }.boxed().shared();
        state.entries.push(Entry { id, serial, abort, load: load.clone(), bytes: 0 });
        load
    }

    fn settle(&self, serial: u64, read: Result<Vec<u8>, ServiceError>) -> Loaded {
        let mut state = self.state();
        let index = state.entries.iter().position(|entry| entry.serial == serial);
        let bytes = match read {
            Ok(bytes) => bytes,
            Err(error) => {
                if let Some(index) = index {
                    state.entries.remove(index);
                }
                return Err(error);
            }
        };
        if let Some(index) = index {
            state.entries[index].bytes = bytes.len();
        }
        let mut total: usize = state.entries.iter().map(|entry| entry.bytes).sum();
        state.entries.retain(|entry| {
            if total <= CACHE_LIMIT || entry.bytes == 0 {
                return true;
            }
            total -= entry.bytes;
            false
        });
        Ok(Arc::new(bytes))
    }

    pub fn remove(&self, id: &str) {
        self.state().entries.retain(|entry| {
            if entry.id == id {
                entry.abort.abort(ABORTED);
            }
            entry.id != id
        });
    }

    /// Keep only the files the session still has.
    pub fn retain(&self, files: &[SessionFile]) {
        self.state().entries.retain(|entry| {
            let kept = files.iter().any(|file| file.id == entry.id);
            if !kept {
                entry.abort.abort(ABORTED);
            }
            kept
        });
    }

    pub fn clear(&self) {
        for entry in std::mem::take(&mut self.state().entries) {
            entry.abort.abort(ABORTED);
        }
    }
}

/// The offsets and lengths of the chunks a file of `size` bytes moves in; an empty
/// file is one empty chunk.
fn chunks(size: u64) -> impl Iterator<Item = (u64, usize)> {
    let chunk = FILE_CHUNK as u64;
    (0..size.div_ceil(chunk).max(1)).map(move |i| (i * chunk, (size - i * chunk).min(chunk) as usize))
}

/// Base64 whose length fits `bytes` exactly, decoded.
fn decode(chunk: Option<&String>, bytes: usize) -> Option<Vec<u8>> {
    let chunk = chunk.filter(|c| c.len() == bytes.div_ceil(3) * 4)?;
    STANDARD.decode(chunk).ok().filter(|decoded| decoded.len() == bytes)
}

/// Requests time out individually. Only one batch is buffered, even on a slow disk.
async fn read_file(
    link: &Link,
    file: &SessionFile,
    abort: &Abort,
    output: &mut (impl AsyncWrite + Unpin),
) -> Result<(), ServiceError> {
    let attempt = link
        .attempt()
        .await
        .ok_or_else(|| ServiceError::new("Connect the terminal before downloading a file."))?;
    let guard = Some(Guard { attempt, error: CHANGED });
    let mut chunks = chunks(file.size).peekable();
    let mut received = 0u64;
    while chunks.peek().is_some() {
        // Wait for the whole batch, so a failed read leaves no request behind.
        let reads = chunks.by_ref().take(READ_LANES).map(|(offset, length)| async move {
            abort.check()?;
            let message = json!({ "type": "file-read", "file": file.id, "offset": offset });
            let reply = link.request(message, guard, REQUEST_TIMEOUT).await?;
            abort.check()?;
            let reply = reply.check("Could not read the session file.")?;
            decode(reply.chunk.as_ref(), length)
                .ok_or_else(|| ServiceError::new("The session sent an incomplete file."))
        });
        // join_all preserves offset order even when the replies arrive out of order.
        for read in join_all(reads).await {
            let bytes = read?;
            output.write_all(&bytes).await?;
            received += bytes.len() as u64;
            link.emit_if_current("fileProgress", json!({ "id": file.id, "received": received }));
        }
    }
    output.flush().await?;
    Ok(())
}

/// The session's files (`listFiles`), from the answer to a `file-list` request.
async fn listed(answer: Answer) -> Result<Vec<SessionFile>, ServiceError> {
    let started = Instant::now();
    let reply = answer.await?;
    if started.elapsed() >= Duration::from_secs(20) {
        return Err(ServiceError::new(TIMED_OUT));
    }
    let reply = reply.check("Could not list session files.")?;
    let files = reply
        .files
        .as_ref()
        .and_then(Value::as_array)
        .filter(|files| files.len() <= MAX_SESSION_FILES)
        .ok_or_else(|| ServiceError::new("Invalid session file list."))?;
    files.iter().map(parse_session_file).collect()
}

/// List the session's files for the files panel.
pub async fn refresh(link: Link, cache: Arc<FileCache>, answer: Answer) -> Result<(), ServiceError> {
    let files = listed(answer).await?;
    if link.current() {
        cache.retain(&files);
        link.emit("files", json!({ "files": files }));
    }
    Ok(())
}

fn list(link: &Link) -> Answer {
    link.request(json!({ "type": "file-list" }), None, REQUEST_TIMEOUT)
}

async fn remove(link: &Link, id: &str) -> Result<(), ServiceError> {
    let reply = link.request(json!({ "type": "file-remove", "file": id }), None, REQUEST_TIMEOUT).await?;
    reply.check("Could not remove the session file.").map(drop)
}

/// A file's preview, or why there is none.
pub fn preview(link: Link, cache: &Arc<FileCache>, file: Value) -> Work {
    let file = match parse_session_file(&file) {
        Ok(file) => file,
        Err(error) => return Box::pin(std::future::ready(Err(error))),
    };
    let kind = preview_kind_of(&file.name, &file.media_type);
    let read = match kind {
        Some(kind) if file.size <= preview_limit_of(kind) => Ok((kind, cache.read(file.clone()))),
        Some(_) => Err(ServiceError::new("This file is too large to preview.")),
        None => Err(ServiceError::new("Preview not supported.")),
    };
    Box::pin(async move {
        let loaded = match read {
            Ok((kind, read)) => read.await.map(|bytes| (kind, bytes)),
            Err(error) => Err(error),
        };
        if link.current() {
            match loaded {
                Ok((kind, bytes)) => link.send(ServiceEvent::Preview {
                    pane: link.events.pane,
                    id: file.id,
                    kind,
                    mime: file.media_type,
                    data: Bytes::copy_from_slice(&bytes),
                }),
                Err(error) => link.emit("previewFailed", json!({ "id": file.id, "message": error.message })),
            }
        }
        Ok(())
    })
}

/// Save a session file on this computer, from the cache when a preview read it.
pub fn save(link: Link, cache: &Arc<FileCache>, file: Value, path: String) -> Work {
    let file = match parse_session_file(&file) {
        Ok(file) => file,
        Err(error) => return Box::pin(std::future::ready(Err(error))),
    };
    let preview = cache.state().cached(&file.id);
    let cache = cache.clone();
    Box::pin(async move {
        // Keep the destination intact on disconnect, a bad chunk or a full disk.
        #[cfg(not(target_family = "wasm"))]
        let (mut output, temporary) = {
            let dir = Path::new(&path).parent().unwrap_or_else(|| Path::new("."));
            let (writer, temporary) = tempfile::NamedTempFile::new_in(dir)?.into_parts();
            (tokio::fs::File::from_std(writer), temporary)
        };
        #[cfg(target_family = "wasm")]
        let mut output = Download::new();
        if let Some(preview) = preview {
            output.write_all(preview.await?.as_slice()).await?;
            output.flush().await?;
        } else {
            let _reading = cache.reads.lock().await;
            read_file(&link, &file, &Abort::default(), &mut output).await?;
        }
        #[cfg(not(target_family = "wasm"))]
        {
            drop(output);
            temporary.persist(&path).map_err(|err| err.error)?;
        }
        #[cfg(target_family = "wasm")]
        output.save(&file.name)?;
        link.events.emit_always("fileSaved", json!({ "path": path }));
        Ok(())
    })
}

/// Remove one session file, given the answer to its `file-remove` request.
pub async fn delete(
    link: Link,
    cache: Arc<FileCache>,
    file: SessionFile,
    answer: Answer,
) -> Result<(), ServiceError> {
    answer.await?.check("Could not remove the session file.")?;
    if link.current() {
        cache.remove(&file.id);
        refresh(link.clone(), cache, list(&link)).await?;
    }
    Ok(())
}

/// Remove all the session files the panel showed.
pub async fn delete_all(
    link: Link,
    cache: Arc<FileCache>,
    files: Vec<SessionFile>,
) -> Result<(), ServiceError> {
    let mut failed = 0;
    for file in &files {
        match remove(&link, &file.id).await {
            Ok(())
                if link.events.shared.connection.load(std::sync::atomic::Ordering::SeqCst)
                    == link.connection =>
            {
                cache.remove(&file.id)
            }
            Ok(()) => {}
            Err(_) => failed += 1,
        }
    }
    if link.current() {
        refresh(link.clone(), cache, list(&link)).await?;
    }
    if failed > 0 {
        return Err(ServiceError::new(format!(
            "{failed} of {} files could not be removed. Refresh and try again.",
            files.len()
        )));
    }
    Ok(())
}

enum InlineImageError {
    Transient,
    Permanent,
}

/// The bytes of an image the terminal shows inline, for the pane to draw.
pub fn inline_image(link: Link, attempt: Option<u64>, id: Value) -> Work {
    let Some(id) = id.as_str().filter(|id| inline_image_id(id)).map(str::to_owned) else {
        return Box::pin(std::future::ready(Err(ServiceError::new("Invalid inline image."))));
    };
    Box::pin(async move {
        match read_inline_image(&link, attempt, &id).await {
            Ok((mime, bytes)) => link.send_if_current(ServiceEvent::InlineImage {
                pane: link.events.pane,
                id,
                mime,
                data: Bytes::from(bytes),
            }),
            Err(error) => link.emit_if_current(
                "inlineImageFailed",
                json!({ "id": id, "retryable": matches!(error, InlineImageError::Transient) }),
            ),
        }
        Ok(())
    })
}

async fn read_inline_image(
    link: &Link,
    attempt: Option<u64>,
    image: &str,
) -> Result<(String, Vec<u8>), InlineImageError> {
    let attempt = attempt.ok_or(InlineImageError::Transient)?;
    let guard = Some(Guard { attempt, error: CHANGED });
    let deadline = Instant::now() + Duration::from_secs(120);
    let (mut size, mut mime, mut parts) = (None, String::new(), Vec::new());
    let mut offset = 0;
    while size.is_none_or(|size| offset < size) {
        if Instant::now() >= deadline {
            return Err(InlineImageError::Transient);
        }
        let message = json!({ "type": "image-read", "image": image, "offset": offset });
        let reply = link
            .request(message, guard, REQUEST_TIMEOUT)
            .await
            .map_err(|_| InlineImageError::Transient)?;
        if !reply.ok {
            let gone = reply.message.as_deref() == Some(IMAGE_UNAVAILABLE);
            return Err(if gone { InlineImageError::Permanent } else { InlineImageError::Transient });
        }
        let length =
            reply.size.as_ref().and_then(integer).filter(|s| (0..=MAX_IMAGE_BYTES as i64).contains(s));
        let (Some(length), Some(kind)) =
            (length, reply.mime.filter(|m| IMAGE_MEDIA_TYPES.contains(&m.as_str())))
        else {
            return Err(InlineImageError::Permanent);
        };
        let length = length as usize;
        match size {
            None => (size, mime) = (Some(length), kind),
            Some(size) if size != length || mime != kind => {
                return Err(InlineImageError::Permanent);
            }
            Some(_) => {}
        }
        let bytes = decode(reply.chunk.as_ref(), FILE_CHUNK.min(length - offset.min(length)))
            .ok_or(InlineImageError::Permanent)?;
        parts.extend(bytes);
        offset += FILE_CHUNK;
    }
    Ok((mime, parts))
}

/// Upload a clipboard image to the session in order, then paste it. Answers with
/// how it was pasted: as an attachment or as its path.
pub async fn paste_image(
    link: &Link,
    attempt: u64,
    abort: &Abort,
    bytes: &[u8],
    mime: &str,
    mode: &str,
) -> Result<String, ServiceError> {
    if let Some(problem) = image_problem(mime, bytes.len()) {
        return Err(ServiceError::new(problem));
    }
    let transfer = uuid();
    let guard = Some(Guard { attempt, error: "The terminal changed during image upload." });
    // Requests enter the socket in offset order. Keep a bounded window open,
    // and wait for every acknowledgement before sending the paste key.
    let mut pending = FuturesOrdered::new();
    for (offset, length) in chunks(bytes.len() as u64) {
        abort.check()?;
        let chunk = &bytes[offset as usize..offset as usize + length];
        let message = json!({ "type": "image-write", "transfer": transfer, "mime": mime, "size": bytes.len(),
            "offset": offset, "chunk": STANDARD.encode(chunk) });
        pending.push_back(link.request(message, guard, REQUEST_TIMEOUT));
        if pending.len() >= UPLOAD_WINDOW {
            pending.next().await.expect("a chunk in flight")?.check("Image upload failed.")?;
        }
    }
    while let Some(reply) = pending.next().await {
        reply?.check("Image upload failed.")?;
    }
    abort.check()?;
    let guard =
        Some(Guard { attempt, error: "The terminal changed before the image was pasted. Attach it again." });
    let message = json!({ "type": "image-paste", "transfer": transfer, "mode": mode });
    let reply = link.request(message, guard, REQUEST_TIMEOUT).await?.check("")?;
    if reply.delivery.as_deref() == Some("path") {
        return Ok("path".into());
    }
    Ok("attachment".into())
}

/// A file dropped on a pane, read from this computer's disk when its turn comes.
#[cfg(not(target_family = "wasm"))]
struct Source {
    name: String,
    size: u64,
    path: String,
}

#[cfg(not(target_family = "wasm"))]
impl Source {
    async fn open(path: &str) -> Result<Self, ServiceError> {
        let name = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let info = tokio::fs::metadata(path).await?;
        if !info.is_file() {
            return Err(ServiceError::new(format!("{name} is a folder. Only files can be uploaded.")));
        }
        Ok(Self { name, size: info.len(), path: path.to_owned() })
    }
}

/// Upload files dropped on the pane, one after another, then paste their paths. A
/// batch pastes all its paths or leaves nothing behind: on failure or cancel, the
/// files it already stored are removed again (`uploadBatch`).
pub async fn upload(link: &Link, paths: &[String], abort: &Abort) -> Result<(), ServiceError> {
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        files.push(Source::open(path).await?);
    }
    if let Some(problem) = files.iter().find_map(|file| upload_problem(&file.name, file.size)) {
        return Err(ServiceError::new(problem));
    }
    let (count, total) = (files.len(), files.iter().map(|file| file.size).sum::<u64>());
    let report = |name: &str, index: usize, sent: u64| {
        link.emit(
            "upload",
            json!({ "name": name, "index": index, "count": count, "sent": sent, "total": total }),
        );
    };
    let mut stored = Vec::new();
    let mut remote = Vec::new();
    let result = async {
        let (mut done, mut reported) = (0, None::<Instant>);
        for (index, file) in files.iter().enumerate() {
            report(&file.name, index, done);
            let (stored_file, path) = upload_file(link, file, abort, |sent| {
                // Often enough to move a progress bar, rarely enough not to flood the view.
                if reported.is_none_or(|at| at.elapsed() >= Duration::from_millis(200)) {
                    reported = Some(Instant::now());
                    report(&file.name, index, done + sent);
                }
            })
            .await?;
            stored.push(stored_file.id);
            remote.push(path);
            done += file.size;
            report(&file.name, index, done);
        }
        abort.check()?;
        let words: Vec<String> = remote.iter().map(|path| shell_word(path)).collect();
        let message = json!({ "type": "paste", "data": words.join(" ") + " " });
        link.request(message, None, REQUEST_TIMEOUT)
            .await?
            .check("Could not paste into the terminal.")
            .map(drop)
    }
    .await;
    if result.is_err() {
        for id in &stored {
            let _ = remove(link, id).await;
        }
    }
    result
}

/// Upload one file as it is read, in order, with a few chunks in flight, and store
/// it on the machine. Answers with the stored file and its path there. Aborting
/// stops the upload; the machine deletes what arrived.
async fn upload_file(
    link: &Link,
    file: &Source,
    abort: &Abort,
    mut progress: impl FnMut(u64),
) -> Result<(SessionFile, String), ServiceError> {
    let attempt = link
        .attempt()
        .await
        .ok_or_else(|| ServiceError::new("Connect the terminal before uploading a file."))?;
    if file.size > MAX_UPLOAD_BYTES {
        return Err(ServiceError::new(format!("{} is larger than 512 MiB.", file.name)));
    }
    const FAILED: &str = "The upload failed.";
    let guard = Some(Guard { attempt, error: RECONNECTED });
    let transfer = uuid();
    let mut in_flight = FuturesOrdered::new();
    let mut sent = 0;
    let result = async {
        #[cfg(not(target_family = "wasm"))]
        let mut reader = tokio::fs::File::open(&file.path).await?;
        for (offset, length) in chunks(file.size) {
            #[cfg(not(target_family = "wasm"))]
            let bytes = {
                let mut bytes = vec![0; length];
                reader.read_exact(&mut bytes).await?;
                bytes
            };
            #[cfg(target_family = "wasm")]
            let bytes = file.chunk(offset, length).await?;
            abort.check()?;
            // Sent in order now; only the answers are awaited out of turn.
            let message = json!({
                "type": "file-write",
                "transfer": transfer,
                "name": file.name,
                "size": file.size,
                "offset": offset,
                "chunk": STANDARD.encode(&bytes),
            });
            let answer = link.request(message, guard, REQUEST_TIMEOUT);
            in_flight.push_back(async move { answer.await?.check(FAILED).map(|_| length as u64) });
            if in_flight.len() >= UPLOAD_WINDOW {
                sent += in_flight.next().await.expect("a chunk in flight")?;
                progress(sent);
            }
        }
        while let Some(chunk) = in_flight.next().await {
            sent += chunk?;
            progress(sent);
        }
        abort.check()?;
        let message = json!({ "type": "file-commit", "transfer": transfer });
        let reply = link.request(message, guard, Duration::from_secs(120)).await?.check(FAILED)?;
        match (reply.file.as_ref().and_then(|file| parse_session_file(file).ok()), reply.path) {
            (Some(stored), Some(path)) => Ok((stored, path)),
            _ => Err(ServiceError::new(reply.message.filter(|m| !m.is_empty()).unwrap_or(FAILED.into()))),
        }
    }
    .await;
    if result.is_err() {
        while in_flight.next().await.is_some() {}
        let cancel = json!({ "type": "file-cancel", "transfer": transfer });
        drop(link.request(cancel, guard, REQUEST_TIMEOUT));
    }
    result
}
