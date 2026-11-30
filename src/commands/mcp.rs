use std::path::Path;

use crate::commands::Project;
use crate::errors::{CtxError, CtxResult};
use crate::mcp::server;
use crate::mcp::tools::McpEnv;

/// Start the MCP server for `cwd` (or an explicit `-R` root).
///
/// MCP must handshake even when the project has not been indexed: container
/// introspection and first-run clients call `tools/list` before indexing.
/// Graph tools then return a structured "project is not indexed" error
/// (`isError: true`) instead of silently creating an empty index.
pub fn cmd_mcp(cwd: &Path, root_override: Option<&Path>) -> CtxResult<()> {
    let root = match root_override {
        Some(r) => r.to_path_buf(),
        None => crate::commands::discover_root(cwd).unwrap_or_else(|_| cwd.to_path_buf()),
    };
    if !root.is_dir() {
        return Err(CtxError::NotInitialized(
            root.join(".ctx").display().to_string(),
        ));
    }

    let initialized = crate::graph::database::Database::exists(&root);
    let project = if initialized {
        Project::open(&root, Some(&root))?
    } else {
        Project::open_unindexed(&root)?
    };
    let env = McpEnv {
        project,
        initialized,
    };
    server::run(&env)
}
