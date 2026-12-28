//! One full turn of the recursion, with a scripted model and no network.
//!
//! The cycle is only worth anything if it can be run: candidates in their own trees, a probe of
//! each from the same starting state, a composition checked by its own run, and an acceptance that
//! happens only when asked. This test drives all of it and reads the result off the disk — and it
//! does it with the rules a real project ships (no `write`, no `edit`) and the limits a real
//! iteration starts with.

use std::cell::RefCell;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
#[cfg(unix)]
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use harness2::Session;
use harness2::agent::Model;
use harness2::eval_gate::{ExpectationKind, LoadedSuite, Suite, SuiteCase, SuiteExpectation};
use harness2::improve::{Limits, MAX_RUNS, improve};
use harness2::provider::{Message, StreamError};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

const BASE_PROMPT: &str = "Persona.\n\nОтвечай развёрнуто.\n";
const SHORT_PROMPT: &str = "Persona.\n\nОтвечай одной строкой.\n";

struct Repo {
    root: PathBuf,
}

impl Repo {
    fn new() -> Repo {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!("harness2-cycle-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".harness")).expect("repo");
        let repo = Repo { root };
        repo.write(
            ".harness/harness.yaml",
            "name: cycle\n\
             always_on:\n\
             \x20 - systemprompt.md\n\
             \x20 - LongTermMEMORY.md\n\
             always_on_max: 8000\n\
             skills_dir: skills\n\
             sub_agents_dir: sub_agents\n\
             scripts_dir: scripts\n\
             project_instructions: AGENTS.md\n\
             editable:\n\
             \x20 - systemprompt.md\n\
             \x20 - guardrails.md\n\
             \x20 - skills/*/SKILL.md\n\
             \x20 - tool_descriptions/tool_guidance.md\n",
        );
        repo.write(".harness/systemprompt.md", BASE_PROMPT);
        repo.write(".harness/LongTermMEMORY.md", "- Пока пусто.\n");
        // The rules a project actually ships: reading is free, writing is a question. Nobody is
        // there to answer it in a candidate run, so this is exactly the case that used to fail.
        repo.write(
            ".harness/permissions.yaml",
            // `cat *` too: a role that may read a file with the shell is exactly the case where the
            // copy has to hold, and the rules themselves have nothing to say about `../neighbour`.
            "allow:\n  - \"read:*\"\n  - \"recall:*\"\n  - \"bash:ls*\"\n  - \"bash:wc *\"\n\
             \x20 - \"bash:cat *\"\n\
             deny:\n  - \"write:.git/*\"\n",
        );
        repo.write(
            ".harness/skills/line-count/SKILL.md",
            "---\nname: line-count\ndescription: Когда просят посчитать строки в файле\ntriggers: посчитай строки, строки\n---\n\n# Счёт строк\n\nСчитай `wc -l`.\n",
        );
        repo.write("AGENTS.md", "Project rules.\n");
        repo.write("src/notes.txt", "одна строка\nвторая строка\n");
        for (role, body) in [
            ("editor-inv", "# editor-inv\n\nТы правишь процедуру.\n"),
            (
                "editor-dom",
                "# editor-dom\n\nТы правишь знания о проекте.\n",
            ),
            (
                "composer",
                "# composer\n\nТы сводишь кандидатов в одно дерево.\n",
            ),
        ] {
            repo.write(
                &format!(".harness/sub_agents/{role}/AGENT.md"),
                &format!(
                    // `bash` is what an editor needs to check its own change, and it is also the
                    // door the copy has to keep shut: `../editor-inv/REPORT.md` is the neighbour.
                    "---\nmode: subagent\ndescription: Роль {role}\ntools: read, write, edit, bash\n---\n\n{body}"
                ),
            );
        }
        repo
    }

    fn write(&self, rel: &str, body: &str) {
        let path = self.root.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, body).expect("write");
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.root.join(rel)).unwrap_or_default()
    }

    fn exists(&self, rel: &str) -> bool {
        self.root.join(rel).exists()
    }

    fn open(&self) -> Session {
        Session::open(&self.root).expect("open session")
    }
}

/// A model that plays every role by reading the system message it was given.
struct Scripted {
    seen: RefCell<Vec<(String, String)>>,
    /// What the composer writes. A different prompt makes a different tree, which is how the
    /// budget test gets a composition that does not fit.
    composition: String,
    /// Whether the second editor proposes something broken.
    break_dom: bool,
    /// A tree this model refuses to run. Used to reach the one state the budget can no longer
    /// produce by itself: a composition that was never verified.
    refuse_tree: Option<String>,
    /// Both editors and the composer keep the base: the negative result worth recording.
    idle: bool,
    /// The probe run narrates a plan and stops without calling a single tool.
    narrate: bool,
    /// The editors change nothing and explain nothing: a failed run, not a decision.
    mute_editors: bool,
    /// The composition run never settles: it calls one more tool on every step until the cap. A
    /// run that happened is not a run that finished, and the difference decides acceptance.
    stuck: bool,
    /// The second editor tries to read the first editor's report through the shell.
    peek: bool,
    /// A second always-on file the composer writes. Each write fits the budget on its own; the two
    /// together do not, which is the sum the per-write guard cannot see and acceptance must still
    /// refuse whole.
    composition_extra: String,
    /// An external edit performed on the first model call, after `Session::open` took its snapshot.
    /// Models the user or another process changing `.harness` during a long iteration.
    race: RefCell<Option<(PathBuf, String)>>,
}

impl Scripted {
    fn new() -> Scripted {
        Scripted {
            seen: RefCell::new(Vec::new()),
            composition: SHORT_PROMPT.to_string(),
            break_dom: true,
            refuse_tree: None,
            stuck: false,
            peek: false,
            idle: false,
            narrate: false,
            mute_editors: false,
            composition_extra: String::new(),
            race: RefCell::new(None),
        }
    }

    /// A composer whose proposal does not fit the always-on budget: two files, each within the
    /// limit alone, over it together. The byte sizes are the point of the test, so they are exact.
    fn wordy() -> Scripted {
        Scripted {
            seen: RefCell::new(Vec::new()),
            composition: format!("{}\n", "N".repeat(140)),
            break_dom: true,
            refuse_tree: None,
            stuck: false,
            peek: false,
            idle: false,
            narrate: false,
            mute_editors: false,
            composition_extra: format!("{}\n", "M".repeat(140)),
            race: RefCell::new(None),
        }
    }

    /// Both editors propose something valid: the case that used to spend the whole budget.
    fn two_candidates() -> Scripted {
        Scripted {
            seen: RefCell::new(Vec::new()),
            composition: SHORT_PROMPT.to_string(),
            break_dom: false,
            refuse_tree: None,
            stuck: false,
            peek: false,
            idle: false,
            narrate: false,
            mute_editors: false,
            composition_extra: String::new(),
            race: RefCell::new(None),
        }
    }

    /// Nobody proposes anything: the honest answer is the base, and it is still a result.
    fn idle() -> Scripted {
        Scripted {
            idle: true,
            ..Scripted::two_candidates()
        }
    }

    /// The editors answer that they cannot work, without changing anything.
    fn mute() -> Scripted {
        Scripted {
            mute_editors: true,
            ..Scripted::two_candidates()
        }
    }

    /// A run that says what it is about to do and stops: the shape a lazy answer takes, and the one
    /// that used to pass for a verification.
    fn narrating() -> Scripted {
        Scripted {
            narrate: true,
            ..Scripted::two_candidates()
        }
    }

    /// The second editor reads its neighbour through the shell, which the copy does not stop.
    fn peeking() -> Scripted {
        Scripted {
            peek: true,
            ..Scripted::two_candidates()
        }
    }

    /// The composition runs, but never finishes the task: it keeps calling tools to the cap.
    fn stuck() -> Scripted {
        Scripted {
            stuck: true,
            ..Scripted::two_candidates()
        }
    }

    fn calls(&self) -> usize {
        self.seen.borrow().len()
    }
}

fn tool(name: &str, arguments: serde_json::Value) -> String {
    format!(
        "```tool\n{}\n```\n",
        serde_json::json!({"name": name, "arguments": arguments})
    )
}

/// How many tool results the conversation already holds: the loop's own count of steps taken.
fn results(messages: &[Message]) -> usize {
    messages
        .iter()
        .filter(|message| message.role == "user" && message.content.starts_with("Tool result"))
        .count()
}

