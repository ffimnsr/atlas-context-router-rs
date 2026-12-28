//! Import-source resolution shared by call, import-edge, and heritage passes.
//!
//! Extracted from `call_resolution.rs` so that module stays below the 1,000 LOC
//! threshold while the Java call resolver grows.

use std::collections::HashSet;
use std::fs;

use camino::{Utf8Path, Utf8PathBuf};

use crate::package_resolution::ImportBinding;

#[derive(Default)]
pub(crate) struct ResolverConfig {
    tsconfigs: Vec<TsConfigEntry>,
    go_module: Option<String>,
    java_files: Vec<String>,
    pub(crate) reachability: crate::config::ReachabilityConfig,
}

struct TsConfigEntry {
    dir: Utf8PathBuf,
    config: TsConfig,
}

struct TsConfig {
    paths: Vec<TsPathAlias>,
}

struct TsPathAlias {
    pattern: String,
    targets: Vec<String>,
}

pub(crate) fn load_resolver_config(repo_root: &Utf8Path) -> ResolverConfig {
    load_resolver_config_for_languages(repo_root, true, true, true)
}

pub(crate) fn load_resolver_config_for_languages(
    repo_root: &Utf8Path,
    need_ts: bool,
    need_go: bool,
    need_java: bool,
) -> ResolverConfig {
    let reachability = crate::Config::load(&crate::paths::atlas_dir(repo_root.as_str()))
        .map(|config| config.reachability)
        .unwrap_or_default();
    ResolverConfig {
        tsconfigs: if need_ts {
            load_tsconfigs(repo_root)
        } else {
            Vec::new()
        },
        go_module: if need_go {
            load_go_module(repo_root)
        } else {
            None
        },
        java_files: if need_java {
            collect_java_files(repo_root)
        } else {
            Vec::new()
        },
        reachability,
    }
}

/// Repo-relative `.java` files, collected once per resolver config.
fn collect_java_files(repo_root: &Utf8Path) -> Vec<String> {
    fn walk(root: &Utf8Path, dir: &Utf8Path, out: &mut Vec<String>) {
        let Ok(entries) = fs::read_dir(root.join(dir).as_std_path()) else {
            return;
        };
        let mut children: Vec<String> = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                if matches!(
                    name.as_str(),
                    ".git" | ".atlas" | "target" | "node_modules" | "build" | "dist"
                ) {
                    continue;
                }
                let child = if dir.as_str().is_empty() {
                    Utf8PathBuf::from(name)
                } else {
                    dir.join(name)
                };
                children.push(child.to_string());
            } else if name.ends_with(".java") {
                let file = if dir.as_str().is_empty() {
                    Utf8PathBuf::from(name)
                } else {
                    dir.join(name)
                };
                out.push(file.to_string());
            }
        }
        children.sort();
        for child in children {
            walk(root, Utf8Path::new(&child), out);
        }
    }
    let mut files = Vec::new();
    walk(repo_root, Utf8Path::new(""), &mut files);
    files.sort();
    files.truncate(200_000);
    files
}

fn load_tsconfigs(repo_root: &Utf8Path) -> Vec<TsConfigEntry> {
    let mut entries = Vec::new();
    collect_tsconfigs(repo_root, Utf8Path::new(""), &mut entries);
    entries.sort_by(|left, right| {
        right
            .dir
            .components()
            .count()
            .cmp(&left.dir.components().count())
    });
    entries
}

fn collect_tsconfigs(repo_root: &Utf8Path, rel_dir: &Utf8Path, entries: &mut Vec<TsConfigEntry>) {
    let abs_dir = repo_root.join(rel_dir);
    let Ok(read_dir) = fs::read_dir(abs_dir.as_std_path()) else {
        return;
    };

    for entry in read_dir.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let child_rel = rel_dir.join(name.as_ref());

        if entry.file_type().ok().is_some_and(|kind| kind.is_dir()) {
            if matches!(name.as_ref(), ".git" | "target" | ".atlas") {
                continue;
            }
            collect_tsconfigs(repo_root, &child_rel, entries);
            continue;
        }

        if !matches!(name.as_ref(), "tsconfig.json" | "jsconfig.json") {
            continue;
        }

        if let Some(config) = parse_tsconfig(repo_root, &child_rel) {
            let dir_path = child_rel.parent().unwrap_or_else(|| Utf8Path::new(""));
            entries.push(TsConfigEntry {
                dir: dir_path.to_owned(),
                config,
            });
        }
    }
}

