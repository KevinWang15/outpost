//! Shared offline fixture for the retrieval and memory test binaries.
use outpost_server::history::embeddings::{
    Embedder, MODEL_REPO, MODEL_REV, PriorityEmbedder, required_model_file_specs,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub fn cache_dir() -> PathBuf {
    std::env::var_os("OUTPOST_HISTORY_MODEL_DIR").map(PathBuf::from).unwrap_or_else(|| {
        let data = std::env::var_os("OUTPOST_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| directories::BaseDirs::new().unwrap().home_dir().join(".outpost"));
        data.join("history-models").join(MODEL_REPO).join(MODEL_REV)
    })
}

pub fn local_model(path: &Path) -> Arc<dyn Embedder> {
    let cache = cache_dir();
    // Keep model recovery and all writes confined to the test directory.
    let dir = path.join("model");
    for spec in required_model_file_specs() {
        let src = cache.join(spec.rel);
        assert!(
            src.is_file(),
            "Missing {}. Set OUTPOST_HISTORY_MODEL_DIR to the local model revision directory.",
            src.display()
        );
        let dest = dir.join(spec.rel);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        if std::fs::hard_link(&src, &dest).is_err() {
            std::fs::copy(src, dest).unwrap();
        }
    }
    PriorityEmbedder::new(path.to_owned(), Some(dir))
}
