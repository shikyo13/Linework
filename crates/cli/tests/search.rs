use std::process::Command;

#[test]
fn search_alias_matches_find_and_forwards_help() {
    let invoke = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_lw"))
            .args(args)
            .output()
            .unwrap()
    };
    for (args, reference) in [
        (
            &["search", "COMMANDS", "src"][..],
            &["find", "COMMANDS", "src"][..],
        ),
        (&["search", "src", "COMMANDS"], &["find", "COMMANDS", "src"]),
        (
            &["search", "src", "COMMANDS|FILE_TOOLS"],
            &["find", "COMMANDS|FILE_TOOLS", "src"],
        ),
        (
            &["search", "src", "src/main.rs"],
            &["find", "src", "src/main.rs"],
        ),
        (
            &["search", "-ni", "commands", "src/main.rs"],
            &["find", "-ni", "commands", "src/main.rs"],
        ),
        (
            &["search", "count", "src/main.rs"],
            &["find", "count", "src/main.rs"],
        ),
        (
            &["search", "search", "src/main.rs"],
            &["-e", "search", "src/main.rs"],
        ),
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
