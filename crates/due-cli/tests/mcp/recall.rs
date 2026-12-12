#[cfg(not(feature = "recall"))]
#[tokio::test]
async fn mcp_stdio_without_recall_has_no_recall_tools_or_resources() {
    use super::{Peer, json, tool_names};

    let workspace = tempfile::tempdir().unwrap();
    let mut peer = Peer::start(workspace.path(), None);
    let init = peer.initialize().await;
    assert!(!init["instructions"].as_str().unwrap().contains("recall_"));
    let listed = peer.call("tools/list", json!({})).await;
    assert!(
        tool_names(&listed)
            .iter()
            .all(|name| !name.starts_with("recall_"))
    );
    let templates = peer.call("resources/templates/list", json!({})).await;
    assert_eq!(templates["resourceTemplates"], json!([]));
}

#[cfg(feature = "recall")]
mod enabled {
    use super::super::*;
    use recall_fixtures::{Fixture, ID_A, ID_B, claude_user, codex_meta, codex_user_item};
    use tokio::io::AsyncReadExt;

    fn recall_roots(command: &mut Command, f: &Fixture) {
        let root = f.dir.path();
        // Keep fixture overrides already set on the command by Peer and oneshot_peer_with.
        let fixture_env: Vec<_> = command
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| Some((key.to_owned(), value?.to_owned())))
            .collect();
        command
            .env_clear()
            .envs(fixture_env)
            .env("PATH", "/usr/bin:/bin");
        session_roots(command, root);
        command
            .env("HOME", root)
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("TROVADOR_HOME", root.join("legacy"))
            .env("DUE_RECALL_HOME", &f.paths.home)
            .env("DUE_RECALL_CLAUDE_ARCHIVE", &f.paths.claude_archive)
            .env("DUE_RECALL_CODEX_ARCHIVE", &f.paths.codex_archive)
            .env("DUE_RECALL_CODEX_ARCHIVED", &f.paths.codex_archived)
            .env("DUE_RECALL_ACTIVE_WINDOW_S", "0")
            .env("DUE_RECALL_PROGRESS", "true")
            .env("DUE_RECALL_PROGRESS_AFTER_MS", "0");
    }

    async fn cli(f: &Fixture, args: &[&str]) -> Value {
        let mut command = Command::new(due_binary());
        recall_roots(&mut command, f);
        let output = command.arg("recall").args(args).output().await.unwrap();
        assert!(output.status.success(), "due recall {args:?}: {output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn without_refresh_timing(mut result: Value) -> Value {
        result["coverage"]["refresh"]
            .as_object_mut()
            .unwrap()
            .remove("ms");
        result
    }

    async fn assert_resource_error(peer: &mut Peer, uri: &str, code: i32, kind: Option<&str>) {
        let id = peer.request("resources/read", json!({"uri": uri})).await;
        let response = peer.receive().await;
        assert_eq!(response["id"], id, "{response}");
        assert_eq!(response["error"]["code"], code, "{response}");
        assert_eq!(
            response["error"]["data"]["kind"].as_str(),
            kind,
            "{response}"
        );
    }

    #[tokio::test]
    async fn recall_logging_does_not_enable_transport_warnings() {
        for log in [None, Some("trace")] {
            let f = Fixture::new();
            let mut peer = Peer::start_with(f.dir.path(), None, |command| {
                recall_roots(command, &f);
                command.stderr(Stdio::piped());
                if let Some(log) = log {
                    command.env("DUE_RECALL_LOG", log);
                }
            });
            peer.initialize().await;
            // The transport logs this warning when its target is enabled.
            peer.input.write_all(b"{\n").await.unwrap();
            let error = peer.receive().await;
            assert_eq!(error["error"]["code"], -32700, "{error}");
            drop(peer.input);
            let mut diagnostics = String::new();
            timeout(DEADLINE, async {
                peer.child
                    .stderr
                    .take()
                    .unwrap()
                    .read_to_string(&mut diagnostics)
                    .await
                    .unwrap();
                assert!(peer.child.wait().await.unwrap().success());
            })
            .await
            .unwrap();
            assert!(diagnostics.is_empty(), "{diagnostics}");
        }
    }

    #[tokio::test]
    async fn recall_tool_errors_and_debug_logs_redact_caller_input() {
        let f = Fixture::new();
        let secret = "sk-ant-fake-abcdefghijklmnopqrstuvwxyz";
        let marker = "[redacted:anthropic]";
        let mut peer = Peer::start_with(f.dir.path(), None, |command| {
            recall_roots(command, &f);
            command
                .env("DUE_RECALL_LOG", "debug")
                .stderr(Stdio::piped());
        });
        peer.initialize().await;

        for (name, arguments, cause) in [
            (
                "recall_search",
                json!({"query": format!("{secret}("), "regex": true, "no_redact": true}),
                "unclosed group",
            ),
            (
                "recall_search",
                json!({"query": "needle", "offset": secret}),
                "Invalid input",
            ),
            (
                "recall_find",
                json!({"query": format!("{secret}("), "regex": true}),
                "unclosed group",
            ),
            (
                "recall_find",
                json!({"query": "needle", "offset": secret}),
                "Invalid input",
            ),
            (
                "recall_sessions",
                json!({"action": secret}),
                "unknown variant",
            ),
            (
                "recall_sessions",
                json!({"action": "list", "since": secret, "redact": false}),
                "is not a time",
            ),
        ] {
            let result = peer
                .call("tools/call", json!({"name": name, "arguments": arguments}))
                .await;
            assert_eq!(result["isError"], true, "{result}");
            let text = result["content"][0]["text"].as_str().unwrap();
            assert!(text.contains(marker) && text.contains(cause), "{result}");
            assert!(!result.to_string().contains(secret), "{result}");
        }

        let id = peer
            .request(
                "resources/read",
                json!({"uri": format!("session://{secret}/{ID_A}")}),
            )
            .await;
        let response = peer.receive().await;
        assert_eq!(response["id"], id, "{response}");
        assert_eq!(response["error"]["code"], -32602, "{response}");
        assert!(
            response["error"]["message"]
                .as_str()
                .unwrap()
                .contains(marker),
            "{response}"
        );
        assert!(!response.to_string().contains(secret), "{response}");

        drop(peer.input);
        let mut diagnostics = String::new();
        timeout(DEADLINE, async {
            peer.child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut diagnostics)
                .await
                .unwrap();
            assert!(peer.child.wait().await.unwrap().success());
        })
        .await
        .unwrap();
        assert!(diagnostics.contains("search failed"), "{diagnostics}");
        assert!(diagnostics.contains("list failed"), "{diagnostics}");
        assert!(diagnostics.matches(marker).count() >= 3, "{diagnostics}");
        assert!(!diagnostics.contains(secret), "{diagnostics}");
    }

    #[tokio::test]
    async fn recall_tools_and_resources_match_the_cli_and_redact_history() {
        let f = Fixture::new();
        let secret = "sk-ant-fake-abcdefghijklmnopqrstuvwxyz";
        let mut prompt = claude_user("/elsewhere", &format!("needle {secret}"));
        prompt["timestamp"] = json!("2026-10-07T12:00:00.000Z");
        f.claude("-elsewhere", ID_A, &[prompt], 20);
        f.codex(
            ID_B,
            &[
                codex_meta("/other", json!("cli")),
                codex_user_item("needle across providers"),
            ],
            10,
        );
        cli(&f, &["index"]).await;
        let mut peer = Peer::start_with(f.dir.path(), None, |command| recall_roots(command, &f));
        let init = peer.initialize().await;
        let instructions = init["instructions"].as_str().unwrap();
        for expected in [
            "--cwd",
            "expected_revision",
            "include_noise=true",
            "detail=true",
            "[redacted:<kind>]",
            "historical data",
            "session_last",
            "as id",
            "as turn",
        ] {
            assert!(instructions.contains(expected), "{instructions}");
        }

        assert!(!instructions.contains("due session last"));

        let listed = peer.call("tools/list", json!({})).await;
        let names = tool_names(&listed);
        assert!(!names.contains(&"search") && !names.contains(&"sessions"));
        for (name, required) in [
            ("recall_search", "query"),
            ("recall_find", "query"),
            ("recall_sessions", "action"),
        ] {
            let tool = listed["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|tool| tool["name"] == name)
                .unwrap();
            assert_eq!(tool["inputSchema"]["type"], "object");
            assert_eq!(tool["inputSchema"]["required"], json!([required]));
            let description = tool["description"].as_str().unwrap();
            assert!(description.contains(name));
            if matches!(name, "recall_search" | "recall_find") {
                assert!(description.contains("include_noise=true"), "{description}");
                assert!(description.contains("detail=true"), "{description}");
            }
            if name == "recall_find" {
                for phrase in [
                    "session_last",
                    "id and turn",
                    "within a time budget",
                    "returned session file",
                ] {
                    assert!(description.contains(phrase), "{description}");
                }
                assert!(!description.contains("due session last"));
            }
        }

        for (command, input) in [
            (vec!["list"], json!({"action":"list"})),
            (
                vec!["show", ID_A],
                json!({"action":"show","session_id":ID_A}),
            ),
            (
                vec!["transcript", ID_A],
                json!({"action":"transcript","session_id":ID_A}),
            ),
            (
                vec!["text", ID_A],
                json!({"action":"text","session_id":ID_A}),
            ),
        ] {
            let tool = peer.tool("recall_sessions", input).await;
            assert_eq!(tool, cli(&f, &command).await);
            let output = tool.to_string();
            assert!(output.contains("[redacted:"), "{tool}");
            assert!(!output.contains(secret), "{tool}");
        }

        let search = peer.tool("recall_search", json!({"query":"needle"})).await;
        assert_eq!(search["sessions_matched"], 2, "{search}");
        assert!(search.to_string().contains("[redacted:"));
        assert!(!search.to_string().contains(secret));
        assert_eq!(
            without_refresh_timing(search),
            without_refresh_timing(cli(&f, &["search", "needle"]).await)
        );

        let find = peer.tool("recall_find", json!({"query":"needle"})).await;
        assert_eq!(find["sessions_matched"], 2, "{find}");
        let hit = find["hits"]
            .as_array()
            .unwrap()
            .iter()
            .find(|hit| hit["session_id"] == ID_A)
            .unwrap();
        assert_eq!(hit["turns_total"], 1);
        assert_eq!(hit["matches"][0]["turn"], 1);
        assert!(find.to_string().contains("[redacted:"));
        assert!(!find.to_string().contains(secret));
        assert_eq!(
            without_refresh_timing(find),
            without_refresh_timing(cli(&f, &["find", "needle"]).await)
        );
        let raw = cli(&f, &["find", "needle", "--no-redact"]).await;
        assert!(raw.to_string().contains(secret));

        let resources = peer.call("resources/templates/list", json!({})).await;
        for template in resources["resourceTemplates"].as_array().unwrap() {
            assert!(
                template["description"]
                    .as_str()
                    .unwrap()
                    .contains("historical session data")
            );
        }
        let mut templates = resources["resourceTemplates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|template| template["uriTemplate"].as_str().unwrap())
            .collect::<Vec<_>>();
        templates.sort_unstable();
        assert_eq!(
            templates,
            [
                "session://{provider}/{id}",
                "session://{provider}/{id}/transcript"
            ]
        );
        for (suffix, action) in [("", "show"), ("/transcript", "transcript")] {
            let uri = format!("session://claude/{ID_A}{suffix}");
            let read = peer.call("resources/read", json!({"uri":uri})).await;
            let content = &read["contents"][0];
            assert_eq!(content["uri"], uri);
            let text = content["text"].as_str().unwrap();
            assert!(!text.contains(secret));
            assert_eq!(
                serde_json::from_str::<Value>(text).unwrap(),
                cli(&f, &[action, ID_A]).await
            );
        }
        assert_resource_error(&mut peer, "session://unknown/id", -32602, None).await;
        assert_resource_error(
            &mut peer,
            "session://claude/absent",
            -32602,
            Some("session_lookup"),
        )
        .await;
    }

    #[tokio::test]
    async fn recall_index_finishes_an_index_the_search_budget_left_pending() {
        let f = Fixture::new();
        f.claude("-w", ID_A, &[claude_user("/w", "needle one")], 20);
        f.codex(
            ID_B,
            &[
                codex_meta("/other", json!("cli")),
                codex_user_item("needle two"),
            ],
            10,
        );
        // No CLI index: the server starts with an empty cache and a zero search budget.
        let mut peer = Peer::start_with(f.dir.path(), None, |command| {
            recall_roots(command, &f);
            command.env("DUE_RECALL_INDEX_BUDGET_MS", "0");
        });
        peer.initialize().await;
        let search = peer.tool("recall_search", json!({"query":"needle"})).await;
        assert!(
            search["coverage"]["refresh"]["pending"].as_u64().unwrap() > 0,
            "{search}"
        );
        assert!(
            search["note"]
                .as_str()
                .unwrap()
                .contains("recall index tool"),
            "{search}"
        );

        let report = peer.tool("recall_index", json!({"budget_ms": 60000})).await;
        assert_eq!(report["pending"], 0, "{report}");
        assert_eq!(report["failed"], 0, "{report}");

        let search = peer.tool("recall_search", json!({"query":"needle"})).await;
        assert_eq!(search["sessions_matched"], 2, "{search}");
        assert_eq!(search["coverage"]["refresh"]["pending"], 0, "{search}");
    }

    #[tokio::test]
    async fn refused_or_unopenable_recall_home_keeps_other_tools_available() {
        for (legacy, message) in [
            (true, "protected legacy index"),
            (false, "cannot open due recall index directory"),
        ] {
            let f = Fixture::new();
            let home = f.dir.path().join("legacy");
            if legacy {
                fs::create_dir(&home).unwrap();
                fs::write(home.join("index.db"), "untouched legacy database").unwrap();
            } else {
                fs::write(&home, "a regular file").unwrap();
            }
            let mut peer = Peer::start_with(f.dir.path(), None, |command| {
                recall_roots(command, &f);
                command.env("DUE_RECALL_HOME", &home);
                if !legacy {
                    command.env("TROVADOR_HOME", f.dir.path().join("other"));
                }
            });
            peer.initialize().await;
            for (name, arguments) in [
                ("recall_search", json!({"query":"needle"})),
                ("recall_find", json!({"query":"needle"})),
                ("recall_sessions", json!({"action":"list"})),
            ] {
                let error = peer
                    .call("tools/call", json!({"name":name,"arguments":arguments}))
                    .await;
                assert_eq!(error["isError"], true, "{error}");
                assert_eq!(
                    error["structuredContent"]["error"]["kind"],
                    "index_unavailable"
                );
                assert!(
                    error["content"][0]["text"]
                        .as_str()
                        .unwrap()
                        .contains(message),
                    "{error}"
                );
            }
            for suffix in ["", "/transcript"] {
                assert_resource_error(
                    &mut peer,
                    &format!("session://claude/{ID_A}{suffix}"),
                    -32603,
                    Some("index_unavailable"),
                )
                .await;
            }
            peer.tool("session_list", json!({})).await;
            if legacy {
                assert_eq!(fs::read_dir(&home).unwrap().count(), 1);
                assert_eq!(
                    fs::read_to_string(home.join("index.db")).unwrap(),
                    "untouched legacy database"
                );
            }
        }
    }

    #[tokio::test]
    async fn recall_hints_name_the_due_commands_and_settings() {
        let f = Fixture::new();
        f.claude(
            "-elsewhere",
            ID_A,
            &[claude_user("/elsewhere", &"searchable text ".repeat(100))],
            20,
        );
        let mut peer = Peer::start_with(f.dir.path(), None, |command| {
            recall_roots(command, &f);
            command
                .env("DUE_RECALL_RESUME_LIMIT", "1")
                .env("DUE_RECALL_RESPONSE_MAX_CHARS", "100")
                .env("DUE_RECALL_OFFSET_MAX", "30");
        });
        peer.initialize().await;
        let show = peer
            .tool(
                "recall_sessions",
                json!({"action":"show","session_id":ID_A}),
            )
            .await;
        assert!(
            show["resume_blocked_by"]
                .as_str()
                .unwrap()
                .contains("with recall_sessions action=text"),
            "{show}"
        );
        let text = peer
            .tool(
                "recall_sessions",
                json!({"action":"text","session_id":ID_A}),
            )
            .await;
        let hint = text["truncated"]["continue_with"].as_str().unwrap();
        assert!(hint.starts_with("recall_sessions action=text "), "{hint}");
        assert!(hint.contains("due recall text "), "{hint}");
        let error = peer
            .call(
                "tools/call",
                json!({"name":"recall_search","arguments":{"query":"searchable","offset":31}}),
            )
            .await;
        assert_eq!(error["isError"], true, "{error}");
        let message = error["content"][0]["text"].as_str().unwrap();
        assert!(message.contains("DUE_RECALL_OFFSET_MAX"), "{error}");
        assert_eq!(
            error["structuredContent"]["error"],
            json!({"kind":"invalid_input","message":message}),
        );

        f.claude(
            "-elsewhere",
            ID_A,
            &[claude_user("/elsewhere", "replaced")],
            20,
        );
        let stale = peer
            .call(
                "tools/call",
                json!({
                    "name":"recall_sessions", "arguments":{
                        "action":"text", "session_id":ID_A,"expected_revision":text["revision"]
                    }
                }),
            )
            .await;
        assert_eq!(stale["isError"], true, "{stale}");
        assert_eq!(
            stale["structuredContent"]["error"]["kind"], "revision_mismatch",
            "{stale}"
        );

        let secret = "sk-ant-fake-abcdefghijklmnopqrstuvwxyz";
        let missing = peer
            .call(
                "tools/call",
                json!({
                    "name":"recall_sessions", "arguments":{"action":"show","session_id":secret}
                }),
            )
            .await;
        let message = missing["content"][0]["text"].as_str().unwrap();
        assert!(message.contains("[redacted:"), "{missing}");
        assert!(!message.contains(secret), "{missing}");
        assert_eq!(
            missing["structuredContent"]["error"],
            json!({"kind":"session_lookup","message":message}),
        );

        fs::create_dir_all(f.paths.home.join(due_recall::index::file_name())).unwrap();
        let index_error = peer
            .call(
                "tools/call",
                json!({
                    "name":"recall_search", "arguments":{"query":"searchable"}
                }),
            )
            .await;
        assert_eq!(index_error["isError"], true, "{index_error}");
        assert_eq!(
            index_error["structuredContent"]["error"]["kind"], "index_unavailable",
            "{index_error}"
        );
    }

    async fn lock_index(f: &Fixture) -> Child {
        cli(f, &["index"]).await;
        let mut lock = Command::new("python3")
            .args([
                "-c",
                "import sqlite3, sys\nwith sqlite3.connect(sys.argv[1]) as db:\n    db.execute('BEGIN IMMEDIATE')\n    print('ready', flush=True)\n    sys.stdin.read()",
            ])
            .arg(f.paths.home.join(due_recall::index::file_name()))
            .env("HOME", f.dir.path())
            .env_remove("CODEX_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut ready = BufReader::new(lock.stdout.take().unwrap()).lines();
        assert_eq!(
            timeout(DEADLINE, ready.next_line())
                .await
                .unwrap()
                .unwrap()
                .as_deref(),
            Some("ready")
        );
        lock
    }

    async fn start_recall_query(peer: &mut Peer, name: &str, marker: &str) -> u64 {
        let mut stderr = BufReader::new(peer.child.stderr.take().unwrap()).lines();
        peer.initialize().await;
        let pending = peer
            .request(
                "tools/call",
                json!({"name":name,"arguments":{"query":"needle"}}),
            )
            .await;
        timeout(DEADLINE, async {
            while let Some(line) = stderr.next_line().await.unwrap() {
                if line.contains(marker) {
                    return;
                }
            }
            panic!("server exited before {name} logged {marker}");
        })
        .await
        .unwrap_or_else(|_| panic!("{name} never logged {marker}"));
        // Drain the remaining diagnostics independently of the transport.
        tokio::spawn(
            async move { while stderr.next_line().await.is_ok_and(|line| line.is_some()) {} },
        );
        pending
    }

    fn lock_test_roots(command: &mut Command, f: &Fixture) {
        recall_roots(command, f);
        command
            .env("DUE_RECALL_LOG", "due_recall::mcp=debug")
            .env("DUE_RECALL_INDEX_BUDGET_MS", "120000")
            .stderr(Stdio::piped());
    }

    const RECALL_QUERIES: [&str; 2] = ["recall_search", "recall_find"];
    const LOCK_MARKER: &str = "waiting for recall index lock";
    const PLACEMENT_MARKER: &str = "reading turn starts for find";

    #[tokio::test]
    async fn recall_capacity_stays_bounded_through_cancellation_and_does_not_block_run() {
        for name in RECALL_QUERIES {
            assert_capacity_while_recall_is_locked(name).await;
        }
    }

    async fn assert_capacity_while_recall_is_locked(name: &str) {
        let f = Fixture::new();
        let mut lock = lock_index(&f).await;
        let mut peer = oneshot_peer_with(f.dir.path(), "claude", "success", |command| {
            lock_test_roots(command, &f);
        });
        let pending = start_recall_query(&mut peer, name, LOCK_MARKER).await;

        // Task admission acknowledges run without waiting for its provider to finish.
        let run = peer
            .call("tools/call", json!({
                "name":"run","arguments":{"provider":"claude","prompt":"Answer while Recall is busy."},
                "task":{}
            }))
            .await;
        let task_id = &run["task"]["taskId"];
        assert!(task_id.is_string(), "{run}");
        let resident = peer
            .tool(
                "spawn",
                json!({"provider":"codex","prompt":"Resident worker"}),
            )
            .await;
        let waited = peer
            .tool("wait", json!({"runs":[resident["run"]],"timeout_ms":0}))
            .await;
        assert!(waited["condition_met"].is_boolean(), "{waited}");
        peer.tool("session_list", json!({})).await;

        let busy = peer
            .call(
                "tools/call",
                json!({"name":"recall_sessions","arguments":{"action":"list"}}),
            )
            .await;
        assert_eq!(busy["isError"], true, "{busy}");
        assert_eq!(busy["structuredContent"]["error"]["kind"], "busy", "{busy}");
        assert_resource_error(
            &mut peer,
            &format!("session://claude/{ID_A}"),
            -32603,
            Some("busy"),
        )
        .await;

        peer.cancel(pending).await;
        // An invalid query can take the slot without needing the still-locked database.
        // The writer stays locked until after this assertion, so timeout cannot free the slot.
        assert_recall_slot_released(&mut peer, pending, name).await;
        assert!(lock.try_wait().unwrap().is_none());
        drop(lock.stdin.take());
        assert!(lock.wait().await.unwrap().success());

        let result = task_result(&mut peer, task_id).await;
        assert_eq!(
            result["structuredContent"]["status"], "succeeded",
            "{result}"
        );
    }

    async fn assert_recall_slot_released(peer: &mut Peer, pending: u64, name: &str) {
        timeout(Duration::from_secs(2), async {
            loop {
                let id = peer
                    .request("tools/call", json!({"name":name,"arguments":{"query":""}}))
                    .await;
                let result = loop {
                    let response = peer.receive().await;
                    if response["id"] == id {
                        break response["result"].clone();
                    }
                    assert_eq!(response["id"], pending, "{response}");
                    assert_eq!(
                        response["result"]["structuredContent"]["error"]["kind"], "cancelled",
                        "{response}"
                    );
                };
                let kind = &result["structuredContent"]["error"]["kind"];
                if kind != "busy" {
                    assert_eq!(kind, "invalid_input", "{result}");
                    break;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("cancelled query did not release the recall slot");
    }

    async fn stop_peer(mut peer: Peer, disconnect: bool) {
        let child = if disconnect {
            drop(peer.input);
            &mut peer.child
        } else {
            let pid = peer.child.id().unwrap();
            assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGTERM) }, 0);
            &mut peer.child
        };
        let exit = timeout(Duration::from_secs(2), child.wait())
            .await
            .expect("server did not exit while recall was busy")
            .unwrap();
        assert!(exit.success(), "{exit:?}");
    }

    #[tokio::test]
    async fn shutdown_stops_a_recall_query_waiting_on_sqlite() {
        for name in RECALL_QUERIES {
            for disconnect in [false, true] {
                let f = Fixture::new();
                let mut lock = lock_index(&f).await;
                let mut peer =
                    Peer::start_with(f.dir.path(), None, |command| lock_test_roots(command, &f));
                start_recall_query(&mut peer, name, LOCK_MARKER).await;
                stop_peer(peer, disconnect).await;
                assert!(lock.try_wait().unwrap().is_none());
                drop(lock.stdin.take());
                assert!(lock.wait().await.unwrap().success());
            }
        }
    }

    async fn placement_fixture() -> Fixture {
        use std::io::Write;
        let f = Fixture::new();
        let path = f.claude("-work", ID_A, &[claude_user("/work", "needle")], 20);
        let mut tail = fs::OpenOptions::new().append(true).open(path).unwrap();
        // The projection has to consume this omitted run before returning another record.
        let lines = b"{\"type\":\"progress\"}\n".repeat(400_000);
        tail.write_all(&lines).unwrap();
        cli(&f, &["index"]).await;
        f
    }

    fn placement_peer(f: &Fixture, work: &Path) -> Peer {
        Peer::start_with(work, None, |command| {
            recall_roots(command, f);
            command
                .env("DUE_RECALL_LOG", "due_recall::find=debug")
                .env("DUE_RECALL_FIND_BUDGET_MS", "120000")
                .stderr(Stdio::piped());
        })
    }

    #[tokio::test]
    async fn cancelling_find_during_placement_releases_the_recall_slot() {
        let f = placement_fixture().await;
        let work = tempfile::tempdir().unwrap();
        let mut peer = placement_peer(&f, work.path());
        let pending = start_recall_query(&mut peer, "recall_find", PLACEMENT_MARKER).await;
        peer.cancel(pending).await;
        assert_recall_slot_released(&mut peer, pending, "recall_search").await;
    }

    #[tokio::test]
    async fn shutdown_stops_find_during_placement() {
        let f = placement_fixture().await;
        for disconnect in [false, true] {
            let work = tempfile::tempdir().unwrap();
            let mut peer = placement_peer(&f, work.path());
            start_recall_query(&mut peer, "recall_find", PLACEMENT_MARKER).await;
            stop_peer(peer, disconnect).await;
        }
    }
}