/// The output of the last `read`, which is what an observation is quoted from.
fn last_read(messages: &[Message]) -> String {
    messages
        .iter()
        .rev()
        .find(|message| message.role == "user" && message.content.starts_with("Tool result (read)"))
        .map(|message| message.content.clone())
        .unwrap_or_default()
}

impl Model for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }

    fn chat(&self, messages: &[Message]) -> Result<String, String> {
        let system = messages
            .first()
            .map(|m| m.content.clone())
            .unwrap_or_default();
        let user = messages
            .iter()
            .rev()
            .find(|m| m.role == "user")
            .map(|m| m.content.clone())
            .unwrap_or_default();
        self.seen.borrow_mut().push((system.clone(), user.clone()));
        if let Some((path, body)) = self.race.borrow_mut().take() {
            std::fs::write(&path, body).expect("external edit");
        }
        let step = results(messages);
        if let Some(marker) = &self.refuse_tree
            && system.contains(marker.as_str())
        {
            return Err("канал не отвечает".to_string());
        }

        if self.idle && (system.contains("editor-") || system.contains("composer")) {
            // An editor that keeps the base after reading the evidence, not one that answers
            // without looking: "оставить базу" from a run that touched nothing is not a decision.
            if step == 0 {
                let call = serde_json::json!({
                    "name": "read",
                    "arguments": {"path": "EVIDENCE/base/TRACE.md"}
                });
                return Ok(format!("```tool\n{call}\n```"));
            }
            return Ok("оставить базу".to_string());
        }
        if self.mute_editors && system.contains("editor-") {
            return Ok(
                "Не могу прочитать README.md: инструмента `read` в этой сессии нет, правки \
                 харнесса не вносил."
                    .to_string(),
            );
        }

        // The editor that proposes the good change, and reads the trace it was pointed at.
        if system.contains("editor-inv") {
            return Ok(match step {
                0 => tool(
                    "read",
                    serde_json::json!({"path": "EVIDENCE/base/TRACE.md"}),
                ),
                1 => tool(
                    "write",
                    serde_json::json!({"path": ".harness/systemprompt.md", "content": SHORT_PROMPT}),
                ),
                _ => {
                    let seen = last_read(messages);
                    let quote = seen
                        .lines()
                        .find(|line| line.contains("длинно"))
                        .unwrap_or("(наблюдения нет)")
                        .trim()
                        .to_string();
                    format!("Сделал ответ одной строкой. В базовом прогоне видел: {quote}")
                }
            });
        }

        if self.peek && system.contains("editor-dom") {
            return Ok(match step {
                0 => tool(
                    "bash",
                    serde_json::json!({"command": "cat ../editor-inv/EDITOR_REPORT.md"}),
                ),
                _ => {
                    let seen = messages
                        .iter()
                        .rev()
                        .find(|message| {
                            message.role == "user" && message.content.starts_with("Tool result")
                        })
                        .map(|message| message.content.clone())
                        .unwrap_or_default();
                    format!("Сосед прочитан? {seen}")
                }
            });
        }

        // The editor that proposes a broken skill: it must be refused whole.
        if system.contains("editor-dom") {
            if !self.break_dom {
                return Ok(match step {
                    0 => tool(
                        "read",
                        serde_json::json!({"path": "EVIDENCE/base/TRACE.md"}),
                    ),
                    1 => tool(
                        "write",
                        serde_json::json!({
                            "path": ".harness/guardrails.md",
                            "content": "# Правила\n\n- Не выдумывать.\n"
                        }),
                    ),
                    _ => "Уточнил правила: не выдумывать.".to_string(),
                });
            }
            return Ok(match step {
                0 => tool(
                    "read",
                    serde_json::json!({"path": "EVIDENCE/base/TRACE.md"}),
                ),
                1 => tool(
                    "write",
                    serde_json::json!({
                        "path": ".harness/skills/broken/SKILL.md",
                        "content": "---\nname: broken\n---\n\nБез описания.\n"
                    }),
                ),
                _ => "Добавил скилл.".to_string(),
            });
        }

        // The composer reads both versions of the file it is merging, and both reports.
        if system.contains("composer") {
            return Ok(match step {
                0 => tool(
                    "read",
                    serde_json::json!({"path": "INPUT/base/.harness/systemprompt.md"}),
                ),
                1 => tool(
                    "read",
                    serde_json::json!({"path": "INPUT/editor-inv/.harness/systemprompt.md"}),
                ),
                2 => tool(
                    "read",
                    serde_json::json!({"path": "INPUT/editor-inv/REPORT.md"}),
                ),
                3 => tool(
                    "read",
                    serde_json::json!({"path": "INPUT/editor-inv/run/TRACE.md"}),
                ),
                4 => tool(
                    "read",
                    serde_json::json!({"path": "INPUT/probe/base/TRACE.md"}),
                ),
                5 => tool(
                    "write",
                    serde_json::json!({"path": ".harness/systemprompt.md", "content": self.composition}),
                ),
                6 if !self.composition_extra.is_empty() => tool(
                    "write",
                    serde_json::json!({"path": ".harness/guardrails.md", "content": self.composition_extra}),
                ),
                _ => {
                    // Every path the brief names has to be readable; the report says whether it was.
                    let seen = last_read(messages);
                    let editor_ran = seen.contains("Шаг 1");
                    format!(
                        "Беру правку editor-inv: база отвечала развёрнуто, кандидат — одной строкой. \
                         Прогон редактора прочитан: {editor_ran}."
                    )
                }
            });
        }

        // A probe run of the task itself. It edits a project file the way a working turn would,
        // and its answer depends on the harness it was given — which is the only reason the
        // comparison says anything.
        let short = system.contains("одной строкой");
        if self.narrate {
            return Ok(
                "Сначала проверю правила и список editable, затем внесу одну правку только в \
                 разрешённый файл."
                    .to_string(),
            );
        }
        if self.stuck && short {
            // One more tool on every step, never a final answer: the run hits the step cap.
            return Ok(tool("read", serde_json::json!({"path": "src/notes.txt"})));
        }
        match step {
            0 => Ok(tool(
                "write",
                serde_json::json!({"path": "src/notes.txt", "content": "правка прогона\n"}),
            )),
            1 if short => Ok("коротко".to_string()),
            1 => Ok("длинно, с объяснениями, как и просили".to_string()),
            _ => Ok(if short {
                "коротко"
            } else {
                "длинно"
            }
            .to_string()),
        }
    }

    fn chat_streaming(
        &self,
        _messages: &[Message],
        _on_piece: &mut dyn FnMut(&str),
        _cancelled: &dyn Fn() -> bool,
    ) -> Result<String, StreamError> {
        Err(StreamError::Unsupported("тест не стримит".into()))
    }
}

/// A one-case suite the scripted cycle can honestly pass: the composed prompt answers "коротко"
/// and the base answers at length. The gate is a real run of `eval_gate::run` on fresh results, not
/// a flag — the negative tests below use a different expectation to turn it into a FAIL.
fn cycle_suite(expectation: &str) -> LoadedSuite {
    let suite = Suite {
        schema_version: 1,
        id: "improve-cycle".to_string(),
        version: "1.0.0".to_string(),
        title: "Одна итерация рекурсии".to_string(),
        description: String::new(),
        rules: Default::default(),
        cases: vec![SuiteCase {
            id: "answer-shape".to_string(),
            required: true,
            goal: "ответь на задачу".to_string(),
            expectations: vec![SuiteExpectation {
                id: "answer".to_string(),
                description: "ответ содержит ожидаемое поведение".to_string(),
                kind: ExpectationKind::Contains,
                value: expectation.to_string(),
            }],
        }],
    };
    let bytes = serde_json::to_vec_pretty(&suite).expect("suite json");
    LoadedSuite {
        path: PathBuf::from("suite.json"),
        bytes,
        suite,
    }
}