fn parse_tsconfig(repo_root: &Utf8Path, rel_path: &Utf8Path) -> Option<TsConfig> {
    let mut visited = HashSet::new();
    parse_tsconfig_recursive(repo_root, rel_path, &mut visited)
}

fn parse_tsconfig_recursive(
    repo_root: &Utf8Path,
    rel_path: &Utf8Path,
    visited: &mut HashSet<String>,
) -> Option<TsConfig> {
    let normalized = normalize_relative_path(rel_path.to_owned());
    if !visited.insert(normalized.to_string()) {
        return None;
    }

    let contents = fs::read_to_string(repo_root.join(&normalized).as_std_path()).ok()?;
    let value = serde_json::from_str::<serde_json::Value>(&contents).ok()?;
    let config_dir = normalized.parent().unwrap_or_else(|| Utf8Path::new(""));

    let mut config = value
        .get("extends")
        .and_then(|extends| extends.as_str())
        .and_then(|extends| resolve_tsconfig_extends_path(repo_root, &normalized, extends))
        .and_then(|parent_path| parse_tsconfig_recursive(repo_root, &parent_path, visited))
        .unwrap_or_else(|| TsConfig { paths: Vec::new() });

    let options = value
        .get("compilerOptions")
        .and_then(|compiler_options| compiler_options.as_object());

    let base_url = options
        .and_then(|compiler_options| compiler_options.get("baseUrl"))
        .and_then(|base_url| base_url.as_str())
        .map(|base_url| normalize_relative_path(config_dir.join(base_url)));

    if let Some(paths_obj) = options
        .and_then(|compiler_options| compiler_options.get("paths"))
        .and_then(|paths| paths.as_object())
    {
        let mut paths = Vec::new();
        for (pattern, replacements) in paths_obj {
            let Some(items) = replacements.as_array() else {
                continue;
            };
            let targets: Vec<String> = items
                .iter()
                .filter_map(|item| item.as_str())
                .flat_map(|item| resolve_ts_path_targets(config_dir, base_url.as_deref(), item))
                .collect();
            if !targets.is_empty() {
                paths.push(TsPathAlias {
                    pattern: pattern.clone(),
                    targets,
                });
            }
        }
        if !paths.is_empty() {
            config.paths = paths;
        }
    }

    (!config.paths.is_empty()).then_some(config)
}

fn resolve_ts_path_targets(
    config_dir: &Utf8Path,
    base_url: Option<&Utf8Path>,
    item: &str,
) -> Vec<String> {
    let mut targets = Vec::new();

    let direct = normalize_relative_path(config_dir.join(item)).to_string();
    targets.push(direct);

    if let Some(base_url) = base_url {
        let legacy = normalize_relative_path(base_url.join(item)).to_string();
        if !targets.contains(&legacy) {
            targets.push(legacy);
        }
    }

    targets
}

fn resolve_tsconfig_extends_path(
    repo_root: &Utf8Path,
    current_path: &Utf8Path,
    extends: &str,
) -> Option<Utf8PathBuf> {
    if extends.is_empty() {
        return None;
    }

    if extends.starts_with('.') || extends.starts_with('/') {
        let current_dir = current_path.parent().unwrap_or_else(|| Utf8Path::new(""));
        let mut candidate = normalize_relative_path(current_dir.join(extends));
        if candidate.extension().is_none() {
            candidate.set_extension("json");
        }
        return Some(candidate);
    }

    let current_dir = current_path.parent().unwrap_or_else(|| Utf8Path::new(""));
    for ancestor in current_dir
        .ancestors()
        .chain(std::iter::once(Utf8Path::new("")))
    {
        let node_modules_dir = if ancestor.as_str().is_empty() {
            Utf8PathBuf::from("node_modules")
        } else {
            ancestor.join("node_modules")
        };
        for mut candidate in package_tsconfig_candidates(&node_modules_dir, extends) {
            candidate = normalize_relative_path(candidate);
            if repo_root.join(&candidate).exists() {
                return Some(candidate);
            }
        }
    }

    None
}

