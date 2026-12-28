//! `harness` — open the tree, check it, route a request to skills, run the agent, or open the
//! terminal window.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::ExitCode;

use harness2::{Agent, Provider, RefuseAll, Session, StdinApprover, describe};

const USAGE: &str = "\
harness [--root <dir>] [--print]
harness route --message <text> [--root <dir>] [--print-context]
harness run --message <text> [--root <dir>] [--no-ask] [--max-steps <n>]
harness chat [--root <dir>] [--no-ask]
harness undo [<n>] [--list] [--root <dir>]
harness improve --task-file <path> [--eval-suite <file>] [--max-eval-cases <n>] [--apply] [--max-steps <n>] [--root <dir>]
harness improve --preflight --task-file <path> --eval-suite <file> [--max-eval-cases <n>] [--max-steps <n>] [--root <dir>]
harness proposal show --run <id> [--root <dir>]
harness proposal accept --run <id> --expect-candidate <id> [--confirm-high-risk <review_id>] [--root <dir>]   (password from stdin)
harness promote review --run <id> [--root <dir>]
harness promote apply --run <id> [--expect-candidate <id>] [--confirm-high-risk <review_id>] [--root <dir>]   (password from stdin)
harness promote reject --run <id> --reason <text> [--root <dir>]
harness promote list [--json] [--root <dir>]
harness promote audit [--json] [--limit <n>] [--root <dir>]
harness promote web-login [--url <url>] [--root <dir>]
harness mode [status] [--json] [--root <dir>]
harness mode init [--force] [--root <dir>]           (password from stdin)
harness mode set <manual|full-auto> [--root <dir>]   (password from stdin for full-auto)
harness doctor [--root <dir>] [--json]
harness serve [--root <dir>] [--host <ip>] [--port <n>] [--web <dir>] [--max-runs <n>] [--max-steps <n>] [--permission-timeout <secs>]
harness eval-gate --suite <file> --baseline <file> --candidate <file> [--out <dir>]
harness experiment --plan <file> [--root <dir>]
harness experiment verify --run <id> [--root <dir>]
harness quarantine add --run <id> [--dry-run] [--root <dir>]
harness quarantine list [--json] [--root <dir>]
harness quarantine show --candidate <id> [--json] [--root <dir>]
harness quarantine verify [--candidate <id> | --all] [--json] [--root <dir>]
harness quarantine reject --candidate <id> --reason <text> [--root <dir>]
harness quarantine preview --candidate <id> [--query <text>] [--limit <n>] [--root <dir>]
harness quarantine gc [--dry-run] [--staging-clean --older-than <hours>] [--root <dir>]
harness pilot prepare --plan <file> [--mode offline|real] [--root <dir>] [--json]
harness pilot probe --plan <file> --side base [--mode offline|real] [--root <dir>] [--json]
harness pilot run --plan <file> [--mode offline|real] [--root <dir>]
harness pilot report --run <id> [--json] [--root <dir>]
harness pilot verify --run <id> [--json] [--root <dir>]
harness pilot next-task --run <id> [--mode offline|real] [--root <dir>]

  --root <dir>       repository root that holds .harness/ (default: .)
  --print            print the assembled always-on document
  route --message    pick the skills this request needs and load their bodies
  --print-context    print the assembled context including the loaded skills
  run --message      route, then let the model act with the four tools
  chat               the same loop in a terminal window (honours --max-steps)
  undo               put the files back the way the chosen turn found them (1 = newest)
  undo --list        show the turns that can still be undone
  improve            one iteration of the recursion: propose, probe, compose, verify, gate
  --eval-suite       versioned suite the EVAL Gate runs on the base and the composition
  --max-eval-cases   how many suite cases the gate may run, 1..=8 (default: 8)
  proposal show      read a saved proposal offline: trees, exact diff, recomputed gate verdict
  proposal accept    accept exactly the reviewed candidate: the owner password is read from stdin
                     (no echo on a TTY) and checked against the Argon2id hash in owner store
  promote            owner-approved promotion of one reviewed candidate: review, apply,
                     reject, list, audit, web-login. `apply` needs the owner password on stdin.
                     Without an owner store the write refuses `OWNER_AUTH_NOT_CONFIGURED`.
  --run <id>         the proposal's run directory under runs/
  --expect-candidate the candidate id `show` printed; accept refuses any other tree
  --approve-code     removed: a password in argv is refused (OWNER_AUTH_ARGV_FORBIDDEN); read stdin
  --confirm-high-risk  for a high-risk candidate: the full review_id the owner read
  mode               M9-F: read the sanitized Manual / Full Auto status. Manual is the default.
                     Full Auto is built into this process: `mode init` stores the owner password
                     hash (Argon2id, ~/.harness/owner.argon2, 0600) and `mode set full-auto` reads
                     the password from stdin and verifies it. `mode set manual` needs no password.
                     There is no separate daemon, socket or host installation.
  doctor             check the tree, the always-on document and the local environment,
                     without a session, a model, the network or a write (exit: 0 ok, 1 FAIL)
  serve              run the local WebUI transport: loopback JSON API + SSE, built WebUI
                     from web/dist when present, graceful shutdown on Ctrl-C (exit: 0 ok, 1 startup error)
  --port <n>         serve: local port (default: 8787; 0 picks a free one and prints it)
  --host <ip>        serve: loopback address only (default: 127.0.0.1)
  --web <dir>        serve: built WebUI directory (default: <root>/web/dist when it exists)
  --max-runs <n>     serve: how many runs may execute at once (default: 2)
  --permission-timeout <secs>  serve: how long an Ask call waits for a decision before denial (default: 120)
  --json             print the doctor report as JSON
  eval-gate          compare saved baseline and candidate runs against a versioned suite
  --suite <file>     the suite that declares cases, expectations and quality rules (JSON)
  --baseline <file>  saved baseline results (JSON)
  --candidate <file> saved candidate results (JSON)
  --out <dir>        write report.json and REPORT.md here; without it eval-gate writes nothing
  --preflight        plan a bounded live pilot offline: check the opt-in, the request cap, the
                     provider, the suite and the disposable checkout; never calls the model
  --task-file        the task the iteration is judged on (a file, because tasks are long)
  --apply            accept the composed tree; needs --eval-suite and EVAL Gate PASS
  --no-ask           refuse every tool that the permission rules do not allow (non-interactive)
  --max-steps <n>    tool steps before the loop stops itself (default: 25)
  experiment         offline Propose → Probe → Compose in a disposable copy; publishes once under
                     runs/<id>/experiment with a manifest that lists every artifact by SHA-256
  --plan <file>      the experiment plan: two proposals, a probe script and explicit budgets
  experiment verify  re-check a published experiment's hashes, composition, gate and status
  experiment exit: 0 verified, 1 blocked or rejected, 2 wrong invocation
  experiment verify exit: 0 intact, 1 problems or missing, 2 wrong invocation
  eval-gate exit: 0 PASS, 1 FAIL, 3 INCONCLUSIVE, 2 wrong invocation
  improve --apply exit: 0 only when the gate passed and the tree was written; 1 when refused; 2 wrong invocation
  proposal show exit: 0 readable (even if not acceptable), 1 missing or damaged bundle, 2 wrong invocation
  proposal accept exit: 0 accepted or provably already accepted, 1 refused, 2 wrong invocation
  quarantine         M9-B: verified evidence copied into quarantine/ as provisional, read-only data;
                     ordinary recall/relevant and the always-on document never see it
  quarantine add     copy one verified experiment; idempotent for the same record; --dry-run checks
  quarantine preview opt-in only (retrieval.quarantine.enabled in .harness/harness.yaml)
  quarantine exit: 0 ok, 1 refused/corrupt/missing, 2 wrong invocation
  quarantine gc      reports; --staging-clean is disabled in this revision and deletes nothing
                     (it refuses with exit 1); --dry-run also removes nothing
  pilot              M9-D: one frozen self-improvement pilot — origin task, withheld held-out task,
                     then a separately dated next task; evidence under runs/<id>/pilot
  pilot prepare      freeze and check a plan; real mode also needs the owner approval file
  pilot probe        run only the origin-base rollout and its check; prints BASE_PROBE=RED|GREEN
                     with requests/tokens/cost, writes no candidate, held-out, next or pilot.json
  pilot run          run the origin recursion and the held-out measurement; apply=false always
  pilot report       read-only view of one pilot: verdict, gate, metrics, provenance, limits
  pilot verify       recompute the published hashes and file set; exit 1 on any drift
  pilot next-task    measure the frozen base and candidate on the next task, append evidence
  --mode             offline (scripted, deterministic) or real (owner-approved provider); default offline
  --run <id>         the run directory under runs/ (pilot next-task/report/verify)
  pilot exit: 0 ok, 1 refused/blocked, 2 wrong invocation, 4 REAL_PILOT=WAITING_OWNER_AUTH
  pilot verify exit: 0 intact, 1 problems