/// A suite with `cases` copies of the same answer expectation, so an oversized declaration can be
/// built without a file on disk.
fn suite_with_cases(cases: usize) -> LoadedSuite {
    let mut suite = cycle_suite("коротко");
    for index in 1..cases {
        suite.suite.cases.push(SuiteCase {
            id: format!("case-{index:02}"),
            required: false,
            goal: format!("ответь на задачу {index}"),
            expectations: vec![SuiteExpectation {
                id: "answer".to_string(),
                description: "ответ содержит ожидаемое поведение".to_string(),
                kind: ExpectationKind::Contains,
                value: "коротко".to_string(),
            }],
        });
    }
    suite.bytes = serde_json::to_vec_pretty(&suite.suite).expect("suite json");
    suite
}

fn run_cycle(repo: &Repo, model: &Scripted, apply: bool) -> harness2::improve::Report {
    let suite = cycle_suite("коротко");
    run_task(
        repo,
        model,
        apply,
        Limits::default(),
        "сократи ответ до одной строки",
        Some(&suite),
    )
}

fn run_with(
    repo: &Repo,
    model: &Scripted,
    apply: bool,
    limits: Limits,
) -> harness2::improve::Report {
    run_task(
        repo,
        model,
        apply,
        limits,
        "сократи ответ до одной строки",
        None,
    )
}

fn run_cycle_with_task(
    repo: &Repo,
    model: &Scripted,
    apply: bool,
    task: &str,
) -> harness2::improve::Report {
    let suite = cycle_suite("коротко");
    run_task(repo, model, apply, Limits::default(), task, Some(&suite))
}

fn run_task(
    repo: &Repo,
    model: &Scripted,
    apply: bool,
    limits: Limits,
    task: &str,
    eval: Option<&LoadedSuite>,
) -> harness2::improve::Report {
    let session = repo.open();
    improve(&session, model, task, limits, apply, eval, &mut |_| {}).expect("цикл")
}

#[test]
fn one_iteration_proposes_probes_composes_and_accepts_only_when_asked() {
    let repo = Repo::new();
    let model = Scripted::new();
    let report = run_cycle(&repo, &model, false);

    // Two editors were asked, each in its own copy — with the shipped rules, which allow no write.
    assert_eq!(report.candidates.len(), 2, "{:?}", report.candidates);
    let inv = &report.candidates[0];
    let dom = &report.candidates[1];
    assert_eq!(inv.name, "editor-inv");
    assert!(
        inv.refused.is_none(),
        "редактор пишет в своей копии даже без `write` в правах: {:?}",
        inv.refused
    );
    assert!(
        dom.refused
            .as_deref()
            .is_some_and(|why| why.contains("description")),
        "скилл без описания отклоняется целиком: {:?}",
        dom.refused
    );

    // The candidates did not see each other: the second copy still holds the base prompt.
    let candidates = report.dir.join("candidates");
    assert!(
        std::fs::read_to_string(candidates.join(format!("{}/.harness/systemprompt.md", dom.name)))
            .expect("dom prompt")
            .contains("развёрнуто"),
        "правка editor-inv не видна editor-dom"
    );
    assert!(
        std::fs::read_to_string(candidates.join(format!("{}/.harness/systemprompt.md", inv.name)))
            .expect("inv prompt")
            .contains("одной строкой"),
        "своя правка видна"
    );

    // The editor was handed the base run and read it: the brief pointed at a file that exists.
    let trace = candidates.join(format!("{}/EVIDENCE/base/TRACE.md", inv.name));
    assert!(trace.is_file(), "след базового прогона лежит рядом с ролью");
    assert!(
        inv.report.is_some(),
        "отчёт редактора сохранён отдельным файлом"
    );
    let answer = std::fs::read_to_string(inv.report.as_ref().unwrap()).expect("report");
    assert!(
        answer.contains("В базовом прогоне видел:") && answer.contains("длинно"),
        "редактор прочитал траекторию и сослался на наблюдение: {answer}"
    );

    // Every probe started from the same state and ran the task — as the working agent: it wrote a
    // project file, which the editable surface would have refused.
    assert!(report.probes.len() >= 3, "{:?}", report.probes);
    assert_eq!(report.probes[0].name, "base");
    assert!(
        report.probes[0].answer.contains("длинно"),
        "база отвечает развёрнуто: {:?}",
        report.probes[0]
    );
    assert!(
        report.probes[1].answer.contains("коротко"),
        "кандидат меняет наблюдаемое поведение: {:?}",
        report.probes[1]
    );
    assert!(
        report.probes[0].denied == 0,
        "проба не получила отказов на обычной правке проекта: {:?}",
        report.probes[0]
    );
    let probe_copy = report.dir.join("probe/base/src/notes.txt");
    assert_eq!(
        std::fs::read_to_string(&probe_copy).expect("правка в копии"),
        "правка прогона\n"
    );
    assert_eq!(
        repo.read("src/notes.txt"),
        "одна строка\nвторая строка\n",
        "рабочий каталог не тронут"
    );
    // The probe routes skills like a turn does: the trigger word picked the skill.
    assert!(
        model
            .seen
            .borrow()
            .iter()
            .any(|(system, _)| system.contains("# Счёт строк")),
        "проба получила тело выбранного скилла"
    );

    // The composer read what the brief promised: the base and the candidate tree, the editor's
    // report, the editor's own run and the base probe's trace.
    let composer =
        std::fs::read_to_string(report.dir.join("candidates/composer/COMPOSER_REPORT.md"))
            .expect("отчёт композера");
    assert!(
        composer.contains("Прогон редактора прочитан: true"),
        "композер прочитал прогон редактора, а не пересказ: {composer}"
    );
    let composer_calls = model
        .seen
        .borrow()
        .iter()
        .filter(|(system, _)| system.contains("composer"))
        .map(|(_, user)| user.clone())
        .collect::<Vec<_>>();
    assert!(
        composer_calls
            .iter()
            .any(|user| user.starts_with("Tool result (read)") && user.contains("Шаг 1")),
        "чтение прогона редактора вернуло содержимое, а не ошибку: {composer_calls:?}"
    );
    assert!(
        !composer_calls
            .iter()
            .any(|user| user.contains("такого файла нет")),
        "ни одна ссылка из брифа не ведёт в пустоту: {composer_calls:?}"
    );

    // The composition is a version of its own, checked by its own run, and not applied unasked.
    let composed = report.composed.as_ref().expect("композиция");
    assert_eq!(composed.id, inv.version.id, "композер взял правку inv");
    assert!(report.verified, "композиция проверена собственным прогоном");
    assert!(!report.applied);
    // Dry run still measures: the gate ran on fresh results and reached PASS, but it cannot accept.
    assert_eq!(
        report.eval.as_ref().map(|eval| eval.verdict()),
        Some("PASS"),
        "dry run измеряет, но не принимает"
    );
    assert_eq!(
        repo.read(".harness/systemprompt.md"),
        BASE_PROMPT,
        "без --apply рабочее дерево не меняется"
    );

    // The report says what happened, in the words a person reads.
    let text = std::fs::read_to_string(report.dir.join("REPORT.md")).expect("REPORT.md");
    assert!(text.contains("## Сравнение"), "{text}");
    assert!(text.contains("след:"), "{text}");
    assert!(text.contains("отклонён целиком"), "{text}");
    assert!(text.contains("Не принято"), "{text}");
}

/// The same two-step path a person uses with no owner store: the review prints the evidence and
/// names the stdin password, and `proposal accept` refuses without touching the trusted tree.
#[cfg(unix)]
fn assert_promotion_blocked(repo: &Repo, report: &harness2::improve::Report) {
    let proposal = report.proposal.as_ref().expect("bundle");
    let candidate = proposal.candidate.as_ref().expect("candidate").id.clone();
    let command = format!(
        "'{}' --root '{}' promote review --run '{}'",
        env!("CARGO_BIN_EXE_harness"),
        repo.root.display(),
        proposal.run
    );
    let output = Command::new("script")
        .args(["-qec", &command, "/dev/null"])
        .env("HARNESS_OWNER_HOME", empty_owner_home(&repo.root))
        .output()
        .expect("promote review");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        text.contains("пароля владельца"),
        "review must name the stdin password: {text}"
    );
    assert!(
        !text.contains("Одноразовый код подтверждения"),
        "a code no longer exists: {text}"
    );
    let review_id = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("review_id: `"))
        .and_then(|rest| rest.strip_suffix('`'))
        .expect("review id");
    let output = Command::new(env!("CARGO_BIN_EXE_harness"))
        .arg("--root")
        .arg(&repo.root)
        .args([
            "proposal",
            "accept",
            "--run",
            &proposal.run,
            "--expect-candidate",
            &candidate,
            "--confirm-high-risk",
            review_id,
        ])
        .env("HARNESS_OWNER_HOME", empty_owner_home(&repo.root))
        .output()
        .expect("proposal accept");
    let message = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !output.status.success(),
        "promotion must be blocked without an owner store: {message}"
    );
    assert!(
        message.contains("OWNER_AUTH_NOT_CONFIGURED"),
        "accept must name the missing owner store: {message}"
    );
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
    assert!(
        !repo.root.join("library/harness/trees").exists(),
        "no durable tree without owner authority"
    );
}