fn load_go_module(repo_root: &Utf8Path) -> Option<String> {
    let path = repo_root.join("go.mod");
    let contents = fs::read_to_string(path.as_std_path()).ok()?;
    contents.lines().find_map(|line| {
        line.trim()
            .strip_prefix("module ")
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    })
}

pub(crate) fn resolve_import_files(
    config: &ResolverConfig,
    repo_root: &Utf8Path,
    path: &str,
    language: &str,
    binding: &ImportBinding,
) -> Option<HashSet<String>> {
    match language {
        "javascript" | "typescript" => {
            resolve_js_ts_import_files(config, repo_root, path, language, &binding.source)
        }
        "python" => resolve_python_import_files(repo_root, path, binding),
        "go" => resolve_go_import_files(config, repo_root, binding),
        "java" => resolve_java_import_files(config, binding),
        _ => None,
    }
}

fn resolve_java_import_files(
    config: &ResolverConfig,
    binding: &ImportBinding,
) -> Option<HashSet<String>> {
    if binding.kind == "wildcard" || binding.source.is_empty() {
        return None;
    }
    let parts: Vec<&str> = binding
        .source
        .split('.')
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }
    // Match the full package path from the first segment. Dropping leading
    // package segments would bind `java.util.Objects` to any repo `Objects.java`
    // and `java.util.function.Function` to a same-named repo type.
    let suffix = format!("{}.java", parts.join("/"));
    let nested = format!("/{suffix}");
    let matches: Vec<&String> = config
        .java_files
        .iter()
        .filter(|candidate| candidate.as_str() == suffix || candidate.ends_with(&nested))
        .collect();
    if matches.len() == 1 {
        return Some(HashSet::from([matches[0].clone()]));
    }
    if matches.len() > 1 {
        // Multiple source trees can carry the same package path (GWT
        // supersource, Android forks). Pick the shortest path, then the
        // lexicographically smallest, so the choice stays deterministic.
        let mut sorted = matches;
        sorted.sort_by_key(|path| (path.len(), (*path).clone()));
        return Some(HashSet::from([sorted[0].clone()]));
    }
    // Nested type `a.b.C.D` lives in `a/b/C.java`.
    for end in (1..parts.len()).rev() {
        let suffix = format!("{}.java", parts[..end].join("/"));
        let nested = format!("/{suffix}");
        let matches: Vec<&String> = config
            .java_files
            .iter()
            .filter(|candidate| candidate.as_str() == suffix || candidate.ends_with(&nested))
            .collect();
        if !matches.is_empty() {
            let mut sorted = matches;
            sorted.sort_by_key(|path| (path.len(), (*path).clone()));
            return Some(HashSet::from([sorted[0].clone()]));
        }
    }
    None
}

fn resolve_js_ts_import_files(
    config: &ResolverConfig,
    repo_root: &Utf8Path,
    path: &str,
    language: &str,
    source: &str,
) -> Option<HashSet<String>> {
    if !source.starts_with('.') {
        return resolve_tsconfig_import_files(
            find_nearest_tsconfig(&config.tsconfigs, path)?,
            repo_root,
            source,
            language,
        );
    }
    let current_dir = Utf8Path::new(path).parent()?;
    let base = current_dir.join(source);
    existing_repo_paths(repo_root, js_ts_candidates_for_base(&base, language))
}

fn resolve_python_import_files(
    repo_root: &Utf8Path,
    path: &str,
    binding: &ImportBinding,
) -> Option<HashSet<String>> {
    let current_dir = Utf8Path::new(path)
        .parent()
        .unwrap_or_else(|| Utf8Path::new(""));
    let base_dir = if binding.relative_level == 0 {
        Utf8PathBuf::new()
    } else {
        let mut base = current_dir.to_owned();
        for _ in 1..binding.relative_level {
            base.pop();
        }
        base
    };

    let candidates =
        python_import_candidates(&base_dir, &binding.source, binding.imported.as_deref());
    existing_repo_paths(repo_root, candidates)
}

