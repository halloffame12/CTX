//! Command implementations shared between the CLI and the MCP server.

pub mod benchmark;
pub mod changed;
pub mod context;
pub mod deps;
pub mod diff;
pub mod doctor;
pub mod impact;
pub mod init;
pub mod mcp;
pub mod search;
pub mod skeleton;
pub mod stats;
pub mod symbol;
pub mod watch;

use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::errors::{CtxError, CtxResult};
use crate::git::GitRepo;
use crate::graph::database::Database;

#[derive(Debug)]
pub struct Project {
    pub root: PathBuf,
    pub config: Config,
    pub db: Database,
    pub git: Option<GitRepo>,
}

impl Project {
    pub fn open(cwd: &Path, root_override: Option<&Path>) -> CtxResult<Project> {
        let root = match root_override {
            Some(r) => r.to_path_buf(),
            None => discover_root(cwd)?,
        };
        // Never create a project tree under a path that does not exist
        // (e.g. a mistyped `-R`). Callers that are allowed to initialize a
        // directory (MCP fallback, `ctx init`) must pass an existing path.
        if !root.is_dir() {
            return Err(CtxError::NotInitialized(
                root.join(".ctx").display().to_string(),
            ));
        }
        let config = Config::load(&root)?;
        let db = Database::open(&root)?;
        let git = GitRepo::discover(&root)?;
        Ok(Project {
            root,
            config,
            db,
            git,
        })
    }

    /// Open a project without requiring (or creating) an on-disk index.
    /// Used by MCP so the server can start and report "not indexed".
    pub fn open_unindexed(root: &Path) -> CtxResult<Project> {
        if !root.is_dir() {
            return Err(CtxError::NotInitialized(
                root.join(".ctx").display().to_string(),
            ));
        }
        let config = Config::load(root)?;
        let db = Database::open_memory()?;
        let git = GitRepo::discover(root)?;
        Ok(Project {
            root: root.to_path_buf(),
            config,
            db,
            git,
        })
    }

    pub fn require_initialized(&self) -> CtxResult<()> {
        if Database::exists(&self.root) {
            Ok(())
        } else {
            Err(CtxError::NotInitialized(
                self.root.join(".ctx").display().to_string(),
            ))
        }
    }
}

/// Walk up from `cwd` to find the project root (a directory containing .ctx).
pub fn discover_root(cwd: &Path) -> CtxResult<PathBuf> {
    let mut dir = Some(cwd);
    while let Some(d) = dir {
        if d.join(".ctx").is_dir() || d.join(".ctx").is_file() {
            // .ctx could be a file marker; canonicalize
            return Ok(d.to_path_buf());
        }
        dir = d.parent();
    }
    Err(CtxError::NotInitialized(
        cwd.join(".ctx").display().to_string(),
    ))
}

/// Re-exported for existing call sites (`commands::normalize_rel_path`).
pub use crate::paths::{normalize_rel_path, safe_join};

/// Resolve a path argument to a file record (exact path match, else LIKE).
pub fn resolve_file(project: &Project, arg: &str) -> CtxResult<crate::graph::database::FileRecord> {
    if let Some(f) = project.db.file_by_path(arg)? {
        return Ok(f);
    }
    for f in project.db.files_like(arg, 20)? {
        if f.path.contains(arg) {
            return Ok(f);
        }
    }
    Err(CtxError::Other(format!(
        "no indexed file matching `{arg}`; run `ctx init` after adding it"
    )))
}

pub fn project_summary(project: &Project) -> CtxResult<serde_json::Value> {
    let (files, symbols, deps) = project.db.stats()?;
    let mut languages: Vec<String> = Vec::new();
    for f in project.db.all_files()? {
        if let Some(lang) = f.language
            && !languages.contains(&lang)
        {
            languages.push(lang);
        }
    }
    languages.sort();
    Ok(serde_json::json!({
        "root": project.root.display().to_string(),
        "git": project.git.as_ref().map(|g| g.root.display().to_string()),
        "indexed": Database::exists(&project.root),
        "files": files,
        "symbols": symbols,
        "dependencies": deps,
        "languages": languages,
    }))
}
