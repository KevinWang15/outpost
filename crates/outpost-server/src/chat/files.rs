//! True-streaming channel attachment store (`<data_dir>/channel-files/<user_id>/`).
//! Streams up to 256 MiB directly from an Axum `Body` into `.staged/<id>/content` (constant 64 KiB
//! RAM!) and streams downloads back via `tokio::fs::File` + `ReaderStream`.

use crate::db::ensure_private_dir;
use crate::error::{ServerError, ServerResult};
use crate::signed::now_iso;
use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use outpost_protocol::files::{
    is_session_file_id, is_valid_session_file_name, sniff_media_type, SessionFile,
    SessionFileSource, MAX_SESSION_FILE_BYTES,
};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

const STAGED_LIFETIME: Duration = Duration::from_secs(60 * 60);
const MAX_CHANNEL_FILES: usize = 1000;

#[derive(Clone)]
pub struct ChannelFiles {
    root: PathBuf,
}

impl ChannelFiles {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn staged_dir(&self, id: &str) -> PathBuf {
        self.root.join(".staged").join(id)
    }

    fn stored_dir(&self, channel_id: &str, id: &str) -> PathBuf {
        self.root.join(channel_id).join(id)
    }

    /// Stream an incoming HTTP upload directly into `.staged/<id>/content` with constant RAM.
    pub async fn stage_stream<S, E>(&self, name: &str, mut body: S) -> ServerResult<SessionFile>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
        E: std::fmt::Display,
    {
        if !is_valid_session_file_name(name) {
            return Err(ServerError::bad_request(
                "Use a filename without folders or control characters.",
            ));
        }
        let _ = self.sweep().await;
        let id = Uuid::new_v4().simple().to_string();
        let tmp_dir = self.root.join(".staged").join(format!(".{id}.tmp"));
        ensure_private_dir(&tmp_dir)?;

        let content_path = tmp_dir.join("content");
        let write_res: ServerResult<(u64, Vec<u8>)> = async {
            let mut file = tokio::fs::File::create(&content_path).await?;
            let mut size = 0u64;
            let mut head = Vec::with_capacity(16);
            while let Some(next) = body.next().await {
                let chunk = next.map_err(|e| {
                    ServerError::bad_request(format!("Upload stream interrupted: {e}"))
                })?;
                if chunk.is_empty() {
                    continue;
                }
                size = size.saturating_add(chunk.len() as u64);
                if size > MAX_SESSION_FILE_BYTES {
                    return Err(ServerError::payload_too_large(
                        "Files can be up to 256 MiB.",
                    ));
                }
                if head.len() < 16 {
                    let take = (16 - head.len()).min(chunk.len());
                    head.extend_from_slice(&chunk[..take]);
                }
                file.write_all(&chunk).await?;
            }
            file.flush().await?;
            file.sync_all().await?;
            Ok((size, head))
        }
        .await;

        let (size, head) = match write_res {
            Ok(v) => v,
            Err(e) => {
                let _ = tokio::fs::remove_dir_all(&tmp_dir).await;
                return Err(e);
            }
        };

        let meta = SessionFile {
            id: id.clone(),
            name: name.to_owned(),
            created_at: now_iso(),
            size,
            media_type: sniff_media_type(&head).to_owned(),
            source: SessionFileSource::Received,
        };
        let meta_bytes = serde_json::to_vec(&meta)?;
        let meta_res = async {
            let mut mf = tokio::fs::File::create(tmp_dir.join("metadata.json")).await?;
            mf.write_all(&meta_bytes).await?;
            mf.flush().await?;
            mf.sync_all().await?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&content_path, std::fs::Permissions::from_mode(0o600));
                let _ = std::fs::set_permissions(
                    tmp_dir.join("metadata.json"),
                    std::fs::Permissions::from_mode(0o600),
                );
            }
            tokio::fs::rename(&tmp_dir, self.staged_dir(&id)).await?;
            Ok::<_, ServerError>(())
        }
        .await;

        if let Err(e) = meta_res {
            let _ = tokio::fs::remove_dir_all(&tmp_dir).await;
            return Err(e);
        }
        Ok(meta)
    }

    pub async fn commit(&self, channel_id: &str, ids: &[String]) -> ServerResult<Vec<SessionFile>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut files = Vec::with_capacity(ids.len());
        for id in ids {
            if !is_session_file_id(id) {
                return Err(ServerError::bad_request("Invalid file ID."));
            }
            let Some(meta) = self.read_metadata(&self.staged_dir(id)).await else {
                return Err(ServerError::gone("An attachment expired. Attach it again."));
            };
            files.push(meta);
        }
        if self.list(channel_id).await?.len() + ids.len() > MAX_CHANNEL_FILES {
            return Err(ServerError::conflict("This channel has too many files."));
        }
        let dest_root = self.root.join(channel_id);
        ensure_private_dir(&dest_root)?;
        for id in ids {
            tokio::fs::rename(self.staged_dir(id), self.stored_dir(channel_id, id)).await?;
        }
        Ok(files)
    }

    pub async fn list(&self, channel_id: &str) -> ServerResult<Vec<SessionFile>> {
        let dir = self.root.join(channel_id);
        let mut rd = match tokio::fs::read_dir(&dir).await {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut files = Vec::new();
        while let Some(entry) = rd.next_entry().await? {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !is_session_file_id(&name) {
                continue;
            }
            if let Some(meta) = self.read_metadata(&entry.path()).await {
                files.push(meta);
            }
        }
        files.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));
        Ok(files)
    }

    pub async fn open_file(
        &self,
        channel_id: &str,
        file_id: &str,
    ) -> ServerResult<(SessionFile, tokio::fs::File)> {
        if !is_session_file_id(file_id) {
            return Err(ServerError::bad_request("Invalid file ID."));
        }
        let dir = self.stored_dir(channel_id, file_id);
        let Some(meta) = self.read_metadata(&dir).await else {
            return Err(ServerError::not_found("File not found."));
        };
        let file = tokio::fs::File::open(dir.join("content"))
            .await
            .map_err(|_| ServerError::not_found("File not found."))?;
        Ok((meta, file))
    }

    pub async fn read_bounded(
        &self,
        channel_id: &str,
        file_id: &str,
        limit: u64,
    ) -> ServerResult<(SessionFile, Vec<u8>)> {
        if !is_session_file_id(file_id) {
            return Err(ServerError::bad_request("Invalid file ID."));
        }
        let dir = self.stored_dir(channel_id, file_id);
        let Some(meta) = self.read_metadata(&dir).await else {
            return Err(ServerError::not_found("File not found."));
        };
        if meta.size > limit {
            return Err(ServerError::payload_too_large(
                "This file is too large to preview.",
            ));
        }
        let bytes = tokio::fs::read(dir.join("content")).await?;
        if bytes.len() as u64 != meta.size {
            return Err(ServerError::internal("The stored file is incomplete."));
        }
        Ok((meta, bytes))
    }

    pub async fn remove_channel(&self, channel_id: &str) {
        let _ = tokio::fs::remove_dir_all(self.root.join(channel_id)).await;
    }

    async fn read_metadata(&self, dir: &Path) -> Option<SessionFile> {
        let raw = tokio::fs::read(dir.join("metadata.json")).await.ok()?;
        serde_json::from_slice(&raw).ok()
    }

    async fn sweep(&self) -> ServerResult<()> {
        let staged = self.root.join(".staged");
        let mut rd = match tokio::fs::read_dir(&staged).await {
            Ok(r) => r,
            Err(_) => return Ok(()),
        };
        let now = SystemTime::now();
        while let Ok(Some(entry)) = rd.next_entry().await {
            if let Ok(meta) = entry.metadata().await
                && let Ok(modified) = meta.modified()
                && let Ok(age) = now.duration_since(modified)
                && age > STAGED_LIFETIME
            {
                let _ = tokio::fs::remove_dir_all(entry.path()).await;
            }
        }
        Ok(())
    }
}