fn resolve_go_import_files(
    config: &ResolverConfig,
    repo_root: &Utf8Path,
    binding: &ImportBinding,
) -> Option<HashSet<String>> {
    let module_path = config.go_module.as_deref()?;
    let suffix = if binding.source == module_path {
        ""
    } else {
        binding.source.strip_prefix(&format!("{module_path}/"))?
    };

    let dir = if suffix.is_empty() {
        Utf8PathBuf::new()
    } else {
        Utf8PathBuf::from(suffix)
    };
    let abs_dir = repo_root.join(&dir);
    if !abs_dir.is_dir() {
        return None;
    }

    let mut files = HashSet::new();
    for entry in fs::read_dir(abs_dir.as_std_path()).ok()? {
        let entry = entry.ok()?;
        let candidate = dir.join(entry.file_name().to_string_lossy().as_ref());
        if candidate.extension() == Some("go") {
            files.insert(candidate.to_string());
        }
    }

    if files.is_empty() { None } else { Some(files) }
}

fn resolve_tsconfig_import_files(
    config: &TsConfig,
    repo_root: &Utf8Path,
    source: &str,
    language: &str,
) -> Option<HashSet<String>> {
    let mut candidates = Vec::new();

    for alias in &config.paths {
        let Some(wildcard) = match_alias_pattern(&alias.pattern, source) else {
            continue;
        };
        for target in &alias.targets {
            let replaced = apply_alias_target(target, wildcard);
            candidates.extend(js_ts_candidates_for_base(
                Utf8Path::new(&replaced),
                language,
            ));
        }
    }

    existing_repo_paths(repo_root, candidates)
}

fn find_nearest_tsconfig<'a>(entries: &'a [TsConfigEntry], path: &str) -> Option<&'a TsConfig> {
    let current_dir = Utf8Path::new(path)
        .parent()
        .unwrap_or_else(|| Utf8Path::new(""));
    entries
        .iter()
        .find(|entry| current_dir.starts_with(&entry.dir))
        .map(|entry| &entry.config)
}

fn js_ts_candidates_for_base(base: &Utf8Path, language: &str) -> Vec<Utf8PathBuf> {
    if let Some(extension) = base.extension()
        && candidate_extensions(language).contains(&extension)
    {
        return vec![base.to_owned()];
    }

    let mut candidates = Vec::new();
    if base.extension().is_some() {
        // A dotted basename such as `upload-batch.constants` is not an
        // extension; try the literal path first, then the real extensions.
        candidates.push(base.to_owned());
        for ext in candidate_extensions(language) {
            candidates.push(Utf8PathBuf::from(format!("{base}.{ext}")));
        }
        return candidates;
    }
    for ext in candidate_extensions(language) {
        candidates.push(Utf8PathBuf::from(format!("{base}.{ext}")));
        candidates.push(base.join(format!("index.{ext}")));
    }
    candidates
}

fn candidate_extensions(language: &str) -> &'static [&'static str] {
    if language == "typescript" {
        &["ts", "tsx", "js", "jsx", "mjs", "cjs"]
    } else {
        &["js", "jsx", "mjs", "cjs", "ts", "tsx"]
    }
}

fn python_import_candidates(
    base_dir: &Utf8Path,
    source: &str,
    imported: Option<&str>,
) -> Vec<Utf8PathBuf> {
    let normalized_source = source.trim_start_matches('.');
    let mut candidates = Vec::new();
    if normalized_source.is_empty() {
        candidates.push(base_dir.join("__init__.py"));
        if let Some(name) = imported {
            let module_path = name.replace('.', "/");
            candidates.push(base_dir.join(format!("{module_path}.py")));
            candidates.push(base_dir.join(format!("{module_path}/__init__.py")));
        }
        return candidates;
    }

    let module_path = normalized_source.replace('.', "/");
    candidates.push(base_dir.join(format!("{module_path}.py")));
    candidates.push(base_dir.join(format!("{module_path}/__init__.py")));
    candidates.push(base_dir.join(format!("{module_path}/__init__.py")));
    if let Some(imported_name) = imported
        && !matches!(imported_name, "" | "*")
    {
        let imported_module_path = imported_name.replace('.', "/");
        candidates.push(base_dir.join(format!("{module_path}/__init__.py")));
        candidates.push(base_dir.join(format!("{module_path}/{imported_module_path}.py")));
        candidates.push(base_dir.join(format!("{module_path}/{imported_module_path}/__init__.py")));
    }
    candidates
}

fn match_alias_pattern<'a>(pattern: &'a str, source: &'a str) -> Option<&'a str> {
    if let Some((prefix, suffix)) = pattern.split_once('*') {
        if source.starts_with(prefix)
            && source.ends_with(suffix)
            && source.len() >= prefix.len() + suffix.len()
        {
            return Some(&source[prefix.len()..source.len() - suffix.len()]);
        }
        return None;
    }

    (pattern == source).then_some("")
}

