//! Path safety shared by the CLI, indexing and the MCP server.
//!
//! Two layers of defence:
//! 1. [`normalize_rel_path`] rejects *lexical* escapes (`../../etc/passwd`,
//!    `..\..\etc\passwd`) before any filesystem call.
//! 2. [`safe_join`] resolves symlinks and rejects any path whose canonical
//!    form lands outside the canonical project root. A symlink inside the
//!    repository that points at `/etc/passwd` cannot be used to read it.

use std::path::{Component, Path, PathBuf};

use crate::errors::{CtxError, CtxResult};

/// Normalise a user-supplied path to a project-relative path. Accepts
/// absolute paths and repo-relative paths and ensures the result stays
/// inside the project. Relative arguments are interpreted relative to the
/// current directory when possible, otherwise as project-relative.
///
/// Security: any argument that lexically escapes the project root (e.g.
/// `../../etc/passwd`) is rejected with [`CtxError::PathOutsideRoot`] and is
/// never turned into a `root.join(...)` path.
pub fn normalize_rel_path(root: &Path, arg: &str) -> CtxResult<String> {
    // Treat backslashes as path separators on every platform so that
    // Windows-style traversal (..\..\etc\passwd) is rejected consistently.
    let norm_arg = arg.replace('\\', "/");
    let p = Path::new(&norm_arg);
    let candidates: Vec<PathBuf> = if p.is_absolute() {
        vec![p.to_path_buf()]
    } else {
        vec![
            std::env::current_dir()
                .unwrap_or_else(|_| root.to_path_buf())
                .join(p),
            root.join(p),
        ]
    };
    for cand in candidates {
        if let Some(rel) = lexically_rel(root, &cand) {
            return Ok(rel);
        }
    }
    Err(CtxError::PathOutsideRoot(arg.to_string()))
}

/// Resolve `full` to a project-relative path only when it lexically lives
/// inside `root` (after normalising `.`/`..` segments). Returns `None` when
/// the path is outside the root or escapes it.
fn lexically_rel(root: &Path, full: &Path) -> Option<String> {
    let parts = |p: &Path| {
        let mut stack: Vec<std::ffi::OsString> = Vec::new();
        for c in p.components() {
            match c {
                Component::Prefix(_) | Component::RootDir => stack.clear(),
                Component::CurDir => {}
                Component::ParentDir => {
                    stack.pop();
                }
                Component::Normal(s) => stack.push(s.to_owned()),
            }
        }
        stack
    };
    let root_parts = parts(root);
    let full_parts = parts(full);
    if full_parts.len() < root_parts.len() || full_parts[..root_parts.len()] != root_parts[..] {
        return None;
    }
    let rel: Vec<String> = full_parts[root_parts.len()..]
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    Some(rel.join("/"))
}

/// Join `rel` onto `root` and verify, after resolving symlinks, that the
/// result is still inside `root`. Use this before every filesystem read of a
/// user-controlled repository path.
pub fn safe_join(root: &Path, rel: &str) -> CtxResult<PathBuf> {
    let full = root.join(rel);
    let canon_root = std::fs::canonicalize(root)
        .map_err(|e| CtxError::Io(format!("resolving project root {}: {e}", root.display())))?;
    let canon = std::fs::canonicalize(&full)
        .map_err(|e| CtxError::Io(format!("resolving {}: {e}", full.display())))?;
    if !canon.starts_with(&canon_root) {
        return Err(CtxError::PathOutsideRoot(rel.to_string()));
    }
    Ok(canon)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_rejects_escape_attempts() {
        let root = Path::new("/repo/proj");
        assert!(normalize_rel_path(root, "/etc/passwd").is_err());
        assert!(normalize_rel_path(root, "../../etc/passwd").is_err());
        assert!(normalize_rel_path(root, "src/../../../../etc/passwd").is_err());
        assert!(normalize_rel_path(root, r"..\..\etc\passwd").is_err());
    }

    #[test]
    fn normalize_accepts_internal_paths() {
        let root = Path::new("/repo/proj");
        assert_eq!(
            normalize_rel_path(root, "src/app.ts").unwrap(),
            "src/app.ts"
        );
        assert_eq!(
            normalize_rel_path(root, "./src/./app.ts").unwrap(),
            "src/app.ts"
        );
        assert_eq!(
            normalize_rel_path(root, "src/../util.ts").unwrap(),
            "util.ts"
        );
    }

    #[test]
    fn safe_join_rejects_lexical_and_symlink_escapes() {
        let base = std::env::temp_dir().join(format!(
            "ctx_safe_join_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let root = base.join("repo");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("inside.txt"), "ok").unwrap();
        assert!(safe_join(&root, "inside.txt").is_ok());

        // A symlink inside the repo pointing outside must be rejected.
        #[cfg(unix)]
        {
            let outside = base.join("outside.txt");
            std::fs::write(&outside, "secret").unwrap();
            let link = root.join("escape.txt");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            let err = safe_join(&root, "escape.txt").unwrap_err();
            assert!(matches!(err, CtxError::PathOutsideRoot(_)), "{err:?}");
        }

        std::fs::remove_dir_all(&base).ok();
    }
}
