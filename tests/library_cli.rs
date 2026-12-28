//! Acceptance for `harness library verify`: the versioned lesson catalog, as a person runs it.
//!
//! Each test builds a disposable root and drives the binary Cargo built, so this exercises the
//! argument parsing, the exit codes and the JSON a script reads. Nothing here uses a model or the
//! network: the catalog is files on disk.

use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Lab {
    root: PathBuf,
}

impl Lab {
    fn new() -> Lab {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("harness2-library-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("library/harness")).expect("catalog");
        Lab { root }
    }

    fn write(&self, name: &str, body: &str) -> &Lab {
        std::fs::write(self.root.join("library/harness").join(name), body).expect("write");
        self
    }

    fn record(&self, name: &str, id: &str, lesson: &str, supersedes: Option<&str>) -> &Lab {
        let body = json!({
            "schema_version": 1,
            "id": id,
            "created_at": "2026-11-26T06:00:00Z",
            "scope": "editor-brief",
            "applies_to": ["editor-inv", "tests"],
            "lesson": lesson,
            "evidence": [{
                "run_id": "2026-11-26T00-29-38-pilot-m9d-commandcode-example",
                "verdict": "INCONCLUSIVE"
            }],
            "supersedes": supersedes,
        });
        self.write(name, &serde_json::to_string_pretty(&body).expect("json"))
    }

    fn harness(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_harness"))
            .args(args)
            .arg("--root")
            .arg(&self.root)
            .current_dir(&self.root)
            .output()
            .expect("run harness")
    }
}

#[test]
fn a_sound_catalog_exits_zero_and_lists_its_records_in_brief_order() {
    let lab = Lab::new();
    lab.record("ih-0002.json", "ih-0002", "второй урок", None);
    lab.write(
        "ih-0001.json",
        &json!({
            "schema_version": 1,
            "id": "ih-0001",
            "created_at": "2026-11-25T06:00:00Z",
            "scope": "editor-brief",
            "applies_to": ["editor-dom"],
            "lesson": "первый урок",
            "evidence": [{
                "run_id": "2026-11-25T16-49-02-pilot-m9d-commandcode-example",
                "verdict": "NO_CANDIDATE"
            }],
            "supersedes": null,
        })
        .to_string(),
    );

    let out = lab.harness(&["library", "verify"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("2 record(s) verified"), "{text}");

    let json_out = lab.harness(&["library", "verify", "--json"]);
    assert_eq!(json_out.status.code(), Some(0));
    let report: serde_json::Value =
        serde_json::from_slice(&json_out.stdout).expect("verify --json prints one document");
    assert_eq!(report["ok"], true);
    assert_eq!(report["records"], 2);
    // Ordered by created_at, then id — not by file name.
    assert_eq!(report["ids"], json!(["ih-0001", "ih-0002"]));
    assert_eq!(report["problems"], json!([]));
}

#[test]
fn superseded_records_are_reported_but_not_counted() {
    let lab = Lab::new();
    lab.record("old.json", "ih-0001", "старый урок", None);
    lab.record("new.json", "ih-0002", "новый урок", Some("ih-0001"));

    let out = lab.harness(&["library", "verify", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(report["records"], 1);
    assert_eq!(report["ids"], json!(["ih-0002"]));
    assert_eq!(report["superseded"], json!(["ih-0001"]));

    let text = String::from_utf8_lossy(&lab.harness(&["library", "verify"]).stdout).into_owned();
    assert!(text.contains("superseded"), "{text}");
    assert!(text.contains("ih-0001"), "{text}");
}

#[test]
fn a_broken_record_exits_one_and_names_the_file_and_the_rule() {
    let lab = Lab::new();
    lab.write("broken.json", "{ not json");
    let out = lab.harness(&["library", "verify"]);
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("broken.json"), "{text}");

    // The JSON form is the script's view: exit 1 and a non-empty problem list.
    let out = lab.harness(&["library", "verify", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json on failure");
    assert_eq!(report["ok"], false);
    assert_eq!(report["records"], 0);
    assert!(!report["problems"].as_array().expect("problems").is_empty());
}

#[test]
fn each_refused_rule_exits_one() {
    let cases: [(&str, String); 4] = [
        (
            "unknown field",
            json!({
                "schema_version": 1,
                "id": "ih-0001",
                "created_at": "2026-11-26T06:00:00Z",
                "scope": "editor-brief",
                "applies_to": ["editor-inv"],
                "lesson": "урок",
                "evidence": [{"run_id": "r", "verdict": "INCONCLUSIVE"}],
                "supersedes": null,
                "note": "лишнее",
            })
            .to_string(),
        ),
        (
            "schema version",
            json!({
                "schema_version": 2,
                "id": "ih-0001",
                "created_at": "2026-11-26T06:00:00Z",
                "scope": "editor-brief",
                "applies_to": ["editor-inv"],
                "lesson": "урок",
                "evidence": [{"run_id": "r", "verdict": "INCONCLUSIVE"}],
                "supersedes": null,
            })
            .to_string(),
        ),
        (
            "created_at",
            json!({
                "schema_version": 1,
                "id": "ih-0001",
                "created_at": "вчера",
                "scope": "editor-brief",
                "applies_to": ["editor-inv"],
                "lesson": "урок",
                "evidence": [{"run_id": "r", "verdict": "INCONCLUSIVE"}],
                "supersedes": null,
            })
            .to_string(),
        ),
        (
            "empty applies_to",
            json!({
                "schema_version": 1,
                "id": "ih-0001",
                "created_at": "2026-11-26T06:00:00Z",
                "scope": "editor-brief",
                "applies_to": [],
                "lesson": "урок",
                "evidence": [{"run_id": "r", "verdict": "INCONCLUSIVE"}],
                "supersedes": null,
            })
            .to_string(),
        ),
    ];
    for (name, body) in cases {
        let lab = Lab::new();
        lab.write("ih-0001.json", &body);
        let out = lab.harness(&["library", "verify"]);
        assert_eq!(
            out.status.code(),
            Some(1),
            "{name}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn an_empty_catalog_is_not_a_failure() {
    // A project that has not learned anything yet is a valid state, not a broken one.
    let lab = Lab::new();
    let out = lab.harness(&["library", "verify"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let out = lab.harness(&["library", "verify", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(report["records"], 0);
}

#[test]
fn a_wrong_invocation_exits_two() {
    let lab = Lab::new();
    for args in [
        vec!["library"],
        vec!["library", "check"],
        vec!["library", "--nope"],
    ] {
        let out = lab.harness(&args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
    }
}