fn apply_alias_target(target: &str, wildcard: &str) -> String {
    if let Some((prefix, suffix)) = target.split_once('*') {
        return format!("{prefix}{wildcard}{suffix}");
    }
    target.to_owned()
}

fn existing_repo_paths(
    repo_root: &Utf8Path,
    candidates: Vec<Utf8PathBuf>,
) -> Option<HashSet<String>> {
    let mut paths = HashSet::new();
    for candidate in candidates {
        let normalized = normalize_relative_path(candidate);
        if repo_root.join(&normalized).exists() {
            paths.insert(normalized.to_string());
        }
    }
    if paths.is_empty() { None } else { Some(paths) }
}

fn package_tsconfig_candidates(base_dir: &Utf8Path, extends: &str) -> Vec<Utf8PathBuf> {
    let mut candidates = Vec::new();
    let base = base_dir.join(extends);
    candidates.push(base.clone());
    if base.extension().is_none() {
        candidates.push(Utf8PathBuf::from(format!("{base}.json")));
    }
    candidates.push(base.join("tsconfig.json"));
    candidates
}

/// Follow Python `__init__.py` re-exports for a symbol, bounded to depth 3.
///
/// Python re-exports are ordinary `from .x import name` statements, so the
/// candidate file set is expanded through its own import bindings until the
/// symbol's defining module is reached. Ambiguity is reported as multiple
/// options; the caller's uniqueness check decides.
pub(crate) fn follow_python_reexports(
    config: &ResolverConfig,
    repo_root: &Utf8Path,
    files: &HashSet<String>,
    imported_name: &str,
    depth: usize,
    visited: &mut HashSet<(String, String)>,
) -> Vec<(HashSet<String>, String)> {
    if depth >= 3 {
        return Vec::new();
    }
    let mut results = Vec::new();
    let mut sorted: Vec<&String> = files.iter().collect();
    sorted.sort();
    for file in sorted {
        if !visited.insert((file.clone(), imported_name.to_owned())) {
            continue;
        }
        let Ok(source) = fs::read_to_string(repo_root.join(file).as_std_path()) else {
            continue;
        };
        for (module, local, imported, relative_level) in python_reexport_bindings(&source) {
            if local != imported_name && local != "*" {
                continue;
            }
            let next_name = if local == "*" {
                imported_name.to_owned()
            } else {
                imported
            };
            let binding = ImportBinding {
                source: module,
                local,
                imported: Some(next_name.clone()),
                kind: "from".to_owned(),
                relative_level,
                reexport: true,
            };
            let Some(next_files) =
                resolve_import_files(config, repo_root, file, "python", &binding)
            else {
                continue;
            };
            results.push((next_files.clone(), next_name.clone()));
            results.extend(follow_python_reexports(
                config,
                repo_root,
                &next_files,
                &next_name,
                depth + 1,
                visited,
            ));
        }
    }
    results
}

/// Parse Python import statements into `(module, local, imported, level)`.
///
/// Only what re-export following needs: parenthesised multi-line imports are
/// joined first, aliases are resolved, and wildcard names keep local `*`.
fn python_reexport_bindings(source: &str) -> Vec<(String, String, String, usize)> {
    let mut bindings = Vec::new();
    for statement in python_import_statements(source) {
        let Some(rest) = statement.strip_prefix("from ") else {
            continue;
        };
        let Some((module_part, names_part)) = rest.split_once(" import ") else {
            continue;
        };
        let module_part = module_part.trim();
        let relative_level = module_part.chars().take_while(|ch| *ch == '.').count();
        let module = module_part.trim_start_matches('.').to_owned();
        if module.is_empty() {
            continue;
        }
        let names_part = names_part
            .trim()
            .trim_start_matches('(')
            .trim_end_matches(')')
            .trim();
        for spec in names_part
            .split(',')
            .map(str::trim)
            .filter(|spec| !spec.is_empty())
        {
            let spec = spec.split('#').next().unwrap_or(spec).trim();
            let (imported, local) = if let Some((left, right)) = spec.split_once(" as ") {
                (left.trim().to_owned(), right.trim().to_owned())
            } else {
                (spec.to_owned(), spec.to_owned())
            };
            if imported.is_empty() || local.is_empty() {
                continue;
            }
            bindings.push((module.clone(), local, imported, relative_level));
        }
    }
    bindings
}

