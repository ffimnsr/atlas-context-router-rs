use anyhow::{Context, Result};
use atlas_adapters::{AdapterHooks, CliAdapter};
use atlas_core::GraphToolRequirement;
use atlas_docs::{
    CommunityInput, CoverageInput, DocsExportFormat, DocsExportScope, DocsView, ExportRequest,
    export_diagram, generate_architecture_report, generate_docs, generate_wiki,
    load_docs_context_with_timestamp,
};
use atlas_repo::stable_repo_id;
use atlas_store_sqlite::Store;
use camino::{Utf8Path, Utf8PathBuf};

use crate::cli::{Cli, Command, DocsCommand, DocsFormat};

use super::{
    check_graph_readiness, db_path, derive_graph_readiness, derive_graph_readiness_open_failed,
    readiness_overrides, resolve_repo,
};

/// Maximum diagram size embedded by `atlas docs generate --include-diagrams`.
const EMBEDDED_DIAGRAM_MAX_NODES: usize = 200;
const EMBEDDED_DIAGRAM_MAX_EDGES: usize = 400;

pub fn run_docs(cli: &Cli) -> Result<()> {
    let repo = resolve_repo(cli)?;
    let command_label = match &cli.command {
        Command::Docs { subcommand, .. } => match subcommand {
            DocsCommand::Generate { .. } => "docs:generate",
            DocsCommand::Report { .. } => "docs:report",
            DocsCommand::Wiki { .. } => "docs:wiki",
            DocsCommand::Export { .. } => "docs:export",
        },
        _ => "docs",
    };
    let mut adapter = CliAdapter::open(&repo);
    if let Some(ref mut active) = adapter {
        active.before_command(command_label);
    }

    let result = (|| -> Result<()> {
        let db_path = db_path(cli, &repo);
        let (allow_stale, allow_partial) = match &cli.command {
            Command::Docs {
                allow_stale,
                allow_partial,
                ..
            } => (*allow_stale, *allow_partial),
            _ => (false, false),
        };

        let store = match Store::open(&db_path) {
            Ok(store) => store,
            Err(error) => {
                let readiness =
                    derive_graph_readiness_open_failed(&repo, &db_path, &error.to_string());
                check_graph_readiness(
                    &readiness,
                    GraphToolRequirement::Analysis,
                    readiness_overrides(allow_stale, allow_partial),
                    "docs",
                    cli,
                )?;
                return Err(error).with_context(|| format!("cannot open database at {db_path}"));
            }
        };

        let readiness = derive_graph_readiness(&store, &repo, &db_path);
        if let Some(warning) = check_graph_readiness(
            &readiness,
            GraphToolRequirement::Analysis,
            readiness_overrides(allow_stale, allow_partial),
            "docs",
            cli,
        )? {
            eprintln!("Warning: {warning}");
        }
        // Docs are written artifacts: never publish content derived from an
        // un-indexed working tree unless the caller opts in explicitly.
        if readiness.stale_index && !allow_stale {
            anyhow::bail!(
                "graph is stale: {} pending change(s) are not indexed; run `atlas update` first or pass --allow-stale",
                readiness.pending_graph_changes.len()
            );
        }

        let subcommand = match &cli.command {
            Command::Docs { subcommand, .. } => subcommand,
            _ => unreachable!(),
        };

        match subcommand {
            DocsCommand::Generate {
                output,
                timestamp,
                include_diagrams,
            } => {
                let output_dir = match output {
                    Some(path) => Utf8PathBuf::from(path),
                    // Default into the ignored `.atlas` work directory: generated
                    // Markdown is indexable, so writing into the repo tree would
                    // make the graph stale on the very next run.
                    None => Utf8PathBuf::from(&repo).join(".atlas/docs"),
                };
                let data = load_docs_context_with_timestamp(&store, &repo, timestamp.clone())?;
                let view = DocsView::new(&data);
                let mut docs = generate_docs(&view);
                if *include_diagrams {
                    embed_diagrams(&view, &mut docs)?;
                }
                std::fs::create_dir_all(output_dir.as_std_path())
                    .with_context(|| format!("cannot create output directory {output_dir}"))?;
                for (name, content) in &docs {
                    std::fs::write(output_dir.join(name), content)
                        .with_context(|| format!("cannot write {output_dir}/{name}"))?;
                }
                println!(
                    "Generated {} Markdown file{} in {}",
                    docs.len(),
                    if docs.len() == 1 { "" } else { "s" },
                    output_dir
                );
            }
            DocsCommand::Report {
                output,
                timestamp,
                exclude_hubs_percentile,
            } => {
                let output_dir = docs_output_dir(&repo, output);
                let data = load_docs_context_with_timestamp(&store, &repo, timestamp.clone())?;
                let view = DocsView::new(&data);
                let report = generate_architecture_report(
                    &view,
                    &load_coverage(&repo, &store),
                    &load_communities(&store),
                    &data.generated_at,
                    *exclude_hubs_percentile,
                );
                write_docs_file(&output_dir, "ARCHITECTURE_REPORT.md", &report)?;
                println!("Wrote {output_dir}/ARCHITECTURE_REPORT.md");
            }
            DocsCommand::Wiki { output, timestamp } => {
                let output_dir = docs_output_dir(&repo, output);
                let data = load_docs_context_with_timestamp(&store, &repo, timestamp.clone())?;
                let view = DocsView::new(&data);
                let wiki = generate_wiki(&view, &load_communities(&store));
                for (name, content) in &wiki {
                    write_docs_file(&output_dir, name, content)?;
                }
                println!(
                    "Generated {} wiki file{} in {output_dir}",
                    wiki.len(),
                    if wiki.len() == 1 { "" } else { "s" }
                );
            }
            DocsCommand::Export {
                format,
                scope,
                name,
                max_nodes,
                max_edges,
                output,
            } => {
                let data = load_docs_context_with_timestamp(&store, &repo, None)?;
                let view = DocsView::new(&data);
                let content = if matches!(format, DocsFormat::Html) {
                    atlas_docs::render_html(
                        &view,
                        &load_communities(&store),
                        *max_nodes,
                        *max_edges,
                    )
                } else {
                    export_diagram(
                        &view,
                        &ExportRequest {
                            format: (*format).into(),
                            scope: (*scope).into(),
                            name: name.clone(),
                            max_nodes: *max_nodes,
                            max_edges: *max_edges,
                        },
                    )?
                    .content
                };
                match output {
                    Some(path) => {
                        std::fs::write(path, &content)
                            .with_context(|| format!("cannot write diagram to {path}"))?;
                    }
                    None => {
                        print!("{content}");
                    }
                }
            }
        }

        Ok(())
    })();

    if let Some(ref mut active) = adapter {
        active.after_command(command_label, result.is_ok());
    }
    result
}

