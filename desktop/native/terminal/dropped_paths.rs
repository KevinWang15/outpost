//! Files dropped on a terminal type their paths, as in other terminals: each path quoted
//! for the shell that reads it, separated by spaces and followed by one.

use std::path::Path;

/// How a shell reads a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PathStyle {
    /// sh, bash, zsh, fish: single quotes when needed.
    Posix,
    /// Windows cmd.exe: double quotes when needed.
    Cmd,
    /// PowerShell: single quotes when needed, with `'` doubled.
    PowerShell,
    /// A WSL shell on Windows: the drive path as `/mnt/<drive>/…`, quoted as in sh.
    Wsl,
}

impl PathStyle {
    /// The style of a local shell, from its executable.
    pub(crate) fn for_shell(shell: &str) -> Self {
        if !cfg!(windows) {
            return Self::Posix;
        }
        let name = Path::new(shell)
            .file_stem()
            .map(|s| s.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        match name.as_str() {
            "pwsh" | "powershell" => Self::PowerShell,
            "cmd" => Self::Cmd,
            "wsl" => Self::Wsl,
            _ => Self::Posix,
        }
    }

    /// This computer's own style, for programs that are not a local shell.
    pub(crate) fn native() -> Self {
        if cfg!(windows) {
            Self::Cmd
        } else {
            Self::Posix
        }
    }

    pub(crate) fn quote(self, path: &str) -> String {
        match self {
            Self::Posix => posix(path),
            Self::Wsl => posix(&wsl_path(path)),
            Self::Cmd if needs_quotes(path, " \t&()[]{}^=;!'+,`~%") => format!("\"{path}\""),
            Self::PowerShell if needs_quotes(path, " \t&()[]{}$;,`'\"@#|<>") => {
                format!("'{}'", path.replace('\'', "''"))
            }
            Self::Cmd | Self::PowerShell => path.to_owned(),
        }
    }
}

fn needs_quotes(path: &str, special: &str) -> bool {
    path.is_empty() || path.chars().any(|c| special.contains(c) || c.is_control())
}

fn posix(path: &str) -> String {
    let plain = !path.is_empty()
        && path
            .chars()
            .all(|c| c.is_alphanumeric() || "_./~:@%+=,-".contains(c));
    if plain {
        path.to_owned()
    } else {
        format!("'{}'", path.replace('\'', r"'\''"))
    }
}

/// `C:\Users\me\a.txt` as WSL mounts it: `/mnt/c/Users/me/a.txt`.
fn wsl_path(path: &str) -> String {
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let rest = path[2..].replace('\\', "/");
        format!("/mnt/{}{rest}", (bytes[0] as char).to_ascii_lowercase())
    } else {
        path.replace('\\', "/")
    }
}

/// What dropping `paths` types: each one quoted, then a space after the last.
pub(crate) fn dropped_text(style: PathStyle, paths: &[std::path::PathBuf]) -> String {
    let mut text = paths
        .iter()
        .map(|p| style.quote(&p.to_string_lossy()))
        .collect::<Vec<_>>()
        .join(" ");
    if !text.is_empty() {
        text.push(' ');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn posix_quotes_only_what_the_shell_would_split_or_expand() {
        let q = |p| PathStyle::Posix.quote(p);
        assert_eq!(q("/home/me/notes.txt"), "/home/me/notes.txt");
        assert_eq!(q("/home/me/My File.txt"), "'/home/me/My File.txt'");
        assert_eq!(q("/tmp/it's here"), r"'/tmp/it'\''s here'");
        assert_eq!(q("/tmp/$HOME*"), "'/tmp/$HOME*'");
        assert_eq!(q("/tmp/日本語.md"), "/tmp/日本語.md");
    }

    #[test]
    fn windows_shells_quote_their_own_way() {
        assert_eq!(PathStyle::Cmd.quote(r"C:\work\a.txt"), r"C:\work\a.txt");
        assert_eq!(
            PathStyle::Cmd.quote(r"C:\My Files\a b.txt"),
            r#""C:\My Files\a b.txt""#
        );
        assert_eq!(
            PathStyle::PowerShell.quote(r"C:\work\a.txt"),
            r"C:\work\a.txt"
        );
        assert_eq!(
            PathStyle::PowerShell.quote(r"C:\Bob's Files\a.txt"),
            r"'C:\Bob''s Files\a.txt'"
        );
        assert_eq!(
            PathStyle::Wsl.quote(r"C:\Users\me\a b.txt"),
            "'/mnt/c/Users/me/a b.txt'"
        );
        assert_eq!(PathStyle::Wsl.quote(r"D:\data\x.csv"), "/mnt/d/data/x.csv");
    }

    #[test]
    fn several_files_are_separated_and_followed_by_a_space() {
        let paths = [
            PathBuf::from("/a/one.txt"),
            PathBuf::from("/a/two words.txt"),
        ];
        assert_eq!(
            dropped_text(PathStyle::Posix, &paths),
            "/a/one.txt '/a/two words.txt' "
        );
        assert_eq!(dropped_text(PathStyle::Posix, &[]), "");
    }
}
