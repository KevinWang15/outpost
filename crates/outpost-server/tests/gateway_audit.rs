//! The journal reader is a standalone, read-only host command.
use rusqlite::Connection;
use serde_json::Value;
use std::{fs, process::Command};

#[test]
fn inspect_legacy_journal_without_starting_or_upgrading_the_service() {
    let dir = tempfile::tempdir().unwrap();
    outpost_server::db::ensure_private_dir(dir.path()).unwrap();
    let file = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    let path = file.path();
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        "CREATE TABLE gateway_events (
            seq INTEGER PRIMARY KEY, at_ms INTEGER, id TEXT, account TEXT, login TEXT,
            workstation TEXT, revision TEXT, operation TEXT, bytes INTEGER, status INTEGER, results INTEGER
         );
         INSERT INTO gateway_events VALUES
            (1,0,'a','u','l','s','r','/api/targets',0,NULL,NULL),
            (2,1,'a','u','l','s','r','/api/targets',2,200,0),
            (4,2,'b','u','l','s','r','/api/targets',0,NULL,NULL);",
    ).unwrap();
    drop(db);
    let before = fs::read(path).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_outpost-server"))
            .current_dir(dir.path())
            .env("OUTPOST_DATA_DIR", dir.path().join("unused"))
            .env("OUTPOST_MODE", "gateway")
            .env("OUTPOST_GATEWAY_CONFIG", dir.path().join("missing.json"))
            .env("PORT", "invalid")
            .arg("--read-audit")
            .arg(path)
            .args(args)
            .output()
            .unwrap()
    };
    let page = |args: &[&str]| {
        let output = run(args);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>()
    };
    let all = page(&[]);
    assert_eq!(all.len(), 3);
    assert_eq!(all[0]["time"], "1970-01-01T00:00:00Z");
    assert_eq!(all[0]["phase"], "request");
    assert_eq!(all[1]["phase"], "response");
    assert_eq!(all[1]["resultCount"], 0);
    assert!(all[2]["noticeSha256"].is_null());
    assert_eq!(page(&["--limit", "2"]), all[1..]);
    assert_eq!(page(&["--after", "0", "--limit", "2"]), all[..2]);
    assert_eq!(page(&["--after", "2"]), all[2..]);
    assert!(page(&["--after", "4"]).is_empty());
    for args in [
        &["--limit", "0"][..],
        &["--limit", "1001"],
        &["--after", "-1"],
        &["--limit", "1", "--limit", "2"],
        &["--mode", "gateway"],
        &["--create-user", "alex@example.org"],
        &["--supervise-local"],
    ] {
        let output = run(args);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
    }
    assert_eq!(fs::read(path).unwrap(), before);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}
