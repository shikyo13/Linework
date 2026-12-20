//! Exercise the installed interfaces with a disposable profile and work tree.
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};
use tempfile::tempdir;

fn lw(root: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_lw"));
    c.current_dir(root).env("LINEWORK_PROFILE", root.join(".profile"));
    c
}
fn request(root: &Path, args: &[&str], body: Option<&Value>) -> Value {
    let mut c = lw(root)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(v) = body {
        writeln!(c.stdin.take().unwrap(), "{v}").unwrap();
    }
    let o = c.wait_with_output().unwrap();
    assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice(&o.stdout).unwrap()
}
fn server(root: &Path, data: &[Value]) -> Vec<Value> {
    let mut c = lw(root)
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let messages = data.iter().map(|v| format!("{v}\n")).collect::<String>();
    c.stdin.take().unwrap().write_all(messages.as_bytes()).unwrap();
    let o = c.wait_with_output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect()
}
fn call(id: u32, name: &str, args: Value) -> Value {
    json!({"id":id,"jsonrpc":"2.0","method":"tools/call","params":{"name":name,"arguments":args}})
}
fn body(v: &Value) -> &str {
    assert_eq!(v["result"]["isError"], false, "{v}");
    v["result"]["content"][0]["text"].as_str().unwrap()
}
#[test]
fn scoped_search_groups_even_unscoped_lines_under_their_path() {
    let d = tempdir().unwrap();
    let file = d.path().join("input.rs");
    fs::write(&file, "// needle\n// context\n\n\n\n// needle\n").unwrap();
    let args = json!({"path":file, "pattern":"needle", "scope":true, "context":1});
    let responses = server(d.path(), &[call(1, "search", args)]);
    let text = body(&responses[0]);
    assert!(text.starts_with(&format!("{}\n1:// needle", file.display())), "{text}");
    assert!(text.contains("\n--\n") && !text.contains("\n0-") && text.ends_with("6:// needle\n"), "{text}");
}

#[test]
fn search_tools_read_without_granting_file_output() {
    let d = tempdir().unwrap();
    let file = d.path().join("input.txt");
    fs::write(&file, "one\ntwo(1)\nthree\n").unwrap();
    let list = server(d.path(), &[json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})]);
    let tools = list[0]["result"]["tools"].as_array().unwrap();
    let by_name = |n: &str| tools.iter().find(|t| t["name"] == n).unwrap();
    for (read, export) in [("search", "find"), ("search_count", "count")] {
        let out = d.path().join(export);
        assert_eq!(by_name(read)["annotations"]["readOnlyHint"], true);
        assert!(by_name(read)["inputSchema"]["properties"].get("output").is_none());
        assert!(by_name(export)["inputSchema"]["properties"].get("output").is_some());
        let mut args = json!({"path":file, "pattern":"two(1)", "fixed":true});
        let plain = call(1, read, args.clone());
        args["json"] = json!(true);
        let structured = call(2, read, args.clone());
        args.as_object_mut().unwrap().remove("json");
        args["output"] = json!(out);
        let denied = call(3, read, args.clone());
        let results = server(d.path(), &[plain, structured, denied.clone()]);
        let expected = if read == "search" { "input.txt\n2:two(1)" } else { ":1" };
        let text = body(&results[0]);
        assert!(text.contains("input.txt") && text.trim_end().ends_with(expected), "{text}");
        assert!(body(&results[1]).contains("\"summary\""));
        assert_eq!(results[2]["result"]["isError"], true);
        assert!(!out.exists());
        body(&server(d.path(), &[call(4, export, args)])[0]);
        assert!(out.is_file());
        fs::write(&out, "unchanged").unwrap();
        assert_eq!(server(d.path(), &[denied])[0]["result"]["isError"], true);
        assert_eq!(fs::read_to_string(&out).unwrap(), "unchanged");
    }
}

