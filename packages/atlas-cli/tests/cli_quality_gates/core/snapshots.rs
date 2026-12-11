use super::*;

fn normalize_build_like_snapshot(value: &mut Value) {
    value["elapsed_ms"] = json!(0);
    value["nodes_per_sec"] = json!(0);
}

fn normalize_doctor_snapshot(value: &mut Value) {
    normalize_repo_provenance_value(&mut value["repo_provenance"]);
    let checks = value["checks"].as_array_mut().expect("doctor checks array");
    for item in checks {
        if item["name"] == "backup_inventory" {
            item["detail"] = json!("backup inventory normalized");
            item["message"] = json!("backup inventory normalized");
        }
        if let Some(detail) = item["detail"].as_str()
            && detail.contains(" tracked files")
        {
            item["detail"] = json!("2 tracked files");
        }
    }
}

#[test]
fn build_dry_run_output_matches_golden() {
    let repo = setup_fixture_repo();
    run_atlas(repo.path(), &["init"]);

    assert_cli_json_snapshot(
        repo.path(),
        "build",
        run_atlas(repo.path(), &["--json", "build", "--dry-run"]),
        "build_dry_run.json",
        normalize_build_like_snapshot,
    );
}

#[test]
fn update_dry_run_output_matches_golden() {
    let repo = setup_fixture_repo();
    run_atlas(repo.path(), &["init"]);
    run_atlas(repo.path(), &["build"]);
    rewrite_fixture_helper(repo.path());

    assert_cli_json_snapshot(
        repo.path(),
        "update",
        run_atlas(
            repo.path(),
            &["--json", "update", "--base", "HEAD", "--dry-run"],
        ),
        "update_dry_run.json",
        normalize_build_like_snapshot,
    );
}

#[test]
fn doctor_output_matches_golden() {
    let repo = setup_fixture_repo();
    // Standard profile keeps the golden snapshot machine-independent.
    run_atlas(repo.path(), &["init", "--profile", "standard"]);
    run_atlas(repo.path(), &["build"]);

    assert_cli_json_snapshot(
        repo.path(),
        "doctor",
        run_atlas_capture(repo.path(), &["--json", "doctor"]),
        "doctor.json",
        normalize_doctor_snapshot,
    );
}

