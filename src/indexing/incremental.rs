//! Incremental indexing: only re-parse files whose hash changed, remove
//! deleted files, batch writes in a single transaction. Safe to interrupt.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Instant;

use rayon::prelude::*;

use crate::config::Config;
use crate::errors::CtxResult;
use crate::graph::database::{Database, FileRecord};
use crate::indexing::hasher::hash_bytes;
use crate::indexing::scanner::{DiscoveredFile, scan};
use crate::lang::LanguageId;
use crate::parser::{ParsedFile, parse_source};

pub const OVERSIZED_SKIPPED: &str = "file exceeds configured max_file_size; skipped";

#[derive(Debug, Clone, serde::Serialize)]
pub struct IndexReport {
    pub total_files: usize,
    pub supported_files: usize,
    pub parsed_files: usize,
    pub unchanged_files: usize,
    pub metadata_only: usize,
    pub deleted_files: usize,
    pub skipped: usize,
    pub skipped_reason: Option<String>,
    pub symbols_indexed: usize,
    pub dependencies_indexed: usize,
    pub parse_errors: Vec<String>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ParsedOutcome {
    pub rel_path: String,
    pub language: LanguageId,
    pub parsed: ParsedFile,
}

pub fn run_index(root: &Path, config: &Config) -> CtxResult<IndexReport> {
    run_index_inner(root, config, false)
}

pub fn force_reindex(root: &Path, config: &Config) -> CtxResult<IndexReport> {
    run_index_inner(root, config, true)
}

fn run_index_inner(root: &Path, config: &Config, force: bool) -> CtxResult<IndexReport> {
    let start = Instant::now();
    // `--force` builds into a temporary database and only replaces the live
    // index after a successful pass. A crash or kill therefore leaves the
    // previous index intact instead of destroying it up front.
    let db_path = if force {
        root.join(".ctx/index.db.tmp")
    } else {
        root.join(crate::graph::database::DB_PATH)
    };
    if force {
        remove_db_files(&db_path);
    }
    let mut db = if force {
        Database::open_at(&db_path)?
    } else {
        Database::open(root)?
    };
    let mut report = IndexReport {
        total_files: 0,
        supported_files: 0,
        parsed_files: 0,
        unchanged_files: 0,
        metadata_only: 0,
        deleted_files: 0,
        skipped: 0,
        skipped_reason: None,
        symbols_indexed: 0,
        dependencies_indexed: 0,
        parse_errors: Vec::new(),
        elapsed_ms: 0,
    };

    let discovered = scan(root, config)?;
    report.total_files = discovered.len();

    let existing = db.all_files()?;
    let existing_by_path: HashMap<String, FileRecord> =
        existing.into_iter().map(|f| (f.path.clone(), f)).collect();

    let discovered_set: HashSet<&str> = discovered.iter().map(|d| d.rel_path.as_str()).collect();

    // Classify. Oversized files are skipped for new *and* existing rows; an
    // existing row is removed below so the graph never reports a file it no
    // longer indexes.
    let max_size = config.index.max_file_size as i64;
    let mut to_parse: Vec<(&DiscoveredFile, Option<&FileRecord>)> = Vec::new();
    let mut unchanged: Vec<&FileRecord> = Vec::new();
    let mut metadata_only: Vec<(&DiscoveredFile, &FileRecord)> = Vec::new();
    let mut skipped: Vec<&DiscoveredFile> = Vec::new();
    let mut read_errors: Vec<String> = Vec::new();

    for d in &discovered {
        if d.size > max_size {
            skipped.push(d);
            continue;
        }
        match existing_by_path.get(&d.rel_path) {
            None => {
                to_parse.push((d, None));
            }
            Some(rec) => {
                if rec.size != d.size || rec.mtime != d.mtime {
                    // content may have changed: hash it to be sure
                    let path = match crate::paths::safe_join(root, &d.rel_path) {
                        Ok(p) => p,
                        Err(e) => {
                            read_errors.push(format!("{}: {e}", d.rel_path));
                            // keep the existing row untouched
                            continue;
                        }
                    };
                    match std::fs::read(&path) {
                        Ok(current) => {
                            if hash_bytes(&current) == rec.hash {
                                metadata_only.push((d, rec));
                            } else {
                                to_parse.push((d, Some(rec)));
                            }
                        }
                        Err(e) => {
                            // Keep the existing row untouched so the next pass
                            // retries instead of silently recording empty data.
                            read_errors.push(format!("{}: read error: {e}", d.rel_path));
                        }
                    }
                } else {
                    unchanged.push(rec);
                }
            }
        }
    }
    report.supported_files = discovered.len() - skipped.len();
    report.unchanged_files = unchanged.len();
    report.metadata_only = metadata_only.len();
    report.skipped = skipped.len();
    if report.skipped > 0 {
        report.skipped_reason = Some(OVERSIZED_SKIPPED.to_string());
    }

    // Deleted: paths that vanished, plus paths that are now oversized.
    let skipped_paths: HashSet<&str> = skipped.iter().map(|d| d.rel_path.as_str()).collect();
    let deleted: Vec<String> = existing_by_path
        .keys()
        .filter(|p| !discovered_set.contains(p.as_str()) || skipped_paths.contains(p.as_str()))
        .cloned()
        .collect();
    report.deleted_files = deleted.len();

    // Parse in parallel. Each successful (or parse-failed) read reports the
    // hash of the exact bytes parsed, so the `files` row can never drift from
    // the symbols it describes.
    let parsed_results: Vec<(String, Option<String>, Result<ParsedOutcome, String>)> =
        if to_parse.is_empty() {
            Vec::new()
        } else {
            let root_arc = root.to_path_buf();
            to_parse
                .par_iter()
                .map(|(d, _)| {
                    let path = match crate::paths::safe_join(&root_arc, &d.rel_path) {
                        Ok(p) => p,
                        Err(e) => {
                            return (d.rel_path.clone(), None, Err(format!("read error: {e}")));
                        }
                    };
                    let data = match std::fs::read(&path) {
                        Ok(d) => d,
                        Err(e) => {
                            return (d.rel_path.clone(), None, Err(format!("read error: {e}")));
                        }
                    };
                    let hash = hash_bytes(&data);
                    if data.is_empty() {
                        return (
                            d.rel_path.clone(),
                            Some(hash),
                            Ok(ParsedOutcome {
                                rel_path: d.rel_path.clone(),
                                language: d.language,
                                parsed: ParsedFile {
                                    language: d.language,
                                    symbols: Vec::new(),
                                    dependencies: Vec::new(),
                                    has_errors: false,
                                },
                            }),
                        );
                    }
                    let source = String::from_utf8_lossy(&data).into_owned();
                    match parse_source(d.language, &source, &d.rel_path, &root_arc) {
                        Ok(parsed) => (
                            d.rel_path.clone(),
                            Some(hash),
                            Ok(ParsedOutcome {
                                rel_path: d.rel_path.clone(),
                                language: d.language,
                                parsed,
                            }),
                        ),
                        Err(e) => {
                            tracing::debug!("parse error {}: {e}", d.rel_path);
                            (d.rel_path.clone(), Some(hash), Err(e.to_string()))
                        }
                    }
                })
                .collect()
        };

    let outcomes: Vec<&ParsedOutcome> = parsed_results
        .iter()
        .filter_map(|(_, _, r)| r.as_ref().ok())
        .collect();
    let hashes: HashMap<String, String> = parsed_results
        .iter()
        .filter_map(|(path, hash, _)| hash.clone().map(|h| (path.clone(), h)))
        .collect();
    let read_failed: HashSet<&str> = parsed_results
        .iter()
        .filter(|(_, hash, result)| hash.is_none() && result.is_err())
        .map(|(path, _, _)| path.as_str())
        .collect();
    let parse_failed: Vec<&str> = parsed_results
        .iter()
        .filter(|(_, hash, result)| hash.is_some() && result.is_err())
        .map(|(path, _, _)| path.as_str())
        .collect();
    let hard_failures: Vec<String> = parsed_results
        .iter()
        .filter_map(|(path, _, r)| r.as_ref().err().map(|e| format!("{path}: {e}")))
        .collect();

    report.parsed_files = outcomes.len();

    let mut id_by_path: HashMap<String, i64> = HashMap::new();
    let mut parse_errors_inner: Vec<String> = Vec::new();

    let tx = db.begin()?;
    // deletions
    for path in &deleted {
        Database::delete_file(&tx, path)?;
    }
    // upsert every non-skipped discovered file. Skipped (oversized) files
    // never enter the graph, so `ctx search`/`ctx stats` cannot report them as
    // indexed. Files whose bytes could not be read keep their previous row.
    for d in &discovered {
        if skipped_paths.contains(d.rel_path.as_str()) || read_failed.contains(d.rel_path.as_str())
        {
            continue;
        }
        let hash = hashes
            .get(&d.rel_path)
            .cloned()
            .or_else(|| existing_by_path.get(&d.rel_path).map(|r| r.hash.clone()))
            .unwrap_or_default();
        let id = Database::upsert_file(
            &tx,
            &d.rel_path,
            &hash,
            d.mtime,
            d.language.as_str(),
            d.size,
        )?;
        id_by_path.insert(d.rel_path.clone(), id);
    }
    // index new/changed content
    for outcome in &outcomes {
        let Some(&file_id) = id_by_path.get(&outcome.rel_path) else {
            continue;
        };
        report.symbols_indexed += outcome.parsed.symbols.len();
        report.dependencies_indexed += outcome.parsed.dependencies.len();
        Database::replace_symbols(&tx, file_id, &outcome.parsed.symbols)?;
        Database::replace_dependencies(&tx, file_id, &outcome.parsed.dependencies, &id_by_path)?;
        if outcome.parsed.has_errors {
            parse_errors_inner.push(outcome.rel_path.clone());
        }
    }
    // A hard parse failure must not leave symbols from the previous version
    // behind. The row is kept (with the new hash) but its graph content is
    // cleared until the parser can read the file again.
    for path in &parse_failed {
        if let Some(&file_id) = id_by_path.get(*path) {
            Database::replace_symbols(&tx, file_id, &[])?;
            Database::replace_dependencies(&tx, file_id, &[], &id_by_path)?;
        }
    }
    drop(id_by_path);
    tx.commit()?;

    if force {
        // Make the temporary database self-contained, then swap it in.
        db.checkpoint()?;
        drop(db);
        crate::graph::database::install_index_db(root, &db_path)?;
    }

    parse_errors_inner.sort();
    parse_errors_inner.extend(read_errors);
    parse_errors_inner.extend(hard_failures);
    report.parse_errors = parse_errors_inner;
    report.elapsed_ms = start.elapsed().as_millis() as u64;
    Ok(report)
}

/// Remove a database file and its WAL/SHM sidecars.
fn remove_db_files(path: &Path) {
    let _ = std::fs::remove_file(path);
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    let _ = std::fs::remove_file(std::path::PathBuf::from(wal));
    let mut shm = path.as_os_str().to_owned();
    shm.push("-shm");
    let _ = std::fs::remove_file(std::path::PathBuf::from(shm));
}

pub fn index_single_file(
    root: &Path,
    db: &mut Database,
    rel_path: &str,
    language: LanguageId,
    config: &Config,
) -> CtxResult<()> {
    // Re-index one file (used by watch mode / changed).
    let path = crate::paths::safe_join(root, rel_path)?;
    let data = std::fs::read(&path)
        .map_err(|e| crate::errors::CtxError::Io(format!("reading {}: {e}", path.display())))?;
    let hash = hash_bytes(&data);
    let meta = std::fs::metadata(&path)
        .map_err(|e| crate::errors::CtxError::Io(format!("stat {}: {e}", path.display())))?;
    let mtime = meta.modified().ok().and_then(|t| {
        t.duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|d| d.as_secs() as i64)
    });
    let mtime = mtime.unwrap_or(0);
    let size = data.len() as i64;

    let parsed = if data.is_empty() || size as u64 > config.index.max_file_size {
        ParsedFile {
            language,
            symbols: Vec::new(),
            dependencies: Vec::new(),
            has_errors: false,
        }
    } else {
        let source = String::from_utf8_lossy(&data).into_owned();
        parse_source(language, &source, rel_path, root)?
    };

    let id_map = db.path_id_map()?;
    let tx = db.begin()?;
    let file_id = Database::upsert_file(&tx, rel_path, &hash, mtime, language.as_str(), size)?;
    Database::replace_symbols(&tx, file_id, &parsed.symbols)?;
    Database::replace_dependencies(&tx, file_id, &parsed.dependencies, &id_map)?;
    tx.commit()?;
    Ok(())
}

pub fn remove_file(root: &Path, db: &mut Database, rel_path: &str) -> CtxResult<()> {
    let _ = root;
    let tx = db.begin()?;
    Database::delete_file(&tx, rel_path)?;
    tx.commit()?;
    Ok(())
}
