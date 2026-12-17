//! Exercise actual image replacement on a single stdio connection.
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};
const EXE: &str = env!("CARGO_BIN_EXE_lw");

#[test]
fn hot_update_preserves_edits_and_request_ids() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let image = root.join(format!("lw{}", std::env::consts::EXE_SUFFIX));
    fs::copy(EXE, &image).unwrap();
    fs::write(root.join("sample.txt"), "a\n").unwrap();
    let start = || {
        Command::new(&image)
            .arg("serve")
            .current_dir(root)
            .env("LINEWORK_PROFILE", root.join("profile"))
            .env("RUNWAY_HOME", root.join("history"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let mut server = start();
    let mut input = server.stdin.take().unwrap();
    let mut replies = BufReader::new(server.stdout.take().unwrap()).lines();
    let read = |replies: &mut std::io::Lines<BufReader<std::process::ChildStdout>>, id: u64| {
        let line = replies.next().unwrap().unwrap();
        let answer: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(answer["id"], id, "{answer}");
        assert_eq!(answer["result"]["isError"], false, "{answer}");
        answer["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let call = |id: u64, name: &str, args: Value| json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":args}});
    writeln!(input, "{}", json!({"jsonrpc":"2.0","id":0,"method":"initialize",
        "params":{"clientInfo":{"name":"claude-code"},"protocolVersion":"2025-06-18"}})).unwrap();
    let greeting: Value = serde_json::from_str(&replies.next().unwrap().unwrap()).unwrap();
    assert_eq!(greeting["id"], 0);
    let record = root.join("history/sessions").join(format!("{}.json", server.id()));
    let info = |id| call(id, "info", json!({"path":"sample.txt"}));
    writeln!(input, "{}", info(1)).unwrap();
    let before = read(&mut replies, 1);
    // A missing or non-regular replacement must not displace the working image.
    let old = root.join("original");
    fs::rename(&image, &old).unwrap();
    fs::create_dir(&image).unwrap();
    writeln!(input, "{}", info(2)).unwrap();
    assert_eq!(read(&mut replies, 2), before);
    fs::remove_dir(&image).unwrap();
    fs::copy(EXE, &image).unwrap();
    // No request, not even a ping, may be needed to adopt the new image.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
    loop {
        let seen = fs::read(&record).ok().and_then(|v| serde_json::from_slice::<Value>(&v).ok());
        if let Some(s) = seen.filter(|s| s["worker"].is_u64() && s["state"] == "ready") {
            assert_eq!(s["client"], "claude");
            assert_eq!(s["tool"], "linework");
            assert_eq!(s["pid"], server.id());
            break;
        }
        assert!(std::time::Instant::now() < deadline, "idle replacement never arrived");
        std::thread::park_timeout(std::time::Duration::from_millis(40));
    }
    writeln!(input, "{}", info(3)).unwrap();
    assert_eq!(read(&mut replies, 3), before);
    #[cfg(windows)]
    let mut held = start();
    #[cfg(windows)]
    for id in [40, 41] {
        writeln!(
            input,
            "{}",
            call(id, "wait", json!({"pid":[held.id()],"timeout":"10s"}))
        )
        .unwrap();
    }
    writeln!(input, "{}", info(4)).unwrap();
    assert_eq!(read(&mut replies, 4), before);
    fs::rename(&image, root.join("second")).unwrap();
    fs::copy(EXE, &image).unwrap();
    writeln!(input, "{}", info(5)).unwrap();
    assert_eq!(read(&mut replies, 5), before);
    #[cfg(windows)]
    {
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":40}})
        )
        .unwrap();
        writeln!(input, "{}", info(6)).unwrap();
        assert_eq!(read(&mut replies, 6), before);
        drop(held.stdin.take());
        assert!(held.wait().unwrap().success());
        let end = read(&mut replies, 41);
        assert!(!end.to_lowercase().contains("timeout"), "{end}");
    }
    // A duplicated delivery would double the bytes again.
    writeln!(
        input,
        "{}",
        call(
            7,
            "replace",
            json!({"path":"sample.txt","old":"a","new":"aa","preview":false})
        )
    )
    .unwrap();
    read(&mut replies, 7);
    fs::rename(&image, root.join("third")).unwrap();
    fs::rename(old, &image).unwrap();
    writeln!(
        input,
        "{}",
        call(8, "lines", json!({"path":"sample.txt","from":1,"to":1}))
    )
    .unwrap();
    assert_eq!(read(&mut replies, 8).trim(), "aa");
    drop(input);
    assert!(replies.next().is_none());
    assert!(server.wait().unwrap().success());
    assert!(!record.exists());
}
