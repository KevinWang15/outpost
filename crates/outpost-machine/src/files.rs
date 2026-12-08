//! Session file storage (`~/.outpost/files/<session>/<32hex>/`) and clipboard image cache
//! (`~/.outpost/clipboard/<session>/`).
//!
//! Blobs stay on disk with atomic staging/commit and streaming chunked I/O (up to 512 MiB
//! terminal uploads, 256 MiB session files, 100 files / 2 GiB per session quota).

use crate::db::MachineDb;
use crate::error::{MachineError, MachineResult};
use crate::state::{
    ensure_private_dir, now_iso, sync_directory, write_file_atomic, StateDir,
};
use outpost_protocol::files::{
    is_session_file_id, is_valid_session_file_name, sniff_media_type, ImageMediaType, SessionFile,
    SessionFileSource, MAX_IMAGE_BYTES, MAX_SESSION_FILES, MAX_SESSION_FILE_BYTES,
    MAX_UPLOAD_BYTES, TERMINAL_FILE_CHUNK,
};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use uuid::Uuid;

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

pub const MAX_SESSION_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;
static PASTED_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn files_dir(state: &StateDir, session_id: &str) -> PathBuf {
    state.path("files").join(session_id)
}

pub fn content_path(state: &StateDir, session_id: &str, file: &SessionFile) -> PathBuf {
    files_dir(state, session_id).join(&file.id).join("content").join(&file.name)
}

fn require_session_exists(state: &StateDir, session_id: &str) -> MachineResult<()> {
    let db = MachineDb::open(state)?;
    if !db.session_exists(session_id)? {
        return Err(MachineError::not_found("Session not found"));
    }
    Ok(())
}

pub fn list_files(state: &StateDir, session_id: &str) -> Vec<SessionFile> {
    let dir = files_dir(state, session_id);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !is_session_file_id(&name) {
            continue;
        }
        let meta_path = entry.path().join("metadata.json");
        if let Ok(raw) = fs::read(&meta_path)
            && let Ok(file) = serde_json::from_slice::<SessionFile>(&raw)
        {
            files.push(file);
        }
    }
    files.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));
    files
}

/// A file being streamed to a private staging directory; invisible until `commit()`.
pub struct StoredFile {
    state: StateDir,
    session_id: String,
    name: String,
    source: SessionFileSource,
    temp_dir: PathBuf,
    file: Option<File>,
    size: u64,
    prefix: Vec<u8>,
}

