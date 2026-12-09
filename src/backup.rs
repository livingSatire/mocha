//! Autosave backups in the state directory, mirroring the source path:
//! `$XDG_STATE_HOME/mocha/backups/home/robert/Projects/x.rs.bak`-style.
//! Unsaved work therefore survives a crash or `kill -9`.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

/// Make `path` absolute and normalise `.`/`..` lexically (no fs access
/// to the target itself), so `..` can never escape the backup tree.
pub fn absolute_lexical(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut out = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::RootDir => out.push("/"),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(c) => out.push(c),
            Component::Prefix(p) => out.push(p.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push("/");
    }
    out
}

pub fn backup_path(state_dir: &Path, source: &Path) -> PathBuf {
    let abs = absolute_lexical(source);
    let mut out = state_dir.join("backups");
    for comp in abs.components() {
        match comp {
            Component::Normal(c) => out.push(c),
            Component::RootDir | Component::CurDir | Component::ParentDir => {}
            Component::Prefix(p) => out.push(p.as_os_str()),
        }
    }
    // append ".bak" (set_extension would replace the real extension)
    let mut os = out.into_os_string();
    os.push(".bak");
    PathBuf::from(os)
}

pub fn write_backup(state_dir: &Path, source: &Path, contents: &str) -> io::Result<PathBuf> {
    let path = backup_path(state_dir, source);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("bak.tmp");
    fs::write(&tmp, contents)?;
    fs::rename(&tmp, &path)?;
    Ok(path)
}

pub fn read_backup(state_dir: &Path, source: &Path) -> Option<String> {
    fs::read_to_string(backup_path(state_dir, source)).ok()
}

pub fn clear_backup(state_dir: &Path, source: &Path) {
    let _ = fs::remove_file(backup_path(state_dir, source));
}

fn mtime(path: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

/// True when a backup exists and is strictly newer than the source file
/// (or the source file is gone).
pub fn backup_is_newer(state_dir: &Path, source: &Path) -> bool {
    let backup = backup_path(state_dir, source);
    if !backup.exists() {
        return false;
    }
    match (mtime(&backup), mtime(source)) {
        (Some(b), Some(s)) => b >= s,
        (Some(_), None) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirrors_absolute_path() {
        let p = backup_path(Path::new("/state"), Path::new("/home/robert/x.rs"));
        assert_eq!(p, PathBuf::from("/state/backups/home/robert/x.rs.bak"));
    }

    #[test]
    fn dotdot_cannot_escape() {
        let p = backup_path(
            Path::new("/state"),
            Path::new("/tmp/../etc/passwd"),
        );
        // normalised to /etc/passwd, mirrored inside the backup tree
        assert_eq!(p, PathBuf::from("/state/backups/etc/passwd.bak"));
    }

    #[test]
    fn round_trip() {
        let state = std::env::temp_dir().join(format!("mocha-backup-{}", std::process::id()));
        let src = state.join("proj").join("f.txt");
        std::fs::create_dir_all(src.parent().unwrap()).unwrap();
        std::fs::write(&src, "on disk").unwrap();
        write_backup(&state, &src, "unsaved work").unwrap();
        assert_eq!(read_backup(&state, &src).as_deref(), Some("unsaved work"));
        assert!(backup_is_newer(&state, &src)); // just written
        clear_backup(&state, &src);
        assert_eq!(read_backup(&state, &src), None);
        let _ = std::fs::remove_dir_all(&state);
    }
}
