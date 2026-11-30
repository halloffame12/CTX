# CTX v0.1.7

CTX v0.1.7 is the first stable release of the P0 codebase-intelligence engine.
It is a substantial security, reliability, parser, and MCP hardening release over v0.1.6.

## Security
- Filesystem path validation and traversal prevention (`normalize_rel_path`, `safe_join`).
- Git ref argument validation to prevent argument injection.
- Symlink containment in the scanner (external/ancestor symlinks rejected).
- Filesystem read errors surfaced instead of silently swallowed.
- TOCTOU hardening: `safe_join` returns the canonical path.

## Reliability
- Incremental indexing correctness: changed files store their new content hash.
- Deterministic graph impact output (BTreeMap/BTreeSet + explicit sorting).
- SQLite `busy_timeout(5000)` on all connections.
- Safer atomic database replacement with backup/restore.
- Rename cleanup in incremental sync.
- Watch respects configured exclusions and `.gitignore`.

## Parser improvements
- Go aliased import handling (`import alias "path"`).
- Deterministic Go package file selection (sorted, prefers non-test files).
- Recursive Rust inline module collection.

## MCP improvements
- Corrected output schemas for `ctx_search`, `ctx_symbol`, `ctx_skeleton`, `ctx_project`.
- Real `isError` indicators for logical failures and unindexed projects.
- MCP server starts without an index (in-memory schema DB) and reports "not indexed".
- Docker MCP support: multi-stage build, glibc-compatible base image.

## Verification
- 121 Rust tests (28 unit + 76 integration + 17 skeleton), all passing.
- Linux CI: fmt, clippy, test, website tsc — all green.
- Windows CI: fmt, clippy, test — all green.
- Docker MCP integration: both unindexed and indexed scenarios passed.

## Known limitations
- SQLite concurrency has no dedicated automated test.
- Symlink scenario coverage is partial (3 of 8+ scenarios).
- Context permission-denied and disappearing-file scenarios are partially untested.
- Filesystem protection is path-based, not fully handle-based (O_NOFOLLOW).
- No crates.io release; install via npm or GitHub releases.

## Installation
See README.md and website docs for install instructions (npm, Homebrew, Scoop, winget).