impl StoredFile {
    pub fn create(
        state: &StateDir,
        session_id: &str,
        name: &str,
        source: SessionFileSource,
    ) -> MachineResult<Self> {
        require_session_exists(state, session_id)?;
        if !is_valid_session_file_name(name) {
            return Err(MachineError::bad_request(
                "Provide a filename without directories or control characters (240 UTF-8 bytes maximum).",
            ));
        }
        let base = files_dir(state, session_id);
        ensure_private_dir(&base)?;
        let temp_dir = base.join(format!(".storing-{}", Uuid::new_v4()));
        ensure_private_dir(&temp_dir)?;
        let content_dir = temp_dir.join("content");
        ensure_private_dir(&content_dir)?;
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600);
        let file = opts.open(content_dir.join(name))?;
        Ok(Self {
            state: state.clone(),
            session_id: session_id.to_owned(),
            name: name.to_owned(),
            source,
            temp_dir,
            file: Some(file),
            size: 0,
            prefix: Vec::with_capacity(16),
        })
    }

    pub fn write_chunk(&mut self, data: &[u8]) -> MachineResult<()> {
        self.size = self.size.saturating_add(data.len() as u64);
        let limit = match self.source {
            SessionFileSource::Uploaded => MAX_UPLOAD_BYTES,
            _ => MAX_SESSION_FILE_BYTES,
        };
        if self.size > limit {
            return Err(MachineError::payload_too_large(match self.source {
                SessionFileSource::Uploaded => "Uploads must be at most 512 MiB.",
                _ => "Files must be at most 256 MiB.",
            }));
        }
        if self.prefix.len() < 16 {
            let need = (16 - self.prefix.len()).min(data.len());
            self.prefix.extend_from_slice(&data[..need]);
        }
        let f = self
            .file
            .as_mut()
            .ok_or_else(|| MachineError::internal("StoredFile already closed."))?;
        f.write_all(data)?;
        Ok(())
    }

    pub async fn commit(mut self) -> MachineResult<SessionFile> {
        if let Some(f) = self.file.take() {
            f.sync_all()?;
        }
        let file = SessionFile {
            id: Uuid::new_v4().simple().to_string(),
            name: self.name.clone(),
            size: self.size,
            created_at: now_iso(),
            media_type: sniff_media_type(&self.prefix),
            source: self.source,
        };
        let meta_bytes = serde_json::to_vec(&file)?;
        write_file_atomic(&self.temp_dir.join("metadata.json"), &meta_bytes, 0o600)?;
        sync_directory(&self.temp_dir.join("content"));
        sync_directory(&self.temp_dir);

        let _lock = self
            .state
            .lock(&format!("files-{}", self.session_id), Duration::from_secs(15))
            .await?;
        require_session_exists(&self.state, &self.session_id)?;
        let existing = list_files(&self.state, &self.session_id);
        let total: u64 = existing.iter().map(|f| f.size).sum();
        if existing.len() >= MAX_SESSION_FILES || total + file.size > MAX_SESSION_TOTAL_BYTES {
            return Err(MachineError::conflict(
                "Session file storage is full (100 files / 2 GiB). Remove files in Files before adding more.",
            ));
        }
        let final_dir = files_dir(&self.state, &self.session_id).join(&file.id);
        fs::rename(&self.temp_dir, &final_dir)?;
        sync_directory(&files_dir(&self.state, &self.session_id));
        Ok(file)
    }

    pub fn abort(mut self) {
        self.file.take();
        let _ = fs::remove_dir_all(&self.temp_dir);
    }
}

impl Drop for StoredFile {
    fn drop(&mut self) {
        self.file.take();
        if self.temp_dir.exists() {
            let _ = fs::remove_dir_all(&self.temp_dir);
        }
    }
}

/// Snapshot a regular file from the machine filesystem into session storage.
pub async fn publish_file(
    state: &StateDir,
    session_id: &str,
    path_str: &str,
    name_override: Option<&str>,
) -> MachineResult<SessionFile> {
    if path_str.is_empty() || path_str.len() > 4096 {
        return Err(MachineError::bad_request("Provide a file path"));
    }
    let path = Path::new(path_str);
    if !path.is_absolute() {
        return Err(MachineError::bad_request("Use an absolute path for the file to publish"));
    }
    let before = fs::metadata(path).map_err(|_| MachineError::not_found("File not found"))?;
    if !before.is_file() {
        return Err(MachineError::bad_request("Only regular files can be published"));
    }
    if before.len() > MAX_SESSION_FILE_BYTES {
        return Err(MachineError::payload_too_large("Files must be at most 256 MiB."));
    }
    let file_name = match name_override {
        Some(n) => n.to_owned(),
        None => path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| MachineError::bad_request("Invalid filename."))?,
    };
    let mut stored = StoredFile::create(state, session_id, &file_name, SessionFileSource::Published)?;
    let mut src = File::open(path)?;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        stored.write_chunk(&buf[..n])?;
    }
    let after = src.metadata()?;
    if after.len() != before.len() || after.modified().ok() != before.modified().ok() {
        stored.abort();
        return Err(MachineError::conflict(
            "File changed while publishing. Finish writing it and retry.",
        ));
    }
    stored.commit().await
}

pub fn read_file(state: &StateDir, session_id: &str, file_id: &str) -> MachineResult<(SessionFile, PathBuf)> {
    if !is_session_file_id(file_id) {
        return Err(MachineError::bad_request("Invalid session file ID."));
    }
    let meta_path = files_dir(state, session_id).join(file_id).join("metadata.json");
    let raw = fs::read(&meta_path)
        .map_err(|_| MachineError::not_found("Session file not found"))?;
    let file: SessionFile = serde_json::from_slice(&raw)
        .map_err(|_| MachineError::not_found("Session file not found"))?;
    let path = content_path(state, session_id, &file);
    let meta = fs::metadata(&path)
        .map_err(|_| MachineError::internal("The stored file is incomplete."))?;
    if meta.len() != file.size {
        return Err(MachineError::internal("The stored file is incomplete."));
    }
    Ok((file, path))
}