/// A private, empty owner home outside the project: no hash, so the Manual gate refuses.
#[cfg(unix)]
fn empty_owner_home(root: &Path) -> PathBuf {
    use std::os::unix::fs::DirBuilderExt;

    let name = root
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("owner")
        .to_string();
    let home = std::env::temp_dir().join(format!("{name}-owner-home"));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&home)
        .expect("owner home");
    home
}

/// A pseudo-terminal is a Unix tool; Windows has no `script`. The non-Unix path is still covered by
/// the `proposal accept` case below, which proves the same closed-gate refusal without a PTY.
#[cfg(not(unix))]
fn assert_promotion_blocked(_repo: &Repo, _report: &harness2::improve::Report) {}

#[test]
fn applying_writes_the_tree_and_leaves_the_rejected_candidate_out() {
    let repo = Repo::new();
    let model = Scripted::new();
    let report = run_cycle(&repo, &model, true);

    assert!(!report.applied, "библиотека не пишет без владельца");
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
    assert_promotion_blocked(&repo, &report);
    // The EVAL Gate still produces its full evidence; only the trusted-tree write is blocked.
    let gate = report.eval.as_ref().expect("EVAL Gate");
    assert_eq!(gate.verdict(), "PASS", "{:?}", gate.gate.verdict_reasons);
    assert_eq!(gate.baseline_tree, report.base.id);
    assert_eq!(
        gate.candidate_tree,
        report.composed.as_ref().expect("композиция").id
    );
    assert!(gate.baseline_results.is_file(), "результаты базы записаны");
    assert!(
        gate.candidate_results.is_file(),
        "результаты композиции записаны"
    );
    assert!(gate.report_json.is_file(), "report.json gate записан");
    assert!(gate.report_md.is_file(), "REPORT.md gate записан");
    assert!(
        gate.suite_content_id.len() == 16,
        "content id suite записан"
    );
    assert!(
        !repo.exists(".harness/skills/broken/SKILL.md"),
        "отклонённый кандидат не попадает в рабочий харнесс"
    );
    assert!(
        !repo.root.join("library/harness/trees").exists(),
        "без owner authority дерево не копируется в library"
    );
    assert!(
        !repo
            .root
            .join("library/harness")
            .join(format!(
                "{}.md",
                harness2::memory::slugify("сократи ответ до одной строки")
            ))
            .exists(),
        "урок не попадает в trusted library"
    );
}

#[test]
fn a_gate_regression_blocks_apply_and_leaves_the_working_tree_alone() {
    // The negative control the EVAL Gate exists for: the base already satisfies the suite and the
    // composition does not. A finished verification run is not enough; `--apply` must refuse.
    let repo = Repo::new();
    let model = Scripted::new();
    let suite = cycle_suite("длинно");
    let report = run_task(
        &repo,
        &model,
        true,
        Limits::default(),
        "сократи ответ до одной строки",
        Some(&suite),
    );

    let gate = report.eval.as_ref().expect("EVAL Gate запускался");
    assert_eq!(gate.verdict(), "FAIL", "{:?}", gate.gate.verdict_reasons);
    assert!(!report.applied, "регрессия не принимается");
    assert_eq!(
        repo.read(".harness/systemprompt.md"),
        BASE_PROMPT,
        "рабочее дерево не менялось"
    );
    assert!(
        report.decision.contains("EVAL Gate FAIL"),
        "решение называет вердикт: {}",
        report.decision
    );
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("композиция не принята")),
        "{:?}",
        report.notes
    );
    // A rejected candidate is not recorded as the accepted tree.
    let library = repo.root.join("library");
    assert!(
        !library.exists() || !walk(&library).iter().any(|path| path.ends_with(".md")),
        "отклонённая версия не попала в библиотеку опыта"
    );
}

#[test]
fn an_unsupported_observation_cannot_become_a_pass() {
    // `route` and `p95` are not measured by the probe. A suite that asks for one is not silently
    // guessed into a PASS: the case becomes `error`, the gate cannot pass and apply is refused.
    let repo = Repo::new();
    let model = Scripted::new();
    let mut suite = cycle_suite("cargo-checks");
    suite.suite.cases[0].expectations[0].id = "route".to_string();
    suite.bytes = serde_json::to_vec_pretty(&suite.suite).expect("suite json");
    let report = run_task(
        &repo,
        &model,
        true,
        Limits::default(),
        "сократи ответ до одной строки",
        Some(&suite),
    );

    let gate = report.eval.as_ref().expect("EVAL Gate запускался");
    assert_ne!(
        gate.verdict(),
        "PASS",
        "неподдерживаемое наблюдение не PASS"
    );
    assert!(!report.applied);
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
    let results = std::fs::read_to_string(&gate.candidate_results).expect("результаты");
    assert!(
        results.contains("route") && results.contains("не производятся"),
        "причина называет неподдерживаемое наблюдение: {results}"
    );
    assert_eq!(
        gate.gate.cases[0]
            .candidate
            .as_ref()
            .map(|side| side.effective),
        Some(harness2::eval_gate::Outcome::Error),
        "кейс не засчитан ни pass, ни fail"
    );
}

#[test]
fn a_gate_pass_that_tolerates_an_unmeasured_case_is_still_refused() {
    // A suite may soften its own rules enough that the gate returns PASS while one optional case
    // was never measured (`error`). That PASS must not be read as approval: the runner refuses it
    // too, otherwise an unsupported observation would be masked by the suite's thresholds.
    let repo = Repo::new();
    let model = Scripted::new();
    let mut suite = cycle_suite("коротко");
    suite.suite.rules.max_regressions = 1;
    suite.suite.rules.required_must_pass = false;
    suite.suite.rules.min_candidate_pass_ratio = 0.5;
    suite.suite.cases.push(SuiteCase {
        id: "route-shape".to_string(),
        required: false,
        goal: "выбери скилл".to_string(),
        expectations: vec![SuiteExpectation {
            id: "route".to_string(),
            description: "маршрутизатор назвал скилл".to_string(),
            kind: ExpectationKind::Contains,
            value: "line-count".to_string(),
        }],
    });
    suite.bytes = serde_json::to_vec_pretty(&suite.suite).expect("suite json");
    let report = run_task(
        &repo,
        &model,
        true,
        Limits::default(),
        "сократи ответ до одной строки",
        Some(&suite),
    );

    let gate = report.eval.as_ref().expect("EVAL Gate запускался");
    assert_eq!(
        gate.gate.verdict.as_str(),
        "PASS",
        "suite действительно мягкая"
    );
    assert_eq!(gate.unmeasured(), vec!["route-shape"]);
    assert!(!gate.pass(), "PASS с неучтённым error не разрешает приёмку");
    assert!(!report.applied);
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
    assert!(
        report.decision.contains("не измерены"),
        "решение называет причину: {}",
        report.decision
    );
    assert!(
        report.text().contains("принятие: запрещено"),
        "и отчёт итерации тоже: {}",
        report.text()
    );
}

#[test]
fn a_missing_composition_skips_the_gate_and_still_refuses_to_apply() {
    let repo = Repo::new();
    let model = Scripted::idle();
    let report = run_cycle(&repo, &model, true);

    assert!(report.composed.is_none());
    assert!(report.eval.is_none());
    assert!(
        report
            .eval_skipped
            .as_deref()
            .is_some_and(|why| why.contains("композиции нет")),
        "{:?}",
        report.eval_skipped
    );
    assert!(!report.applied);
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
}