#[test]
fn search_alias_uses_find_even_for_command_names_and_literal_search() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/example.txt"), "needle\nsearch\ncount\n").unwrap();
    let invoke = |args: &[&str]| lw(root).args(args).output().unwrap();
    for (args, reference) in [
        (&["search", "needle", "src"][..], &["find", "needle", "src"][..]),
        (&["search", "src", "needle"], &["find", "needle", "src"]),
        (&["search", "src", "needle|count"], &["find", "needle|count", "src"]),
        (&["search", "src", "src/example.txt"], &["find", "src", "src/example.txt"]),
        (&["search", "-ni", "NEEDLE", "src"], &["find", "-ni", "NEEDLE", "src"]),
        (&["search", "count", "src"], &["find", "count", "src"]),
        (&["search", "search", "src"], &["-e", "search", "src"]),
        (&["search", "absent", "src"], &["find", "absent", "src"]),
        (&["search", "--help"], &["help", "find"]),
        (&["help", "search"], &["help", "find"]),
    ] {
        let expected = invoke(reference);
        let got = invoke(args);
        assert_eq!(got.status.code(), expected.status.code(), "{args:?}");
        assert_eq!(got.stdout, expected.stdout, "{args:?}");
        assert_eq!(got.stderr, expected.stderr, "{args:?}");
    }
}

