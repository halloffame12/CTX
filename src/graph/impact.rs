//! Impact analysis: walk the inverted dependency graph from a changed symbol
//! or file, collecting affected files and symbols.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use crate::errors::CtxResult;
use crate::graph::database::{Database, SymbolRow};

#[derive(Debug, Clone, serde::Serialize)]
pub struct ImpactReport {
    pub target: String,
    /// When the target resolved to a symbol (not just a file), its name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_symbol: Option<String>,
    pub depth: u32,
    pub direct: Vec<ImpactedFile>,
    pub indirect: Vec<ImpactedFile>,
    pub tests: Vec<ImpactedFile>,
    /// Imports among the affected set that could not be mapped to a concrete
    /// file. Their ripple is unknowable statically, so they are surfaced
    /// explicitly instead of being silently treated as internal edges.
    pub unknown: Vec<UnknownDep>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct UnknownDep {
    pub source: String,
    pub dependency_type: String,
    pub source_raw: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ImpactedFile {
    pub path: String,
    pub distance: u32,
    pub symbols: Vec<SymbolRow>,
}

#[derive(Debug, Clone)]
pub struct Graph {
    /// file_id -> sorted set of file_ids that depend on it. A `BTreeSet` makes
    /// BFS iteration independent of the per-process hasher seed, so identical
    /// graphs always produce identical reports.
    dependents: BTreeMap<i64, BTreeSet<i64>>,
    /// file_id -> path
    paths: HashMap<i64, String>,
}

impl Graph {
    pub fn build(db: &Database) -> CtxResult<Graph> {
        let mut dependents: BTreeMap<i64, BTreeSet<i64>> = BTreeMap::new();
        let mut paths = HashMap::new();
        for file in db.all_files()? {
            paths.insert(file.id, file.path);
        }
        let mut stmt = db.conn().prepare(
            "SELECT source_file_id, target_file_id FROM dependencies WHERE target_file_id IS NOT NULL",
        )?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        for (source, target) in rows {
            dependents.entry(target).or_default().insert(source);
        }
        Ok(Graph { dependents, paths })
    }

    /// Files at each BFS distance from `start` (file id). Returns
    /// Vec of (file_id, distance).
    pub fn reachable(&self, start: i64, max_depth: u32) -> Vec<(i64, u32)> {
        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();
        let mut out = Vec::new();
        visited.insert(start);
        queue.push_back((start, 0u32));
        while let Some((node, dist)) = queue.pop_front() {
            if let Some(deps) = self.dependents.get(&node) {
                for &d in deps {
                    if visited.insert(d) {
                        let nd = dist + 1;
                        if nd <= max_depth {
                            out.push((d, nd));
                            queue.push_back((d, nd));
                        }
                    }
                }
            }
        }
        out
    }

    /// Total count of files reachable at any depth.
    pub fn reachable_counts(&self, start: i64, max_depth: u32) -> (Vec<(i64, u32)>, usize) {
        let all = self.reachable(start, max_depth);
        let count = all.len();
        (all, count)
    }
}

/// Segment-aware test-file detection. A file counts as a test when a path
/// segment is a test directory (`test`, `tests`, `__tests__`) or the basename
/// follows a conventional test pattern. Whole-segment matching avoids
/// substring false positives such as `src/testing.ts` or `contest.ts`.
pub fn is_test_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let segs: Vec<&str> = lower.split('/').collect();
    if segs
        .iter()
        .any(|s| *s == "test" || *s == "tests" || *s == "__tests__")
    {
        return true;
    }
    let base = segs.last().copied().unwrap_or(&lower);
    base.ends_with(".test.ts")
        || base.ends_with(".test.tsx")
        || base.ends_with(".test.js")
        || base.ends_with(".test.jsx")
        || base.ends_with(".spec.ts")
        || base.ends_with(".spec.js")
        || base.ends_with("_test.py")
        || base.ends_with("_test.go")
        || base.starts_with("test_")
}

/// Run impact analysis. `file_id` is the starting point; files are grouped by
/// BFS distance. Traversal is cycle-safe (each file is visited once) and
/// bounded by `depth`.
pub fn impact(
    db: &Database,
    target_path: &str,
    file_id: i64,
    target_symbol: Option<&str>,
    depth: u32,
) -> CtxResult<ImpactReport> {
    let graph = Graph::build(db)?;
    let reach = graph.reachable(file_id, depth);
    let mut direct = Vec::new();
    let mut indirect = Vec::new();
    let mut tests = Vec::new();

    for &(fid, dist) in &reach {
        let Some(path) = graph.paths.get(&fid) else {
            continue;
        };
        let path = path.clone();
        let symbols = db.symbols_for_file(fid).unwrap_or_default();
        let entry = ImpactReportEntry {
            path,
            distance: dist,
            symbols,
        };
        if is_test_file(&entry.path) {
            tests.push(entry);
        } else if dist == 1 {
            direct.push(entry);
        } else {
            indirect.push(entry);
        }
    }

    // Collect statically-unresolvable imports across the whole affected set
    // (target file + every reachable dependent). These edges can't be walked,
    // so their downstream impact is UNKNOWN by definition.
    let mut unknown: Vec<UnknownDep> = Vec::new();
    let mut seen_unknown: HashSet<(i64, i64)> = HashSet::new();
    let mut affected: Vec<i64> = vec![file_id];
    affected.extend(reach.iter().map(|(fid, _)| *fid));
    affected.sort_unstable();
    affected.dedup();
    for fid in affected {
        let Some(path) = graph.paths.get(&fid) else {
            continue;
        };
        for dep in db.dependencies_of(fid)? {
            if dep.target_file_id.is_some() {
                continue;
            }
            if !seen_unknown.insert((fid, dep.id)) {
                continue;
            }
            unknown.push(UnknownDep {
                source: path.clone(),
                dependency_type: dep.dependency_type,
                source_raw: dep.source_raw,
            });
        }
    }
    // Deterministic report order: (source, type, raw) keeps identical inputs
    // byte-identical across processes and hash seeds.
    unknown.sort_by(|a, b| {
        a.source
            .cmp(&b.source)
            .then(a.dependency_type.cmp(&b.dependency_type))
            .then(a.source_raw.cmp(&b.source_raw))
    });
    unknown.dedup_by(|a, b| {
        a.source == b.source
            && a.dependency_type == b.dependency_type
            && a.source_raw == b.source_raw
    });

    // The BFS itself is deterministic now, but path ordering is the contract
    // users and tests observe, so sort explicitly.
    for bucket in [&mut direct, &mut indirect, &mut tests] {
        bucket.sort_by(|a, b| a.distance.cmp(&b.distance).then(a.path.cmp(&b.path)));
    }

    Ok(ImpactReport {
        target: target_path.to_string(),
        target_symbol: target_symbol.map(str::to_string),
        depth,
        direct: direct
            .into_iter()
            .map(ImpactedFile::from)
            .collect::<Vec<_>>(),
        indirect: indirect
            .into_iter()
            .map(ImpactedFile::from)
            .collect::<Vec<_>>(),
        tests: tests.into_iter().map(ImpactedFile::from).collect(),
        unknown,
    })
}

#[derive(Debug, Clone, serde::Serialize)]
struct ImpactReportEntry {
    path: String,
    distance: u32,
    symbols: Vec<SymbolRow>,
}

impl From<ImpactReportEntry> for ImpactedFile {
    fn from(e: ImpactReportEntry) -> Self {
        ImpactedFile {
            path: e.path,
            distance: e.distance,
            symbols: e.symbols,
        }
    }
}

/// Resolve a target string (symbol or file path) to a file record. Returns
/// `(project-relative path, file id, resolved symbol name)`.
pub fn resolve_target(
    db: &Database,
    target: &str,
) -> CtxResult<Option<(String, i64, Option<String>)>> {
    // exact file match first
    if let Some(f) = db.file_by_path(target)? {
        return Ok(Some((target.to_string(), f.id, None)));
    }
    // file path via LIKE (partial)
    for f in db.files_like(target, 10)? {
        if f.path.contains(target) {
            return Ok(Some((f.path, f.id, None)));
        }
    }
    // symbol (bare name). Prefer a production definition over a test double
    // when several files define the same symbol; tests are only used when no
    // production definition exists.
    let mut symbol_fallback: Option<(String, i64, Option<String>)> = None;
    for row in db.symbols_by_name(target, 10)? {
        if row.name == target
            && let Some(file) = db.file_by_id(row.file_id)?
        {
            let hit = (file.path.clone(), file.id, Some(row.name));
            if !is_test_file(&file.path) {
                return Ok(Some(hit));
            }
            symbol_fallback.get_or_insert(hit);
        }
    }
    if let Some(hit) = symbol_fallback {
        return Ok(Some(hit));
    }
    // qualified symbol (Parent.member)
    if let Some((parent, member)) = target.split_once('.') {
        let mut qualified_fallback: Option<(String, i64, Option<String>)> = None;
        for row in db.symbols_by_parent_and_name(parent, member, 10)? {
            if let Some(file) = db.file_by_id(row.file_id)? {
                let hit = (file.path.clone(), file.id, Some(row.name));
                if !is_test_file(&file.path) {
                    return Ok(Some(hit));
                }
                qualified_fallback.get_or_insert(hit);
            }
        }
        if let Some(hit) = qualified_fallback {
            return Ok(Some(hit));
        }
    }
    Ok(None)
}
