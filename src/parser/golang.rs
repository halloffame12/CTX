use std::path::Path;

use tree_sitter::{Node, Tree};

use crate::errors::{CtxError, CtxResult};
use crate::lang::LanguageId;
use crate::parser::resolve::resolve_import;
use crate::parser::traits::{
    Dependency, DependencyType, ParsedFile, ResolvedDependency, Symbol, SymbolKind,
};
use crate::parser::util::{header_signature, make_symbol, node_text, short_text};

pub struct GoParser {
    /// Value of `module` in go.mod at index time; None when absent.
    pub module_path: Option<String>,
}

impl Default for GoParser {
    fn default() -> Self {
        Self::new()
    }
}

impl GoParser {
    pub fn new() -> Self {
        Self { module_path: None }
    }

    pub fn detect(root: &Path) -> Self {
        let module_path = read_go_module(root);
        Self { module_path }
    }

    fn language(&self) -> tree_sitter::Language {
        tree_sitter_go::LANGUAGE.into()
    }

    fn parse_tree(&self, source: &str) -> CtxResult<Tree> {
        let mut parser = tree_sitter::Parser::new();
        let lang = self.language();
        parser
            .set_language(&lang)
            .map_err(|e| CtxError::Other(format!("failed to set Go language: {e}")))?;
        parser
            .parse(source, None)
            .ok_or_else(|| CtxError::Parse("go".into(), "no tree produced".into()))
    }

    fn resolve_go_import(&self, root: &Path, path: &str) -> ResolvedDependency {
        let path = path.trim();
        if path.is_empty() {
            return ResolvedDependency::Unresolved(String::new());
        }
        if path.starts_with("./") || path.starts_with("../") {
            return resolve_import(root, "", path);
        }
        if let Some(module) = &self.module_path {
            if path == module.as_str() {
                // importing the package that lives at module root
                if let Some(rel) = go_internal_file(root, "") {
                    return ResolvedDependency::Internal(rel);
                }
            }
            if let Some(rest) = path.strip_prefix(&format!("{module}/")) {
                if let Some(rel) = go_internal_file(root, rest) {
                    return ResolvedDependency::Internal(rel);
                }
                return ResolvedDependency::Unresolved(path.to_string());
            }
        }
        ResolvedDependency::External(path.to_string())
    }
}

/// Map an import path suffix to a concrete .go file in the project.
fn go_internal_file(root: &Path, rest: &str) -> Option<String> {
    if rest.is_empty() {
        return None;
    }
    let mut cands: Vec<String> = Vec::new();
    if let Some((dir, file)) = rest.rsplit_once('/') {
        cands.push(format!("{dir}/{file}.go"));
        cands.push(rest.to_string());
    } else {
        cands.push(format!("{rest}.go"));
        cands.push(rest.to_string());
    }
    for c in &cands {
        let p = root.join(c);
        if p.is_file() {
            return Some(crate::parser::resolve::normalize_rel(c));
        }
    }
    // the path may point to a package directory
    let dir = root.join(rest);
    if dir.is_dir()
        && let Ok(read) = std::fs::read_dir(&dir)
    {
        let mut files: Vec<std::path::PathBuf> = read
            .flatten()
            .map(|entry| entry.path())
            .filter(|p| p.extension().map(|e| e == "go").unwrap_or(false))
            .collect();
        // `read_dir` order is filesystem-dependent; sort so the same package
        // always resolves to the same representative file.
        files.sort();
        if let Some(p) = files
            .iter()
            .find(|p| !p.to_string_lossy().ends_with("_test.go"))
            .or_else(|| files.first())
        {
            let rel = p
                .strip_prefix(root)
                .map(|q| q.to_string_lossy().to_string())
                .unwrap_or_default();
            return Some(crate::parser::resolve::normalize_rel(&rel));
        }
    }
    None
}

fn read_go_module(root: &Path) -> Option<String> {
    let content = std::fs::read_to_string(root.join("go.mod")).ok()?;
    content.lines().find_map(|l| {
        let l = l.trim();
        l.strip_prefix("module ").map(|m| m.trim().to_string())
    })
}

impl super::traits::LanguageParser for GoParser {
    fn language(&self) -> LanguageId {
        LanguageId::Go
    }

    fn parse(&self, source: &str, current_rel: &str, root: &Path) -> CtxResult<ParsedFile> {
        let tree = self.parse_tree(source)?;
        let root_node = tree.root_node();
        let has_errors = crate::parser::util::has_errors(&root_node);
        let mut symbols = Vec::new();
        self.collect(&root_node, source, &mut symbols);
        let dependencies = self.extract_dependencies(&tree, source, current_rel, root)?;
        Ok(ParsedFile {
            language: LanguageId::Go,
            symbols,
            dependencies,
            has_errors,
        })
    }