/// Build an ACP `resource_link` JSON block for a stored session file.
pub fn file_link(
    state: &StateDir,
    session_id: &str,
    file_id: &str,
) -> MachineResult<serde_json::Value> {
    let (file, path) = read_file(state, session_id, file_id)?;
    let uri = url::Url::from_file_path(&path)
        .map(|u| u.to_string())
        .unwrap_or_else(|_| format!("file://{}", path.to_string_lossy()));
    Ok(serde_json::json!({
        "type": "resource_link",
        "uri": uri,
        "name": file.name,
        "mimeType": file.media_type,
        "size": file.size,
        "_meta": { "outpost": { "file": file } },
    }))
}

pub fn read_file_chunk(
    state: &StateDir,
    session_id: &str,
    file_id: &str,
    offset: u64,
) -> MachineResult<Vec<u8>> {
    let (file, path) = read_file(state, session_id, file_id)?;
    if offset > file.size {
        return Err(MachineError::bad_request("Invalid session file offset."));
    }
    let to_read = (file.size - offset).min(TERMINAL_FILE_CHUNK as u64) as usize;
    let mut f = File::open(&path)?;
    f.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; to_read];
    f.read_exact(&mut buf).map_err(|_| MachineError::internal("The stored file is incomplete."))?;
    Ok(buf)
}

pub async fn remove_file(state: &StateDir, session_id: &str, file_id: &str) -> MachineResult<()> {
    if !is_session_file_id(file_id) {
        return Err(MachineError::bad_request("Invalid session file ID."));
    }
    let _lock = state.lock(&format!("files-{session_id}"), Duration::from_secs(15)).await?;
    let base = files_dir(state, session_id);
    let dir = base.join(file_id);
    let discarded = base.join(format!(".removed-{}", Uuid::new_v4()));
    if fs::rename(&dir, &discarded).is_ok() {
        let _ = fs::remove_dir_all(&discarded);
    }
    Ok(())
}

pub async fn remove_session_files(state: &StateDir, session_id: &str) -> MachineResult<()> {
    let _lock = state.lock(&format!("files-{session_id}"), Duration::from_secs(15)).await?;
    let _ = fs::remove_dir_all(files_dir(state, session_id));
    Ok(())
}

/// Save a pasted image into `dir`, keeping only the newest 20 files.
pub fn save_image_in_dir(dir: &Path, mime: ImageMediaType, bytes: &[u8]) -> MachineResult<PathBuf> {
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return Err(MachineError::payload_too_large(
            "Images must be between 1 byte and 16 MB.",
        ));
    }
    ensure_private_dir(dir)?;
    let seq = PASTED_SEQ.fetch_add(1, Ordering::Relaxed) % 1_000_000;
    let ts = now_iso().replace(['-', ':', '.'], "");
    let name = format!(
        "{ts}-{seq:06}-{}.{}",
        &Uuid::new_v4().simple().to_string()[..8],
        mime.extension()
    );
    let target = dir.join(name);
    write_file_atomic(&target, bytes, 0o600)?;

    let mut entries: Vec<String> = fs::read_dir(dir)?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.'))
        .collect();
    entries.sort();
    if entries.len() > 20 {
        for stale in &entries[..entries.len() - 20] {
            let _ = fs::remove_file(dir.join(stale));
        }
    }
    Ok(target)
}

pub fn save_session_image(
    state: &StateDir,
    session_id: &str,
    mime: ImageMediaType,
    bytes: &[u8],
) -> MachineResult<PathBuf> {
    require_session_exists(state, session_id)?;
    save_image_in_dir(&state.path("clipboard").join(session_id), mime, bytes)
}
