//! Read-only directory suggestions for creating sessions (`directories` node RPC).

use crate::error::{MachineError, MachineResult};
use crate::state::expand_home_path;
use outpost_protocol::session::DirectorySuggestions;
use outpost_protocol::validate::has_control_chars;
use std::path::Path;

pub fn list_directories(prefix: &str) -> MachineResult<DirectorySuggestions> {
    if prefix.len() > 4096 || has_control_chars(prefix) {
        return Err(MachineError::bad_request("Invalid directory path"));
    }
    let typed = if prefix.is_empty() || prefix == "~" {
        "~/".to_owned()
    } else if cfg!(windows) {
        prefix.replace('\\', "/")
    } else {
        prefix.to_owned()
    };
    if !Path::new(&typed).is_absolute() && !typed.starts_with("~/") {
        return Err(MachineError::bad_request("Directory path must be absolute or begin with ~/"));
    }
    let slash = typed.rfind('/').unwrap_or(0);
    let parent = &typed[..=slash];
    let name_prefix = &typed[slash + 1..];
    let dir_path = expand_home_path(parent);

    let read = match std::fs::read_dir(&dir_path) {
        Ok(rd) => rd,
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(DirectorySuggestions { directories: Vec::new(), truncated: false });
        }
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(MachineError::new(
                403,
                "Permission denied while reading the directory",
            ));
        }
        Err(err) => {
            return Err(MachineError::bad_request(format!(
                "Could not read the directory: {err}"
            )));
        }
    };

    let show_hidden = name_prefix.starts_with('.');
    let mut matches = Vec::new();
    for entry in read.flatten() {
        let Ok(entry_name) = entry.file_name().into_string() else {
            continue;
        };
        if !entry_name.starts_with(name_prefix) || (entry_name.starts_with('.') && !show_hidden) {
            continue;
        }
        let candidate = format!("{parent}{entry_name}/");
        if candidate.len() > 4096 || has_control_chars(&candidate) {
            continue;
        }
        if std::fs::metadata(entry.path()).is_ok_and(|m| m.is_dir()) {
            matches.push(candidate);
        }
    }
    matches.sort();
    let truncated = matches.len() > 50;
    matches.truncate(50);
    Ok(DirectorySuggestions { directories: matches, truncated })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_subdirectories_sorted_and_hides_dotfiles_until_typed() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("beta")).unwrap();
        std::fs::create_dir(tmp.path().join("alpha")).unwrap();
        std::fs::create_dir(tmp.path().join(".hidden")).unwrap();
        std::fs::write(tmp.path().join("file.txt"), b"x").unwrap();

        let base = format!("{}/", tmp.path().to_string_lossy().replace('\\', "/"));
        let res = list_directories(&base).unwrap();
        assert_eq!(res.directories, vec![format!("{base}alpha/"), format!("{base}beta/")]);
        assert!(!res.truncated);

        let dot = list_directories(&format!("{base}.")).unwrap();
        assert_eq!(dot.directories, vec![format!("{base}.hidden/")]);
    }
}