/// Append fenced Mermaid diagrams to `index.md` (repo graph) and `modules.md`
/// (one diagram per inferred module) when `--include-diagrams` is passed.
fn embed_diagrams(
    view: &DocsView<'_>,
    docs: &mut std::collections::BTreeMap<String, String>,
) -> Result<()> {
    let request = ExportRequest {
        format: DocsExportFormat::Mermaid,
        scope: DocsExportScope::Repo,
        name: None,
        max_nodes: EMBEDDED_DIAGRAM_MAX_NODES,
        max_edges: EMBEDDED_DIAGRAM_MAX_EDGES,
    };
    if let Some(index) = docs.get_mut("index.md") {
        index.push_str("\n## Repository dependency diagram\n\n");
        index.push_str(&fence_mermaid(export_diagram(view, &request)?.content));
        index.push('\n');
    }
    if let Some(modules) = docs.get_mut("modules.md") {
        for module in &view.data().modules {
            let module_request = ExportRequest {
                format: DocsExportFormat::Mermaid,
                scope: DocsExportScope::Module,
                name: Some(module.display_name.clone()),
                max_nodes: EMBEDDED_DIAGRAM_MAX_NODES,
                max_edges: EMBEDDED_DIAGRAM_MAX_EDGES,
            };
            let result = export_diagram(view, &module_request)?;
            if result.node_count == 0 {
                continue;
            }
            modules.push_str(&format!("\n### {} diagram\n\n", module.display_name));
            modules.push_str(&fence_mermaid(result.content));
            modules.push('\n');
        }
    }
    Ok(())
}

