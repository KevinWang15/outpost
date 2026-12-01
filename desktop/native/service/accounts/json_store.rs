//! A value the service keeps in a profile file. Changes are written
//! one at a time, and the value changes in memory only once it is on disk.
use crate::service::{ServiceError, error::Result, store};
use serde::Serialize;
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};

pub struct JsonStore<T> {
    path: PathBuf,
    value: Mutex<T>,
    /// Held while a change is written, so changes apply in order.
    writes: tokio::sync::Mutex<()>,
}

impl<T: Clone + Serialize + Send> JsonStore<T> {
    pub fn new(path: PathBuf, initial: T) -> Self {
        Self { path, value: Mutex::new(initial), writes: tokio::sync::Mutex::new(()) }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Look at the value without copying it.
    pub fn read<R>(&self, look: impl FnOnce(&T) -> R) -> R {
        look(&self.value.lock().unwrap())
    }

    /// Read the file, when there is one, into the value `parse` makes of it. A file
    /// that cannot be read or is not JSON fails with `unreadable`, when given.
    pub async fn load(&self, unreadable: Option<&str>, parse: impl FnOnce(Value) -> Result<T>) -> Result<()> {
        let raw = match store::read_json::<Value>(&self.path).await {
            Ok(Some(raw)) => raw,
            Ok(None) => return Ok(()),
            Err(error) => return Err(unreadable.map_or_else(|| error.into(), ServiceError::new)),
        };
        let value = parse(raw)?;
        *self.value.lock().unwrap() = value;
        Ok(())
    }

    /// Apply `update` once the changes before it are written, and keep the result
    /// once it is on disk.
    pub async fn change(&self, update: impl FnOnce(&T) -> T) -> Result<()> {
        let _turn = self.writes.lock().await;
        let next = self.read(update);
        store::write_json(&self.path, &next).await?;
        *self.value.lock().unwrap() = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn changes_apply_in_order_and_publish_after_writing() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(JsonStore::new(dir.path().join("list.json"), Vec::<u32>::new()));
        store.load(Some("unreadable"), |_| unreachable!("no file yet")).await.unwrap();
        let writes: Vec<_> = (0..20)
            .map(|n| {
                let store = store.clone();
                tokio::spawn(async move { store.change(|list| [list.as_slice(), &[n]].concat()).await })
            })
            .collect();
        for write in writes {
            write.await.unwrap().unwrap();
        }
        assert_eq!(store.read(Vec::len), 20);
        let reloaded = JsonStore::new(store.path().to_owned(), Vec::<u32>::new());
        reloaded.load(None, |raw| Ok(serde_json::from_value(raw)?)).await.unwrap();
        assert_eq!(reloaded.read(Vec::clone), store.read(Vec::clone));

        std::fs::write(store.path(), "{ not json").unwrap();
        let broken = JsonStore::new(store.path().to_owned(), Vec::<u32>::new());
        assert_eq!(
            broken.load(Some("Could not read it."), |_| Ok(vec![])).await.unwrap_err().message,
            "Could not read it."
        );
    }
}