#[test]
fn index_rebuild_records_retrieval_status_for_invoked_repo() {
    let repo = setup_fixture_repo();
    run_atlas(repo.path(), &["init", "--profile", "standard"]);
    // No saved artifacts exist yet: the run must still be recorded so a repo
    // with nothing to index does not fail `atlas doctor` forever.
    run_atlas(repo.path(), &["index", "rebuild"]);

    let data = read_json_data_output(
        "doctor",
        run_atlas_capture(repo.path(), &["--json", "doctor"]),
    );
    let retrieval = data["checks"]
        .as_array()
        .expect("doctor checks array")
        .iter()
        .find(|check| check["name"] == "retrieval_index")
        .expect("retrieval_index check");
    assert_eq!(
        retrieval["status"],
        json!("pass"),
        "retrieval_index must pass after an explicit rebuild: {retrieval}"
    );
    assert!(
        retrieval["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("state=indexed"),
        "unexpected detail: {retrieval}"
    );

    let status = read_json_data_output(
        "status",
        run_atlas_capture(repo.path(), &["--json", "status"]),
    );
    assert_eq!(
        status["retrieval_index"]["files_discovered"],
        json!(0),
        "files_discovered must reflect the artifact count at run start"
    );
}

#[test]
fn mcp_query_graph_output_matches_golden() {
    let repo = setup_fixture_repo();
    run_atlas(repo.path(), &["init"]);
    run_atlas(repo.path(), &["build"]);

    let output = run_serve_jsonrpc_session(
        repo.path(),
        &["serve"],
        format!(
            "{}{}",
            initialized_session_prelude(1),
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"query_graph\",\"arguments\":{\"text\":\"greet_twice\"}}}\n"
        ),
    );
    assert!(output.status.success(), "serve query_graph failed");

    assert_mcp_json_snapshot(
        repo.path(),
        &output,
        2,
        "mcp_query_graph_greet_twice.json",
        |value| {
            if let Some(matches_value) = value.get_mut("matches") {
                let results = matches_value
                    .as_array_mut()
                    .expect("query_graph matches array");
                for item in results.iter_mut() {
                    item["score"] = json!(0.0);
                    item["ranking_evidence"]["raw_score"] = json!(0.0);
                    item["ranking_evidence"]["final_score"] = json!(0.0);
                    if let Some(node) = item.get_mut("node").and_then(Value::as_object_mut) {
                        match node.get_mut("repo_provenance") {
                            Some(repo_provenance) if !repo_provenance.is_null() => {
                                normalize_repo_provenance_value(repo_provenance);
                            }
                            Some(_) => {
                                node.remove("repo_provenance");
                            }
                            None => {}
                        }
                    }
                    if let Some(object) = item.as_object_mut() {
                        object.remove("repo");
                    }
                }
                let simplified = Value::Array(results.clone());
                *value = simplified;
                return;
            }

            let results = value.as_array_mut().expect("query_graph array");
            for item in results {
                item["score"] = json!(0.0);
                item["ranking_evidence"]["raw_score"] = json!(0.0);
                item["ranking_evidence"]["final_score"] = json!(0.0);
                if let Some(node) = item.get_mut("node").and_then(Value::as_object_mut) {
                    match node.get_mut("repo_provenance") {
                        Some(repo_provenance) if !repo_provenance.is_null() => {
                            normalize_repo_provenance_value(repo_provenance);
                        }
                        Some(_) => {
                            node.remove("repo_provenance");
                        }
                        None => {}
                    }
                }
                if let Some(object) = item.as_object_mut() {
                    object.remove("repo");
                }
            }
        },
    );

    cleanup_mcp_daemons(repo.path());
}

#[test]
fn mcp_get_context_output_matches_golden() {
    let repo = setup_fixture_repo();
    run_atlas(repo.path(), &["init"]);
    run_atlas(repo.path(), &["build"]);

    let output = run_serve_jsonrpc_session(
        repo.path(),
        &["serve"],
        format!(
            "{}{}",
            initialized_session_prelude(1),
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"get_context\",\"arguments\":{\"target\":{\"kind\":\"files\",\"files\":[\"src/lib.rs\"]},\"max_nodes\":1,\"max_edges\":0,\"max_files\":1}}}\n"
        ),
    );
    assert!(output.status.success(), "serve get_context failed");

    assert_mcp_json_snapshot(
        repo.path(),
        &output,
        2,
        "mcp_get_context_greet_twice.json",
        |value| {
            if let Some(ambiguity) = value["ambiguity"].as_object_mut() {
                ambiguity.remove("candidates_detailed");
            }
            if let Some(object) = value.as_object_mut() {
                object.remove("cross_repo_context_hops");
                object.remove("target");
            }
            if let Some(detail_controls) = value["detail_controls"].as_object_mut() {
                detail_controls.remove("allow_cross_repo_edges");
            }
            if !value["repo_provenance"].is_null() {
                normalize_repo_provenance_value(&mut value["repo_provenance"]);
            }
            if let Some(nodes) = value["nodes"].as_array_mut() {
                for node in nodes.iter_mut() {
                    if node["repo_provenance"].is_null() {
                        if let Some(object) = node.as_object_mut() {
                            object.remove("repo_provenance");
                        }
                    } else {
                        normalize_repo_provenance_value(&mut node["repo_provenance"]);
                    }
                }
            }
            if let Some(files) = value["ranked_files"].as_array_mut() {
                for file in files.iter_mut() {
                    if file["repo_provenance"].is_null() {
                        if let Some(object) = file.as_object_mut() {
                            object.remove("repo_provenance");
                        }
                    } else {
                        normalize_repo_provenance_value(&mut file["repo_provenance"]);
                    }
                }
            }
        },
    );

    cleanup_mcp_daemons(repo.path());
}