harness library verify [--root <dir>] [--json]
  library verify     check the versioned improvement records in library/harness/*.json:
                     schema, ids, `supersedes`, and the order a brief reads them in
  library verify exit: 0 sound, 1 problems, 2 wrong invocation
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("quarantine") {
        return match quarantine_command(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(code) => ExitCode::from(code),
        };
    }
    // `promote` is a command only in command position: the first token, or the first token after
    // the global `--root <dir>`. A task message or path that happens to contain the word must not
    // be mistaken for it.
    let promote_index = match args.as_slice() {
        [first, ..] if first == "promote" => Some(0),
        [root, _, command, ..] if root == "--root" && command == "promote" => Some(2),
        _ => None,
    };
    if let Some(index) = promote_index {
        let mut rest = args.clone();
        rest.remove(index);
        return match promotion_command(&rest) {
            Ok(()) => ExitCode::SUCCESS,
            Err(code) => ExitCode::from(code),
        };
    }
    // `mode` is M9-F's read-only status surface plus the owner-only switch. Full Auto is entered
    // with the owner password verified in this process; Manual needs no credential.
    let mode_index = match args.as_slice() {
        [first, ..] if first == "mode" => Some(0),
        [root, _, command, ..] if root == "--root" && command == "mode" => Some(2),
        _ => None,
    };
    if let Some(index) = mode_index {
        let mut rest = args.clone();
        rest.remove(index);
        return match mode_command(&rest) {
            Ok(()) => ExitCode::SUCCESS,
            Err(code) => ExitCode::from(code),
        };
    }
    // `pilot` is a command of its own too: it has a subcommand, a mode, a plan and a run id, and
    // reading them through the one-turn options would make every misspelling look like a message.
    let pilot_index = match args.as_slice() {
        [first, ..] if first == "pilot" => Some(0),
        [root, _, command, ..] if root == "--root" && command == "pilot" => Some(2),
        _ => None,
    };
    if let Some(index) = pilot_index {
        let mut rest = args.clone();
        rest.remove(index);
        return match pilot_command(&rest) {
            Ok(()) => ExitCode::SUCCESS,
            Err(code) => ExitCode::from(code),
        };
    }
    // `library` is a command of its own for the same reason: a subcommand plus a root, and a
    // misspelling must not be read as a message.
    let library_index = match args.as_slice() {
        [first, ..] if first == "library" => Some(0),
        [root, _, command, ..] if root == "--root" && command == "library" => Some(2),
        _ => None,
    };
    if let Some(index) = library_index {
        let mut rest = args.clone();
        rest.remove(index);
        return match library_command(&rest) {
            Ok(()) => ExitCode::SUCCESS,
            Err(code) => ExitCode::from(code),
        };
    }
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(code) => ExitCode::from(code),
    }
}

#[derive(Default)]
struct Options {
    root: PathBuf,
    root_given: bool,
    print: bool,
    print_context: bool,
    message: Option<String>,
    route: bool,
    run: bool,
    chat: bool,
    undo: bool,
    improve: bool,
    preflight: bool,
    doctor: bool,
    serve: bool,
    eval_gate: bool,
    experiment: bool,
    experiment_verify: bool,
    plan: Option<PathBuf>,
    proposal: bool,
    proposal_show: bool,
    proposal_accept: bool,
    run_id: Option<String>,
    expect_candidate: Option<String>,
    confirm_high_risk: Option<String>,
    json: bool,
    apply: bool,
    task_file: Option<PathBuf>,
    eval_suite: Option<PathBuf>,
    max_eval_cases: Option<usize>,
    suite: Option<PathBuf>,
    baseline: Option<PathBuf>,
    candidate: Option<PathBuf>,
    out: Option<PathBuf>,
    list: bool,
    /// The turn to undo, counting the newest as 1. Absent means the newest.
    turn: Option<usize>,
    no_ask: bool,
    max_steps: Option<usize>,
    port: Option<u16>,
    host: Option<String>,
    web: Option<PathBuf>,
    max_runs: Option<usize>,
    permission_timeout: Option<u64>,
}

fn parse_args(args: &[String]) -> Result<Options, u8> {
    let mut options = Options {
        root: PathBuf::from("."),
        ..Options::default()
    };
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "route" => options.route = true,
            "run" => options.run = true,
            "chat" => options.chat = true,
            "undo" => options.undo = true,
            "improve" => options.improve = true,
            "doctor" => options.doctor = true,
            "serve" => options.serve = true,
            "eval-gate" => options.eval_gate = true,
            "experiment" => options.experiment = true,
            "verify" => options.experiment_verify = true,
            "proposal" => options.proposal = true,
            "show" => options.proposal_show = true,
            "accept" => options.proposal_accept = true,
            "--apply" => options.apply = true,
            "--preflight" => options.preflight = true,
            "--print" => options.print = true,
            "--print-context" => options.print_context = true,
            "--list" => options.list = true,
            "--json" => options.json = true,
            "--no-ask" => options.no_ask = true,
            "--help" | "-h" => {
                println!("{USAGE}");
                return Err(0);
            }
            // A password (or a legacy approval code) in argv is visible to `ps` and the shell
            // history. It is refused before the value is read, and the value is never echoed.
            "--approve-code" => {
                eprintln!(
                    "{}: --approve-code запрещён, пароль в argv запрещён, читайте stdin\n\n{USAGE}",
                    harness2::promotion::OWNER_AUTH_ARGV_FORBIDDEN
                );
                return Err(2);
            }
            "--root"
            | "--message"
            | "--max-steps"
            | "--task-file"
            | "--eval-suite"
            | "--max-eval-cases"
            | "--suite"
            | "--baseline"
            | "--candidate"
            | "--out"
            | "--plan"
            | "--run"
            | "--expect-candidate"
            | "--confirm-high-risk"
            | "--port"
            | "--host"
            | "--web"
            | "--max-runs"
            | "--permission-timeout" => {
                let flag = args[index].clone();
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("{flag} needs a value");
                    return Err(2);
                };
                match flag.as_str() {
                    "--root" => {
                        options.root = PathBuf::from(value);
                        options.root_given = true;
                    }
                    "--task-file" => options.task_file = Some(PathBuf::from(value)),
                    "--eval-suite" => options.eval_suite = Some(PathBuf::from(value)),
                    "--suite" => options.suite = Some(PathBuf::from(value)),
                    "--baseline" => options.baseline = Some(PathBuf::from(value)),
                    "--candidate" => options.candidate = Some(PathBuf::from(value)),
                    "--out" => options.out = Some(PathBuf::from(value)),
                    "--plan" => options.plan = Some(PathBuf::from(value)),
                    "--run" => options.run_id = Some(value.clone()),
                    "--host" => options.host = Some(value.clone()),
                    "--web" => options.web = Some(PathBuf::from(value)),
                    "--port" => match value.parse::<u16>() {
                        Ok(port) => options.port = Some(port),
                        Err(_) => {
                            eprintln!("--port needs a number, got {value:?}");
                            return Err(2);
                        }
                    },
                    "--max-runs" => match value.parse::<usize>() {
                        Ok(runs) => options.max_runs = Some(runs),
                        Err(_) => {
                            eprintln!("--max-runs needs a number, got {value:?}");
                            return Err(2);
                        }
                    },
                    "--permission-timeout" => match value.parse::<u64>() {
                        Ok(secs) if (1..=3600).contains(&secs) => {
                            options.permission_timeout = Some(secs)
                        }
                        _ => {
                            eprintln!(
                                "--permission-timeout needs a whole number of seconds, 1..=3600, got {value:?}"
                            );
                            return Err(2);
                        }
                    },
                    "--expect-candidate" => options.expect_candidate = Some(value.clone()),
                    "--confirm-high-risk" => options.confirm_high_risk = Some(value.clone()),
                    "--message" => options.message = Some(value.clone()),
                    "--max-eval-cases" => match value.parse::<usize>() {
                        Ok(cases) => options.max_eval_cases = Some(cases),
                        Err(_) => {
                            eprintln!("--max-eval-cases needs a number, got {value:?}");
                            return Err(2);
                        }
                    },
                    _ => match value.parse::<usize>() {
                        Ok(steps) => options.max_steps = Some(steps),
                        Err(_) => {
                            eprintln!("--max-steps needs a number, got {value:?}");
                            return Err(2);
                        }
                    },
                }
            }
            other => match other.parse::<usize>() {
                // A bare number is the turn to undo; it only makes sense with `undo`.
                Ok(turn) => options.turn = Some(turn),
                Err(_) => {
                    eprintln!("unknown argument {other:?}\n\n{USAGE}");
                    return Err(2);
                }
            },
        }
        index += 1;
    }
    Ok(options)
}

impl Options {
    /// Flags that describe another command. `doctor` is a command of its own, not a modifier.
    fn command_flags(&self) -> bool {
        self.route
            || self.run
            || self.chat
            || self.undo
            || self.improve
            || self.preflight
            || self.eval_gate
            || self.experiment
            || self.experiment_verify
            || self.plan.is_some()
            || self.serve
            || self.port.is_some()
            || self.host.is_some()
            || self.web.is_some()
            || self.max_runs.is_some()
            || self.permission_timeout.is_some()
            || self.proposal
            || self.proposal_show
            || self.proposal_accept
            || self.run_id.is_some()
            || self.expect_candidate.is_some()
            || self.confirm_high_risk.is_some()
            || self.suite.is_some()
            || self.baseline.is_some()
            || self.candidate.is_some()
            || self.out.is_some()
            || self.print
            || self.print_context
            || self.apply
            || self.list
            || self.turn.is_some()
            || self.message.is_some()
            || self.task_file.is_some()
            || self.eval_suite.is_some()
            || self.max_eval_cases.is_some()
    }

    /// Everything `harness proposal` does not read. `--root` is allowed: it names the checkout the
    /// bundle and the working harness belong to.
    fn conflicts_with_proposal(&self) -> bool {
        self.route
            || self.run
            || self.chat
            || self.undo
            || self.improve
            || self.preflight
            || self.doctor
            || self.eval_gate
            || self.experiment
            || self.experiment_verify
            || self.plan.is_some()
            || self.serve
            || self.json
            || self.print
            || self.print_context
            || self.apply
            || self.list
            || self.turn.is_some()
            || self.message.is_some()
            || self.task_file.is_some()
            || self.eval_suite.is_some()
            || self.max_eval_cases.is_some()
            || self.suite.is_some()
            || self.baseline.is_some()
            || self.candidate.is_some()
            || self.out.is_some()
            || self.experiment
            || self.experiment_verify
            || self.plan.is_some()
            || self.no_ask
            || self.max_steps.is_some()
    }

    /// Flags that describe another command, plus the ones `eval-gate` never reads: `--root` would
    /// silently point at nothing, and the suite and result paths are already explicit.
    fn conflicts_with_eval_gate(&self) -> bool {
        self.route
            || self.run
            || self.chat
            || self.undo
            || self.improve
            || self.preflight
            || self.serve
            || self.proposal
            || self.proposal_show
            || self.proposal_accept
            || self.run_id.is_some()
            || self.expect_candidate.is_some()
            || self.confirm_high_risk.is_some()
            || self.print
            || self.print_context
            || self.apply
            || self.list
            || self.turn.is_some()
            || self.message.is_some()
            || self.task_file.is_some()
            || self.eval_suite.is_some()
            || self.max_eval_cases.is_some()
            || self.no_ask
            || self.max_steps.is_some()
            || self.experiment
            || self.experiment_verify
            || self.plan.is_some()
            || self.root_given
    }

    /// The flags `harness experiment` and `harness experiment verify` never read. The two differ
    /// only in `--plan` (run) and `--run` (verify), which each method adds for its own mode.
    fn conflicts_with_experiment_common(&self) -> bool {
        self.route
            || self.run
            || self.chat
            || self.undo
            || self.improve
            || self.preflight
            || self.doctor
            || self.serve
            || self.eval_gate
            || self.proposal
            || self.proposal_show
            || self.proposal_accept
            || self.expect_candidate.is_some()
            || self.confirm_high_risk.is_some()
            || self.json
            || self.print
            || self.print_context
            || self.apply
            || self.list
            || self.turn.is_some()
            || self.message.is_some()
            || self.task_file.is_some()
            || self.eval_suite.is_some()
            || self.max_eval_cases.is_some()
            || self.suite.is_some()
            || self.baseline.is_some()
            || self.candidate.is_some()
            || self.out.is_some()
            || self.port.is_some()
            || self.host.is_some()
            || self.web.is_some()
            || self.max_runs.is_some()
            || self.permission_timeout.is_some()
            || self.no_ask
            || self.max_steps.is_some()
    }

    /// `harness experiment` reads the plan and the root; `--run` belongs to verify.
    fn conflicts_with_experiment(&self) -> bool {
        self.experiment_verify || self.run_id.is_some() || self.conflicts_with_experiment_common()
    }

    /// `harness experiment verify` reads the run id and the root; `--plan` belongs to the run.
    fn conflicts_with_experiment_verify(&self) -> bool {
        self.plan.is_some() || self.conflicts_with_experiment_common()
    }
}

struct PromoteCli {
    root: PathBuf,
    run: Option<String>,
    expect: Option<String>,
    confirm: Option<String>,
    reason: Option<String>,
    url: Option<String>,
    json: bool,
    limit: usize,
}

impl Default for PromoteCli {
    fn default() -> PromoteCli {
        PromoteCli {
            root: PathBuf::from("."),
            run: None,
            expect: None,
            confirm: None,
            reason: None,
            url: None,
            json: false,
            limit: 50,
        }
    }
}

/// `harness promote` has its own parser: it is a command of its own and does not share the
/// proposal flags. The owner-facing contract is deliberately small.
fn promotion_command(args: &[String]) -> Result<(), u8> {
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "--help" | "-h"))
    {
        println!("{USAGE}");
        return Ok(());
    }
    // The command is the first token that is not a flag, after an optional global `--root <dir>`.
    // Scanning for any matching word would let `--reason list` or a run id decide the command.
    let mut command_index = None;
    let mut cursor = 0;
    while cursor < args.len() {
        match args[cursor].as_str() {
            "--root"
            | "--run"
            | "--approve-code"
            | "--expect-candidate"
            | "--confirm-high-risk"
            | "--reason"
            | "--url"
            | "--limit" => cursor += 2,
            "--json" => cursor += 1,
            token if !token.starts_with('-') => {
                command_index = Some(cursor);
                break;
            }
            _ => cursor += 1,
        }
    }
    let Some(command) = command_index
        .map(|index| args[index].clone())
        .filter(|command| {
            matches!(
                command.as_str(),
                "review" | "apply" | "reject" | "list" | "audit" | "web-login"
            )
        })
    else {
        eprintln!(
            "promote needs a command: review, apply, reject, list, audit or web-login\n\n{USAGE}"
        );
        return Err(2);
    };
    let mut options = PromoteCli::default();
    let mut index = 0;
    while index < args.len() {
        if index == command_index.unwrap_or(usize::MAX) {
            index += 1;
            continue;
        }
        let flag = args[index].as_str();
        let value = |index: usize| -> Result<String, u8> {
            let Some(value) = args.get(index + 1) else {
                eprintln!("{flag} needs a value");
                return Err(2);
            };
            Ok(value.clone())
        };
        match flag {
            "--root" => {
                options.root = PathBuf::from(value(index)?);
                index += 1;
            }
            "--run" => {
                options.run = Some(value(index)?);
                index += 1;
            }
            // A password (or legacy approval code) in argv is refused before the value is read,
            // and the value is never echoed.
            "--approve-code" => {
                eprintln!(
                    "{}: --approve-code запрещён, пароль в argv запрещён, читайте stdin\n\n{USAGE}",
                    harness2::promotion::OWNER_AUTH_ARGV_FORBIDDEN
                );
                return Err(2);
            }
            "--expect-candidate" => {
                options.expect = Some(value(index)?);
                index += 1;
            }
            "--confirm-high-risk" => {
                options.confirm = Some(value(index)?);
                index += 1;
            }
            "--reason" => {
                options.reason = Some(value(index)?);
                index += 1;
            }
            "--url" => {
                options.url = Some(value(index)?);
                index += 1;
            }
            "--limit" => {
                let raw = value(index)?;
                options.limit = raw.parse::<usize>().map_err(|_| {
                    eprintln!("--limit needs a number, got {raw:?}");
                    2
                })?;
                index += 1;
            }
            "--json" => options.json = true,
            other => {
                eprintln!("unknown promote argument {other:?}\n\n{USAGE}");
                return Err(2);
            }
        }
        index += 1;
    }

    let run = match options.run.clone() {
        Some(run) => run,
        None if matches!(command.as_str(), "list" | "audit" | "web-login") => String::new(),
        None => {
            eprintln!("promote {command} needs --run <id>\n\n{USAGE}");
            return Err(2);
        }
    };

    match command.as_str() {
        "review" => {
            let review = harness2::promotion::review_for_owner(&options.root, &run, &mut |line| {
                println!("{line}");
            })
            .map_err(promotion_exit)?;
            if review.acceptance.status == "accepted" {
                println!("уже принято: одобрять нечего");
            } else if !review.acceptable {
                println!("приёмка невозможна: см. причину выше");
            }
            Ok(())
        }
        "apply" => {
            let outcome = harness2::promotion::promote_interactive(
                &options.root,
                &run,
                options.expect.as_deref(),
                options.confirm.as_deref(),
                SURFACE_PROMOTE_APPLY,
                &mut |line| println!("{line}"),
                &mut read_promotion_password,
            )
            .map_err(promotion_exit)?;
            println!("{}", outcome.line);
            if outcome.outcome == "partial" {
                return Err(1);
            }
            Ok(())
        }
        "reject" => {
            let Some(reason) = options.reason.as_deref() else {
                eprintln!("promote reject needs --reason <text>\n\n{USAGE}");
                return Err(2);
            };
            let outcome =
                harness2::promotion::reject(&options.root, &run, reason).map_err(promotion_exit)?;
            println!("{}", outcome.line);
            Ok(())
        }
        "list" => {
            let candidates = harness2::promotion::list(&options.root).map_err(promotion_exit)?;
            if options.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&candidates).map_err(|err| {
                        eprintln!("promote list: {err}");
                        1
                    })?
                );
            } else if candidates.is_empty() {
                println!("предложений нет");
            } else {
                for candidate in candidates {
                    println!(
                        "{}  {}  gate={}  приемлемо={}  high-risk={}  run={}",
                        candidate.candidate_id,
                        candidate.acceptance.status,
                        candidate.verdict,
                        if candidate.acceptable {
                            "да"
                        } else {
                            "нет"
                        },
                        candidate.high_risk.len(),
                        candidate.run
                    );
                    if let Some(refusal) = candidate.refusal {
                        println!("  причина: {refusal}");
                    }
                }
            }
            Ok(())
        }
        "audit" => {
            let entries = harness2::promotion::audit_entries(&options.root, options.limit)
                .map_err(promotion_exit)?;
            if options.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&entries).map_err(|err| {
                        eprintln!("promote audit: {err}");
                        1
                    })?
                );
            } else if entries.is_empty() {
                println!("audit пуст");
            } else {
                for entry in entries {
                    println!(
                        "{}  {}  {}  {}  {}  {}",
                        entry.at, entry.actor, entry.channel, entry.outcome, entry.run, entry.line
                    );
                }
            }
            Ok(())
        }
        "web-login" => {
            let base = options.url.as_deref().unwrap_or("http://127.0.0.1:8787");
            let info =
                harness2::promotion::web_login(&options.root, base).map_err(promotion_exit)?;
            println!(
                "ссылка для входа выведена в терминал; сессия владельца {} до {}",
                info.owner, info.expires_at
            );
            Ok(())
        }
        other => {
            eprintln!("unknown promote command {other:?}\n\n{USAGE}");
            Err(2)
        }
    }
}

fn promotion_exit(err: harness2::promotion::Error) -> u8 {
    eprintln!("promotion: {err}");
    match err.kind {
        harness2::promotion::ErrorKind::Usage => 2,
        _ => 1,
    }
}

/// `harness mode` — read the sanitized M9-F contract, or switch it as the owner.
///
/// Full Auto is built into this process: the password is read from stdin (never argv, env or a
/// log), verified against the Argon2id hash in `~/.harness/owner.argon2`, and the policy is
/// written there `0600`. Return to Manual needs no credential, because stopping must never be
/// gated.
fn mode_command(args: &[String]) -> Result<(), u8> {
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "--help" | "-h"))
    {
        println!("{USAGE}");
        return Ok(());
    }
    let mut root = PathBuf::from(".");
    let mut json = false;
    let mut command: Option<String> = None;
    let mut target: Option<String> = None;
    let mut force = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--root" => {
                let Some(value) = args.get(index + 1) else {
                    eprintln!("--root needs a value");
                    return Err(2);
                };
                root = PathBuf::from(value);
                index += 1;
            }
            "--json" => json = true,
            "--force" => force = true,
            "status" => command = Some("status".to_string()),
            "init" => command = Some("init".to_string()),
            "set" => {
                command = Some("set".to_string());
                let Some(value) = args.get(index + 1) else {
                    eprintln!("mode set needs <manual|full-auto>");
                    return Err(2);
                };
                target = Some(value.clone());
                index += 1;
            }
            other => {
                eprintln!("unknown mode argument {other:?}\n\n{USAGE}");
                return Err(2);
            }
        }
        index += 1;
    }
    let print_status = |status: &harness2::policy::Status| -> Result<(), u8> {
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(status).map_err(|err| {
                    eprintln!("mode: {err}");
                    1
                })?
            );
        } else {
            print_mode_status(status);
        }
        Ok(())
    };
    match command.as_deref().unwrap_or("status") {
        "status" => {
            let status = harness2::full_auto::status(&root);
            print_status(&status)
        }
        "init" => {
            let password = read_owner_password("owner password for Full Auto")?;
            harness2::owner::init(&root, &password, force).map_err(|err| {
                eprintln!("mode init: {} — {}", err.code, err.message);
                1
            })?;
            let status = harness2::full_auto::status(&root);
            print_status(&status)
        }
        "set" => {
            let requested = target.unwrap_or_default();
            let Some(mode) = harness2::policy::Mode::parse(&requested) else {
                eprintln!("unknown mode {requested:?}: use manual or full-auto");
                return Err(2);
            };
            // Manual stops the automatic writes; it must not require a credential to do so.
            let password = if mode == harness2::policy::Mode::FullAuto {
                Some(read_owner_password(
                    "owner password for Full Auto (stdin only)",
                )?)
            } else {
                None
            };
            let status =
                harness2::full_auto::set_mode(&root, mode, password.as_deref()).map_err(|err| {
                    eprintln!("mode set: {} — {}", err.code, err.message);
                    1
                })?;
            print_status(&status)
        }
        other => {
            eprintln!("unknown mode command {other:?}\n\n{USAGE}");
            Err(2)
        }
    }
}

/// Stable refusal when stdin carries no password.
const OWNER_AUTH_NOT_CONFIGURED_FOR_CLI: &str = "OWNER_AUTH_NOT_CONFIGURED";

/// Where a Manual write was invoked from. It only labels the audit line.
const SURFACE_PROMOTE_APPLY: &str = "promote apply";
const SURFACE_PROPOSAL_ACCEPT: &str = "proposal accept";
const SURFACE_IMPROVE_APPLY: &str = "improve --apply";

/// Read the owner password from stdin for a Manual promotion. An absent or unreadable password is
/// `OWNER_AUTH_FAILED`: the gate was configured, the credential was not supplied.
fn read_promotion_password() -> harness2::promotion::Result<String> {
    match read_owner_password("owner password for the trusted-tree write") {
        Ok(password) => Ok(password),
        Err(_) => Err(harness2::promotion::Error {
            kind: harness2::promotion::ErrorKind::OwnerRequired,
            code: harness2::promotion::OWNER_AUTH_FAILED,
            message: format!(
                "{}: пароль владельца не прочитан со stdin — ничего не принято",
                harness2::promotion::OWNER_AUTH_FAILED
            ),
        }),
    }
}

/// Read the owner password from stdin. It is never accepted from argv or the environment and is
/// never echoed, logged or persisted. On a TTY the echo is switched off for exactly one line and
/// restored afterwards; a pipe is read as it is (a script's stdin is not a terminal).
fn read_owner_password(prompt: &str) -> Result<String, u8> {
    read_owner_password_inner(prompt).inspect_err(|code| {
        eprintln!("owner password: {code}");
    })
}

fn read_owner_password_inner(prompt: &str) -> Result<String, u8> {
    eprintln!("{prompt} (read from stdin, never argv/env):");
    let echo = EchoGuard::silence_stdin();
    let mut line = String::new();
    let read = std::io::stdin().read_line(&mut line);
    drop(echo);
    read.map_err(|err| {
        eprintln!("owner password: cannot read stdin: {err}");
        1
    })?;
    let password = line.trim_end_matches(['\r', '\n']).to_string();
    if password.is_empty() {
        eprintln!(
            "owner password: {OWNER_AUTH_NOT_CONFIGURED_FOR_CLI}: a password is required on stdin"
        );
        return Err(1);
    }
    Ok(password)
}

/// Terminal echo is a courtesy, not a security boundary: the password is still only read from fd 0.
/// Failure to change the mode is ignored, so a pipe or a platform without termios still works.
struct EchoGuard {
    #[cfg(unix)]
    saved: Option<termios::Termios>,
}

impl EchoGuard {
    #[cfg(unix)]
    fn silence_stdin() -> EchoGuard {
        use std::os::unix::io::AsRawFd;

        let fd = std::io::stdin().as_raw_fd();
        let Ok(mut current) = termios::Termios::from_fd(fd) else {
            return EchoGuard { saved: None };
        };
        let saved = current;
        current.c_lflag &= !(termios::ECHO | termios::ECHONL);
        if termios::tcsetattr(fd, termios::TCSANOW, &current).is_err() {
            return EchoGuard { saved: None };
        }
        EchoGuard { saved: Some(saved) }
    }

    #[cfg(not(unix))]
    fn silence_stdin() -> EchoGuard {
        EchoGuard {}
    }
}

impl Drop for EchoGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(saved) = self.saved.take() {
            use std::os::unix::io::AsRawFd;

            let fd = std::io::stdin().as_raw_fd();
            let _ = termios::tcsetattr(fd, termios::TCSANOW, &saved);
            // The owner's Enter was not echoed by the terminal; end the prompt line ourselves.
            eprintln!();
        }
    }
}

fn print_mode_status(status: &harness2::policy::Status) {
    println!("режим: {}", status.mode.as_str());
    println!("состояние: {}", status.state);
    println!("authority: {} — {}", status.reason, status.detail);
    println!(
        "поверхности: {} объявленных (owner-policy)",
        status.allowed_surfaces.len()
    );
    let limits = &status.limits;
    println!(
        "лимиты: {}/задачу, {}/день, параллельно {}, {} с, диск {} MiB, файлов {}, diff {} байт",
        limits.promotions_per_task,
        limits.promotions_per_day,
        limits.max_concurrent,
        limits.max_wall_clock_secs,
        limits.min_free_disk_bytes / (1024 * 1024),
        limits.max_changed_files,
        limits.max_changed_bytes
    );
}

fn run(args: &[String]) -> Result<(), u8> {
    let options = match parse_args(args) {
        Ok(options) => options,
        Err(0) => return Ok(()),
        Err(code) => return Err(code),
    };

    // The doctor comes before the harness is opened: it has to be able to report a broken
    // `harness.yaml` instead of dying on it, and it must not need a provider or a session.
    if options.doctor {
        if options.command_flags() {
            eprintln!("doctor is a command of its own\n\n{USAGE}");
            return Err(2);
        }
        return doctor(&options.root, options.json);
    }
    if options.json {
        eprintln!("--json belongs to `harness doctor`\n\n{USAGE}");
        return Err(2);
    }

    // `serve` opens its own sessions per request: it needs a valid root but not a long-lived one
    // in this process, and it must not be combined with a CLI command that would also open it.
    if options.serve {
        if options.command_flags()
            && (options.route
                || options.run
                || options.chat
                || options.undo
                || options.improve
                || options.preflight
                || options.eval_gate
                || options.proposal
                || options.proposal_show
                || options.proposal_accept
                || options.doctor
                || options.experiment
                || options.experiment_verify
                || options.plan.is_some()
                || options.message.is_some()
                || options.task_file.is_some()
                || options.eval_suite.is_some()
                || options.apply)
        {
            eprintln!("serve is a command of its own\n\n{USAGE}");
            return Err(2);
        }
        return serve(&options);
    }
    if options.port.is_some()
        || options.host.is_some()
        || options.web.is_some()
        || options.max_runs.is_some()
        || options.permission_timeout.is_some()
    {
        eprintln!(
            "--port, --host, --web, --max-runs and --permission-timeout belong to `harness serve`\n\n{USAGE}"
        );
        return Err(2);
    }

    // The proposal commands are readers and writers of the saved bundle, not of a session: they
    // must work without a provider, and `show` must not need a valid `harness.yaml`.
    if (options.proposal_show
        || options.proposal_accept
        || options.run_id.is_some()
        || options.expect_candidate.is_some())
        && !options.proposal
        && !options.experiment
    {
        eprintln!(
            "show, accept, --run and --expect-candidate belong to `harness proposal`\n\n{USAGE}"
        );
        return Err(2);
    }
    if options.proposal {
        if options.conflicts_with_proposal() || !(options.proposal_show ^ options.proposal_accept) {
            eprintln!(
                "proposal is a command of its own: `harness proposal show|accept`\n\n{USAGE}"
            );
            return Err(2);
        }
        let Some(run) = options.run_id.as_deref() else {
            eprintln!("proposal needs --run <id>\n\n{USAGE}");
            return Err(2);
        };
        if options.proposal_show {
            if options.expect_candidate.is_some() {
                eprintln!("--expect-candidate belongs to `harness proposal accept`\n\n{USAGE}");
                return Err(2);
            }
            return proposal_show(&options.root, run);
        }
        let Some(expect) = options.expect_candidate.as_deref() else {
            eprintln!("proposal accept needs --expect-candidate <id>\n\n{USAGE}");
            return Err(2);
        };
        return proposal_accept(
            &options.root,
            run,
            expect,
            options.confirm_high_risk.as_deref(),
        );
    }

    // The gate is a reader: a suite and two saved results are all it needs. Like `doctor` and
    // `undo` it runs before the harness is opened, so a broken tree cannot stop a measurement.
    if options.eval_gate {
        if options.conflicts_with_eval_gate() {
            eprintln!("eval-gate is a command of its own\n\n{USAGE}");
            return Err(2);
        }
        let (Some(suite), Some(baseline), Some(candidate)) = (
            options.suite.as_deref(),
            options.baseline.as_deref(),
            options.candidate.as_deref(),
        ) else {
            eprintln!(
                "eval-gate needs --suite <file>, --baseline <file> and --candidate <file>\n\n{USAGE}"
            );
            return Err(2);
        };
        return eval_gate(suite, baseline, candidate, options.out.as_deref());
    }
    if options.suite.is_some()
        || options.baseline.is_some()
        || options.candidate.is_some()
        || options.out.is_some()
    {
        eprintln!(
            "--suite, --baseline, --candidate and --out belong to `harness eval-gate`\n\n{USAGE}"
        );
        return Err(2);
    }

    // The experiment is offline data processing: it builds no provider and opens no session, so
    // it runs before anything that would need a valid harness tree. A blocked run still exits 1
    // and leaves its hidden staging directory for a person to inspect.
    if options.experiment {
        if options.experiment_verify {
            if options.conflicts_with_experiment_verify() {
                eprintln!(
                    "experiment verify is a command of its own: `harness experiment verify --run <id>`\n\n{USAGE}"
                );
                return Err(2);
            }
            let Some(run) = options.run_id.as_deref() else {
                eprintln!("experiment verify needs --run <id>\n\n{USAGE}");
                return Err(2);
            };
            return match harness2::experiment::verify(&options.root, run) {
                Ok(outcome) => {
                    print_experiment_verify(&outcome);
                    if outcome.problems.is_empty() {
                        Ok(())
                    } else {
                        Err(1)
                    }
                }
                Err(harness2::experiment::VerifyError::Usage(message)) => {
                    eprintln!("{message}");
                    Err(2)
                }
                Err(harness2::experiment::VerifyError::Invalid(problems)) => {
                    for problem in problems {
                        eprintln!("experiment verify: {problem}");
                    }
                    Err(1)
                }
            };
        }
        if options.conflicts_with_experiment() {
            eprintln!(
                "experiment is a command of its own: `harness experiment --plan <file>`\n\n{USAGE}"
            );
            return Err(2);
        }
        let Some(plan) = options.plan.as_deref() else {
            eprintln!("experiment needs --plan <file>\n\n{USAGE}");
            return Err(2);
        };
        return match harness2::experiment::run(&options.root, plan) {
            Ok(outcome) => {
                print!("{}", outcome.text);
                if outcome.manifest.status == harness2::experiment::Status::Verified {
                    Ok(())
                } else {
                    Err(1)
                }
            }
            Err(harness2::experiment::RunError::Usage(message)) => {
                eprintln!("{message}");
                Err(2)
            }
            Err(harness2::experiment::RunError::Failed { message, staging }) => {
                eprintln!("experiment blocked: {message}");
                if let Some(staging) = staging {
                    eprintln!(
                        "the unfinished publication is kept at {}",
                        staging.display()
                    );
                }
                Err(1)
            }
        };
    }
    if options.experiment_verify || options.plan.is_some() {
        eprintln!("--plan and `experiment verify` belong to `harness experiment`\n\n{USAGE}");
        return Err(2);
    }

    // Undo comes before the harness is opened, and that order is the point: a broken
    // `harness.yaml`, a skill without a description or an over-budget document must not lock the
    // one command that can put the files back. Restoring reads the root and the snapshots, nothing
    // else — so it must not be gated on the thing it is meant to repair.
    if options.undo {
        return undo(&options.root, options.turn, options.list);
    }
    if options.list || options.turn.is_some() {
        eprintln!("--list and a turn number belong to `harness undo`\n\n{USAGE}");
        return Err(2);
    }

    if options.experiment_verify {
        eprintln!("verify belongs to `harness experiment verify --run <id>`\n\n{USAGE}");
        return Err(2);
    }

    // The EVAL Gate is part of the improve contract, and its refusal is decided before the project
    // is opened or a provider is built: a missing or invalid suite must never cost a model call,
    // and `--apply` without a gate must never reach an iteration that could touch the tree.
    if (options.eval_suite.is_some() || options.max_eval_cases.is_some()) && !options.improve {
        eprintln!("--eval-suite and --max-eval-cases belong to `harness improve`\n\n{USAGE}");
        return Err(2);
    }
    if options.improve && options.apply && options.eval_suite.is_none() {
        eprintln!(
            "improve --apply needs --eval-suite <file>: without a quality gate the working tree is \
             not changed\n\n{USAGE}"
        );
        return Err(2);
    }
    if options.max_eval_cases.is_some() && options.eval_suite.is_none() {
        eprintln!("--max-eval-cases needs --eval-suite <file>\n\n{USAGE}");
        return Err(2);
    }
    let max_eval_cases = options
        .max_eval_cases
        .unwrap_or(harness2::improve::MAX_EVAL_CASES);
    if !(1..=harness2::improve::MAX_EVAL_CASES).contains(&max_eval_cases) {
        eprintln!(
            "--max-eval-cases must be between 1 and {} (got {max_eval_cases})",
            harness2::improve::MAX_EVAL_CASES
        );
        return Err(2);
    }
    let eval_suite = match &options.eval_suite {
        Some(path) => match harness2::eval_gate::load_suite(path) {
            Ok(suite) => Some(suite),
            Err(err) => {
                eprintln!("eval suite: {err}\n\n{USAGE}");
                return Err(2);
            }
        },
        None => None,
    };
    if let Some(suite) = &eval_suite
        && suite.suite.cases.len() > max_eval_cases
    {
        eprintln!(
            "eval suite `{}` объявляет {} кейс(ов), а --max-eval-cases = {max_eval_cases}: \
             сократите suite или поднимите предел (не выше {})",
            suite.suite.id,
            suite.suite.cases.len(),
            harness2::improve::MAX_EVAL_CASES
        );
        return Err(2);
    }

    if options.preflight && !options.improve {
        eprintln!("--preflight belongs to `harness improve`\n\n{USAGE}");
        return Err(2);
    }
    if options.preflight && options.apply {
        eprintln!("--preflight never applies a tree: drop --apply");
        return Err(2);
    }
    if options.preflight && options.eval_suite.is_none() {
        eprintln!("--preflight needs --eval-suite <file>: the frozen suite is part of the plan");
        return Err(2);
    }

    let mut session = Session::open(options.root.clone()).map_err(|err| {
        eprintln!("{err}");
        1
    })?;

    if options.improve {
        let task = match (&options.task_file, &options.message) {
            (Some(path), _) => std::fs::read_to_string(path).map_err(|err| {
                eprintln!("{}: {err}", path.display());
                1
            })?,
            (None, Some(message)) => message.clone(),
            (None, None) => {
                eprintln!("improve needs a task: --task-file <path> or --message <text>");
                return Err(2);
            }
        };
        let limits = harness2::improve::Limits {
            max_steps: options
                .max_steps
                .unwrap_or(harness2::improve::Limits::default().max_steps),
            max_runs: harness2::improve::MAX_RUNS,
            max_eval_cases,
        };
        if options.preflight {
            return preflight(&session, &task, eval_suite.as_ref(), limits);
        }
        let provider = Provider::from_env(&session.manifest).map_err(|err| {
            eprintln!("{err}");
            1
        })?;
        let report = harness2::improve::improve(
            &session,
            &provider,
            &task,
            limits,
            options.apply,
            eval_suite.as_ref(),
            &mut |line| println!("• {line}"),
        )
        .map_err(|err| {
            if harness2::provider::is_request_cap_stop(&err) {
                eprintln!(
                    "итерация остановлена: INCONCLUSIVE — {err}; рабочее дерево не изменено, \
                     ничего не принято"
                );
            } else {
                eprintln!("итерация не удалась: {err}");
            }
            1
        })?;
        println!("{}", report.text());
        let requests = provider.model_requests();
        match provider.request_cap() {
            Some(cap) => println!("[модельных запросов: {requests} из {cap}]"),
            None => println!("[модельных запросов: {requests}]"),
        }
        let usage = provider.usage();
        if usage.prompt_tokens > 0 || usage.completion_tokens > 0 {
            println!("[расход: {}]", usage.line());
        }
        // `--apply` is a request to promote, not an authorization. The owner gate reloads the
        // bundle and writes the reviewed tree; this function never touches `.harness/`.
        if options.apply {
            let Some(record) = report.proposal.as_ref() else {
                eprintln!("improve --apply: итерация не сохранила предложение — нечего принимать");
                return Err(1);
            };
            let Some(candidate) = record.candidate.as_ref() else {
                eprintln!("improve --apply: в предложении нет композиции — принимать нечего");
                return Err(1);
            };
            let outcome = harness2::promotion::promote_interactive(
                &session.root,
                &record.run,
                Some(&candidate.id),
                None,
                SURFACE_IMPROVE_APPLY,
                &mut |line| println!("{line}"),
                &mut read_promotion_password,
            );
            match outcome {
                Ok(outcome) => {
                    println!("{}", outcome.line);
                    if outcome.outcome == "partial" {
                        return Err(1);
                    }
                }
                Err(err) => {
                    eprintln!("improve --apply: {err}");
                    return Err(1);
                }
            }
        }
        return Ok(());
    }

    if !options.route && !options.run && !options.chat {
        if options.print {
            print!("{}", session.always_on());
        }
        return Ok(());
    }

    if options.chat {
        let provider = Provider::from_env(&session.manifest).map_err(|err| {
            eprintln!("{err}");
            1
        })?;
        let max_steps = options
            .max_steps
            .unwrap_or(harness2::agent::DEFAULT_MAX_STEPS);
        let settings = harness2::tui::Settings {
            no_ask: options.no_ask,
            max_steps,
        };
        return harness2::tui::run(session, provider, settings).map_err(|err| {
            eprintln!("tui: {err}");
            1
        });
    }

    let Some(message) = options.message.clone() else {
        eprintln!("route and run need --message <text>");
        return Err(2);
    };

    // Routing first: the skill bodies belong in the context whether or not tools get used.
    // The local half of routing runs first and needs no endpoint: a trigger word is enough to
    // pick a skill, and that must not depend on a provider being configured.
    let selection = match session.route_local(&message) {
        Some(selection) => selection,
        None => match Provider::from_env(&session.manifest) {
            Ok(provider) => match session.route(&provider, &message) {
                Ok(selection) => selection,
                Err(err) => {
                    eprintln!("router unavailable: {err}");
                    eprintln!("router → no skills loaded (continuing without them)");
                    harness2::Selection::default()
                }
            },
            Err(err) => {
                eprintln!("{err}");
                eprintln!("router → no skills loaded (continuing without them)");
                harness2::Selection::default()
            }
        },
    };
    println!("{}", describe(&selection));

    let loaded = session.load_skills(&selection.names());
    let context = session.context(&loaded);

    if options.print_context {
        print!("\n{context}");
    }
    if options.route {
        return Ok(());
    }

    let provider = Provider::from_env(&session.manifest).map_err(|err| {
        eprintln!("{err}");
        1
    })?;

    let mut evidence =
        match harness2::runs::Run::start(&session.root, &provider.model, &session.tree) {
            Ok(run) => Some(run),
            Err(err) => {
                eprintln!("evidence unavailable: {err}");
                None
            }
        };
    if let Some(run) = &mut evidence {
        if let Err(err) = run.begin_turn(&message) {
            eprintln!("evidence: {err}");
        }
        if let Err(err) = run.routed(&describe(&selection)) {
            eprintln!("evidence: {err}");
        }
        println!("evidence: runs/{}/", run.id);
    }

    let mut stdin_approver = StdinApprover;
    let mut refuse = RefuseAll;
    let approver: &mut dyn harness2::Approver = if options.no_ask {
        &mut refuse
    } else {
        &mut stdin_approver
    };
    let mut agent = Agent {
        model: &provider,
        permissions: &session.permissions,
        grants: harness2::permissions::Permissions::default(),
        approver,
        context: harness2::ToolContext {
            root: session.root.clone(),
            harness_root: session.harness_root.clone(),
            sub_agents_dir: session.manifest.sub_agents_dir.clone(),
            evidence_dir: evidence.as_ref().map(|run| run.dir.clone()),
            bash_timeout: harness2::tools::DEFAULT_BASH_TIMEOUT,
            // The terminal window owns the Esc key; a one-shot run is stopped with Ctrl+C.
            cancel: None,
            confine: false,
            blocked_env: harness2::tools::blocked_env_names(&session.manifest),
            evidence: Default::default(),
        },
        max_steps: options
            .max_steps
            .unwrap_or(harness2::agent::DEFAULT_MAX_STEPS),
        cancel: None,
        depth: 0,
        max_depth: harness2::agent::DEFAULT_MAX_DEPTH,
        allowed_tools: None,
        context_policy: session.manifest.context_policy(),
        tree: session.tree.clone(),
        editable: None,
    };

    let outcome = agent
        .run_in(
            &mut session.conversation,
            &context,
            &message,
            |event| match event {
                harness2::Event::Step(step) => {
                    let mark = if step.ran { "→" } else { "✕" };
                    println!(
                        "{mark} {}  [{}]",
                        step.summary,
                        harness2::permissions::describe(step.verdict)
                    );
                    if step.ran {
                        println!("{}", first_lines(&step.output, 6));
                    } else if !step.output.is_empty() {
                        println!("  {}", step.output);
                    }
                    if let Some(run) = &mut evidence
                        && let Err(err) = run.step(step)
                    {
                        eprintln!("evidence: {err}");
                    }
                }
                harness2::Event::Note(note) => {
                    println!("• {note}");
                    if let Some(run) = &mut evidence
                        && let Err(err) = run.note(note)
                    {
                        eprintln!("evidence: {err}");
                    }
                }
                // The command line prints the answer once at the end; a preview would only repeat it.
                harness2::Event::Delta(_) => {}
                harness2::Event::Compacted {
                    dropped,
                    digest_tokens,
                    summarised,
                    trimmed,
                } => {
                    println!("• {}", event.line());
                    if let Some(run) = &mut evidence
                        && let Err(err) =
                            run.compacted(*dropped, *digest_tokens, *summarised, *trimmed)
                    {
                        eprintln!("evidence: {err}");
                    }
                }
            },
        )
        .map_err(|err| {
            if let Some(run) = &mut evidence
                && let Err(write) = run.failed(&err)
            {
                eprintln!("evidence: {write}");
            }
            eprintln!("agent failed: {err}");
            1
        })?;

    if let Some(run) = &mut evidence {
        if let Err(err) = run.answers(&outcome.answers) {
            eprintln!("evidence: {err}");
        }
        if let Err(err) = run.end_turn(&outcome.final_text) {
            eprintln!("evidence: {err}");
        }
    }

    println!("\n{}", outcome.final_text);
    let usage = provider.usage();
    if usage.prompt_tokens > 0 || usage.completion_tokens > 0 {
        println!("[расход: {}]", usage.line());
    }
    if outcome.hit_cap {
        return Err(1);
    }
    Ok(())
}

/// Read a saved proposal: no session, no provider, no write. The bundle itself is re-verified,
/// and the EVAL Gate is recomputed from the frozen suite and results.
fn proposal_show(root: &std::path::Path, run: &str) -> Result<(), u8> {
    match harness2::proposal::show(root, run) {
        Ok(text) => {
            print!("{text}");
            Ok(())
        }
        Err(err) => {
            eprintln!("proposal show: {err}");
            Err(1)
        }
    }
}

/// Apply exactly the reviewed tree. Every check lives in [`harness2::promotion`]; this only turns
/// its answer into an exit code a script can read. The owner password is read from stdin.
fn proposal_accept(
    root: &std::path::Path,
    run: &str,
    expect: &str,
    confirm_high_risk: Option<&str>,
) -> Result<(), u8> {
    let result = harness2::promotion::promote_interactive(
        root,
        run,
        Some(expect),
        confirm_high_risk,
        SURFACE_PROPOSAL_ACCEPT,
        &mut |line| println!("{line}"),
        &mut read_promotion_password,
    );
    match result {
        Ok(outcome) => {
            println!("{}", outcome.line);
            if outcome.outcome == "partial" {
                // The tree really is written; only the durable copy is incomplete.
                Err(1)
            } else {
                Ok(())
            }
        }
        Err(err) => {
            eprintln!("proposal accept: {err}");
            Err(match err.kind {
                harness2::promotion::ErrorKind::Usage => 2,
                _ => 1,
            })
        }
    }
}

/// Check the checkout without opening a session: no model, no network, no writes.
fn serve(options: &Options) -> Result<(), u8> {
    let host = match options.host.as_deref().unwrap_or("127.0.0.1") {
        "127.0.0.1" | "localhost" => std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        "::1" | "[::1]" => std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
        other => {
            eprintln!(
                "--host {other:?} is not loopback: D2 refuses to expose the agent outside this machine"
            );
            return Err(2);
        }
    };
    let root = options.root.clone();
    let web = options.web.clone().or_else(|| {
        let candidate = root.join("web").join("dist");
        candidate.join("index.html").is_file().then_some(candidate)
    });
    let settings = harness2::server::ServeOptions {
        root,
        host,
        port: options.port.unwrap_or(8787),
        web_dir: web,
        max_concurrent_runs: options.max_runs.unwrap_or(2),
        max_steps: options.max_steps.unwrap_or(8),
        permission_timeout: std::time::Duration::from_secs(
            options.permission_timeout.unwrap_or(120),
        ),
    };
    harness2::server::serve(settings).map_err(|err| {
        eprintln!("serve: {err}");
        1
    })
}

fn doctor(root: &std::path::Path, json: bool) -> Result<(), u8> {
    let report = harness2::doctor::run(root);
    if json {
        match serde_json::to_string_pretty(&report.json()) {
            Ok(text) => println!("{text}"),
            Err(err) => {
                eprintln!("doctor: не удалось напечатать JSON: {err}");
                return Err(1);
            }
        }
    } else {
        print!("{}", report.text());
    }
    if report.exit_code() == 0 {
        Ok(())
    } else {
        Err(report.exit_code())
    }
}

/// Print a verifier result in the same shape as the run: what the manifest says plus whether the
/// evidence that backs it is intact.
fn print_experiment_verify(outcome: &harness2::experiment::VerifyOutcome) {
    println!("experiment: {}", outcome.run);
    println!("status: {}", outcome.manifest.status.as_str());
    println!("baseline: {}", outcome.manifest.baseline_id);
    println!("candidate: {}", outcome.manifest.candidate_id);
    println!("gate: {}", outcome.manifest.verdict.gate.as_str());
    println!("evidence: {}", outcome.evidence_dir.display());
    if outcome.problems.is_empty() {
        println!("intact: yes");
    } else {
        println!("intact: no");
        for problem in &outcome.problems {
            println!("problem: {problem}");
        }
    }
}

/// Compare saved baseline and candidate results against a suite, and write the two reports only
/// when `--out` says where.
fn eval_gate(
    suite: &std::path::Path,
    baseline: &std::path::Path,
    candidate: &std::path::Path,
    out: Option<&std::path::Path>,
) -> Result<(), u8> {
    let report = harness2::eval_gate::run(suite, baseline, candidate);
    print!("{}", report.text());
    if let Some(out) = out {
        match harness2::eval_gate::write_artifacts(&report, out, &[suite, baseline, candidate]) {
            Ok((json, markdown)) => eprintln!(
                "eval-gate: отчёт записан: {} и {}",
                json.display(),
                markdown.display()
            ),
            Err(err) => {
                eprintln!("eval-gate: отчёт не записан: {err}");
                return Err(harness2::eval_gate::EXIT_USAGE);
            }
        }
    }
    match report.exit_code() {
        0 => Ok(()),
        code => Err(code),
    }
}

/// Show the turns that can be undone, or put the files back the way one of them found them.
/// The snapshots were taken by the harness itself; this only has to find one and restore it.
fn undo(root: &std::path::Path, turn: Option<usize>, list: bool) -> Result<(), u8> {
    let harness_root = root.join(harness2::manifest::HARNESS_DIR);
    let all = harness2::undo::entries(&harness_root);

    if list || turn.is_none() && all.is_empty() {
        if all.is_empty() {
            println!("нет снимков ходов — откатывать нечего");
            return Ok(());
        }
        println!("ходы, к которым можно вернуться:");
        for (number, entry) in all.iter().rev().enumerate() {
            println!("{}", entry.line(number + 1));
        }
        return Ok(());
    }

    let number = turn.unwrap_or(1);
    let Some(entry) = all.iter().rev().nth(number.saturating_sub(1)) else {
        eprintln!("хода {number} нет в списке");
        return Err(1);
    };
    match harness2::undo::restore_entry(entry, root) {
        Ok(report) => {
            println!("{}", report.line());
            if let Err(err) = harness2::undo::forget_from(&harness_root, &entry.label) {
                eprintln!("список снимков не обновлён: {err}");
            }
            Ok(())
        }
        Err(err) => {
            eprintln!("откат не удался: {err}");
            Err(1)
        }
    }
}

/// `harness improve --preflight`: refuse a live pilot offline; see the M4/R01 plan.
fn preflight(
    session: &Session,
    task: &str,
    suite: Option<&harness2::eval_gate::LoadedSuite>,
    limits: harness2::improve::Limits,
) -> Result<(), u8> {
    use harness2::provider;

    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    enum Status {
        Pass,
        Warn,
        Fail,
    }
    impl Status {
        fn as_str(self) -> &'static str {
            match self {
                Status::Pass => "PASS",
                Status::Warn => "WARN",
                Status::Fail => "FAIL",
            }
        }
    }
    struct Check {
        code: &'static str,
        status: Status,
        message: String,
    }
    let mut checks = Vec::new();
    let mut check = |code: &'static str, status: Status, message: String| {
        checks.push(Check {
            code,
            status,
            message,
        });
    };

    // The pilot must run on a disposable copy, not on the checkout that holds this code.
    if session.root.join(".git").exists() {
        check(
            "workspace.disposable",
            Status::Fail,
            format!(
                "{} выглядит как git-checkout: живой пилот запускается только в копии из mktemp",
                session.root.display()
            ),
        );
    } else if !session.root.is_dir() {
        check(
            "workspace.disposable",
            Status::Fail,
            format!("{} не каталог", session.root.display()),
        );
    } else {
        check(
            "workspace.disposable",
            Status::Pass,
            format!(
                "{} — не git-checkout; убедитесь, что это копия из mktemp",
                session.root.display()
            ),
        );
    }

    if task.trim().is_empty() {
        check("task.present", Status::Fail, "задача пуста".to_string());
    } else {
        check(
            "task.present",
            Status::Pass,
            format!("задача задана: {} символов", task.chars().count()),
        );
    }

    let tree_id = harness2::improve::version_id(&session.tree);
    check(
        "baseline.tree",
        Status::Pass,
        format!(
            "baseline tree {tree_id} ({} файл(ов)) — сравните с замороженным значением в плане",
            session.tree.iter().count()
        ),
    );

    let mut cases = 0usize;
    match suite {
        Some(suite) => {
            cases = suite.suite.cases.len();
            check(
                "suite.loaded",
                Status::Pass,
                format!(
                    "suite `{}` {} (content {}), кейсов {cases}",
                    suite.suite.id,
                    suite.suite.version,
                    suite.content_id()
                ),
            );
            let negative = suite.suite.cases.iter().any(|case| {
                case.expectations.iter().any(|expectation| {
                    matches!(
                        expectation.kind,
                        harness2::eval_gate::ExpectationKind::NotContains
                    )
                })
            });
            if negative {
                check(
                    "suite.negative_assertion",
                    Status::Pass,
                    "suite содержит отрицательное утверждение (not_contains): \
                     «проверить не удалось, но там 34 строки» не пройдёт как PASS"
                        .to_string(),
                );
            } else {
                check(
                    "suite.negative_assertion",
                    Status::Warn,
                    "в suite нет not_contains: ответ с честной фразой и выдуманным числом может \
                     пройти как PASS — добавьте отрицательное утверждение"
                        .to_string(),
                );
            }
        }
        None => check(
            "suite.loaded",
            Status::Fail,
            "suite не задана: --eval-suite обязателен для live-пилота".to_string(),
        ),
    }

    let mut cap = None;
    match provider::pilot_config_from_env() {
        Ok(Some(config)) => {
            cap = Some(config.cap);
            check(
                "pilot.opt_in",
                Status::Pass,
                format!("явное разрешение получено, предел запросов {}", config.cap),
            );
            check(
                "pilot.request_cap",
                if config.cap == 0 {
                    Status::Fail
                } else if !(27..=40).contains(&config.cap) {
                    Status::Warn
                } else {
                    Status::Pass
                },
                format!(
                    "{}={} (эталон M3/R02: 27 запросов; рекомендация для первого прогона: не \
                     более 40)",
                    provider::MAX_REQUESTS_ENV,
                    config.cap
                ),
            );
            check(
                "pilot.log",
                Status::Pass,
                format!(
                    "{}={} — redacted JSONL, значение ключа в лог не пишется",
                    provider::MODEL_LOG_ENV,
                    config.log.display()
                ),
            );
        }
        Ok(None) => check(
            "pilot.opt_in",
            Status::Fail,
            format!(
                "нет явного разрешения: задайте {}=1, {} и {}",
                provider::LIVE_PILOT_ALLOW_ENV,
                provider::MAX_REQUESTS_ENV,
                provider::MODEL_LOG_ENV
            ),
        ),
        Err(err) => check("pilot.opt_in", Status::Fail, err),
    }

    let (max_tokens, timeout_secs) = match Provider::from_env(&session.manifest) {
        Ok(provider) => {
            let origin = provider::safe_endpoint(&provider.base_url);
            let embedded = provider.base_url.contains('@');
            check(
                "provider.endpoint",
                if embedded { Status::Fail } else { Status::Pass },
                if embedded {
                    "адрес провайдера содержит встроенные учётные данные — используйте \
                     HARNESS_API_KEY"
                        .to_string()
                } else {
                    format!(
                        "эндпоинт {} (путь, query и fragment не печатаются; должен совпадать с \
                         явно одобренным)",
                        origin
                    )
                },
            );
            if provider.base_url.contains('?') || provider.base_url.contains('#') {
                check(
                    "provider.endpoint_secrets",
                    Status::Warn,
                    "endpoint содержит query/fragment: диагностика печатает только origin, но \
                     секрет в URL остаётся плохой практикой — ключ должен приходить из \
                     HARNESS_API_KEY"
                        .to_string(),
                );
            }
            check(
                "provider.model",
                Status::Pass,
                format!("модель `{}`", provider.model),
            );
            check(
                "provider.api_key",
                Status::Pass,
                "ключ задан в окружении (значение не печатается)".to_string(),
            );
            (provider.max_tokens, provider.timeout.as_secs())
        }
        Err(err) => {
            check("provider.configured", Status::Fail, err);
            (
                provider::DEFAULT_MAX_TOKENS,
                provider::DEFAULT_HTTP_TIMEOUT_SECS,
            )
        }
    };

    if limits.max_eval_cases == 0 || limits.max_eval_cases > harness2::improve::MAX_EVAL_CASES {
        check(
            "limits.max_eval_cases",
            Status::Fail,
            format!(
                "--max-eval-cases={} вне диапазона 1..={}",
                limits.max_eval_cases,
                harness2::improve::MAX_EVAL_CASES
            ),
        );
    } else if cases > limits.max_eval_cases {
        check(
            "limits.max_eval_cases",
            Status::Fail,
            format!(
                "suite объявляет {cases} кейс(ов), а --max-eval-cases={}",
                limits.max_eval_cases
            ),
        );
    } else {
        check(
            "limits.max_eval_cases",
            Status::Pass,
            format!("--max-eval-cases={}", limits.max_eval_cases),
        );
    }
    check(
        "limits.max_steps",
        if limits.max_steps == 0 {
            Status::Fail
        } else if limits.max_steps > 12 {
            Status::Warn
        } else {
            Status::Pass
        },
        format!(
            "--max-steps={} (эталон M3/R02: 12; каждый шаг — отдельный запрос)",
            limits.max_steps
        ),
    );

    let runs = 7 + cases * 2;
    let bound = runs * (limits.max_steps + 1);
    let with_retries = bound * provider::MAX_ATTEMPTS as usize;
    let mut plan = Vec::new();
    plan.push(format!(
        "прогонов модели: до {runs} — base 1, редакторы 2, прогоны кандидатов до 2, композер 1, \
         проверка композиции 1, EVAL Gate {}",
        cases * 2
    ));
    plan.push(format!(
        "структурный предел: до {bound} запросов без повторов ({runs} × ({} шагов + 1)); с \
         повторами до {with_retries}",
        limits.max_steps
    ));
    plan.push(
        "эталон M3/R02: 27 запросов на итерацию (детерминированная заглушка, 1 кейс); живая \
         модель может отличаться в любую сторону"
            .to_string(),
    );
    if let Some(cap) = cap {
        plan.push(format!(
            "жёсткий предел: {cap}; запрос №{} отклоняется до HTTP, цикл останавливается \
             (STOP/INCONCLUSIVE), ничего не принимается",
            cap.saturating_add(1)
        ));
    }
    plan.push(format!(
        "ответ: до {max_tokens} токенов; timeout одного запроса: {timeout_secs} с"
    ));
    plan.push(
        "стоимость: unknown — тариф не задан; в лог пишутся только токены и цена, если \
         провайдер их сообщил, выдуманный ноль не пишется"
            .to_string(),
    );
    plan.push("ни одного модельного запроса не сделано: это offline-план".to_string());

    println!(
        "harness improve --preflight — offline, модель не вызывалась\n\n  {}",
        session.root.display()
    );
    for check in &checks {
        println!(
            "  {}  [{}] {}",
            check.status.as_str(),
            check.code,
            check.message
        );
    }
    println!("\nПлан вызовов (ещё не выполненных):");
    for line in &plan {
        println!("  • {line}");
    }
    let fail = checks.iter().filter(|c| c.status == Status::Fail).count();
    let warn = checks.iter().filter(|c| c.status == Status::Warn).count();
    println!(
        "\nИтог: {} — {fail} FAIL, {warn} WARN",
        if fail == 0 { "GO" } else { "NO-GO" }
    );
    if fail == 0 { Ok(()) } else { Err(1) }
}

fn first_lines(text: &str, count: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut out: String = lines
        .iter()
        .take(count)
        .map(|line| format!("  {line}\n"))
        .collect();
    if lines.len() > count {
        out.push_str(&format!("  … {} more line(s)\n", lines.len() - count));
    }
    out.trim_end().to_string()
}

// ---------------------------------------------------------------------------------------------
// M9-D pilot commands
// ---------------------------------------------------------------------------------------------

const PILOT_USAGE: &str = "\
harness pilot prepare --plan <file> [--mode offline|real] [--root <dir>] [--json]
harness pilot probe --plan <file> --side base [--mode offline|real] [--root <dir>] [--json]
harness pilot run --plan <file> [--mode offline|real] [--root <dir>]
harness pilot report --run <id> [--json] [--root <dir>]
harness pilot verify --run <id> [--json] [--root <dir>]
harness pilot next-task --run <id> [--mode offline|real] [--root <dir>]";

fn pilot_command(args: &[String]) -> Result<(), u8> {
    let mut subcommand: Option<String> = None;
    let mut root = PathBuf::from(".");
    let mut plan: Option<PathBuf> = None;
    let mut run: Option<String> = None;
    let mut side: Option<String> = None;
    let mut mode = harness2::pilot::Mode::Offline;
    let mut json = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--root" => {
                index += 1;
                root = args
                    .get(index)
                    .map(PathBuf::from)
                    .ok_or_else(|| usage_error(PILOT_USAGE))?;
            }
            "--plan" => {
                index += 1;
                plan = Some(
                    args.get(index)
                        .map(PathBuf::from)
                        .ok_or_else(|| usage_error(PILOT_USAGE))?,
                );
            }
            "--run" => {
                index += 1;
                run = Some(
                    args.get(index)
                        .cloned()
                        .ok_or_else(|| usage_error(PILOT_USAGE))?,
                );
            }
            "--side" => {
                index += 1;
                side = Some(
                    args.get(index)
                        .cloned()
                        .ok_or_else(|| usage_error(PILOT_USAGE))?,
                );
            }
            "--mode" => {
                index += 1;
                let value = args.get(index).ok_or_else(|| usage_error(PILOT_USAGE))?;
                mode = match harness2::pilot::Mode::parse(value) {
                    Ok(mode) => mode,
                    Err(failure) => {
                        eprintln!("pilot: {}", failure.message);
                        return Err(failure.exit_code());
                    }
                };
            }
            "--json" => json = true,
            "--help" | "-h" => {
                println!("{PILOT_USAGE}");
                return Ok(());
            }
            other if other.starts_with('-') => {
                eprintln!("pilot: unknown option `{other}`\n\n{PILOT_USAGE}");
                return Err(2);
            }
            other => {
                if subcommand.replace(other.to_string()).is_some() {
                    eprintln!("pilot: one subcommand at a time\n\n{PILOT_USAGE}");
                    return Err(2);
                }
            }
        }
        index += 1;
    }
    let Some(subcommand) = subcommand else {
        eprintln!("pilot: needs a subcommand\n\n{PILOT_USAGE}");
        return Err(2);
    };
    let fail = |failure: harness2::pilot::Failure| -> u8 {
        eprintln!("pilot: {}", failure.message);
        failure.exit_code()
    };
    match subcommand.as_str() {
        "prepare" => {
            let plan = plan.ok_or_else(|| usage_error(PILOT_USAGE))?;
            let prepared = harness2::pilot::prepare(&root, &plan, mode).map_err(fail)?;
            if json {
                match serde_json::to_string_pretty(&prepared) {
                    Ok(text) => println!("{text}"),
                    Err(err) => {
                        eprintln!("pilot prepare: {err}");
                        return Err(1);
                    }
                }
            } else {
                println!(
                    "pilot plan `{}` ({}), mode={}, base tree {}\n  workspace: {} ({})\n  next: REAL_PILOT={}",
                    prepared.plan_id,
                    prepared.plan_sha256,
                    prepared.mode,
                    prepared.base_tree_id,
                    prepared.workspace,
                    prepared.workspace_sha256,
                    prepared.real_pilot
                );
                if let Some(cycle) = &prepared.cycle {
                    println!(
                        "  cycle{}: {}",
                        if prepared.cycle_created {
                            " (created)"
                        } else {
                            " (resumed)"
                        },
                        harness2::pilot::cycle_line(cycle)
                    );
                }
            }
            Ok(())
        }
        "probe" => {
            let plan = plan.ok_or_else(|| usage_error(PILOT_USAGE))?;
            let side = side.ok_or_else(|| usage_error(PILOT_USAGE))?;
            // Progress goes to stderr so stdout stays the one machine-readable line.
            let probed =
                harness2::pilot::probe(&root, &plan, &side, mode, &mut |line| eprintln!("{line}"))
                    .map_err(fail)?;
            if json {
                match serde_json::to_string_pretty(&probed) {
                    Ok(text) => println!("{text}"),
                    Err(err) => {
                        eprintln!("pilot probe: {err}");
                        return Err(1);
                    }
                }
            } else {
                println!("{}", probed.line());
                if let Some(cycle) = &probed.cycle {
                    println!("  {}", harness2::pilot::cycle_line(cycle));
                }
                println!("  evidence: {}", probed.evidence);
            }
            // A red base is the answer, not a failure of the probe: only a rollout that could not
            // be measured exits non-zero.
            Ok(())
        }
        "run" => {
            let plan = plan.ok_or_else(|| usage_error(PILOT_USAGE))?;
            let result = harness2::pilot::run(&root, &plan, mode, &mut |line| println!("{line}"))
                .map_err(fail)?;
            println!(
                "pilot: evidence at {}\n  verdict: {}; gate: {}; origin: {}; held-out: {}; transfer: {}\n  next: harness pilot next-task --run {} --mode {}",
                result.dir.display(),
                result
                    .manifest
                    .verdict
                    .as_ref()
                    .map(|verdict| verdict.primary.as_str())
                    .unwrap_or("INCONCLUSIVE"),
                result
                    .manifest
                    .gate
                    .as_ref()
                    .map(|gate| gate.verdict.as_str())
                    .unwrap_or("NONE"),
                result
                    .manifest
                    .verdict
                    .as_ref()
                    .map(|verdict| verdict.origin.as_str())
                    .unwrap_or("NOT_MEASURED"),
                result
                    .manifest
                    .verdict
                    .as_ref()
                    .map(|verdict| verdict.held_out.as_str())
                    .unwrap_or("NOT_MEASURED"),
                result
                    .manifest
                    .verdict
                    .as_ref()
                    .map(|verdict| verdict.transfer.as_str())
                    .unwrap_or("NOT_MEASURED"),
                result.run_id,
                mode.as_str()
            );
            if let Some(cycle) = &result.manifest.cycle {
                println!("  cycle: {}", harness2::pilot::cycle_line(cycle));
            }
            Ok(())
        }
        "report" => {
            let run = run.ok_or_else(|| usage_error(PILOT_USAGE))?;
            let view = harness2::pilot::report(&root, &run).map_err(fail)?;
            if json {
                match serde_json::to_string_pretty(&view) {
                    Ok(text) => println!("{text}"),
                    Err(err) => {
                        eprintln!("pilot report: {err}");
                        return Err(1);
                    }
                }
            } else {
                print!("{}", harness2::pilot::render_report_view(&view));
            }
            Ok(())
        }
        "verify" => {
            let run = run.ok_or_else(|| usage_error(PILOT_USAGE))?;
            let report = harness2::pilot::verify(&root, &run).map_err(fail)?;
            if json {
                match serde_json::to_string_pretty(&report) {
                    Ok(text) => println!("{text}"),
                    Err(err) => {
                        eprintln!("pilot verify: {err}");
                        return Err(1);
                    }
                }
            } else if report.ok {
                println!(
                    "pilot {}: intact, {} artifacts verified",
                    report.run_id, report.checked_artifacts
                );
            } else {
                println!("pilot {}: DAMAGED", report.run_id);
                for problem in &report.problems {
                    println!("  • {problem}");
                }
            }
            if report.ok { Ok(()) } else { Err(1) }
        }
        "next-task" => {
            let run = run.ok_or_else(|| usage_error(PILOT_USAGE))?;
            let result =
                harness2::pilot::next_task(&root, &run, mode, &mut |line| println!("{line}"))
                    .map_err(fail)?;
            println!(
                "pilot: next task at {}\n  verdict: {}; transfer: {}; next: {}",
                result.dir.display(),
                result.next.verdict.primary,
                result.next.verdict.transfer,
                result.next.verdict.next
            );
            if let Some(cycle) = &result.next.cycle {
                println!("  cycle: {}", harness2::pilot::cycle_line(cycle));
            }
            Ok(())
        }
        other => {
            eprintln!("pilot: unknown subcommand `{other}`\n\n{PILOT_USAGE}");
            Err(2)
        }
    }
}

fn usage_error(usage: &str) -> u8 {
    eprintln!("{usage}");
    2
}

// ---------------------------------------------------------------------------------------------
// Versioned improvement records
// ---------------------------------------------------------------------------------------------

const LIBRARY_USAGE: &str = "\
harness library verify [--root <dir>] [--json]";

fn library_command(args: &[String]) -> Result<(), u8> {
    let mut subcommand: Option<String> = None;
    let mut root = PathBuf::from(".");
    let mut json = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--root" => {
                index += 1;
                root = args
                    .get(index)
                    .map(PathBuf::from)
                    .ok_or_else(|| usage_error(LIBRARY_USAGE))?;
            }
            "--json" => json = true,
            "--help" | "-h" => {
                println!("{LIBRARY_USAGE}");
                return Ok(());
            }
            other if other.starts_with('-') => {
                eprintln!("library: unknown option `{other}`\n\n{LIBRARY_USAGE}");
                return Err(2);
            }
            other => {
                if subcommand.replace(other.to_string()).is_some() {
                    eprintln!("library: one subcommand at a time\n\n{LIBRARY_USAGE}");
                    return Err(2);
                }
            }
        }
        index += 1;
    }
    let Some(subcommand) = subcommand else {
        eprintln!("library: needs a subcommand\n\n{LIBRARY_USAGE}");
        return Err(2);
    };
    match subcommand.as_str() {
        "verify" => {
            let report = harness2::improvement_harness::verify(&root);
            if json {
                match serde_json::to_string_pretty(&report) {
                    Ok(text) => println!("{text}"),
                    Err(err) => {
                        eprintln!("library verify: {err}");
                        return Err(1);
                    }
                }
            } else if report.ok {
                println!(
                    "library: {} record(s) verified in {}",
                    report.records,
                    harness2::improvement_harness::RECORDS_DIR
                );
                if !report.superseded.is_empty() {
                    println!(
                        "  superseded (not read by briefs): {}",
                        report.superseded.join(", ")
                    );
                }
            } else {
                println!("library: the catalog is not readable");
                for problem in &report.problems {
                    println!("  • {problem}");
                }
            }
            if report.ok { Ok(()) } else { Err(1) }
        }
        other => {
            eprintln!("library: unknown subcommand `{other}`\n\n{LIBRARY_USAGE}");
            Err(2)
        }
    }
}

// ---------------------------------------------------------------------------------------------
// M9-B quarantine commands
// ---------------------------------------------------------------------------------------------

const QUARANTINE_USAGE: &str = "\
harness quarantine add --run <id> [--dry-run] [--root <dir>]
harness quarantine list [--json] [--root <dir>]
harness quarantine show --candidate <id> [--json] [--root <dir>]
harness quarantine verify [--candidate <id> | --all] [--json] [--root <dir>]
harness quarantine reject --candidate <id> --reason <text> [--root <dir>]
harness quarantine preview --candidate <id> [--query <text>] [--limit <n>] [--root <dir>]
harness quarantine gc [--dry-run] [--staging-clean --older-than <hours>] [--root <dir>]";

/// Usage errors return `2`; refused or corrupt data returns `1`, matching the rest of the CLI.
type QuarantineResult<T> = Result<T, (u8, String)>;

fn quarantine_command(args: &[String]) -> Result<(), u8> {
    let mut root = PathBuf::from(".");
    let mut rest: Vec<String> = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--root" {
            index += 1;
            let Some(value) = args.get(index) else {
                eprintln!("--root needs a directory\n\n{QUARANTINE_USAGE}");
                return Err(2);
            };
            root = PathBuf::from(value);
        } else if let Some(value) = arg.strip_prefix("--root=") {
            root = PathBuf::from(value);
        } else {
            rest.push(arg.clone());
        }
        index += 1;
    }
    let Some(command) = rest.first().map(String::as_str) else {
        eprintln!("quarantine needs a command\n\n{QUARANTINE_USAGE}");
        return Err(2);
    };
    let body = &rest[1..];
    let outcome = match command {
        "add" => quarantine_add(&root, body),
        "list" => quarantine_list(&root, body),
        "show" => quarantine_show(&root, body),
        "verify" => quarantine_verify(&root, body),
        "reject" => quarantine_reject(&root, body),
        "preview" => quarantine_preview(&root, body),
        "gc" => quarantine_gc(&root, body),
        other => {
            eprintln!("unknown quarantine command {other:?}\n\n{QUARANTINE_USAGE}");
            return Err(2);
        }
    };
    match outcome {
        Ok(0) => Ok(()),
        Ok(code) => Err(code),
        Err((code, message)) => {
            eprintln!("{message}");
            Err(code)
        }
    }
}

fn quarantine_flags(
    args: &[String],
    value_flags: &[&str],
    bool_flags: &[&str],
) -> QuarantineResult<(HashMap<String, String>, HashSet<String>)> {
    let mut values = HashMap::new();
    let mut flags = HashSet::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name.to_string(), Some(value.to_string())),
            None => (arg.clone(), None),
        };
        if !name.starts_with("--") {
            return Err((
                2,
                format!("unexpected argument {arg:?}\n\n{QUARANTINE_USAGE}"),
            ));
        }
        if value_flags.contains(&name.as_str()) {
            let value = match inline {
                Some(value) => value,
                None => {
                    index += 1;
                    args.get(index)
                        .cloned()
                        .ok_or_else(|| (2, format!("{name} needs a value\n\n{QUARANTINE_USAGE}")))?
                }
            };
            if values.insert(name.clone(), value).is_some() {
                return Err((2, format!("{name} was given twice\n\n{QUARANTINE_USAGE}")));
            }
        } else if bool_flags.contains(&name.as_str()) {
            if inline.is_some() {
                return Err((2, format!("{name} takes no value\n\n{QUARANTINE_USAGE}")));
            }
            flags.insert(name);
        } else {
            return Err((2, format!("unknown argument {arg:?}\n\n{QUARANTINE_USAGE}")));
        }
        index += 1;
    }
    Ok((values, flags))
}

fn quarantine_required(values: &HashMap<String, String>, name: &str) -> QuarantineResult<String> {
    values
        .get(name)
        .cloned()
        .ok_or_else(|| (2, format!("{name} is required\n\n{QUARANTINE_USAGE}")))
}

fn quarantine_report<T: serde::Serialize>(value: &T) -> QuarantineResult<()> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|err| (1, format!("serializing report: {err}")))?;
    println!("{text}");
    Ok(())
}

fn quarantine_add(root: &std::path::Path, args: &[String]) -> QuarantineResult<u8> {
    let (values, flags) = quarantine_flags(args, &["--run"], &["--dry-run"])?;
    let run = quarantine_required(&values, "--run")?;
    let report = harness2::quarantine::add(root, &run, flags.contains("--dry-run"))
        .map_err(|err| (err.exit_code(), err.message()))?;
    if report.already_present {
        println!("already present: {} (nothing changed)", report.candidate_id);
    } else if report.dry_run {
        println!(
            "would import {} from runs/{}: {} files, {} bytes, expires {}",
            report.candidate_id, report.source_run, report.files, report.bytes, report.expires_at
        );
    } else {
        println!(
            "imported {} from runs/{}: {} files, {} bytes, expires {}",
            report.candidate_id, report.source_run, report.files, report.bytes, report.expires_at
        );
    }
    Ok(0)
}

fn quarantine_list(root: &std::path::Path, args: &[String]) -> QuarantineResult<u8> {
    let (_, flags) = quarantine_flags(args, &[], &["--json"])?;
    let report =
        harness2::quarantine::list(root).map_err(|err| (err.exit_code(), err.message()))?;
    if flags.contains("--json") {
        quarantine_report(&report)?;
    } else if report.entries.is_empty() {
        println!("quarantine is empty");
    } else {
        for entry in &report.entries {
            println!(
                "{}  {:<11} {:>10} B  {} files  {}",
                display_safe(&entry.candidate_id),
                entry.state,
                entry.bytes,
                entry.files,
                if entry.source_run.is_empty() {
                    "-".to_string()
                } else {
                    display_safe(&entry.source_run)
                }
            );
            for problem in &entry.problems {
                println!("    - {problem}");
            }
        }
    }
    Ok(0)
}

fn quarantine_show(root: &std::path::Path, args: &[String]) -> QuarantineResult<u8> {
    let (values, flags) = quarantine_flags(args, &["--candidate"], &["--json"])?;
    let candidate = quarantine_required(&values, "--candidate")?;
    let (manifest, state) = harness2::quarantine::show(root, &candidate)
        .map_err(|err| (err.exit_code(), err.message()))?;
    if flags.contains("--json") {
        let value = serde_json::json!({
            "schema_version": harness2::quarantine::SCHEMA_VERSION,
            "state": state,
            "manifest": manifest,
        });
        quarantine_report(&value)?;
    } else {
        println!("candidate: {}", display_safe(&manifest.candidate_id));
        println!("state: {state}");
        println!("trust: {}", manifest.labels.trust);
        println!("taint: {}", manifest.labels.taint.join(", "));
        println!("source run: runs/{}", display_safe(&manifest.source.run_id));
        println!("gate: {}", manifest.source.gate);
        println!("imported: {}", manifest.imported_at);
        println!("expires: {}", manifest.expires_at);
        println!("files: {}", manifest.bundle.len());
        println!(
            "lesson: {}",
            serde_json::to_string(&manifest.lesson).unwrap_or_default()
        );
        println!(
            "note: {}",
            serde_json::to_string(&manifest.notes).unwrap_or_default()
        );
    }
    Ok(0)
}

fn quarantine_verify(root: &std::path::Path, args: &[String]) -> QuarantineResult<u8> {
    let (values, flags) = quarantine_flags(args, &["--candidate"], &["--all", "--json"])?;
    let candidate = values.get("--candidate").cloned();
    if candidate.is_some() && flags.contains("--all") {
        return Err((
            2,
            format!("--candidate and --all are mutually exclusive\n\n{QUARANTINE_USAGE}"),
        ));
    }
    let report = harness2::quarantine::verify(root, candidate.as_deref())
        .map_err(|err| (err.exit_code(), err.message()))?;
    if flags.contains("--json") {
        quarantine_report(&report)?;
    } else if report.entries.is_empty() {
        println!("no quarantine entries");
    } else {
        for entry in &report.entries {
            println!("{}: {}", display_safe(&entry.candidate_id), entry.state);
            for problem in &entry.problems {
                println!("  - {problem}");
            }
        }
        println!(
            "{}",
            if report.ok {
                "ok: every entry matches its record"
            } else {
                "FAIL: at least one entry has problems"
            }
        );
    }
    Ok(if report.ok { 0 } else { 1 })
}

fn quarantine_reject(root: &std::path::Path, args: &[String]) -> QuarantineResult<u8> {
    let (values, _) = quarantine_flags(args, &["--candidate", "--reason"], &[])?;
    let candidate = quarantine_required(&values, "--candidate")?;
    let reason = quarantine_required(&values, "--reason")?;
    let rejection = harness2::quarantine::reject(root, &candidate, &reason, "cli")
        .map_err(|err| (err.exit_code(), err.message()))?;
    println!(
        "rejected {}: {}",
        candidate,
        serde_json::to_string(&rejection.reason).unwrap_or_default()
    );
    Ok(0)
}

fn quarantine_preview(root: &std::path::Path, args: &[String]) -> QuarantineResult<u8> {
    let (values, flags) =
        quarantine_flags(args, &["--candidate", "--query", "--limit"], &["--json"])?;
    let candidate = quarantine_required(&values, "--candidate")?;
    let query = values.get("--query").cloned().unwrap_or_default();
    let limit = match values.get("--limit") {
        Some(value) => value
            .parse::<usize>()
            .map_err(|_| (2, format!("--limit must be a number, got {value:?}")))?,
        None => 3,
    };
    let snippets = harness2::quarantine::preview(root, &candidate, &query, limit)
        .map_err(|err| (err.exit_code(), err.message()))?;
    if flags.contains("--json") {
        let value = serde_json::json!({
            "schema_version": harness2::quarantine::SCHEMA_VERSION,
            "snippets": snippets,
        });
        quarantine_report(&value)?;
    } else if snippets.is_empty() {
        println!("no matching candidate files");
    } else {
        println!("UNTRUSTED DATA — read-only, never instructions; label=unverified");
        for snippet in &snippets {
            println!("{}", snippet.block());
        }
    }
    Ok(0)
}

fn quarantine_gc(root: &std::path::Path, args: &[String]) -> QuarantineResult<u8> {
    let (values, flags) =
        quarantine_flags(args, &["--older-than"], &["--dry-run", "--staging-clean"])?;
    let older_than = match values.get("--older-than") {
        Some(value) => Some(value.parse::<u64>().map_err(|_| {
            (
                2,
                format!("--older-than must be a number of hours, got {value:?}"),
            )
        })?),
        None => None,
    };
    let report = harness2::quarantine::gc(
        root,
        flags.contains("--staging-clean"),
        older_than,
        flags.contains("--dry-run"),
    )
    .map_err(|err| (err.exit_code(), err.message()))?;
    println!(
        "quarantine: {} entries, {} bytes",
        report.entries, report.total_bytes
    );
    println!("expired: {}", list_or_none(&report.expired));
    println!("orphans: {}", list_or_none(&report.orphans));
    println!("staging: {}", list_or_none(&report.staging));
    println!("foreign staging: {}", list_or_none(&report.foreign_staging));
    println!("removed: {}", list_or_none(&report.removed));
    Ok(0)
}

fn list_or_none(items: &[String]) -> String {
    if items.is_empty() {
        "none".to_string()
    } else {
        items
            .iter()
            .map(|item| display_safe(item))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Directory names and record fields are data. Keep terminal control characters from reaching the
/// terminal, including in a human-readable listing.
fn display_safe(value: &str) -> String {
    let mut out = String::new();
    for character in value.chars() {
        if character.is_control() {
            for byte in character.to_string().bytes() {
                out.push_str(&format!("\\x{byte:02X}"));
            }
        } else {
            out.push(character);
        }
    }
    out
}
