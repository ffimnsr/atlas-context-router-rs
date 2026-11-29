//! Atlas command-line interface binary.
//!
//! `atlas` is primary operator surface for repository graph build, update,
//! status, query, review, refactor, history, and MCP-serving workflows.
//!
//! This binary crate wires clap parsing, logging, panic handling, and command
//! dispatch into shared library crates.

mod cli;
mod cli_paths;
mod commands;
mod install;
mod logging;
mod mcp_instance;
mod panic_hook;
mod skills;

use atlas_core::user_facing_error_message;
use clap::Parser;
use cli::{Cli, Command};

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() {
    panic_hook::install();

    match std::panic::catch_unwind(run_cli) {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            eprintln!(
                "error: {}",
                user_facing_error_message(&err.to_string(), &format!("{err:#}"))
            );
            std::process::exit(1);
        }
        Err(_) => std::process::exit(1),
    }
}

fn run_cli() -> anyhow::Result<()> {
    let cli = Cli::parse();
    logging::init(cli.verbose);

    match &cli.command {
        Command::Init { .. } => commands::run_init(&cli),
        Command::Migrate { .. } => commands::run_migrate(&cli),
        Command::Repo { .. } => commands::run_repo(&cli),
        Command::Build { .. } => commands::run_build(&cli),
        Command::Update { .. } => commands::run_update(&cli),
        Command::Status { .. } => commands::run_status(&cli),
        Command::Backup { .. } => commands::run_backup(&cli),
        Command::DetectChanges { .. } => commands::run_detect_changes(&cli),
        Command::Query { .. } => commands::run_query(&cli),
        Command::Ask { .. } => {
            let code = commands::run_ask(&cli)?;
            if code == 0 {
                Ok(())
            } else {
                std::process::exit(i32::from(code));
            }
        }
        Command::Symbols { .. } => commands::run_symbols(&cli),
        Command::Trace { .. } => commands::run_trace(&cli),
        Command::Man { .. } => commands::run_man(&cli),
        Command::DocsSection { .. } => commands::run_docs_section(&cli),
        Command::Content { .. } => commands::run_content(&cli),
        Command::Docs { .. } => commands::run_docs(&cli),
        Command::Embed { .. } => commands::run_embed(&cli),
        Command::Impact { .. } => commands::run_impact(&cli),
        Command::ReviewContext { .. } => commands::run_review_context(&cli),
        Command::Serve { .. } => commands::run_serve(&cli),
        Command::ServeDaemon => commands::run_serve_daemon(&cli),
        Command::ServeHttp => commands::run_serve_http(&cli),
        Command::DbCheck => commands::run_db_check(&cli),
        Command::Doctor => commands::run_doctor(&cli),
        Command::PurgeNoncanonical => commands::run_purge_noncanonical(&cli),
        Command::DebugGraph { .. } => commands::run_debug_graph(&cli),
        Command::DebugConfig => commands::run_debug_config(&cli),
        Command::Config { .. } => commands::run_debug_config(&cli),
        Command::ExplainQuery { .. } => commands::run_explain_query(&cli),
        Command::ExplainChange { .. } => commands::run_explain_change(&cli),
        Command::Install { .. } => commands::run_install(&cli),
        Command::Skills { .. } => commands::run_skills(&cli),
        Command::Selfupdate => commands::run_selfupdate(&cli),
        Command::Completions { .. } => commands::run_completions(&cli),
        Command::Shell { .. } => commands::run_shell(&cli),
        Command::Watch { .. } => commands::run_watch(&cli),
        Command::Context { .. } => commands::run_context(&cli),
        Command::Analyze { .. } => commands::run_analyze(&cli),
        Command::Refactor { .. } => commands::run_refactor(&cli),
        Command::Flows { .. } => commands::run_flows(&cli),
        Command::Communities { .. } => commands::run_communities(&cli),
        Command::Postprocess { .. } => commands::run_postprocess(&cli),
        Command::Benchmark { .. } => commands::run_benchmark(&cli),
        Command::Insights { .. } => commands::run_insights(&cli),
        Command::Session { .. } => commands::run_session(&cli),
        Command::Memory { .. } => commands::run_memory(&cli),
        Command::Memoir { .. } => commands::run_memoir(&cli),
        Command::Overview { .. } => commands::run_overview(&cli),
        Command::Uri { .. } => commands::run_uri(&cli),
        Command::Experience { .. } => commands::run_experience(&cli),
        Command::Feedback { .. } => commands::run_feedback(&cli),
        Command::WakeUp { .. } => commands::run_wake_up(&cli),
        Command::Hook { .. } => commands::run_hook(&cli),
        Command::Index { .. } => commands::run_index(&cli),
        Command::History { .. } => commands::run_history(&cli),
        Command::Version => commands::run_version(&cli),
        Command::EmbeddingConfig => commands::run_embedding_config(&cli),
    }
}