fn fence_mermaid(diagram: String) -> String {
    format!("```mermaid\n{diagram}```\n")
}

fn docs_output_dir(repo: &str, output: &Option<String>) -> Utf8PathBuf {
    match output {
        Some(path) => Utf8PathBuf::from(path),
        None => Utf8PathBuf::from(repo).join(".atlas/docs"),
    }
}

fn write_docs_file(dir: &Utf8Path, name: &str, content: &str) -> Result<()> {
    std::fs::create_dir_all(dir.as_std_path())
        .with_context(|| format!("cannot create output directory {dir}"))?;
    std::fs::write(dir.join(name), content)
        .with_context(|| format!("cannot write {dir}/{name}"))?;
    Ok(())
}

fn load_communities(store: &Store) -> Vec<CommunityInput> {
    let signatures = store.community_signatures().unwrap_or_default();
    let mut communities: Vec<CommunityInput> = store
        .list_communities()
        .unwrap_or_default()
        .into_iter()
        .filter(|community| community.algorithm.as_deref() == Some("louvain"))
        .map(|community| {
            let members: Vec<String> = store
                .get_community_nodes(community.id)
                .unwrap_or_default()
                .into_iter()
                .map(|membership| membership.node_qualified_name)
                .collect();
            CommunityInput {
                signature: signatures.get(&community.id).cloned().unwrap_or_default(),
                name: community.name,
                members,
            }
        })
        .collect();
    communities.sort_by(|left, right| {
        right
            .members
            .len()
            .cmp(&left.members.len())
            .then_with(|| left.name.cmp(&right.name))
    });
    communities
}

fn load_coverage(repo: &str, store: &Store) -> CoverageInput {
    let source_repo_id = stable_repo_id(Utf8Path::new(repo));
    let config =
        atlas_engine::Config::load(&atlas_engine::paths::atlas_dir(repo)).unwrap_or_default();
    let coverage = atlas_engine::coverage::measure_repo_coverage(
        Utf8Path::new(repo),
        store,
        &source_repo_id,
        &config.parsers.external,
        &config.parsers.extension_language,
    )
    .unwrap_or_default();
    CoverageInput {
        files_scanned: coverage.files_scanned,
        files_represented: coverage.files_represented,
        unclassified_top_extensions: coverage.unclassified_top_extensions,
    }
}

/// Regenerate Markdown docs, the architecture report, and wiki pages into
/// `.atlas/docs/`. Used by the opt-in `[hooks] refresh_docs` action.
pub(crate) fn refresh_docs_artifacts(repo: &str, db_path: &str) -> Result<usize> {
    let store =
        Store::open(db_path).with_context(|| format!("cannot open database at {db_path}"))?;
    let data = load_docs_context_with_timestamp(&store, repo, None)?;
    let view = DocsView::new(&data);
    let communities = load_communities(&store);
    let coverage = load_coverage(repo, &store);
    let mut docs = generate_docs(&view);
    docs.insert(
        "ARCHITECTURE_REPORT.md".to_owned(),
        generate_architecture_report(&view, &coverage, &communities, &data.generated_at, None),
    );
    docs.extend(generate_wiki(&view, &communities));
    let dir = docs_output_dir(repo, &None);
    for (name, content) in &docs {
        write_docs_file(&dir, name, content)?;
    }
    Ok(docs.len())
}