#[test]
fn apply_without_a_gate_is_refused_by_the_api() {
    let repo = Repo::new();
    let model = Scripted::new();
    let session = repo.open();
    let err = improve(
        &session,
        &model,
        "сократи ответ до одной строки",
        Limits::default(),
        true,
        None,
        &mut |_| {},
    )
    .expect_err("принятие без gate запрещено");
    assert!(err.contains("--eval-suite"), "{err}");
    assert!(
        !repo.root.join("runs").exists(),
        "итерация даже не началась"
    );
}

#[test]
fn an_external_edit_during_the_iteration_blocks_apply_and_survives() {
    // The iteration measures a snapshot of `.harness`; another process edits it while the model
    // runs. The gate can still PASS, but applying would overwrite that edit, so acceptance is
    // refused and the working tree stays as the other writer left it.
    let repo = Repo::new();
    let model = Scripted::new();
    let external = "внешняя правка\n";
    *model.race.borrow_mut() = Some((
        repo.root.join(".harness/systemprompt.md"),
        external.to_string(),
    ));
    let report = run_cycle(&repo, &model, true);

    assert!(report.verified, "композиция проверена");
    assert_eq!(
        report.eval.as_ref().map(|eval| eval.verdict()),
        Some("PASS"),
        "EVAL Gate мог пройти на старом снимке"
    );
    assert!(!report.applied, "устаревшая база не принимается");
    assert_eq!(
        repo.read(".harness/systemprompt.md"),
        external,
        "внешняя правка сохранена"
    );
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("baseline changed")),
        "замечание называет конфликт: {:?}",
        report.notes
    );
    assert!(
        report.decision.contains("baseline changed"),
        "решение называет конфликт: {}",
        report.decision
    );
    let library = repo.root.join("library");
    assert!(
        !library.exists() || !walk(&library).iter().any(|path| path.ends_with(".md")),
        "отклонённая версия не записана как принятая"
    );
}

#[test]
fn a_manifest_edit_during_the_iteration_blocks_apply_and_survives() {
    // `Tree` excludes `harness.yaml`, so the tree guard alone would not see this. The session
    // snapshot includes the exact manifest bytes; a configuration-only edit must still refuse.
    let repo = Repo::new();
    let model = Scripted::new();
    let manifest = repo.read(".harness/harness.yaml");
    let external = format!("{manifest}\n# внешняя правка\n");
    *model.race.borrow_mut() = Some((repo.root.join(".harness/harness.yaml"), external.clone()));
    let report = run_cycle(&repo, &model, true);

    assert!(report.verified);
    assert_eq!(
        report.eval.as_ref().map(|eval| eval.verdict()),
        Some("PASS"),
        "EVAL Gate проходит, но конфигурация уже другая"
    );
    assert!(!report.applied, "изменённый манифест блокирует apply");
    assert_eq!(
        repo.read(".harness/harness.yaml"),
        external,
        "внешний манифест сохранён"
    );
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("input changed") && note.contains("harness.yaml")),
        "замечание называет файл: {:?}",
        report.notes
    );
    assert!(
        report.decision.contains("input changed"),
        "решение называет конфликт: {}",
        report.decision
    );
    let library = repo.root.join("library");
    assert!(
        !library.exists() || !walk(&library).iter().any(|path| path.ends_with(".md")),
        "отклонённая версия не записана как принятая"
    );
}

#[test]
fn the_api_refuses_an_eval_limit_above_the_ceiling_before_any_model_call() {
    let repo = Repo::new();
    let model = Scripted::new();
    let suite = suite_with_cases(9);
    let session = repo.open();
    let limits = Limits {
        max_eval_cases: 1000,
        ..Limits::default()
    };
    let err = improve(
        &session,
        &model,
        "сократи ответ до одной строки",
        limits,
        true,
        Some(&suite),
        &mut |_| {},
    )
    .expect_err("лимит выше MAX_EVAL_CASES запрещён");
    assert!(err.contains("max_eval_cases"), "{err}");
    assert_eq!(model.calls(), 0, "до модели дело не дошло");
    assert!(
        !repo.root.join("runs").exists(),
        "итерация не создавала runs"
    );
}

#[test]
fn the_api_refuses_a_suite_above_its_budget_before_any_model_call() {
    let repo = Repo::new();
    let model = Scripted::new();
    let suite = suite_with_cases(2);
    let session = repo.open();
    let limits = Limits {
        max_eval_cases: 1,
        ..Limits::default()
    };
    let err = improve(
        &session,
        &model,
        "сократи ответ до одной строки",
        limits,
        true,
        Some(&suite),
        &mut |_| {},
    )
    .expect_err("suite больше предела запрещена");
    assert!(err.contains("объявляет 2"), "{err}");
    assert_eq!(model.calls(), 0);
    assert!(!repo.root.join("runs").exists());
}

#[test]
fn the_api_refuses_an_invalid_suite_before_any_model_call() {
    let repo = Repo::new();
    let model = Scripted::new();
    let mut suite = cycle_suite("коротко");
    suite.suite.cases.clear();
    let session = repo.open();
    let err = improve(
        &session,
        &model,
        "сократи ответ до одной строки",
        Limits::default(),
        true,
        Some(&suite),
        &mut |_| {},
    )
    .expect_err("битая suite запрещена до итерации");
    assert!(err.contains("eval suite"), "{err}");
    assert_eq!(model.calls(), 0);
    assert!(!repo.root.join("runs").exists());
}

/// Every file under `dir`, relative to it.
fn walk(dir: &std::path::Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        for entry in std::fs::read_dir(&current).expect("read_dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                found.push(
                    path.strip_prefix(dir)
                        .expect("relative")
                        .to_string_lossy()
                        .to_string(),
                );
            }
        }
    }
    found.sort();
    found
}

#[test]
fn the_next_iteration_is_told_what_the_last_one_learned() {
    // The second level of the recursion: experience reaches the editors of the next task.
    let repo = Repo::new();
    repo.write(
        "library/harness/sokrati-otvet.md",
        "# Харнесс: сократи ответ\n\ncue: сократи ответ до одной строки\n\n---\n\n\
         - Урок: правка системного промпта сокращает ответ, если база отвечала развёрнуто.\n\
         - Границы: проверено на одной задаче.\n",
    );
    let model = Scripted::new();
    let _ = run_cycle(&repo, &model, false);

    let seen = model.seen.borrow();
    let inv_brief = seen
        .iter()
        .find(|(system, _)| system.contains("editor-inv"))
        .map(|(_, user)| user.clone())
        .expect("бриф редактора");
    assert!(
        inv_brief.contains("library/harness/sokrati-otvet.md"),
        "редактор получает прошлый опыт: {inv_brief}"
    );
    assert!(
        inv_brief.contains("Урок"),
        "и урок из него, а не только путь: {inv_brief}"
    );
    // The composer gets it too: merging without the earlier lesson repeats it.
    let composer_brief = seen
        .iter()
        .find(|(system, _)| system.contains("composer"))
        .map(|(_, user)| user.clone())
        .expect("бриф композера");
    assert!(
        composer_brief.contains("sokrati-otvet"),
        "композер видит прошлый опыт: {composer_brief}"
    );
}

#[test]
fn an_empty_catalog_leaves_the_editor_brief_unchanged() {
    // The promise of R01: a project with no versioned records gets exactly the brief it got before.
    // The comparison is against a run of the same cycle with the catalog directory absent, so it is
    // the bytes that are compared, not a count of headings.
    let plain = Repo::new();
    let plain_model = Scripted::new();
    let _ = run_cycle(&plain, &plain_model, false);
    let without = plain_model
        .seen
        .borrow()
        .iter()
        .find(|(system, _)| system.contains("editor-inv"))
        .map(|(_, user)| user.clone())
        .expect("бриф редактора без каталога");
    assert!(
        !without.contains("# Применимые уроки"),
        "пустой каталог не добавляет секцию: {without}"
    );

    // `Repo::new` does not create `library/`, so the two runs differ only by this directory.
    let with_empty = Repo::new();
    std::fs::create_dir_all(with_empty.root.join("library/harness")).expect("catalog dir");
    let empty_model = Scripted::new();
    let _ = run_cycle(&with_empty, &empty_model, false);
    let with_dir = empty_model
        .seen
        .borrow()
        .iter()
        .find(|(system, _)| system.contains("editor-inv"))
        .map(|(_, user)| user.clone())
        .expect("бриф редактора с пустым каталогом");
    assert_eq!(with_dir, without, "пустой каталог меняет бриф");
}

