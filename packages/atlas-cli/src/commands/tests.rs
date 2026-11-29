use super::*;
use crate::cli::{Cli, Command};
use camino::Utf8Path;
use std::process::Command as ProcessCommand;

const GIT_TEST_NAME: &str = "Atlas Test";
const GIT_TEST_EMAIL: &str = "test@atlas";

fn cli_with_repo(repo: &str) -> Cli {
    Cli {
        repo: Some(repo.to_owned()),
        db: None,
        verbose: false,
        json: false,
        command: Command::Doctor,
    }
}

fn cli_no_repo() -> Cli {
    Cli {
        repo: None,
        db: None,
        verbose: false,
        json: false,
        command: Command::Doctor,
    }
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let status = ProcessCommand::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", GIT_TEST_NAME)
        .env("GIT_AUTHOR_EMAIL", GIT_TEST_EMAIL)
        .env("GIT_COMMITTER_NAME", GIT_TEST_NAME)
        .env("GIT_COMMITTER_EMAIL", GIT_TEST_EMAIL)
        .status()
        .expect("git command");
    assert!(status.success(), "git {args:?} failed");
}

fn canonical(path: &Path) -> String {
    canonical_filesystem_path(Utf8Path::from_path(path).unwrap())
        .unwrap()
        .into_string()
}

#[test]
fn resolve_repo_canonicalizes_absolute_path() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("nested")).unwrap();
    let raw = repo.join("nested").join("..");
    let cli = cli_with_repo(raw.to_str().unwrap());

    assert_eq!(
        resolve_repo_with_context(&cli, dir.path(), None).unwrap(),
        canonical(&repo)
    );
}

#[test]
fn resolve_repo_resolves_relative_path_against_startup_cwd() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let cli = cli_with_repo("../repo");
    let cwd = dir.path().join("work");
    std::fs::create_dir_all(&cwd).unwrap();

    assert_eq!(
        resolve_repo_with_context(&cli, &cwd, None).unwrap(),
        canonical(&repo)
    );
}

#[test]
fn resolve_repo_expands_supported_home_prefixes() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let repo = home.join("projects").join("foo");
    std::fs::create_dir_all(&repo).unwrap();

    for raw in [
        "~/projects/foo",
        "$HOME/projects/foo",
        "${HOME}/projects/foo",
    ] {
        let cli = cli_with_repo(raw);
        assert_eq!(
            resolve_repo_with_context(&cli, dir.path(), Some(&home)).unwrap(),
            canonical(&repo),
            "failed to resolve {raw}"
        );
    }

    for raw in ["~", "$HOME", "${HOME}"] {
        let cli = cli_with_repo(raw);
        assert_eq!(
            resolve_repo_with_context(&cli, dir.path(), Some(&home)).unwrap(),
            canonical(&home),
            "failed to resolve {raw}"
        );
    }
}

#[test]
fn resolve_repo_requires_home_for_home_prefixes() {
    for raw in ["~", "~/repo", "$HOME/repo", "${HOME}/repo"] {
        let error =
            resolve_repo_with_context(&cli_with_repo(raw), Path::new("/unused-startup-cwd"), None)
                .unwrap_err()
                .to_string();
        assert!(
            error.contains("HOME is not set"),
            "unexpected error: {error}"
        );
    }
}

#[test]
fn resolve_repo_rejects_unsupported_leading_expansion_syntax() {
    let dir = tempfile::tempdir().unwrap();
    for raw in [
        "$PROJECT_ROOT/repo",
        "${PROJECT_ROOT}/repo",
        "$HOMEfoo/repo",
        "${HOME/repo",
        "~other/repo",
    ] {
        let error = resolve_repo_with_context(&cli_with_repo(raw), dir.path(), Some(dir.path()))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("unsupported home or environment-variable prefix"),
            "unexpected error for {raw}: {error}"
        );
    }
}

