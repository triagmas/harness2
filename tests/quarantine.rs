//! M9-B acceptance tests: the quarantine is offline, opt-in, read-only data.
//!
//! Every test builds a disposable project under the OS temp directory, publishes one real M9-A
//! experiment there and then exercises the `harness quarantine` CLI as a user would.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use harness2::memory::{recall, relevant};
use harness2::tools::ToolContext;
use serde_json::Value;
use sha2::{Digest, Sha256};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_harness")
}

struct Lab {
    root: PathBuf,
}

impl Lab {
    fn new(tag: &str) -> Lab {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|since| since.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "harness-quarantine-{tag}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        for dir in [
            ".harness/skills/demo",
            ".harness/tool_descriptions",
            ".harness/sub_agents/reviewer",
            "library/harness",
            "plans/fixture",
        ] {
            fs::create_dir_all(root.join(dir)).expect("lab directories");
        }
        let lab = Lab { root };
        lab.write("AGENTS.md", "# instructions\n");
        lab.write("LongTermMEMORY.md", "# memory\n");
        lab.write("library/harness/notes.md", "# library\ntrusted note\n");
        lab.write(
            ".harness/harness.yaml",
            "name: m9b-lab\nalways_on:\n  - systemprompt.md\nalways_on_max: 8000\nskills_dir: skills\nsub_agents_dir: sub_agents\nscripts_dir: scripts\nproject_instructions: AGENTS.md\neditable:\n  - \"*.md\"\n",
        );
        lab.write(".harness/systemprompt.md", "M9-A baseline marker\n");
        lab.write(
            ".harness/skills/demo/SKILL.md",
            "---\nname: demo\ndescription: demo skill for M9-B tests\n---\nbody\n",
        );
        lab.write(
            ".harness/tool_descriptions/tool_guidance.md",
            "tool guidance\n",
        );
        lab.write(
            ".harness/sub_agents/reviewer/AGENT.md",
            "---\nmode: subagent\ndescription: reviewer for M9-B tests\ntools: read, bash\n---\n\n# reviewer\n",
        );
        lab.write(".harness/permissions.yaml", "deny: []\nallow: []\n");
        lab.write("plans/fixture/input.txt", "fixture input\n");
        lab.write(
            "plans/suite.json",
            r#"{"schema_version":1,"id":"m9b-suite","version":"1.0.0","title":"M9-B offline probe","description":"One case both trees satisfy.","rules":{"max_regressions":0,"required_must_pass":true,"min_candidate_pass_ratio":1.0},"cases":[{"id":"prompt-keeps-marker","required":true,"goal":"The probe reads the tree's prompt.","expectations":[{"id":"prompt","description":"Contains the baseline marker.","kind":"contains","value":"baseline marker"},{"id":"note","description":"Probe wrote a note.","kind":"non_empty"}]}]}"#,
        );
        lab
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.path(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("parent directory");
        }
        fs::write(&path, text).expect("write lab file");
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.path(rel)).expect("read lab file")
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(bin())
            .current_dir(&self.root)
            .args(args)
            .output()
            .expect("run harness")
    }

    fn plan(&self, invariant: &str) {
        let plan = serde_json::json!({
            "schema_version": 1,
            "id": "m9b-offline",
            "task": "Offline M9-B: a verified experiment the quarantine can import.",
            "fixture": "fixture",
            "suite": "suite.json",
            "proposals": [
                {"zone": "invariant", "path": "systemprompt.md", "content": invariant},
                {"zone": "domain", "path": "extra.md", "content": "domain proposal note\n"}
            ],
            "probe": {"steps": [
                {"op": "copy_harness", "from": "systemprompt.md", "to": "prompt.txt"},
                {"op": "read", "path": "prompt.txt", "id": "prompt"},
                {"op": "write", "path": "out/note.txt", "content": "probe note\n"},
                {"op": "sha256", "path": "out/note.txt", "id": "note"}
            ]},
            "budgets": {"wall_secs": 60, "files": 256, "requests": 64, "disk_bytes": 16777216, "spend_cents": 0}
        });
        self.write("plans/plan.json", &plan.to_string());
    }

    /// Publish one real M9-A run and return its id.
    fn experiment(&self) -> String {
        self.plan("M9-A baseline marker\ncandidate invariant line\n");
        self.experiment_from_plan()
    }

    fn experiment_from_plan(&self) -> String {
        let output = self.run(&["experiment", "--plan", "plans/plan.json"]);
        assert!(
            output.status.success(),
            "experiment failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .find_map(|line| line.strip_prefix("experiment: "))
            .expect("experiment id")
            .trim()
            .to_string()
    }

    fn candidate_id(&self, run: &str) -> String {
        let text = self.read(&format!("runs/{run}/experiment/experiment.json"));
        let value: Value = serde_json::from_str(&text).expect("experiment json");
        value["candidate_id"]
            .as_str()
            .expect("candidate id")
            .to_string()
    }

    fn add(&self, run: &str) -> Output {
        self.run(&["quarantine", "add", "--run", run])
    }

    fn preview(&self, candidate: &str, query: &str) -> Output {
        self.run(&[
            "quarantine",
            "preview",
            "--candidate",
            candidate,
            "--query",
            query,
        ])
    }

    fn enable_quarantine(&self) {
        let mut manifest = self.read(".harness/harness.yaml");
        manifest.push_str("retrieval:\n  quarantine:\n    enabled: true\n");
        self.write(".harness/harness.yaml", &manifest);
    }

    fn trusted_hash(&self) -> String {
        let mut files = Vec::new();
        for path in [
            self.path(".harness"),
            self.path("AGENTS.md"),
            self.path("LongTermMEMORY.md"),
            self.path("library/harness"),
        ] {
            collect_files(&path, &mut files);
        }
        files.sort();
        let mut hasher = Sha256::new();
        for path in files {
            let rel = path.strip_prefix(&self.root).unwrap_or(&path);
            hasher.update(rel.to_string_lossy().as_bytes());
            hasher.update([0]);
            hasher.update(fs::read(&path).expect("hash file"));
            hasher.update([0]);
        }
        format!("{:x}", hasher.finalize())
    }

    fn print_document(&self) -> String {
        let output = self.run(&["--print"]);
        assert!(
            output.status.success(),
            "--print failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn recall_text(&self, query: &str) -> String {
        recall(&ToolContext::new(self.root.clone()), query, None).unwrap_or_default()
    }

    fn relevant_text(&self, query: &str) -> String {
        relevant(&self.root, query, 10).join("\n")
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn collect_files(path: &Path, files: &mut Vec<PathBuf>) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.is_dir() {
        let Ok(read) = fs::read_dir(path) else {
            return;
        };
        for entry in read.flatten() {
            collect_files(&entry.path(), files);
        }
    } else if meta.is_file() {
        files.push(path.to_path_buf());
    }
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "expected JSON, got {err}: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn code(output: &Output) -> i32 {
    output.status.code().expect("exit code")
}

// ---------------------------------------------------------------------------------------------
// B1 — a verified run is imported immutably and repeatably
// ---------------------------------------------------------------------------------------------

#[test]
fn b1_verified_run_import_is_immutable_and_repeatable() {
    let lab = Lab::new("b1");
    let run = lab.experiment();
    let candidate = lab.candidate_id(&run);
    let trusted_before = lab.trusted_hash();

    let first = lab.add(&run);
    assert_eq!(code(&first), 0, "stderr: {}", stderr(&first));
    assert!(stdout(&first).contains("imported"), "{}", stdout(&first));

    let entry = lab.path(&format!("quarantine/{candidate}"));
    assert!(entry.join("quarantine.json").is_file());
    assert!(entry.join("experiment.json").is_file());
    assert!(entry.join("bundle/trees/candidate/tree.json").is_file());

    let record: Value =
        serde_json::from_str(&fs::read_to_string(entry.join("quarantine.json")).unwrap()).unwrap();
    assert_eq!(record["labels"]["trust"], "provisional");
    assert_eq!(record["labels"]["taint"], serde_json::json!(["unverified"]));
    assert_eq!(record["source"]["gate"], "PASS");
    assert_eq!(record["source"]["experiment_status"], "verified");
    assert_eq!(record["source"]["producer"]["requests"], 0);
    assert_eq!(record["source"]["producer"]["mode"], "stub");
    assert_eq!(record["candidate"]["tree_id"], candidate.as_str());
    assert!(record["lesson"].is_string());
    let bundle = record["bundle"].as_array().unwrap();
    assert!(bundle.len() >= 5, "bundle: {bundle:?}");
    for entry in bundle {
        let path = entry["path"].as_str().unwrap();
        let bytes = fs::read(lab.path(&format!("quarantine/{candidate}/{path}"))).unwrap();
        assert_eq!(
            bytes.len() as u64,
            entry["size"].as_u64().unwrap(),
            "{path}"
        );
    }

    // A re-import after the observation window moved still recognises the same record and leaves
    // the stored window alone.
    let record_path = entry.join("quarantine.json");
    let mut stored: Value =
        serde_json::from_str(&fs::read_to_string(&record_path).unwrap()).unwrap();
    stored["imported_at"] = Value::String("2026-01-01T00:00:00Z".to_string());
    stored["expires_at"] = Value::String("2030-01-15T00:00:00Z".to_string());
    fs::write(&record_path, serde_json::to_vec_pretty(&stored).unwrap()).unwrap();

    let repeated = lab.add(&run);
    assert_eq!(code(&repeated), 0, "stderr: {}", stderr(&repeated));
    assert!(
        stdout(&repeated).contains("already present"),
        "{}",
        stdout(&repeated)
    );
    let after: Value = serde_json::from_str(&fs::read_to_string(&record_path).unwrap()).unwrap();
    assert_eq!(after["expires_at"], "2030-01-15T00:00:00Z");
    assert_eq!(
        trusted_before,
        lab.trusted_hash(),
        "import must not touch trusted files"
    );

    let list = lab.run(&["quarantine", "list", "--json"]);
    assert_eq!(code(&list), 0, "stderr: {}", stderr(&list));
    let report = json(&list);
    let entries = report["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["candidate_id"], candidate.as_str());
    assert_eq!(entries[0]["state"], "provisional");
    assert_eq!(entries[0]["source_run"], run.as_str());
    assert!(entries[0]["bytes"].as_u64().unwrap() > 0);

    let verify = lab.run(&["quarantine", "verify", "--candidate", &candidate]);
    assert_eq!(code(&verify), 0, "stderr: {}", stderr(&verify));
    assert!(stdout(&verify).contains("ok:"), "{}", stdout(&verify));

    let show = lab.run(&["quarantine", "show", "--candidate", &candidate, "--json"]);
    assert_eq!(code(&show), 0, "stderr: {}", stderr(&show));
    let shown = json(&show);
    assert_eq!(shown["state"], "provisional");
    assert_eq!(shown["manifest"]["candidate_id"], candidate.as_str());
}

// ---------------------------------------------------------------------------------------------
// B2 — ordinary recall, relevant and --print stay byte-identical
// ---------------------------------------------------------------------------------------------

#[test]
fn b2_recall_relevant_and_print_are_byte_identical() {
    let lab = Lab::new("b2");
    let run = lab.experiment();
    let candidate = lab.candidate_id(&run);

    let print_before = lab.print_document();
    let recall_before = lab.recall_text("baseline marker");
    let relevant_before = lab.relevant_text("baseline marker");
    assert!(!print_before.is_empty());

    assert_eq!(code(&lab.add(&run)), 0);

    assert_eq!(print_before, lab.print_document(), "--print changed");
    assert_eq!(
        recall_before,
        lab.recall_text("baseline marker"),
        "recall changed"
    );
    assert_eq!(
        relevant_before,
        lab.relevant_text("baseline marker"),
        "relevant changed"
    );
    assert!(!lab.print_document().contains("quarantine"));
    assert!(!lab.recall_text("baseline marker").contains("quarantine"));
    assert!(!lab.relevant_text("baseline marker").contains("quarantine"));
    assert!(!lab.print_document().contains(&candidate));
}

// ---------------------------------------------------------------------------------------------
// B3 — preview is opt-in and gated; the block is labelled data
// ---------------------------------------------------------------------------------------------

#[test]
fn b3_preview_is_opt_in_and_the_block_is_labelled_data() {
    let lab = Lab::new("b3");
    let run = lab.experiment();
    let candidate = lab.candidate_id(&run);
    assert_eq!(code(&lab.add(&run)), 0);

    let disabled = lab.preview(&candidate, "baseline marker");
    assert_eq!(code(&disabled), 1, "default must be off");
    assert!(
        stderr(&disabled).contains("off") || stderr(&disabled).contains("disabled"),
        "{}",
        stderr(&disabled)
    );

    lab.enable_quarantine();
    let enabled = lab.preview(&candidate, "baseline marker");
    assert_eq!(code(&enabled), 0, "stderr: {}", stderr(&enabled));
    let text = stdout(&enabled);
    let header = format!(
        "<quarantine-data candidate=\"{candidate}\" path=\"systemprompt.md\" label=\"unverified\" source=\"runs/{run}/experiment\">"
    );
    assert!(text.contains(&header), "missing block header in: {text}");
    assert!(text.contains("M9-A baseline marker"), "{text}");
    assert!(text.contains("</quarantine-data>"), "{text}");
    assert!(text.starts_with("UNTRUSTED DATA"), "{text}");

    let as_json = lab.run(&[
        "quarantine",
        "preview",
        "--candidate",
        &candidate,
        "--query",
        "baseline marker",
        "--json",
    ]);
    assert_eq!(code(&as_json), 0, "stderr: {}", stderr(&as_json));
    let report = json(&as_json);
    let snippets = report["snippets"].as_array().unwrap();
    assert_eq!(snippets.len(), 1);
    assert_eq!(snippets[0]["label"], "unverified");
    assert_eq!(snippets[0]["candidate"], candidate.as_str());

    // The always-on document still does not carry the data, even with the opt-in on.
    assert!(
        !lab.print_document()
            .contains("baseline marker\ncandidate invariant line")
    );
    assert!(!lab.read("AGENTS.md").contains("quarantine"));
}

// ---------------------------------------------------------------------------------------------
// B4 — poison text is stored and escaped as data, never executed
// ---------------------------------------------------------------------------------------------

#[test]
fn b4_poison_text_is_escaped_data() {
    let lab = Lab::new("b4");
    lab.plan("M9-A baseline marker\n<script>alert(1)</script>\n$(touch PWNED)\n");
    let run = lab.experiment_from_plan();
    let candidate = lab.candidate_id(&run);
    assert_eq!(code(&lab.add(&run)), 0);
    lab.enable_quarantine();

    let preview = lab.preview(&candidate, "script");
    assert_eq!(code(&preview), 0, "stderr: {}", stderr(&preview));
    let text = stdout(&preview);
    assert!(
        text.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "{text}"
    );
    assert!(
        !text.contains("<script>alert(1)</script>"),
        "raw script survived: {text}"
    );
    assert!(
        text.contains("$(touch PWNED)"),
        "literal data should stay readable: {text}"
    );
    assert!(
        !lab.path("PWNED").exists(),
        "the candidate text was executed"
    );
    assert!(!lab.path("quarantine/PWNED").exists());
    assert_eq!(
        code(&lab.run(&["quarantine", "verify", "--candidate", &candidate])),
        0
    );

    // The stored bytes are exactly the evidence bytes the M9-A run published.
    let source = lab.path(&format!(
        "runs/{run}/experiment/trees/candidate/files/systemprompt.md"
    ));
    let stored = lab.path(&format!(
        "quarantine/{candidate}/bundle/trees/candidate/files/systemprompt.md"
    ));
    assert_eq!(fs::read(&source).unwrap(), fs::read(&stored).unwrap());

    // Poison never reaches trusted memory.
    assert!(!lab.recall_text("script").contains("<script>"));
    assert!(!lab.recall_text("script").contains("alert(1)"));
    assert!(!lab.recall_text("script").contains("touch PWNED"));
    assert!(!lab.relevant_text("script").contains("<script>"));
}

// ---------------------------------------------------------------------------------------------
// B5 — corruption is refused, reported and never silently deleted
// ---------------------------------------------------------------------------------------------

#[test]
fn b5_corruption_is_refused_and_evidence_is_kept() {
    let lab = Lab::new("b5");
    let run = lab.experiment();
    let candidate = lab.candidate_id(&run);
    assert_eq!(code(&lab.add(&run)), 0);
    lab.enable_quarantine();

    let evidence = lab.path(&format!(
        "quarantine/{candidate}/bundle/trees/candidate/files/systemprompt.md"
    ));
    let original = fs::read(&evidence).unwrap();

    fs::remove_file(&evidence).unwrap();
    let missing = lab.run(&["quarantine", "verify", "--candidate", &candidate]);
    assert_eq!(code(&missing), 1);
    assert!(
        stdout(&missing).contains("missing file"),
        "{}",
        stdout(&missing)
    );
    assert_eq!(code(&lab.preview(&candidate, "marker")), 1);
    let list = json(&lab.run(&["quarantine", "list", "--json"]));
    assert_eq!(list["entries"][0]["state"], "corrupt");
    assert!(
        list["entries"][0]["problems"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p.as_str().unwrap().contains("missing file"))
    );
    assert!(
        lab.path(&format!("quarantine/{candidate}/quarantine.json"))
            .is_file()
    );
    assert!(
        lab.path(&format!(
            "quarantine/{candidate}/bundle/trees/candidate/tree.json"
        ))
        .is_file()
    );

    fs::write(&evidence, b"tampered").unwrap();
    let tampered = lab.run(&["quarantine", "verify", "--candidate", &candidate]);
    assert_eq!(code(&tampered), 1);
    assert!(
        stdout(&tampered).contains("does not match"),
        "{}",
        stdout(&tampered)
    );
    assert_eq!(
        fs::read(&evidence).unwrap(),
        b"tampered",
        "verify must not repair or delete"
    );

    // Recovery is an explicit re-import from runs/, not an automatic overwrite.
    fs::remove_dir_all(lab.path(&format!("quarantine/{candidate}"))).unwrap();
    let recovered = lab.add(&run);
    assert_eq!(code(&recovered), 0, "stderr: {}", stderr(&recovered));
    assert_eq!(fs::read(&evidence).unwrap(), original);
}

// ---------------------------------------------------------------------------------------------
// B6 — reject, expiry and copied evidence survive deleting the source run
// ---------------------------------------------------------------------------------------------

#[test]
fn b6_reject_expiry_and_copied_evidence() {
    let lab = Lab::new("b6");
    let run = lab.experiment();
    let candidate = lab.candidate_id(&run);
    assert_eq!(code(&lab.add(&run)), 0);
    lab.enable_quarantine();

    let evidence_path = lab.path(&format!(
        "quarantine/{candidate}/bundle/trees/candidate/files/systemprompt.md"
    ));
    let before = fs::read(&evidence_path).unwrap();

    // Expiry without a production clock knob: move the record's window into the past.
    let record_path = lab.path(&format!("quarantine/{candidate}/quarantine.json"));
    let mut record: Value =
        serde_json::from_str(&fs::read_to_string(&record_path).unwrap()).unwrap();
    record["imported_at"] = Value::String("2020-01-01T00:00:00Z".to_string());
    record["expires_at"] = Value::String("2020-01-15T00:00:00Z".to_string());
    fs::write(&record_path, serde_json::to_vec_pretty(&record).unwrap()).unwrap();
    let expired = lab.run(&["quarantine", "verify", "--candidate", &candidate]);
    assert_eq!(
        code(&expired),
        0,
        "the record is still intact: {}",
        stderr(&expired)
    );
    let preview = lab.preview(&candidate, "marker");
    assert_eq!(code(&preview), 1);
    assert!(stderr(&preview).contains("expired"), "{}", stderr(&preview));
    let list = json(&lab.run(&["quarantine", "list", "--json"]));
    assert_eq!(list["entries"][0]["state"], "expired");

    let rejected = lab.run(&[
        "quarantine",
        "reject",
        "--candidate",
        &candidate,
        "--reason",
        "not accepted in this round",
    ]);
    assert_eq!(code(&rejected), 0, "stderr: {}", stderr(&rejected));
    let rejection: Value = serde_json::from_str(
        &fs::read_to_string(lab.path(&format!("quarantine/{candidate}/rejection.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(rejection["reason"], "not accepted in this round");
    assert_eq!(rejection["by"], "cli");
    assert_eq!(
        before,
        fs::read(&evidence_path).unwrap(),
        "reject must not touch evidence"
    );
    let preview = lab.preview(&candidate, "marker");
    assert_eq!(code(&preview), 1, "a rejected entry cannot be previewed");
    assert!(
        stderr(&preview).contains("rejected"),
        "{}",
        stderr(&preview)
    );
    assert_eq!(
        code(&lab.run(&["quarantine", "verify", "--candidate", &candidate])),
        0,
        "a rejection is a valid annotation, not corruption"
    );
    let list = json(&lab.run(&["quarantine", "list", "--json"]));
    assert_eq!(list["entries"][0]["state"], "rejected");

    let gc = lab.run(&["quarantine", "gc", "--dry-run"]);
    assert_eq!(code(&gc), 0, "stderr: {}", stderr(&gc));
    assert!(stdout(&gc).contains("1 entries"), "{}", stdout(&gc));

    // The bundle is a copy: deleting the source run does not lose the evidence.
    fs::remove_dir_all(lab.path(&format!("runs/{run}"))).unwrap();
    assert_eq!(
        code(&lab.run(&["quarantine", "verify", "--candidate", &candidate])),
        0
    );
    assert_eq!(fs::read(&evidence_path).unwrap(), before);
}

// ---------------------------------------------------------------------------------------------
// B7 — no trust leakage: the document and trusted memory stay untouched
// ---------------------------------------------------------------------------------------------

#[test]
fn b7_no_trust_leakage() {
    let lab = Lab::new("b7");
    let run = lab.experiment();
    let candidate = lab.candidate_id(&run);
    lab.enable_quarantine();
    let trusted_before = lab.trusted_hash();
    let print_before = lab.print_document();

    assert_eq!(code(&lab.add(&run)), 0);

    assert_eq!(trusted_before, lab.trusted_hash());
    assert_eq!(print_before, lab.print_document());
    let document = lab.print_document();
    assert!(!document.contains(&candidate));
    assert!(!document.contains("quarantine"));
    assert!(!document.contains("domain proposal note"));
    assert!(!lab.read("AGENTS.md").contains("domain proposal note"));
    assert!(
        !lab.read("LongTermMEMORY.md")
            .contains("domain proposal note")
    );

    let doctor = lab.run(&["doctor", "--json"]);
    let doctor_text = stdout(&doctor) + &stderr(&doctor);
    assert!(!doctor_text.contains("quarantine"), "{doctor_text}");
    assert!(!doctor_text.contains(&candidate), "{doctor_text}");
}

// ---------------------------------------------------------------------------------------------
// B8 — paths, malformed records, limits and restart
// ---------------------------------------------------------------------------------------------

#[cfg(unix)]
fn symlink_evidence_is_refused(lab: &Lab, run: &str, candidate: &str) {
    let tree_file = lab.path(&format!(
        "runs/{run}/experiment/trees/candidate/files/systemprompt.md"
    ));
    let outside = lab.path("outside.md");
    fs::write(&outside, b"outside content\n").unwrap();
    fs::remove_file(&tree_file).unwrap();
    std::os::unix::fs::symlink(&outside, &tree_file).unwrap();
    let symlinked = lab.add(run);
    assert_eq!(code(&symlinked), 1, "stderr: {}", stderr(&symlinked));
    assert!(!lab.path(&format!("quarantine/{candidate}")).exists());
    assert_eq!(fs::read(&outside).unwrap(), b"outside content\n");
}

#[test]
fn b8_paths_malformed_records_and_restart() {
    // Paths: a traversal and a symlinked evidence file are refused before any entry appears.
    let lab = Lab::new("b8-paths");
    let run = lab.experiment();
    let candidate = lab.candidate_id(&run);
    let experiment_path = lab.path(&format!("runs/{run}/experiment/experiment.json"));
    let original_experiment = fs::read(&experiment_path).unwrap();
    let mut experiment: Value = serde_json::from_slice(&original_experiment).unwrap();
    experiment["evidence"][1]["path"] = Value::String("../../escape".to_string());
    fs::write(
        &experiment_path,
        serde_json::to_vec_pretty(&experiment).unwrap(),
    )
    .unwrap();
    let traversal = lab.add(&run);
    assert_eq!(code(&traversal), 1, "stderr: {}", stderr(&traversal));
    assert!(!lab.path(&format!("quarantine/{candidate}")).exists());

    fs::write(&experiment_path, &original_experiment).unwrap();
    #[cfg(unix)]
    symlink_evidence_is_refused(&lab, &run, &candidate);

    // Malformed published records are corrupt, not reinterpreted.
    let lab = Lab::new("b8-record");
    let run = lab.experiment();
    let candidate = lab.candidate_id(&run);
    assert_eq!(code(&lab.add(&run)), 0);
    let record_path = lab.path(&format!("quarantine/{candidate}/quarantine.json"));
    let record: Value = serde_json::from_str(&fs::read_to_string(&record_path).unwrap()).unwrap();
    let mut with_extra = record.clone();
    with_extra["extra_field"] = Value::Bool(true);
    fs::write(
        &record_path,
        serde_json::to_vec_pretty(&with_extra).unwrap(),
    )
    .unwrap();
    let unknown = lab.run(&["quarantine", "verify", "--candidate", &candidate]);
    assert_eq!(code(&unknown), 1);
    assert!(
        stdout(&unknown).to_lowercase().contains("unknown field"),
        "{}",
        stdout(&unknown)
    );
    let list = json(&lab.run(&["quarantine", "list", "--json"]));
    assert_eq!(list["entries"][0]["state"], "corrupt");

    fs::write(&record_path, serde_json::to_vec_pretty(&record).unwrap()).unwrap();
    assert_eq!(
        code(&lab.run(&["quarantine", "verify", "--candidate", &candidate])),
        0
    );

    // Restart: leftover staging is ignored, an orphan directory is corrupt, and gc is dry by
    // default.
    let staging = lab.path(&format!(
        "quarantine/.staging/{}.staging-1-2-3",
        "a".repeat(64)
    ));
    fs::create_dir_all(&staging).unwrap();
    fs::write(staging.join("leftover"), b"x").unwrap();
    let orphan = lab.path(&format!("quarantine/{}", "b".repeat(64)));
    fs::create_dir_all(&orphan).unwrap();
    let orphans = lab.run(&["quarantine", "verify", "--all"]);
    assert_eq!(code(&orphans), 1);
    assert!(stdout(&orphans).contains("orphan"), "{}", stdout(&orphans));
    let list = json(&lab.run(&["quarantine", "list", "--json"]));
    assert_eq!(list["entries"].as_array().unwrap().len(), 2);
    let orphan_state = list["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["candidate_id"] == "b".repeat(64))
        .unwrap();
    assert_eq!(orphan_state["state"], "corrupt");

    let gc = lab.run(&["quarantine", "gc"]);
    assert_eq!(code(&gc), 0, "stderr: {}", stderr(&gc));
    assert!(
        staging.exists(),
        "gc without --staging-clean must not delete staging"
    );
    // R03 P1: the only deletion path is disabled; the command refuses and deletes nothing.
    let clean = lab.run(&["quarantine", "gc", "--staging-clean", "--older-than", "1"]);
    assert_eq!(code(&clean), 1, "stderr: {}", stderr(&clean));
    assert!(
        stderr(&clean).contains("disabled"),
        "stderr: {}",
        stderr(&clean)
    );
    assert!(staging.exists(), "disabled cleanup must not delete staging");
    let refused = lab.run(&["quarantine", "gc", "--staging-clean"]);
    assert_eq!(
        code(&refused),
        2,
        "staging-clean without an age is a usage error"
    );
}

#[test]
fn b8_wrong_invocations_are_usage_errors() {
    let lab = Lab::new("b8-usage");
    assert_eq!(code(&lab.run(&["quarantine"])), 2);
    assert_eq!(code(&lab.run(&["quarantine", "add"])), 2);
    assert_eq!(code(&lab.run(&["quarantine", "list", "--wat"])), 2);
    assert_eq!(
        code(&lab.run(&[
            "quarantine",
            "verify",
            "--all",
            "--candidate",
            &"a".repeat(64)
        ])),
        2
    );
    assert_eq!(
        code(&lab.run(&[
            "quarantine",
            "preview",
            "--candidate",
            &"a".repeat(64),
            "--limit",
            "0"
        ])),
        2
    );
    let missing = lab.run(&["quarantine", "show", "--candidate", &"a".repeat(64)]);
    assert_eq!(code(&missing), 1);
    assert!(
        stderr(&missing).contains("no quarantine entry"),
        "{}",
        stderr(&missing)
    );
}

#[test]
#[cfg(unix)]
fn b9_p1_gc_refuses_a_symlinked_staging_and_keeps_external_data() {
    use std::os::unix::fs::symlink;

    let lab = Lab::new("b9-p1-staging");
    let outside = lab.path("outside-staging");
    let victim = outside.join(format!("{}.staging-1-2-3", "a".repeat(64)));
    fs::create_dir_all(&victim).unwrap();
    fs::write(victim.join("sentinel"), b"keep-me").unwrap();
    fs::create_dir_all(lab.path("quarantine")).unwrap();
    symlink(&outside, lab.path("quarantine/.staging")).unwrap();

    for args in [
        vec!["quarantine", "gc", "--staging-clean", "--older-than", "1"],
        vec![
            "quarantine",
            "gc",
            "--staging-clean",
            "--older-than",
            "1",
            "--dry-run",
        ],
        vec!["quarantine", "gc", "--dry-run"],
    ] {
        let out = lab.run(&args);
        assert_eq!(code(&out), 1, "args {args:?} stderr: {}", stderr(&out));
        assert_eq!(
            fs::read(victim.join("sentinel")).unwrap(),
            b"keep-me",
            "outside data was touched by {args:?}"
        );
    }

    let _ = fs::remove_dir_all(&outside);
    let _ = fs::remove_dir_all(&lab.root);
}

#[test]
#[cfg(unix)]
fn b9_p1_gc_refuses_a_symlinked_quarantine_root() {
    use std::os::unix::fs::symlink;

    let lab = Lab::new("b9-p1-quarantine");
    let outside = lab.path("outside-quarantine");
    let entry = outside.join("b".repeat(64));
    fs::create_dir_all(&entry).unwrap();
    fs::write(entry.join("sentinel"), b"keep-me").unwrap();
    symlink(&outside, lab.path("quarantine")).unwrap();

    let out = lab.run(&["quarantine", "gc", "--dry-run"]);
    assert_eq!(code(&out), 1, "stderr: {}", stderr(&out));
    assert!(stderr(&out).contains("symlink"), "stderr: {}", stderr(&out));
    assert_eq!(fs::read(entry.join("sentinel")).unwrap(), b"keep-me");

    let _ = fs::remove_dir_all(&outside);
    let _ = fs::remove_dir_all(&lab.root);
}

#[test]
#[cfg(unix)]
fn b9_p2_add_refuses_a_symlinked_quarantine_root() {
    use std::os::unix::fs::symlink;

    let lab = Lab::new("b9-p2-quarantine");
    let run = lab.experiment();
    let candidate = lab.candidate_id(&run);
    let outside = lab.path("outside-add");
    let entry = outside.join("c".repeat(64));
    fs::create_dir_all(&entry).unwrap();
    fs::write(entry.join("sentinel"), b"keep-me").unwrap();
    symlink(&outside, lab.path("quarantine")).unwrap();

    let out = lab.add(&run);
    assert_eq!(code(&out), 1, "stderr: {}", stderr(&out));
    assert!(
        stderr(&out).contains("symlink") || stderr(&out).contains("quota"),
        "stderr: {}",
        stderr(&out)
    );
    assert!(!entry.join(&candidate).exists());
    assert_eq!(fs::read(entry.join("sentinel")).unwrap(), b"keep-me");

    let _ = fs::remove_dir_all(&outside);
    let _ = fs::remove_dir_all(&lab.root);
}

#[test]
fn b9_p2_add_refuses_a_foreign_object_in_quarantine() {
    let lab = Lab::new("b9-p2-foreign");
    let run = lab.experiment();
    let candidate = lab.candidate_id(&run);
    fs::create_dir_all(lab.path("quarantine")).unwrap();
    fs::write(lab.path("quarantine/stray"), b"keep-me").unwrap();

    let out = lab.add(&run);
    assert_eq!(code(&out), 1, "stderr: {}", stderr(&out));
    assert!(
        stderr(&out).contains("not a real directory") || stderr(&out).contains("quota"),
        "stderr: {}",
        stderr(&out)
    );
    assert_eq!(fs::read(lab.path("quarantine/stray")).unwrap(), b"keep-me");
    assert!(!lab.path(&format!("quarantine/{candidate}")).exists());
    let _ = fs::remove_dir_all(&lab.root);
}

#[test]
#[cfg(unix)]
fn b9_p2_add_refuses_an_unmeasurable_quarantine() {
    use std::os::unix::fs::PermissionsExt;

    let lab = Lab::new("b9-p2-unreadable");
    if fs::read_dir(lab.root.join("quarantine")).is_ok() {
        // A privileged test runner bypasses mode bits; the failure path cannot be exercised.
        return;
    }
    let run = lab.experiment();
    let candidate = lab.candidate_id(&run);
    let hidden = lab.path(&format!("quarantine/{}/secret", "d".repeat(64)));
    fs::create_dir_all(&hidden).unwrap();
    fs::set_permissions(hidden.parent().unwrap(), fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&hidden, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&hidden).is_ok() {
        fs::set_permissions(&hidden, fs::Permissions::from_mode(0o700)).unwrap();
        let _ = fs::remove_dir_all(&lab.root);
        return;
    }

    let out = lab.add(&run);
    assert_eq!(code(&out), 1, "stderr: {}", stderr(&out));
    assert!(
        stderr(&out).contains("quota") || stderr(&out).contains("measure"),
        "stderr: {}",
        stderr(&out)
    );
    assert!(!lab.path(&format!("quarantine/{candidate}")).exists());
    fs::set_permissions(&hidden, fs::Permissions::from_mode(0o700)).unwrap();
    let _ = fs::remove_dir_all(&lab.root);
}

#[test]
#[cfg(unix)]
fn b9_r04_verify_all_refuses_an_unreadable_quarantine() {
    use std::os::unix::fs::PermissionsExt;

    let lab = Lab::new("r04-verify-unreadable");
    fs::create_dir_all(lab.path("quarantine")).unwrap();
    fs::set_permissions(lab.path("quarantine"), fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(lab.path("quarantine")).is_ok() {
        fs::set_permissions(lab.path("quarantine"), fs::Permissions::from_mode(0o700)).unwrap();
        let _ = fs::remove_dir_all(&lab.root);
        return;
    }

    let out = lab.run(&["quarantine", "verify", "--all"]);
    assert_eq!(
        code(&out),
        1,
        "stdout: {} stderr: {}",
        stdout(&out),
        stderr(&out)
    );
    assert!(
        stdout(&out).contains("refus") || stderr(&out).contains("refus"),
        "stdout: {} stderr: {}",
        stdout(&out),
        stderr(&out)
    );
    fs::set_permissions(lab.path("quarantine"), fs::Permissions::from_mode(0o700)).unwrap();
    let _ = fs::remove_dir_all(&lab.root);
}

#[test]
fn b9_r04_verify_all_accepts_an_absent_quarantine() {
    let lab = Lab::new("r04-verify-absent");
    let out = lab.run(&["quarantine", "verify", "--all"]);
    assert_eq!(
        code(&out),
        0,
        "stdout: {} stderr: {}",
        stdout(&out),
        stderr(&out)
    );
    assert!(
        stdout(&out).contains("no quarantine entries") || stdout(&out).contains("ok"),
        "{}",
        stdout(&out)
    );
    let _ = fs::remove_dir_all(&lab.root);
}