#[test]
fn a_versioned_record_adds_exactly_one_section_to_the_brief() {
    let repo = Repo::new();
    repo.write(
        "library/harness/ih-2026-11-26-0001.json",
        r#"{
  "schema_version": 1,
  "id": "ih-2026-11-26-0001",
  "created_at": "2026-11-26T06:00:00Z",
  "scope": "editor-brief",
  "applies_to": ["editor-inv"],
  "lesson": "Прогон без улучшения не доказывает правку.",
  "evidence": [{"run_id": "2026-11-26T00-29-38-pilot-m9d-commandcode-example", "verdict": "INCONCLUSIVE"}],
  "supersedes": null
}
"#,
    );
    let model = Scripted::new();
    let _ = run_cycle(&repo, &model, false);
    let seen = model.seen.borrow();
    let inv_brief = seen
        .iter()
        .find(|(system, _)| system.contains("editor-inv"))
        .map(|(_, user)| user.clone())
        .expect("бриф редактора");
    assert_eq!(
        inv_brief.matches("# Применимые уроки").count(),
        1,
        "ровно одна секция: {inv_brief}"
    );
    assert!(
        inv_brief.contains("Прогон без улучшения не доказывает правку."),
        "{inv_brief}"
    );
    // A record for another role is not this editor's: the second editor's brief has no section.
    let dom_brief = seen
        .iter()
        .find(|(system, _)| system.contains("editor-dom"))
        .map(|(_, user)| user.clone())
        .expect("бриф editor-dom");
    assert!(
        !dom_brief.contains("# Применимые уроки"),
        "чужой роли урок не показывается: {dom_brief}"
    );
}

#[test]
fn a_broken_catalog_stops_the_iteration_before_any_model_call() {
    // "No lesson applies" and "the catalog is broken" are different answers. The second one must
    // not be delivered to an editor as the first: the iteration stops, and it stops before the
    // first run, so no `runs/` directory is even created.
    let repo = Repo::new();
    repo.write("library/harness/ih-0001.json", "{ this is not json");
    let model = Scripted::new();
    let session = repo.open();
    let err = improve(
        &session,
        &model,
        "сократи ответ до одной строки",
        Limits::default(),
        false,
        Some(&cycle_suite("коротко")),
        &mut |_| {},
    )
    .expect_err("битый каталог останавливает итерацию");
    assert!(err.contains("library/harness"), "{err}");
    assert!(err.contains("ih-0001.json"), "{err}");
    assert_eq!(model.calls(), 0);
    assert!(!repo.root.join("runs").exists());
}

#[test]
fn a_broken_harness_is_never_accepted() {
    // The composer writes two always-on files, each inside the budget on its own and over it
    // together. The per-write guard cannot see the sum, so this is the case the last gate is still
    // needed for: the tree is refused whole and nothing is applied.
    let repo = Repo::new();
    let manifest_with = |max: usize| {
        format!(
            "name: cycle\n\
             always_on:\n\
             \x20 - systemprompt.md\n\
             \x20 - guardrails.md\n\
             always_on_max: {max}\n\
             skills_dir: skills\n\
             sub_agents_dir: sub_agents\n\
             scripts_dir: scripts\n\
             project_instructions: AGENTS.md\n\
             editable:\n\
             \x20 - systemprompt.md\n\
             \x20 - guardrails.md\n"
        )
    };
    repo.write(".harness/harness.yaml", &manifest_with(8_000));
    // 40-byte base files and 100 bytes of headroom: a 140-byte replacement of either file fits
    // alone — each single write lands exactly on the limit — and the two together do not.
    let base_prompt = format!("{}\n", "P".repeat(40));
    repo.write(".harness/systemprompt.md", &base_prompt);
    repo.write(".harness/guardrails.md", &format!("{}\n", "G".repeat(40)));
    let harness = repo.root.join(".harness");
    let manifest = harness2::Manifest::load(&harness).expect("manifest");
    let tree = harness2::Tree::load(&harness).expect("tree");
    let base = harness2::assemble(&tree, &manifest, &repo.read("AGENTS.md")).len();
    repo.write(".harness/harness.yaml", &manifest_with(base + 100));
    let model = Scripted::wordy();
    let report = run_cycle(&repo, &model, true);

    // Together the two 140-byte writes are over the budget, so nothing is applied.
    assert!(!report.applied, "{:?}", report.decision);
    assert_eq!(repo.read(".harness/systemprompt.md"), base_prompt);
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("отклонена целиком")),
        "{:?}",
        report.notes
    );
}

#[test]
fn the_default_budget_always_leaves_a_run_for_the_verification() {
    // Two valid candidates used to eat the whole budget: the composition was accepted without ever
    // being run. With the default limits it is always run.
    let repo = Repo::new();
    let model = Scripted::two_candidates();
    let report = run_with(&repo, &model, false, Limits::default());

    assert_eq!(
        report
            .candidates
            .iter()
            .filter(|c| c.refused.is_none())
            .count(),
        2,
        "{:?}",
        report.candidates
    );
    assert!(
        report.composed.is_some(),
        "композиция собрана: {:?}",
        report.decision
    );
    assert!(report.verified, "и проверена: {:?}", report.decision);
    assert!(
        report.probes.iter().any(|probe| probe.name == "composed"),
        "проверочный прогон есть среди сравнения: {:?}",
        report.probes
    );
    assert!(
        model.calls() <= MAX_RUNS * 8,
        "прогонов не больше, чем разрешено: {}",
        model.calls()
    );
    // A dry run without `--eval-suite` is allowed, but it must say "not checked", not "approved".
    assert!(
        report.text().contains("EVAL Gate не проверялся"),
        "отчёт называет отсутствие гейта: {}",
        report.text()
    );
}

#[test]
fn a_probe_may_delegate_like_a_working_turn_does() {
    // The probe is the agent under test, not a stripped one: a working turn may hand a sub-task to
    // a role, and a comparison against an agent that cannot measures the crippling instead.
    let repo = Repo::new();
    repo.write(
        ".harness/sub_agents/analyst/AGENT.md",
        "---\nmode: subagent\ndescription: Разбор файла\ntools: read\n---\n\n# analyst\n\nТы аналитик.\n",
    );
    repo.write(
        ".harness/permissions.yaml",
        "allow:\n  - \"read:*\"\n  - \"recall:*\"\n  - \"task:*\"\n  - \"bash:wc *\"\n",
    );
    let model = Delegating::default();
    let session = repo.open();
    let report = improve(
        &session,
        &model,
        "посчитай строки в src/notes.txt",
        Limits::default(),
        false,
        None,
        &mut |_| {},
    )
    .expect("цикл");

    let seen = model.seen.borrow();
    assert!(
        seen.iter().any(|(system, _)| system.contains("# analyst")),
        "проба делегировала субагенту: {:?}",
        seen.iter()
            .map(|(system, _)| system.lines().next())
            .collect::<Vec<_>>()
    );
    assert!(
        report.probes[0].answer.contains("аналитик"),
        "и получила его отчёт: {:?}",
        report.probes[0]
    );
}

/// A model that plays the task by delegating, and the editors by leaving the harness alone.
#[derive(Default)]
struct Delegating {
    seen: RefCell<Vec<(String, String)>>,
}

impl Model for Delegating {
    fn name(&self) -> &str {
        "delegating"
    }

    fn chat(&self, messages: &[Message]) -> Result<String, String> {
        let system = messages
            .first()
            .map(|m| m.content.clone())
            .unwrap_or_default();
        let user = messages
            .iter()
            .rev()
            .find(|m| m.role == "user")
            .map(|m| m.content.clone())
            .unwrap_or_default();
        self.seen.borrow_mut().push((system.clone(), user));
        if system.contains("# analyst") {
            return Ok("Отчёт аналитика: две строки.".to_string());
        }
        if system.contains("editor-") || system.contains("composer") {
            return Ok("оставить базу".to_string());
        }
        match results(messages) {
            0 => Ok(tool(
                "task",
                serde_json::json!({"name": "analyst", "task": "посчитай строки"}),
            )),
            _ => Ok("Готово: аналитик говорит, что строк две.".to_string()),
        }
    }