#[test]
fn resolve_repo_rejects_missing_path_and_regular_file() {
    let dir = tempfile::tempdir().unwrap();
    let missing = cli_with_repo("missing");
    let missing_error = resolve_repo_with_context(&missing, dir.path(), None)
        .unwrap_err()
        .to_string();
    assert!(missing_error.contains("repository path does not exist"));

    let file = dir.path().join("file.txt");
    std::fs::write(&file, "not a repository directory").unwrap();
    let file_cli = cli_with_repo(file.to_str().unwrap());
    let file_error = resolve_repo_with_context(&file_cli, dir.path(), None)
        .unwrap_err()
        .to_string();
    assert!(file_error.contains("repository path is not a directory"));
}

#[test]
fn resolve_repo_rejects_empty_path_and_relative_home() {
    let dir = tempfile::tempdir().unwrap();
    let empty_error = resolve_repo_with_context(&cli_with_repo(""), dir.path(), None)
        .unwrap_err()
        .to_string();
    assert!(empty_error.contains("must not be empty"));

    let home_error = resolve_repo_with_context(
        &cli_with_repo("$HOME/repo"),
        dir.path(),
        Some(Path::new("relative-home")),
    )
    .unwrap_err()
    .to_string();
    assert!(home_error.contains("HOME must be an absolute path"));
}

#[test]
fn resolve_repo_no_repo_prefers_git_root() {
    let dir = tempfile::tempdir().unwrap();
    let repo_root = dir.path();
    let nested = repo_root.join("packages").join("app");
    std::fs::create_dir_all(&nested).unwrap();
    git(repo_root, &["init", "--quiet"]);

    let cli = cli_no_repo();
    assert_eq!(
        resolve_repo_with_context(&cli, &nested, None).unwrap(),
        canonical(repo_root)
    );
}

#[test]
fn resolve_repo_no_repo_falls_back_to_canonical_cwd_outside_git() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("scratch");
    std::fs::create_dir_all(&nested).unwrap();

    let cli = cli_no_repo();
    assert_eq!(
        resolve_repo_with_context(&cli, &nested, None).unwrap(),
        canonical(&nested)
    );
}

#[test]
fn resolve_repo_does_not_expand_home_syntax_in_middle_of_path() {
    let dir = tempfile::tempdir().unwrap();
    for raw in ["literal/$HOME", "literal/~repo"] {
        let path = dir.path().join(raw);
        std::fs::create_dir_all(&path).unwrap();
        let cli = cli_with_repo(raw);
        assert_eq!(
            resolve_repo_with_context(&cli, dir.path(), Some(dir.path())).unwrap(),
            canonical(&path)
        );
    }
}

#[test]
fn equivalent_repo_forms_produce_same_mcp_instance_identity() {
    use crate::mcp_instance::McpInstance;

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let repo = home.join("projects").join("foo");
    std::fs::create_dir_all(&repo).unwrap();

    let absolute = resolve_repo_with_context(
        &cli_with_repo(repo.to_str().unwrap()),
        dir.path(),
        Some(&home),
    )
    .unwrap();
    let from_home = resolve_repo_with_context(
        &cli_with_repo("$HOME/projects/foo"),
        dir.path(),
        Some(&home),
    )
    .unwrap();
    let absolute_instance =
        McpInstance::for_repo_and_db(&absolute, &atlas_engine::paths::default_db_path(&absolute))
            .unwrap();
    let home_instance = McpInstance::for_repo_and_db(
        &from_home,
        &atlas_engine::paths::default_db_path(&from_home),
    )
    .unwrap();

    assert_eq!(absolute, from_home);
    assert_eq!(absolute_instance.instance_id, home_instance.instance_id);
    assert_eq!(absolute_instance.db_path, home_instance.db_path);
}

#[cfg(unix)]
#[test]
fn resolve_repo_canonicalizes_symlinked_repo_path() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let link = dir.path().join("repo-link");
    std::fs::create_dir_all(&repo).unwrap();
    symlink(&repo, &link).unwrap();

    let resolved_repo =
        resolve_repo_with_context(&cli_with_repo(repo.to_str().unwrap()), dir.path(), None)
            .unwrap();
    let resolved_link =
        resolve_repo_with_context(&cli_with_repo(link.to_str().unwrap()), dir.path(), None)
            .unwrap();
    assert_eq!(resolved_repo, resolved_link);
}