fn python_import_statements(source: &str) -> Vec<String> {
    let mut statements = Vec::new();
    let mut current: Option<String> = None;
    for line in source.lines() {
        // Trailing comments (`from x import (  # isort:skip`) must not become
        // the first name of the statement or the whole import is lost.
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.is_empty() {
            continue;
        }
        match current.as_mut() {
            None => {
                if !(trimmed.starts_with("from ") || trimmed.starts_with("import ")) {
                    continue;
                }
                current = Some(trimmed.to_owned());
            }
            Some(statement) => {
                statement.push(' ');
                statement.push_str(trimmed);
            }
        }
        let open = current
            .as_deref()
            .map(|statement| {
                statement.chars().fold(0i32, |depth, ch| {
                    depth + i32::from(ch == '(') - i32::from(ch == ')')
                })
            })
            .unwrap_or(0);
        if open <= 0
            && let Some(statement) = current.take()
        {
            statements.push(statement);
        }
    }
    if let Some(statement) = current {
        statements.push(statement);
    }
    statements
}

pub(crate) fn follow_js_ts_reexports(
    config: &ResolverConfig,
    repo_root: &Utf8Path,
    language: &str,
    files: &HashSet<String>,
    imported_name: &str,
    depth: usize,
    visited: &mut HashSet<(String, String)>,
) -> Vec<(HashSet<String>, String)> {
    if depth >= 4 {
        return Vec::new();
    }

    let mut results = Vec::new();
    for file in files {
        if !visited.insert((file.clone(), imported_name.to_owned())) {
            continue;
        }
        let abs_path = repo_root.join(file);
        let Ok(source) = fs::read_to_string(abs_path.as_std_path()) else {
            continue;
        };
        for (reexport_source, next_name) in js_ts_reexports_for_symbol(&source, imported_name) {
            let binding = ImportBinding {
                source: reexport_source,
                local: next_name.clone(),
                imported: Some(next_name.clone()),
                kind: "named".to_owned(),
                relative_level: 0,
                reexport: true,
            };
            let Some(next_files) =
                resolve_import_files(config, repo_root, file, language, &binding)
            else {
                continue;
            };
            results.push((next_files.clone(), next_name.clone()));
            results.extend(follow_js_ts_reexports(
                config,
                repo_root,
                language,
                &next_files,
                &next_name,
                depth + 1,
                visited,
            ));
        }
    }
    results
}

fn js_ts_reexports_for_symbol(source: &str, symbol: &str) -> Vec<(String, String)> {
    let mut results = Vec::new();
    for line in source.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with("export ") || !trimmed.contains(" from ") {
            continue;
        }
        let Some(module_source) = quoted_module_source(trimmed) else {
            continue;
        };

        if trimmed.starts_with("export * from ") {
            results.push((module_source.to_owned(), symbol.to_owned()));
            continue;
        }

        let Some(open) = trimmed.find('{') else {
            continue;
        };
        let Some(close) = trimmed[open + 1..].find('}') else {
            continue;
        };
        let clause = &trimmed[open + 1..open + 1 + close];
        for spec in clause
            .split(',')
            .map(str::trim)
            .filter(|spec| !spec.is_empty())
        {
            let (local, exported) = if let Some((left, right)) = spec.split_once(" as ") {
                (left.trim(), right.trim())
            } else {
                (spec, spec)
            };
            if exported == symbol {
                results.push((module_source.to_owned(), local.to_owned()));
            }
        }
    }
    results
}

fn quoted_module_source(input: &str) -> Option<&str> {
    let start = input.find(['"', '\''])?;
    let quote = input.as_bytes()[start] as char;
    let rest = &input[start + 1..];
    let end = rest.find(quote)?;
    Some(&rest[..end])
}

fn normalize_relative_path(path: Utf8PathBuf) -> Utf8PathBuf {
    let mut normalized = Utf8PathBuf::new();
    for component in path.components() {
        match component.as_str() {
            "." => {}
            ".." => {
                normalized.pop();
            }
            part => normalized.push(part),
        }
    }
    normalized
}