    fn chat_streaming(
        &self,
        _messages: &[Message],
        _on_piece: &mut dyn FnMut(&str),
        _cancelled: &dyn Fn() -> bool,
    ) -> Result<String, StreamError> {
        Err(StreamError::Unsupported("тест не стримит".into()))
    }
}

#[test]
fn every_copy_carries_the_manifest_its_run_is_recorded_against() {
    // `harness.yaml` is not part of the tree, and `copy_project` leaves `.harness` behind. A copy
    // without it produces a run record that cannot say which harness produced it, and that guesses
    // the project instructions instead of reading them.
    let repo = Repo::new();
    let model = Scripted::new();
    let report = run_cycle(&repo, &model, false);

    for name in [
        "probe/base",
        "candidates/editor-inv",
        "probe/editor-inv",
        "probe/composed",
    ] {
        let copy = report.dir.join(name);
        assert!(
            copy.join(".harness/harness.yaml").is_file(),
            "{name}: манифест в копии"
        );
        let mut runs = std::fs::read_dir(copy.join("runs"))
            .expect("прогоны")
            .flatten();
        let run = runs.next().expect("запись прогона");
        let snapshot = run.path().join("harness");
        assert!(
            snapshot.join("harness.yaml").is_file(),
            "{name}: манифест попал в снимок прогона"
        );
        assert!(
            snapshot.join("AGENTS.md").is_file(),
            "{name}: проектные инструкции тоже"
        );
    }
}

#[test]
fn an_iteration_that_keeps_the_base_still_leaves_a_lesson() {
    // "We tried and it did not help" is the knowledge that stops the next iteration from trying the
    // same thing. A library that only remembers its successes teaches nothing about what fails.
    let repo = Repo::new();
    let model = Scripted::idle();
    let report = run_cycle(&repo, &model, true);

    assert!(report.composed.is_none(), "дерево не менялось");
    assert!(!report.applied);
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);

    // "Оставить базу" on purpose is an answer: the report has to say so, and quote the reason.
    let text = report.text();
    assert!(
        text.contains("оставил базу"),
        "решение редактора названо решением, а не отказом: {text}"
    );
    assert!(
        !text.contains("отклонён целиком"),
        "и не выдано за отказ: {text}"
    );
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("редакторы оставили базу")),
        "замечание тоже говорит, что это решение: {:?}",
        report.notes
    );

    // A rejected iteration is knowledge, but it is not owner-approved knowledge: the lesson lives
    // in the run bundle, and `library/harness` stays untouched until an explicit promotion.
    assert!(
        !repo.root.join("library/harness").exists(),
        "improve must not write the trusted library"
    );
    let text = std::fs::read_to_string(report.dir.join("LESSON.md")).expect("lesson record");
    assert!(
        text.contains("дерево не менялось: база оставлена"),
        "запись говорит, что база осталась: {text}"
    );
    // The negative result carries the editors' own words: that is what the next iteration can use.
    assert!(
        report.lesson().contains("оставили базу"),
        "урок называет решение: {}",
        report.lesson()
    );
    assert!(
        report.lesson().contains("editor-inv:"),
        "и говорит, кто его принял: {}",
        report.lesson()
    );
    let lesson = text
        .lines()
        .find(|line| line.starts_with("урок:"))
        .unwrap_or_else(|| panic!("урок есть и у отрицательного результата: {text}"));
    assert!(
        lesson.contains("база оставлена"),
        "урок отрицательный, а не пустой: {lesson}"
    );
    assert!(lesson.contains("границы:"), "и границы названы: {lesson}");
}

#[test]
fn an_unaccepted_iteration_does_not_teach_the_next_request() {
    // An unaccepted composition is untrusted: no library record is written and the next request
    // must not receive it through `recall`.
    let repo = Repo::new();
    let first = run_cycle(&repo, &Scripted::new(), true);
    assert!(!first.applied, "библиотека не пишет без владельца");
    assert_promotion_blocked(&repo, &first);
    assert!(
        !first.dir.join("LESSON.md").exists(),
        "непринятая композиция не оставляет trusted-урок"
    );
    assert!(
        !repo.root.join("library/harness").exists(),
        "без приёмки trusted library не создаётся"
    );

    let second = Scripted::new();
    let _ = run_cycle_with_task(&repo, &second, false, "посчитай строки в файле");
    let brief = second
        .seen
        .borrow()
        .iter()
        .find(|(system, _)| system.contains("editor-inv"))
        .map(|(_, user)| user.clone())
        .expect("бриф редактора второй итерации");
    assert!(
        !brief.contains("урок:"),
        "непринятый урок не должен попадать в следующий запрос: {brief}"
    );
}

#[test]
fn one_editor_cannot_read_the_other_through_the_shell() {
    // The copies sit side by side, so `../editor-inv` reaches the neighbour: the candidate that
    // reads it is no longer an independent proposal, and the comparison measures copying.
    let repo = Repo::new();
    let model = Scripted::peeking();
    let report = run_cycle(&repo, &model, false);

    let dom_report = report
        .candidates
        .iter()
        .find(|candidate| candidate.name == "editor-dom")
        .and_then(|candidate| candidate.report.clone())
        .expect("отчёт редактора dom");
    let text = std::fs::read_to_string(&dom_report).expect("отчёт читается");
    assert!(
        text.contains("за пределы этой копии"),
        "сосед недостижим, и отказ это называет: {text}"
    );
    assert!(
        !text.contains("Сделал ответ одной строкой"),
        "и содержимое отчёта соседа не утекло: {text}"
    );
}

#[test]
fn an_editor_that_changed_nothing_without_saying_so_is_a_failure() {
    // The live cycle produced an editor that answered "нет инструмента read" and changed nothing.
    // Read as "дерево не изменилось", that looks like a considered refusal to change the harness —
    // and the next iteration cannot tell a broken run from a decision.
    let repo = Repo::new();
    let model = Scripted::mute();
    let report = run_cycle(&repo, &model, false);

    for candidate in &report.candidates {
        assert!(
            candidate.kept.is_none(),
            "{}: это не решение, а сбой",
            candidate.name
        );
        let why = candidate
            .refused
            .as_ref()
            .unwrap_or_else(|| panic!("{}: отказ назван", candidate.name));
        assert!(
            why.contains("не сделал ни одного вызова"),
            "{}: причина отличает сбой от решения: {why}",
            candidate.name
        );
        assert!(
            why.contains("инструмента"),
            "{}: и цитирует то, что ответил редактор: {why}",
            candidate.name
        );
    }
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("ни одного валидного кандидата")),
        "замечание говорит, что предложения нет: {:?}",
        report.notes
    );
    assert!(
        report.lesson().contains("не прошло проверку")
            || report.lesson().contains("база оставлена"),
        "урок не выдаёт сбой за решение: {}",
        report.lesson()
    );
}

