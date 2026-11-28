use super::*;

/// An explicit `--repo` path is authoritative: a subdirectory inside a git
/// repository is indexed from that subdirectory, not re-rooted to the git
/// root. The no-repo path still discovers the git root from cwd.
#[test]
fn explicit_repo_subdirectory_is_authoritative() {
    let repo = setup_repo(&[
        ("sub/app.py", "def run():\n    return 1\n"),
        ("root.py", "def other():\n    return 2\n"),
    ]);
    let subdir = repo.path().join("sub");

    let init = run_atlas(
        repo.path(),
        &["--repo", subdir.to_str().unwrap(), "init"],
    );
    assert!(
        init.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    let build = read_json_data_output(
        "build",
        run_atlas(
            repo.path(),
            &["--repo", subdir.to_str().unwrap(), "--json", "build"],
        ),
    );
    assert_eq!(build["parsed"], json!(1), "only sub/app.py must be parsed");

    let status = read_json_data_output(
        "status",
        run_atlas(
            repo.path(),
            &["--repo", subdir.to_str().unwrap(), "--json", "status"],
        ),
    );
    let canonical_subdir = subdir.canonicalize().unwrap();
    assert_eq!(
        status["repo_root"],
        json!(canonical_subdir.to_str().unwrap()),
        "repo_root must stay at the explicit subdirectory"
    );
    assert_eq!(status["indexed_file_count"], json!(1));

    let symbols = read_json_data_output(
        "symbols",
        run_atlas(
            repo.path(),
            &["--repo", subdir.to_str().unwrap(), "--json", "symbols"],
        ),
    );
    let names: Vec<&str> = symbols["symbols"]
        .as_array()
        .expect("symbols array")
        .iter()
        .filter_map(|symbol| symbol["name"].as_str())
        .collect();
    assert!(names.contains(&"run"), "subdir symbol missing: {names:?}");
    assert!(
        !names.contains(&"other"),
        "root file leaked into subdir graph: {names:?}"
    );
}

#[test]
fn no_repo_still_discovers_git_root() {
    let repo = setup_repo(&[("sub/app.py", "def run():\n    return 1\n")]);
    let init = run_atlas(repo.path(), &["init"]);
    assert!(init.status.success());
    let build = run_atlas(repo.path(), &["build"]);
    assert!(build.status.success());

    let status = read_json_data_output(
        "status",
        run_atlas(repo.path(), &["--json", "status"]),
    );
    let canonical = repo.path().canonicalize().unwrap();
    assert_eq!(status["repo_root"], json!(canonical.to_str().unwrap()));
}