    fn extract_symbols(&self, tree: &Tree, source: &str) -> CtxResult<Vec<Symbol>> {
        let root = tree.root_node();
        let mut out = Vec::new();
        self.collect(&root, source, &mut out);
        Ok(out)
    }

    fn extract_dependencies(
        &self,
        tree: &Tree,
        source: &str,
        current_rel: &str,
        root: &Path,
    ) -> CtxResult<Vec<Dependency>> {
        let mut out: Vec<Dependency> = Vec::new();
        let root_node = tree.root_node();
        crate::parser::util::walk(&root_node, &mut |n| {
            if n.kind() != "import_spec" {
                return;
            }
            // `import alias "path"` stores the alias in the `name` field and
            // the import string in the `path` field. Reading named_child(0)
            // would read the alias instead of the path.
            let path_node = n.child_by_field_name("path").or_else(|| n.named_child(0));
            let Some(path_node) = path_node else {
                return;
            };
            let path = node_text(&path_node, source.as_bytes())
                .trim()
                .trim_matches('"')
                .trim_matches('`')
                .to_string();
            if path.is_empty() || path == "C" {
                return;
            }
            let resolved = self.resolve_go_import(root, &path);
            out.push(Dependency {
                imported_symbol: None,
                dependency_type: DependencyType::GoImport,
                source_raw: path.clone(),
                resolved,
            });
        });
        let _ = current_rel;
        Ok(out)
    }

    fn skeleton(&self, source: &str, _current_rel: &str) -> CtxResult<String> {
        let lang = self.language();
        Ok(crate::parser::util::skeleton_brace_wrapped(
            source,
            &lang,
            &["function_declaration", "method_declaration", "func_literal"],
            " /* ... implementation hidden ... */ ",
        ))
    }
}

