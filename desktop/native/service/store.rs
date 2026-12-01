//! The profile's JSON files: read whole, and replaced in one rename so a reader
//! sees the old file or the new one, never part of one. Owner-only: the directory
//! is created 0700 and files 0600 (`writeJsonFile` in shared/node/jsonFile.ts).
use serde::{Serialize, de::DeserializeOwned};
use std::path::Path;

/// The file's value, or None when it does not exist.
pub async fn read_json<T: DeserializeOwned>(path: &Path) -> std::io::Result<Option<T>> {
    match tokio::fs::read(path).await {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(std::io::Error::other),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub async fn write_json<T: Serialize + ?Sized>(path: &Path, value: &T) -> std::io::Result<()> {
    let path = path.to_owned();
    let mut text = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    text.push(b'\n');
    tokio::task::spawn_blocking(move || write_file(&path, &text))
        .await
        .map_err(std::io::Error::other)?
}

/// Replace the file whole with `bytes`, owner-only.
pub fn write_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().ok_or_else(|| std::io::Error::other("A file needs a directory."))?;
    create_private_dir(dir)?;
    let mut name = [0u8; 8];
    getrandom::fill(&mut name).map_err(std::io::Error::other)?;
    let suffix: String = name.iter().map(|b| format!("{b:02x}")).collect();
    let temporary = path.with_extension(format!("{suffix}.tmp"));
    let result = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, path)
    })();
    let _ = std::fs::remove_file(&temporary);
    result
}

pub fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_file_is_replaced_whole_and_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/logins.json");
        assert_eq!(read_json::<serde_json::Value>(&path).await.unwrap(), None);
        write_json(&path, &serde_json::json!({"a": 1})).await.unwrap();
        write_json(&path, &serde_json::json!({"a": 2})).await.unwrap();
        let read: serde_json::Value = read_json(&path).await.unwrap().unwrap();
        assert_eq!(read["a"], 2);
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1, "no temporary file left");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }
}