#[test]
fn a_copy_carries_the_project_without_its_spec_graph() {
    // Six copies per iteration, each holding a second architecture.md and a second
    // goal-and-requirements.md, filled the spec index with duplicate ids until `spec_validate` was
    // useless: 47 directories and 94 files before this rule. A probe reads the harness and the
    // project; the spec graph is neither.
    let repo = Repo::new();
    repo.write(
        "architecture.md",
        "---\nid: architecture\ntype: architecture-design\ntitle: Архитектура\n---\n\n# Архитектура\n",
    );
    repo.write(
        "README.md",
        "# Проект\n\nОбычный документ без фронтматтера.\n",
    );

    let model = Scripted::two_candidates();
    let _ = run_cycle(&repo, &model, false);

    let copied: Vec<String> = std::fs::read_dir(repo.root.join("runs"))
        .expect("runs")
        .flatten()
        .flat_map(|entry| walk(&entry.path()))
        .collect();
    assert!(
        copied.iter().any(|path| path.ends_with("README.md")),
        "проект скопирован целиком"
    );
    assert!(
        !copied.iter().any(|path| path.ends_with("architecture.md")),
        "а спека в копию не попала: {:?}",
        copied
            .iter()
            .filter(|path| path.contains("architecture"))
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_brief_says_what_the_role_does_before_it_says_what_the_task_is() {
    // A brief that opens with the task is answered as the task: the live iteration produced two
    // editors that both replied "235" — the right answer to the wrong job. The role comes first.
    let repo = Repo::new();
    let model = Scripted::new();
    let _ = run_cycle(&repo, &model, false);

    let seen = model.seen.borrow();
    for role in ["editor-inv", "editor-dom", "composer"] {
        let brief = seen
            .iter()
            .find(|(system, _)| system.contains(role))
            .map(|(_, user)| user.clone())
            .unwrap_or_else(|| panic!("бриф {role}"));
        assert!(
            brief.starts_with("# Кто ты здесь"),
            "{role}: бриф начинается с роли, а не с задачи: {brief}"
        );
        assert!(
            !brief.starts_with("# Задача"),
            "{role}: задача не первая: {brief}"
        );
        assert!(
            brief.contains("не выполняешь"),
            "{role}: сказано, что задачу выполняет не он: {brief}"
        );
        assert!(
            brief.contains("Задача, на которой видно поведение"),
            "{role}: задача названа наблюдением: {brief}"
        );
        if role != "composer" {
            // The editable surface is named with its path and its list: a live iteration watched an
            // editor spend a step reading `manifest.json`, a file that does not exist, because the
            // brief said "the manifest" and left it to guess.
            assert!(
                brief.contains(".harness/harness.yaml") && brief.contains("`editable`"),
                "{role}: бриф называет манифест путём: {brief}"
            );
            assert!(
                brief.contains("`systemprompt.md`"),
                "{role}: и перечисляет поверхность, а не отсылает к ней: {brief}"
            );
            // Paths alone leave the editor hunting: a live one saw that permissions live outside the
            // surface and concluded there was no lever, while tool_guidance.md sat in the same list.
            assert!(
                brief.contains("как просить инструменты и когда какой уместен"),
                "{role}: и говорит, за что отвечает файл: {brief}"
            );
            assert!(
                !brief.contains("manifest.json"),
                "{role}: файла, которого нет, в брифе нет: {brief}"
            );
        }
    }
}

#[test]
fn a_run_that_called_nothing_never_verifies_a_composition() {
    // The model answers "сначала проверю правила, затем внесу правку" and stops. The loop is over,
    // the step cap is untouched, nobody pressed Esc — and nothing was read, run or changed. Accepting
    // this as a verification is how a composition gets applied on the strength of a sentence.
    let repo = Repo::new();
    let model = Scripted::narrating();
    let report = run_cycle(&repo, &model, true);

    assert!(
        report.probes.iter().all(|probe| probe.empty()),
        "ни один прогон ничего не сделал: {:?}",
        report.probes.iter().map(|p| p.line()).collect::<Vec<_>>()
    );
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("ни одного вызова")),
        "отчёт называет пустой прогон: {:?}",
        report.notes
    );
    // A run that called nothing is a broken run, not a result: it is asked again once. Even when
    // the second answer is the same, the harness tried.
    assert!(
        report.probes.iter().all(|probe| probe.retried),
        "пустой прогон переспрошен: {:?}",
        report.probes.iter().map(|p| p.line()).collect::<Vec<_>>()
    );
    assert!(
        report
            .text()
            .contains("прогон состоялся, но ничего не сделал"),
        "и в решении это видно: {}",
        report.text()
    );
    if report.composed.is_some() {
        assert!(!report.verified, "пустой прогон — не проверка");
        assert!(!report.applied, "и принимать по нему нечего");
    }
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
}

#[test]
fn a_composition_that_never_finishes_the_task_is_not_a_verification() {
    // The composition runs and its record exists — but it stopped on the step cap, so nobody saw
    // the task get done. It is a run, not a proof, and `--apply` must refuse it.
    let repo = Repo::new();
    let model = Scripted::stuck();
    let report = run_cycle(&repo, &model, true);

    let composed = report.composed.as_ref().expect("композиция собрана");
    assert_ne!(composed.id, report.base.id);
    assert!(
        report
            .probes
            .iter()
            .any(|probe| probe.name == "composed" && probe.hit_cap),
        "прогон композиции действительно упёрся в потолок: {:?}",
        report.probes.iter().map(|p| p.line()).collect::<Vec<_>>()
    );
    assert!(!report.verified, "незавершённый прогон — не проверка");
    assert!(!report.applied, "--apply не принимает непроверенное");
    assert_eq!(
        repo.read(".harness/systemprompt.md"),
        BASE_PROMPT,
        "рабочий харнесс не тронут"
    );
    assert!(
        report.decision.contains("не завершена"),
        "решение говорит правду: {}",
        report.decision
    );
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("потолок шагов")),
        "и называет причину: {:?}",
        report.notes
    );
}

#[test]
fn a_copy_records_the_instructions_the_manifest_names_not_the_ones_it_assumes() {
    // `AGENTS.md` is the default, not the rule. A project that keeps its instructions elsewhere
    // gets them assembled into every request, so a run record that assumed `AGENTS.md` would be
    // evidence of a harness nobody ran.
    let repo = Repo::new();
    repo.write(
        ".harness/harness.yaml",
        "name: cycle\n\
         always_on:\n\
         \x20 - systemprompt.md\n\
         \x20 - LongTermMEMORY.md\n\
         always_on_max: 8000\n\
         skills_dir: skills\n\
         sub_agents_dir: sub_agents\n\
         scripts_dir: scripts\n\
         project_instructions: docs/RULES.md\n\
         editable:\n\
         \x20 - systemprompt.md\n\
         \x20 - guardrails.md\n\
         \x20 - skills/*/SKILL.md\n",
    );
    repo.write("docs/RULES.md", "Правила проекта живут здесь.\n");

    let model = Scripted::new();
    let report = run_cycle(&repo, &model, false);

    let copy = report.dir.join("candidates/editor-inv");
    assert!(
        copy.join("docs/RULES.md").is_file(),
        "копия проекта несёт файл, который назван инструкциями"
    );
    let mut runs = std::fs::read_dir(copy.join("runs"))
        .expect("прогоны")
        .flatten();
    let run = runs.next().expect("запись прогона");
    let snapshot = run.path().join("harness");
    assert_eq!(
        std::fs::read_to_string(snapshot.join("docs-RULES.md")).expect("инструкции в снимке"),
        "Правила проекта живут здесь.\n",
        "снимок хранит те инструкции, которые были в запросе"
    );
    assert!(
        !snapshot.join("AGENTS.md").exists(),
        "и не подставляет AGENTS.md, которого манифест не называет"
    );
}

#[test]
fn a_budget_too_small_to_reach_the_composition_leaves_the_base_alone() {
    // Four runs: the base and the two editors. There is no room to compose, and `--apply` must not
    // invent one — the base stays, and the report says the iteration stopped short.
    let repo = Repo::new();
    let model = Scripted::two_candidates();
    let limits = Limits {
        max_steps: 8,
        max_runs: 4,
        max_eval_cases: harness2::improve::MAX_EVAL_CASES,
    };
    let suite = cycle_suite("коротко");
    let report = run_task(
        &repo,
        &model,
        true,
        limits,
        "сократи ответ до одной строки",
        Some(&suite),
    );

    assert!(report.composed.is_none(), "{:?}", report.decision);
    assert!(!report.applied);
    assert_eq!(
        repo.read(".harness/systemprompt.md"),
        BASE_PROMPT,
        "рабочая база не изменилась"
    );
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("предел прогонов исчерпан — композиция не собрана")),
        "{:?}",
        report.notes
    );
}

#[test]
fn an_unverified_composition_is_never_applied() {
    // The composition exists but its own run failed: it is a proposal, not a checked change, and
    // `--apply` must refuse it instead of shipping an untested tree.
    let repo = Repo::new();
    let mut model = Scripted::new();
    model.composition = format!("{SHORT_PROMPT}\nПроверяй себя.\n");
    model.refuse_tree = Some("Проверяй себя".to_string());
    let report = run_cycle(&repo, &model, true);

    assert!(report.composed.is_some(), "{:?}", report.decision);
    assert!(!report.verified, "прогон композиции не состоялся");
    assert!(!report.applied, "непроверенное не принимается");
    assert_eq!(
        repo.read(".harness/systemprompt.md"),
        BASE_PROMPT,
        "рабочая база не изменилась"
    );
    assert!(
        report.decision.contains("не завершена"),
        "статус говорит, что итерация не завершена: {}",
        report.decision
    );
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("композиция не проверена прогоном")),
        "{:?}",
        report.notes
    );
}