impl GoParser {
    fn collect(&self, node: &Node, source: &str, out: &mut Vec<Symbol>) {
        match node.kind() {
            "source_file" => {
                for i in 0..node.named_child_count() as u32 {
                    if let Some(c) = node.named_child(i) {
                        self.collect(&c, source, out);
                    }
                }
            }
            "function_declaration" => {
                if let Some(name) = node.child_by_field_name("name") {
                    let text = node_text(&name, source.as_bytes());
                    out.push(make_symbol(
                        &text,
                        SymbolKind::Function,
                        node,
                        source.as_bytes(),
                        signature_text(node, source),
                        None,
                        crate::parser::resolve::go_exported(&text),
                        None,
                    ));
                }
            }
            "method_declaration" => {
                if let Some(name) = node.child_by_field_name("name") {
                    let text = node_text(&name, source.as_bytes());
                    out.push(make_symbol(
                        &text,
                        SymbolKind::Method,
                        node,
                        source.as_bytes(),
                        signature_text(node, source),
                        receiver_type_name(node, source),
                        crate::parser::resolve::go_exported(&text),
                        None,
                    ));
                }
            }
            "type_declaration" => {
                for i in 0..node.named_child_count() as u32 {
                    if let Some(c) = node.named_child(i) {
                        match c.kind() {
                            "type_spec" => {
                                if let Some(name) = c.child_by_field_name("name") {
                                    let text = node_text(&name, source.as_bytes());
                                    let kind = match c.child_by_field_name("type").map(|t| t.kind())
                                    {
                                        Some("struct_type") => SymbolKind::Struct,
                                        Some("interface_type") => SymbolKind::Interface,
                                        _ => SymbolKind::Type,
                                    };
                                    out.push(make_symbol(
                                        &text,
                                        kind,
                                        &c,
                                        source.as_bytes(),
                                        short_text(&c, source.as_bytes()),
                                        None,
                                        crate::parser::resolve::go_exported(&text),
                                        None,
                                    ));
                                    if kind == SymbolKind::Struct {
                                        self.collect_struct_fields(&c, source, out, &text);
                                    }
                                }
                            }
                            "type_alias" => {
                                if let Some(name) = c.child_by_field_name("name") {
                                    let text = node_text(&name, source.as_bytes());
                                    out.push(make_symbol(
                                        &text,
                                        SymbolKind::Type,
                                        &c,
                                        source.as_bytes(),
                                        short_text(&c, source.as_bytes()),
                                        None,
                                        crate::parser::resolve::go_exported(&text),
                                        None,
                                    ));
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            "const_declaration" | "var_declaration" => {
                let is_const = node.kind() == "const_declaration";
                self.collect_specs(node, source, out, is_const);
            }
            _ => {}
        }
    }

    fn collect_specs(&self, node: &Node, source: &str, out: &mut Vec<Symbol>, is_const: bool) {
        for i in 0..node.named_child_count() as u32 {
            let Some(c) = node.named_child(i) else {
                continue;
            };
            if c.kind() != "const_spec" && c.kind() != "var_spec" {
                continue;
            }
            for i in 0..c.named_child_count() as u32 {
                let Some(name) = c.named_child(i) else {
                    continue;
                };
                // Only the declared names (`identifier`) are symbols. The
                // optional type annotation is a `type_identifier` node; the
                // value expression may nest other identifiers too, so never
                // treat those as new symbols.
                if name.kind() != "identifier" {
                    continue;
                }
                let text = node_text(&name, source.as_bytes());
                out.push(make_symbol(
                    &text,
                    if is_const {
                        SymbolKind::Constant
                    } else {
                        SymbolKind::Variable
                    },
                    &c,
                    source.as_bytes(),
                    short_text(&c, source.as_bytes()),
                    None,
                    crate::parser::resolve::go_exported(&text),
                    None,
                ));
            }
        }
    }
}

fn signature_text(node: &Node, source: &str) -> String {
    let end = node
        .child_by_field_name("body")
        .map(|b| b.start_byte())
        .unwrap_or_else(|| node.end_byte());
    header_signature(node, source.as_bytes(), end)
}

/// Register the fields of a struct as `Field` symbols whose parent is the
/// struct name.
impl GoParser {
    fn collect_struct_fields(
        &self,
        type_spec: &Node,
        source: &str,
        out: &mut Vec<Symbol>,
        struct_name: &str,
    ) {
        let Some(struct_type) = type_spec.child_by_field_name("type") else {
            return;
        };
        // The field_declaration_list is nested inside struct_type; locate it
        // either via the `body` field or as a direct named child.
        let field_list = struct_type
            .child_by_field_name("body")
            .filter(|n| n.kind() == "field_declaration_list")
            .or_else(|| {
                (0..struct_type.named_child_count() as u32)
                    .find_map(|i| struct_type.named_child(i))
                    .filter(|n| n.kind() == "field_declaration_list")
            });
        let Some(field_list) = field_list else {
            return;
        };
        for i in 0..field_list.named_child_count() as u32 {
            let Some(f) = field_list.named_child(i) else {
                continue;
            };
            if f.kind() != "field_declaration" {
                continue;
            }
            let Some(name) = f.child_by_field_name("name") else {
                continue;
            };
            let text = node_text(&name, source.as_bytes());
            if text.is_empty() {
                continue;
            }
            out.push(make_symbol(
                &text,
                SymbolKind::Field,
                &f,
                source.as_bytes(),
                short_text(&f, source.as_bytes()),
                Some(struct_name.to_string()),
                crate::parser::resolve::go_exported(&text),
                None,
            ));
        }
    }
}

/// Extract the base type name of a method receiver, e.g. `*User` -> `User`,
/// `pkg.User` -> `User`.
fn receiver_type_name(node: &Node, source: &str) -> Option<String> {
    let recv = node.child_by_field_name("receiver")?;
    for i in 0..recv.named_child_count() as u32 {
        let Some(p) = recv.named_child(i) else {
            continue;
        };
        if p.kind() != "parameter_declaration" {
            continue;
        }
        let Some(ty) = p.child_by_field_name("type") else {
            continue;
        };
        let base = base_type_node(&ty);
        let text = node_text(&base, source.as_bytes());
        let name = text.rsplit('.').next().unwrap_or(&text).to_string();
        if !name.is_empty() {
            return Some(name);
        }
    }
    None
}

fn base_type_node<'t>(node: &Node<'t>) -> Node<'t> {
    match node.kind() {
        "pointer_type" | "array_type" => node.named_child(0).unwrap_or(*node),
        _ => *node,
    }
}

#[cfg(test)]
mod tests {
    use super::super::{LanguageId, parse_source};
    use std::fs;

    #[test]
    fn aliased_import_resolves_to_path_field() {
        let root = std::env::temp_dir().join(format!(
            "ctx_go_alias_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("pkg")).unwrap();
        fs::write(
            root.join("pkg/util.go"),
            "package pkg\n\nfunc Helper() {}\n",
        )
        .unwrap();
        let src = "package main\n\nimport (\n    p \"demo/pkg\"\n)\n\nfunc main() { p.Helper() }\n";
        let parsed = parse_source(LanguageId::Go, src, "main.go", &root).unwrap();
        assert!(
            parsed
                .dependencies
                .iter()
                .any(|d| d.source_raw == "demo/pkg"),
            "dependencies: {:?}",
            parsed.dependencies
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn deterministic_package_file_selection() {
        let root = std::env::temp_dir().join(format!(
            "ctx_go_pkg_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("pkg")).unwrap();
        fs::write(root.join("pkg/z_test.go"), "package pkg\n").unwrap();
        fs::write(root.join("pkg/a.go"), "package pkg\n").unwrap();
        let got = super::go_internal_file(&root, "pkg").unwrap();
        assert!(got.ends_with("a.go"), "got {got}");
        let _ = fs::remove_dir_all(&root);
    }
}