#[test]
fn diagnostics_keep_failing_command_status_and_replay_the_log() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let out = lw(root)
        .args(["diagnose", "--", env!("CARGO_BIN_EXE_lw"), "lines", "missing.txt"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["exit_code"], 2);
    assert_eq!(v["incomplete"], true);
    let log = v["log"].as_str().unwrap();
    assert!(fs::read_to_string(log).unwrap().contains("missing.txt"));
    let rpc = server(root, &[call(1, "diagnose", json!({"log":log,"exit_code":2}))]);
    assert_eq!(serde_json::from_str::<Value>(body(&rpc[0])).unwrap(), v);
    let o = lw(root)
        .args(["diagnose", "--", "no_such_program_97377.exe"])
        .output()
        .unwrap();
    assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("could not launch"));
}
#[test]
fn diagnostics_keep_locations_across_chunks_and_reject_silent_loss() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let compiler = json!({"reason":"compiler-message","message":{"level":"error","message":"wrong type","spans":[{"is_primary":true,"file_name":"main.rs","line_start":7,"column_start":2,"text":[{"text":"return false"}]}]}});
    let log=format!("{}\n{compiler}\n{compiler}\nthread 'parent' panicked at src/lib.rs:22:8:\nassertion failed: guard\nerror: test failed, to rerun pass `--test copy`\n{}", "ok\n".repeat(349_524),"other\n".repeat(100));
    fs::write(root.join("log"), log).unwrap();
    let v = request(root, &["diagnose", "--log", "log", "--exit-code", "101"], None);
    let a = v["diagnostics"].as_array().unwrap();
    assert_eq!(a.len(), 4, "{v}");
    assert_eq!(a[0]["log_line"], 349526);
    assert_eq!(a[0]["source"]["line"], 7);
    assert_eq!(a[1]["source"]["line"], 22);
    assert_eq!(v["rerun_targets"][0], "--test copy");
    let clipped = request(root, &["diagnose", "--log", "log", "--budget", "400"], None);
    assert_eq!(clipped["incomplete"], true);
    assert!(clipped.to_string().len() < 400);
}
#[test]
fn batch_orders_results_and_never_combines_over_a_write() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("a.rs"), "fn alpha() { old() }\nfn beta() {}\n").unwrap();
    fs::write(root.join("b.rs"), "fn other() {}\n").unwrap();
    let args = json!({"requests":[{"path":"a.rs","names":["alpha"]},{"path":"b.rs","names":["other"]},{"path":"a.rs","names":["beta"]},{"path":"missing.rs","names":["oops"]}]});
    let cli = request(root, &["batch", "-"], Some(&args));
    assert_eq!(cli["files"], 3);
    assert!(cli["results"][3]["error"].is_string());
    let show = |id, n| call(id, "show", json!({"names":[n],"paths":["a.rs"]}));
    let v = server(
        root,
        &[
            call(9, "batch", args),
            show(1, "alpha"),
            show(2, "beta"),
            call(
                3,
                "replace",
                json!({"path":"a.rs","old":"old","new":"new","preview":false,"fixed":true}),
            ),
            show(4, "alpha"),
            show(5, "old"),
            show(6, "new"),
        ],
    );
    assert_eq!(v.len(), 7);
    assert_eq!(serde_json::from_str::<Value>(body(&v[0])).unwrap(), cli);
    assert_eq!(body(&v[1]), cli["results"][0]["text"]);
    assert_eq!(body(&v[2]), cli["results"][2]["text"]);
    assert!(body(&v[1]).contains("old()"));
    assert!(body(&v[4]).contains("new()"));
    assert!(body(&v[5]).contains("not found"));
    assert!(body(&v[6]).contains("new()"));
    for (i, msg) in v.iter().enumerate().skip(1) {
        assert_eq!(msg["id"], i);
    }
}
#[test]
fn change_context_finds_callers_tests_and_matching_revision() {
    let d = tempdir().unwrap();
    let root = d.path();
    let git = |args: &[&str]| {
        let o = Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@localhost",
                "-c",
                "commit.gpgSign=false",
                "-c",
                "core.hooksPath=disabled",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    };
    git(&["init", "--quiet"]);
    let lib = root.join("my functions.rs");
    fs::write(&lib, "fn answer() -> u32 {\n    3\n}\n").unwrap();
    fs::write(
        root.join("client.rs"),
        "// answer()\nfn caller() { answer(); }\nfn noise() { let _ = \"answer()\"; }\n",
    )
    .unwrap();
    fs::write(
        root.join("suite.rs"),
        "#[test]\nfn check_result() { assert_eq!(answer(), 4); }\n",
    )
    .unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "base"]);
    let text = "fn answer() -> u32 {\n    4\n}\n";
    fs::write(lib, text).unwrap();
    let diff = request(root, &["context"], None);
    assert_eq!(diff["definitions"][0]["name"], "answer", "{diff}");
    assert_eq!(diff["changes"][0]["line"], 2);
    assert_eq!(diff["changes"][0]["blake3"], blake3::hash(text.as_bytes()).to_string());
    assert_eq!(diff["callers"].as_array().unwrap().len(), 1, "{diff}");
    assert_eq!(diff["callers"][0]["enclosing"], "caller");
    assert_eq!(diff["tests"][0]["enclosing"], "check_result");
    let focus = request(root, &["context", "--at", "my functions.rs:2"], None);
    assert_eq!(diff["tests"], focus["tests"]);
    let outside = lw(root)
        .args(["context", "--at", "my functions.rs:200"])
        .output()
        .unwrap();
    assert!(!outside.status.success());
}
#[test]
fn edit_validates_every_source_before_saving_and_restores_exact_bytes() {
    let d = tempdir().unwrap();
    let root = d.path();
    let (a, b) = (root.join("a.rs"), root.join("b.rs"));
    let old = "\u{feff}const A: &str = \"α\";\r\nconst B: i32 = 3;\r\n";
    fs::write(&a, old).unwrap();
    fs::write(&b, "foo\nfoo\n").unwrap();
    let preview = json!({"changes":[
        {"path":"a.rs","old":"α","new":"longer β","blake3":blake3::hash(old.as_bytes()).to_string()},
        {"path":"a.rs","old":"= 3;","new":"= 400;"},
        {"path":"b.rs","old":"foo","new":"bar","line":2}
    ]});
    let result = request(root, &["edit", "-"], Some(&preview));
    let id = result["id"].as_str().unwrap();
    assert_eq!(result["status"], "preview");
    assert_eq!(fs::read_to_string(&a).unwrap(), old);
    fs::write(&b, "xyz\nfoo\n").unwrap();
    let stale = lw(root).args(["edit", "--apply", id]).output().unwrap();
    assert!(!stale.status.success());
    assert_eq!(fs::read_to_string(&a).unwrap(), old);
    assert_eq!(fs::read_to_string(&b).unwrap(), "xyz\nfoo\n");
    fs::write(&b, "foo\nfoo\n").unwrap();
    let v = request(root, &["edit", "--apply", id], None);
    assert_eq!(v["status"], "applied");
    assert_eq!(
        fs::read_to_string(&a).unwrap(),
        old.replace('α', "longer β").replace("= 3;", "= 400;")
    );
    assert_eq!(fs::read_to_string(&b).unwrap(), "foo\nbar\n");
    assert!(!lw(root)
        .args(["edit", "--apply", id])
        .output()
        .unwrap()
        .status
        .success());
    fs::write(&b, "own\nbar\n").unwrap();
    assert!(!lw(root).args(["edit", "--undo", id]).output().unwrap().status.success());
    assert_eq!(fs::read_to_string(&b).unwrap(), "own\nbar\n");
    assert!(fs::read_to_string(&a).unwrap().contains("longer β"));
    fs::write(&b, "foo\nbar\n").unwrap();
    let result = server(root, &[call(1, "edit", json!({"undo":id}))]);
    assert_eq!(
        serde_json::from_str::<Value>(body(&result[0])).unwrap()["status"],
        "undone"
    );
    assert_eq!(fs::read(&a).unwrap(), old.as_bytes());
    assert_eq!(fs::read_to_string(&b).unwrap(), "foo\nfoo\n");
}
#[test]
fn edit_refuses_ambiguous_overlapping_tampered_or_linked_inputs() {
    let d = tempdir().unwrap();
    let root = d.path();
    fs::write(root.join("a.txt"), "abcabc").unwrap();
    for changes in [
        json!([{"path":"a.txt","old":"ab","new":"x"}]),
        json!([{"path":"a.txt","old":"abcab","new":"r"},{"path":"a.txt","old":"bca","new":"w"}]),
        json!([{"path":"a.txt","old":"abcabc","new":"x","blake3":"wrong"}]),
    ] {
        let r = server(root, &[call(1, "edit", json!({"changes":changes}))]);
        assert_eq!(r[0]["result"]["isError"], true);
    }
    let plan = json!({"changes":[{"path":"a.txt","old":"abcabc","new":"x"}]});
    let v = request(root, &["edit", "-"], Some(&plan));
    let id = v["id"].as_str().unwrap();
    fs::write(
        root.join(".profile").join("transactions").join(id).join("plan.json"),
        "{}",
    )
    .unwrap();
    assert!(!lw(root)
        .args(["edit", "--apply", id])
        .output()
        .unwrap()
        .status
        .success());
    fs::hard_link(root.join("a.txt"), root.join("alias.txt")).unwrap();
    let r = server(root, &[call(1, "edit", plan)]);
    assert_eq!(r[0]["result"]["isError"], true);
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "abcabc");
}
#[test]
fn recover_handles_an_interrupted_save_without_overwriting_a_later_writer() {
    let d = tempdir().unwrap();
    let root = d.path();
    let a = root.join("a.txt");
    let b = root.join("b.txt");
    fs::write(&a, "first").unwrap();
    fs::write(&b, "second").unwrap();
    let plan = json!({"changes":[{"path":"a.txt","old":"first","new":"1"},{"path":"b.txt","old":"second","new":"2"}]});
    let v = request(root, &["edit", "-"], Some(&plan));
    let id = v["id"].as_str().unwrap();
    let ledger = root.join(".profile").join("transactions").join(id);
    // Recreate the exact on-disk state after a process dies following save 1.
    fs::write(ledger.join("started"), "1").unwrap();
    fs::write(ledger.join("saving-0"), "1").unwrap();
    fs::write(&a, "1").unwrap();
    fs::write(&b, "other writer").unwrap();
    let r = request(root, &["edit", "--recover", id], None);
    assert_eq!(r["status"], "aborted");
    assert_eq!(fs::read_to_string(&a).unwrap(), "first");
    assert_eq!(fs::read_to_string(&b).unwrap(), "other writer");
    fs::write(&b, "second").unwrap();
    let v = request(root, &["edit", "-"], Some(&plan));
    let id = v["id"].as_str().unwrap();
    let ledger = root.join(".profile").join("transactions").join(id);
    for m in ["started", "saving-0", "saving-1"] {
        fs::write(ledger.join(m), "1").unwrap();
    }
    fs::write(&a, "1").unwrap();
    fs::write(&b, "intervening edit").unwrap();
    assert!(!lw(root)
        .args(["edit", "--recover", id])
        .output()
        .unwrap()
        .status
        .success());
    assert_eq!(fs::read_to_string(&a).unwrap(), "first");
    assert_eq!(fs::read_to_string(&b).unwrap(), "intervening edit");
}
