//! The agent loop: ask the model, run what it asks for, feed the result back, stop when it stops
//! asking.

use crate::context;
use crate::permissions::{self, Permissions, Verdict};
use crate::provider::{Message, StreamError};
use crate::subagents;
use crate::tools::{self, ToolCall, ToolContext};
use crate::tree::Tree;

/// How many tool steps one request may take before the loop stops itself. A loop that never
/// converges should end with a message, not with a bill.
pub const DEFAULT_MAX_STEPS: usize = 25;

/// The always-on file that explains the tool protocol. A subagent needs it as much as the
/// session that spawned it — more, since nothing else in its context mentions tools.
pub const TOOL_GUIDANCE: &str = "tool_guidance.md";

/// A subagent gets fewer steps than the session that spawned it: it has one job.
pub const DEFAULT_SUBAGENT_STEPS: usize = 15;

/// One level of nesting: a subagent reports, it does not build a team of its own.
pub const DEFAULT_MAX_DEPTH: usize = 1;

/// Anything that can answer a conversation. The real one is [`crate::provider::Provider`]; tests
/// script their own.
pub trait Model {
    fn chat(&self, messages: &[Message]) -> Result<String, String>;

    /// What produced an answer, for the run record. Evidence that does not name its model is a
    /// transcript of nobody.
    fn name(&self) -> &str {
        "model"
    }

    /// Ask for an answer in pieces, reporting each as it arrives. The default says the model
    /// cannot stream, and the loop asks the plain way instead.
    fn chat_streaming(
        &self,
        messages: &[Message],
        _on_delta: &mut dyn FnMut(&str),
        _cancel: &dyn Fn() -> bool,
    ) -> Result<String, StreamError> {
        let _ = messages;
        Err(StreamError::Unsupported(
            "модель не умеет поток".to_string(),
        ))
    }

    /// What the last request cost in prompt tokens, when the endpoint reports it. Folding the
    /// history reacts to this number: it is the only honest measure of whether the window still
    /// fits, and an estimate is only a fallback.
    fn last_prompt_tokens(&self) -> Option<u64> {
        None
    }

    /// Why the last request stopped generating, when the model can say. `Some("length")` means the
    /// text was cut at the token ceiling: it is a prefix, and the loop has to ask for the rest
    /// instead of treating it as the answer.
    fn last_finish_reason(&self) -> Option<String> {
        None
    }

    /// A blocking exchange the human can abandon. The default cannot be interrupted — only a
    /// model that owns its socket can promise that, and a promise kept by nobody is worse than none.
    fn chat_watched(
        &self,
        messages: &[Message],
        cancel: &dyn Fn() -> bool,
    ) -> Result<String, String> {
        let _ = cancel;
        self.chat(messages)
    }

    /// One system-plus-user exchange, which is all the router needs.
    fn complete(&self, system: &str, user: &str) -> Result<String, String> {
        self.chat(&[Message::system(system), Message::user(user)])
    }
}

/// What the human said about a step that needs a decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// Run it, this once.
    Run,
    /// Do not run it.
    Skip,
    /// Run it, and stop asking about the same kind of call for the rest of the session.
    Always,
}

/// The exact call the human is asked about. A transport may show the summary or the arguments,
/// but its answer is always bound to this one call: there is no "yes to this kind of tool" here.
pub struct ApprovalRequest<'a> {
    pub tool: &'a str,
    pub summary: &'a str,
    pub arguments: &'a serde_json::Value,
}

/// Who answers when a tool is neither allowed nor denied.
pub trait Approver {
    fn approve(&mut self, request: &ApprovalRequest<'_>) -> Answer;
}

/// Asks in the terminal, one line: `y` to run, `a` to stop being asked about this kind of call.
pub struct StdinApprover;

impl Approver for StdinApprover {
    fn approve(&mut self, request: &ApprovalRequest<'_>) -> Answer {
        use std::io::Write;
        print!("run {}? [y/N/a] ", request.summary);
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line).is_err() {
            return Answer::Skip;
        }
        match line.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => Answer::Run,
            "a" | "always" => Answer::Always,
            _ => Answer::Skip,
        }
    }
}

/// Says no to everything — for non-interactive runs and tests.
pub struct RefuseAll;

impl Approver for RefuseAll {
    fn approve(&mut self, _request: &ApprovalRequest<'_>) -> Answer {
        Answer::Skip
    }
}

/// How a cancelled plain request reports itself, so that it is an outcome and not a failure.
pub const INTERRUPTED: &str = "прервано";

/// What happened on one tool step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub summary: String,
    pub verdict: Verdict,
    /// Whether the tool actually ran.
    pub ran: bool,
    /// What the model gets back: bounded, because it rides in every request.
    pub output: String,
    /// Everything the tool produced. The model never sees this; the record does. A transcript cut
    /// down to fit a prompt cannot answer "what exactly did that `edit` change".
    pub full_output: String,
    /// The call as it was made. The summary says what the model asked for, the arguments say what
    /// it did — `edit src/main.rs` hides which lines were replaced.
    pub arguments: serde_json::Value,
}

/// What happened during a turn, reported as it happens: a tool step, or the history being folded.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Step(Step),
    /// A piece of the answer as it is generated: the window shows the model writing, not just a
    /// spinner. The complete answer arrives as usual when the request ends.
    Delta(String),
    /// Something worth a line that is neither a step nor an answer.
    Note(String),
    /// The middle of the history was replaced by a digest because the request was getting too big.
    Compacted {
        dropped: usize,
        digest_tokens: u64,
        summarised: bool,
        trimmed: usize,
    },
}

impl Event {
    pub fn line(&self) -> String {
        match self {
            Event::Step(step) => step.summary.clone(),
            Event::Delta(_) => String::new(),
            Event::Note(note) => note.clone(),
            Event::Compacted {
                dropped,
                digest_tokens,
                summarised,
                trimmed,
            } => {
                if *dropped == 0 {
                    return format!(
                        "контекст сокращён: из вывода убрано {trimmed} символов — он не влезал в бюджет"
                    );
                }
                let how = if *summarised {
                    "сводка моделью"
                } else {
                    "механическая сводка"
                };
                format!(
                    "сжатие контекста: {} → {how}, {digest_tokens} токенов",
                    context::counted(*dropped)
                )
            }
        }
    }
}

/// The talk so far.
///
/// A request used to start from an empty history every time: the window showed a conversation and
/// the model got only the current question. The history belongs to the session, so a second request
/// — "сделай второй вариант" — has the first one in front of it, and a folded middle stays folded.
#[derive(Debug, Clone, Default)]
pub struct Conversation {
    messages: Vec<Message>,
}

impl Conversation {
    /// Open a turn: the system message is refreshed (the tree, and with it the skills, may have
    /// changed since the last turn), the request is appended, everything else stays.
    pub fn begin(&mut self, system: &str, request: &str) {
        // A conversation restored from disk starts with the first human turn, not with a system
        // message: the system prompt is rebuilt every turn, so it is never persisted. Replacing
        // `first` blindly would overwrite that human turn with the prompt and hand the model the
        // answers without the questions.
        match self.messages.first_mut() {
            Some(first) if first.role == "system" => *first = Message::system(system),
            _ => self.messages.insert(0, Message::system(system)),
        }
        self.messages.push(Message::user(request.to_string()));
    }

    /// Something the harness has to tell the model about the state of the world — an undo, for
    /// instance. It goes into the history, not into the tree: this is a fact about the talk.
    pub fn note(&mut self, text: &str) {
        self.messages
            .push(Message::user(format!("[харнесс] {text}")));
    }

    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// The part of the talk worth persisting: system prompts are rebuilt from the current tree on
    /// every turn and a stored copy would only be stale.
    pub fn history(&self) -> Vec<Message> {
        self.messages
            .iter()
            .filter(|message| message.role != "system")
            .cloned()
            .collect()
    }

    /// Rebuild a talk from a persisted history. System messages are ignored for the same reason:
    /// the next turn supplies its own.
    pub fn from_history(messages: Vec<Message>) -> Conversation {
        Conversation {
            messages: messages
                .into_iter()
                .filter(|message| message.role != "system")
                .collect(),
        }
    }

    pub fn len(&self) -> usize {
        self.messages.len()
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }
}

/// How the request ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    pub final_text: String,
    pub steps: Vec<Step>,
    /// True when the loop hit its step cap instead of a final answer.
    pub hit_cap: bool,
    /// True when the human pressed Esc and the turn stopped where it stood.
    pub interrupted: bool,
    /// Paths this turn actually opened or wrote. A claim about a file that is not here is a claim
    /// about nothing.
    pub touched: Vec<String>,
    /// True once the turn was already sent back to look at a file it talked about. One nudge per
    /// turn: a second one would turn a weak model into a loop.
    guarded: bool,
    /// Every answer the model gave this turn, in order — including the ones that carried tool
    /// blocks. The record needs them: without them the rollout shows what was run but not what the
    /// model chose from.
    pub answers: Vec<String>,
}

/// A file the answer talks about that this turn never opened. Only paths that exist in the tree
/// count: a name that is not there could be a plan or an example, and guessing about those is
/// worse than the silence.
fn unbacked_claim(
    root: &std::path::Path,
    request: &str,
    answer: &str,
    touched: &[String],
) -> Option<String> {
    for path in mentions(&format!("{request}\n{answer}")) {
        if touched
            .iter()
            .any(|seen| seen == &path || seen.ends_with(&format!("/{path}")))
        {
            continue;
        }
        if root.join(&path).is_file() {
            return Some(path);
        }
    }
    None
}

/// File-looking words in a text: `big.txt`, `src/main.rs`, `./Cargo.toml`. Deliberately crude —
/// this is a nudge to look, not a parser.
fn mentions(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for word in text.split(|c: char| c.is_whitespace() || ",;:()[]{}<>\"'`!?".contains(c)) {
        let word = word.trim_matches(|c: char| c == '.' || c == '*');
        if word.is_empty() || word.contains("://") || word.contains('@') {
            continue;
        }
        let Some((_, extension)) = word.rsplit_once('.') else {
            continue;
        };
        if extension.is_empty()
            || extension.len() > 6
            || !extension.chars().all(|c| c.is_ascii_alphanumeric())
        {
            continue;
        }
        let cleaned = word.trim_start_matches("./").to_string();
        if !found.contains(&cleaned) {
            found.push(cleaned);
        }
    }
    found
}

/// Why an answer did not arrive: the human stopped it, or the endpoint failed.
enum AskError {
    Cancelled(String),
    Failed(String),
}

pub struct Agent<'a> {
    pub model: &'a dyn Model,
    pub permissions: &'a Permissions,
    /// Answers the human gave for the rest of the session. Kept apart from the tree: a grant is
    /// not a rule, and it dies with the window.
    pub grants: Permissions,
    pub approver: &'a mut dyn Approver,
    pub context: ToolContext,
    pub max_steps: usize,
    /// Set from outside to stop after the current step; checked between steps, so a turn can be
    /// interrupted without killing a request that is already in flight.
    pub cancel: Option<&'a std::sync::atomic::AtomicBool>,
    /// How deep this run is; the session that the human talks to is 0.
    pub depth: usize,
    /// How deep subagents may go.
    pub max_depth: usize,
    /// Tools this role may use; an empty option means all of them.
    pub allowed_tools: Option<Vec<String>>,
    /// When to fold the history; `None` never folds.
    pub context_policy: Option<context::Policy>,
    /// Paths this run may write, as globs. `None` is the session: no restriction. A candidate
    /// editor gets the manifest's `editable` list, because a role scoped by its tool list can
    /// still rewrite the whole tree with `write`.
    pub editable: Option<Vec<String>>,
    /// The harness version this turn works with. Roles are read from here, not from disk: a
    /// subagent that re-reads the tree mid-turn can work with a different harness than the session
    /// that spawned it, and nothing would say so.
    pub tree: Tree,
}

/// How many tool blocks from one answer the harness is willing to run. A model that asks for
/// several is usually working ahead; a model that asks for dozens is degenerating, and the cap
/// keeps one bad answer from becoming dozens of tool runs.
///
/// Five, not three: a live run answered with exactly five — three reads, an edit and the test
/// command — and the cap dropped the last two, so the model had to ask again. On a slow channel
/// that is one whole request spent to say what it had already said.
pub const MAX_CALLS_PER_ANSWER: usize = 5;

/// How many times one step may ask for the rest of an answer cut at the token ceiling. Two is
/// enough for a reasoning block and the tool call after it; a third would only hide a task that
/// does not fit the ceiling.
pub const MAX_CONTINUATIONS: usize = 2;

/// What the model is told when its answer was cut at the token ceiling. It names the break and
/// asks for the rest, because a model told only "continue" restarts from the beginning.
pub const CONTINUATION_NOTE: &str = "Ответ оборван по лимиту токенов (finish_reason=length). \
                                     Продолжи с места обрыва; не повторяй уже написанное.";

/// One line about what happened to a call, in the form the model reads next turn.
fn describe_result(call: &ToolCall, step: &Step) -> String {
    if step.ran {
        format!("Tool result ({}):\n{}", call.name, step.output)
    } else if step.output.is_empty() {
        format!(
            "Tool result ({}): denied — {}",
            call.name,
            permissions::describe(step.verdict)
        )
    } else {
        format!("Tool result ({}): not run — {}", call.name, step.output)
    }
}

impl Agent<'_> {
    /// Run one request with no memory of the previous one. Subagents and candidate probes use
    /// this: two candidates that can read each other are not two candidates.
    pub fn run(
        &mut self,
        system: &str,
        request: &str,
        on_event: impl FnMut(&Event),
    ) -> Result<Outcome, String> {
        let mut conversation = Conversation::default();
        self.run_in(&mut conversation, system, request, on_event)
    }

    /// Run one request inside a history that outlives it.
    pub fn run_in(
        &mut self,
        conversation: &mut Conversation,
        system: &str,
        request: &str,
        mut on_event: impl FnMut(&Event),
    ) -> Result<Outcome, String> {
        conversation.begin(system, request);
        let messages = &mut conversation.messages;
        let mut outcome = Outcome::default();
        let max_steps = self.max_steps.max(1);

        for _ in 0..max_steps {
            if self.cancelled() {
                outcome.final_text = "прервано".to_string();
                return Ok(outcome);
            }
            self.fold_if_needed(messages, &mut on_event)?;
            let answer = match self.ask_complete(messages, &mut on_event) {
                Ok(answer) => answer,
                Err(AskError::Cancelled(partial)) => {
                    outcome.interrupted = true;
                    outcome.final_text = if partial.trim().is_empty() {
                        "прервано".to_string()
                    } else {
                        format!("{}\n\n[прервано]", partial.trim_end())
                    };
                    return Ok(outcome);
                }
                Err(AskError::Failed(why)) => return Err(why),
            };
            messages.push(Message::assistant(answer.clone()));
            outcome.answers.push(answer.clone());

            let (calls, issues) = tools::parse_all_reported(&answer);
            // A refusal the parser made is said out loud: an answer whose call was dropped must
            // not read as a model that chose to do nothing.
            for issue in &issues {
                on_event(&Event::Note(issue.line()));
            }
            if calls.is_empty() {
                // An answer that talks about a file nobody opened is not accepted: the model is
                // sent back to read it, once. Trusting the claim is how "34 строки" happens for a
                // file of 617.
                if !outcome.guarded
                    && let Some(claim) =
                        unbacked_claim(&self.context.root, request, &answer, &outcome.touched)
                {
                    outcome.guarded = true;
                    on_event(&Event::Note(format!(
                        "проверка на выдумку: {claim} в этом ходе не открывали — прошу прочитать"
                    )));
                    messages.push(Message::assistant(answer.clone()));
                    // The nudge has to say "and then carry on": a live run read the file the guard
                    // named and stopped there, as if reading had been the whole request.
                    //
                    // It also has to name the protocol, in the shape of a call. A live run answered
                    // a made-up number, was nudged to read, and replied that it had no read tool —
                    // only an image generator — because "прочитай" without the block does not
                    // connect to the one way this harness can be asked for anything.
                    // The key is `name`: that is what the protocol and the guidance document say, and
                    // what `tools::parse_all` reads. A nudge that shows the wrong key teaches a call
                    // the harness ignores — which reads downstream as "the run did nothing".
                    let call = serde_json::json!({"name": "read", "arguments": {"path": claim}});
                    messages.push(Message::user(format!(
                        "Ты не открывал {claim} в этом ходе. Инструменты в этом ходе есть — они \
                         описаны в системном промпте. Файл читается так:\n\n```tool\n{call}\n```\n\n                         Прочитай его и продолжи выполнять исходную просьбу целиком: без этого \
                         ответ не принимается. Если после чтения проверить всё равно нельзя, скажи \
                         это прямо."
                    )));
                    continue;
                }
                outcome.final_text = answer.trim().to_string();
                return Ok(outcome);
            }

            let mut reply = String::new();
            for call in calls.iter().take(MAX_CALLS_PER_ANSWER) {
                if self.cancelled() {
                    break;
                }
                let step = self.step(call);
                if step.ran
                    && matches!(call.name.as_str(), "read" | "write" | "edit")
                    && let Some(path) = call.arg("path")
                {
                    outcome.touched.push(path.to_string());
                }
                reply.push_str(&describe_result(call, &step));
                reply.push('\n');
                on_event(&Event::Step(step.clone()));
                outcome.steps.push(step);
            }
            if calls.len() > MAX_CALLS_PER_ANSWER {
                reply.push_str(&format!(
                    "Note: the answer carried {} tool blocks; only the first {MAX_CALLS_PER_ANSWER} ran. \
                     Ask for one tool per answer.",
                    calls.len()
                ));
            }
            messages.push(Message::user(reply));
        }

        outcome.hit_cap = true;
        outcome.final_text = format!(
            "stopped after {max_steps} tool steps without a final answer — the request needs splitting"
        );
        Ok(outcome)
    }

    /// Ask for this step's answer and refuse to accept a prefix as one.
    ///
    /// `finish_reason=length` means the endpoint cut the text at the token ceiling: what came back
    /// is the first part of an answer, not an answer. The partial text goes into the conversation
    /// as the assistant's turn, a continuation note follows, and the model is asked again — at
    /// most [`MAX_CONTINUATIONS`] times. After that the step fails naming truncation, because a
    /// cut string that becomes a result is exactly the failure this exists to stop. It is never
    /// routed into the empty-answer path: "answered nothing" and "answered too much to fit" are
    /// different facts.
    fn ask_complete(
        &self,
        messages: &mut Vec<Message>,
        on_event: &mut impl FnMut(&Event),
    ) -> Result<String, AskError> {
        let mut answer = self.ask(messages, on_event)?;
        let mut continuations = 0usize;
        while self.model.last_finish_reason().as_deref() == Some("length") {
            // A cut with nothing in it is not a prefix: another request would spend money on the
            // same answer. W07 produced exactly this twice -- HTTP 200, `finish_reason=length`,
            // every token in reasoning and an empty `content`. It is a stop, not a continuation.
            if answer.trim().is_empty() {
                return Err(AskError::Failed(
                    "ответ пуст при finish_reason=length: весь выход ушёл в reasoning; повторная отправка не выполняется"
                        .to_string(),
                ));
            }
            if tools::truncated_tool_block(&answer) {
                return Err(AskError::Failed(
                    "ответ оборван внутри блока инструмента: неполный вызов не выполняется, повторная отправка не выполняется"
                        .to_string(),
                ));
            }
            if continuations >= MAX_CONTINUATIONS {
                return Err(AskError::Failed(format!(
                    "ответ оборван по лимиту токенов (finish_reason=length) после \
                     {MAX_CONTINUATIONS} продолжений — это не финальный ответ; сократите задачу \
                     или поднимите потолок выходных токенов"
                )));
            }
            continuations += 1;
            on_event(&Event::Note(format!(
                "ответ оборван по лимиту токенов — прошу продолжение {continuations}/{MAX_CONTINUATIONS}"
            )));
            messages.push(Message::assistant(answer.clone()));
            messages.push(Message::user(CONTINUATION_NOTE));
            answer = self.ask(messages, on_event)?;
        }
        // The endpoint may say `stop` over a cut-off tool block too. A complete answer is the only
        // input a tool call may come from, so an unclosed block fails the step instead of being
        // read as a final answer with no work in it.
        if tools::truncated_tool_block(&answer) {
            return Err(AskError::Failed(
                "ответ оборван внутри блока инструмента: неполный вызов не выполняется, повторная отправка не выполняется"
                    .to_string(),
            ));
        }
        Ok(answer)
    }

    /// Ask the model, streaming when it can. An endpoint that will not stream is not a failure:
    /// the same question is asked again the plain way, and the window is told why the text stopped
    /// arriving in pieces.
    fn ask(
        &self,
        messages: &[Message],
        on_event: &mut impl FnMut(&Event),
    ) -> Result<String, AskError> {
        match self.model.chat_streaming(
            messages,
            &mut |piece| on_event(&Event::Delta(piece.to_string())),
            &|| self.cancelled(),
        ) {
            Ok(answer) => Ok(answer),
            Err(StreamError::Unsupported(why)) => {
                on_event(&Event::Note(format!(
                    "поток недоступен ({why}) — спрашиваю обычным запросом"
                )));
                match self.model.chat_watched(messages, &|| self.cancelled()) {
                    Ok(answer) => Ok(answer),
                    Err(why) if why.starts_with(INTERRUPTED) => {
                        Err(AskError::Cancelled(String::new()))
                    }
                    Err(why) => Err(AskError::Failed(why)),
                }
            }
            Err(StreamError::Failed(why, _)) => Err(AskError::Failed(why)),
            Err(StreamError::Interrupted(partial)) => Err(AskError::Cancelled(partial)),
        }
    }

    /// Fold the middle of the history when it stops fitting. The request and the recent steps are
    /// kept, so the model always sees what it is working on; what goes away is the middle, and what
    /// replaces it is a digest that says what happened there.
    fn fold_if_needed(
        &self,
        messages: &mut Vec<Message>,
        on_event: &mut impl FnMut(&Event),
    ) -> Result<(), String> {
        let Some(policy) = &self.context_policy else {
            return Ok(());
        };
        let reported = self.model.last_prompt_tokens().unwrap_or(0);
        let used = context::total_tokens(messages).max(reported);
        if used <= policy.budget_tokens {
            return Ok(());
        }
        let compaction = context::compact(messages, policy, self.model)?;
        if compaction.dropped == 0 && compaction.trimmed == 0 {
            return Ok(());
        }
        *messages = compaction.messages;
        on_event(&Event::Compacted {
            dropped: compaction.dropped,
            digest_tokens: compaction.digest_tokens,
            summarised: compaction.summarised,
            trimmed: compaction.trimmed,
        });
        Ok(())
    }

    fn cancelled(&self) -> bool {
        self.cancel
            .map(|flag| flag.load(std::sync::atomic::Ordering::SeqCst))
            .unwrap_or(false)
    }

    /// The budget refusal for a call that would push the assembled always-on document over the
    /// manifest's limit, with the numbers the editor needs to cut.
    ///
    /// An editor used to be able to write a tree that validation refused only after the role had
    /// ended: the model never saw the size it overran, could not tell how much to cut, and repeated
    /// the same class of edit until the hop budget died. The check runs before the write for the
    /// same reason the scope check does — a deny inside the run is a fact the model can act on.
    ///
    /// `None` means "nothing to say": the call is not an editor write into the harness, or the
    /// prospective file cannot be computed. A broken `edit` stays the tool's own business.
    fn budget_denial(&self, call: &ToolCall) -> Option<String> {
        if self.editable.is_none() || !matches!(call.name.as_str(), "write" | "edit") {
            return None;
        }
        let path = call.arg("path")?;
        let rel = crate::tree::normalize_rel(path).ok()?;
        let inside = rel
            .strip_prefix(&format!("{}/", crate::manifest::HARNESS_DIR))?
            .to_string();
        let manifest = crate::manifest::Manifest::load(&self.context.harness_root).ok()?;
        // The instructions are outside the tree, so they are read here the way `always_on_size`
        // does — a missing file is an empty string, not an error.
        let project =
            std::fs::read_to_string(self.context.root.join(&manifest.project_instructions))
                .unwrap_or_default();

        let mut tree = self.tree.clone();
        if call.name == "write" {
            tree.insert(&inside, call.arg("content").unwrap_or(""))
                .ok()?;
        } else {
            // The tool edits the file on disk; the guard reads the same bytes. When it cannot, the
            // call is left to the tool, which has its own error to give.
            let current = std::fs::read_to_string(self.context.root.join(&rel)).ok()?;
            let edits = call
                .arguments
                .get("edits")
                .and_then(|value| value.as_array())?;
            let next = tools::apply_edits(path, &current, edits).ok()?;
            tree.insert(&inside, next).ok()?;
        }

        let assembled = crate::assemble::assemble(&tree, &manifest, &project).len();
        if assembled <= manifest.always_on_max {
            return None;
        }
        Some(format!(
            "{path}: правка отклонена — собранный always-on станет {assembled} байт при бюджете {}; \
             сократи хотя бы {} байт в своей зоне, лимит поднимать нельзя",
            manifest.always_on_max,
            assembled - manifest.always_on_max
        ))
    }

    fn step(&mut self, call: &ToolCall) -> Step {
        let summary = call.summary();
        if let Some(editable) = &self.editable
            && matches!(call.name.as_str(), "write" | "edit")
            && let Some(path) = call.arg("path")
            // The manifest names paths inside the harness, the tool call names them from the
            // project root:  is  to an editor.
            && !editable.iter().any(|pattern| {
                let inside = path
                    .strip_prefix(&format!("{}/", crate::manifest::HARNESS_DIR))
                    .unwrap_or(path);
                permissions::glob_matches(pattern, inside)
                    || permissions::glob_matches(pattern, path)
            })
        {
            let why = format!(
                "{path}: правка вне редактируемой поверхности ({}) — этот ход правит только её",
                editable.join(", ")
            );
            return Step {
                summary,
                verdict: Verdict::Deny,
                ran: false,
                full_output: why.clone(),
                output: why,
                arguments: call.arguments.clone(),
            };
        }
        // The same shape of answer as the scope check above: both are the run refusing its own
        // write, while there is still room in the run to cut something.
        if let Some(why) = self.budget_denial(call) {
            return Step {
                summary,
                verdict: Verdict::Deny,
                ran: false,
                full_output: why.clone(),
                output: why,
                arguments: call.arguments.clone(),
            };
        }
        if let Some(allowed) = &self.allowed_tools
            && !allowed.iter().any(|tool| tool == &call.name)
        {
            let why = format!("tool {} is not allowed in this role", call.name);
            return Step {
                summary,
                verdict: Verdict::Deny,
                ran: false,
                full_output: why.clone(),
                output: why,
                arguments: call.arguments.clone(),
            };
        }
        // A grant from this session turns a question into a yes; a rule from the tree can still
        // deny, so the grant is only consulted when the tree said "ask".
        let mut verdict = self.permissions.decide(&call.name, &call.argument());
        if verdict == Verdict::Ask
            && self.grants.decide(&call.name, &call.argument()) == Verdict::Allow
        {
            verdict = Verdict::Allow;
        }
        let (ran, output) = match verdict {
            Verdict::Allow => self.execute(call),
            Verdict::Deny => (false, tools::ToolOutput::same(String::new())),
            Verdict::Ask => {
                let answer = self.approver.approve(&ApprovalRequest {
                    tool: &call.name,
                    summary: &summary,
                    arguments: &call.arguments,
                });
                match answer {
                    Answer::Skip => (false, tools::ToolOutput::same(String::new())),
                    Answer::Run | Answer::Always => {
                        // A yes is a yes for this exact call, not a promise to start it after the
                        // run was stopped: cancellation can arrive between the answer and here.
                        if self.cancelled() {
                            (false, tools::ToolOutput::same(String::new()))
                        } else {
                            if answer == Answer::Always {
                                self.grants.grant(&call.name, &call.argument());
                            }
                            self.execute(call)
                        }
                    }
                }
            }
        };
        Step {
            summary,
            verdict,
            ran,
            output: output.shown,
            full_output: output.full,
            arguments: call.arguments.clone(),
        }
    }

    fn execute(&mut self, call: &ToolCall) -> (bool, tools::ToolOutput) {
        if call.name == "task" {
            return match self.run_subagent(call) {
                Ok(report) => (true, tools::ToolOutput::same(report)),
                Err(err) => (false, tools::ToolOutput::same(err)),
            };
        }
        let track =
            self.context.evidence.is_tracked() && matches!(call.name.as_str(), "write" | "edit");
        let before = if track {
            let path = call.arg("path").unwrap_or_default();
            Some(crate::changes::capture(
                &self.context.root,
                &self.context.evidence.secrets,
                path,
            ))
        } else {
            None
        };
        let result = tools::execute(call, &self.context);
        if result.is_ok() {
            if let Some(before) = before {
                let path = call.arg("path").unwrap_or_default();
                let after = crate::changes::capture(
                    &self.context.root,
                    &self.context.evidence.secrets,
                    path,
                );
                crate::changes::record_mutation(&self.context.evidence, call, before, after);
            }
            if call.name == "bash" {
                crate::changes::note_bash(&self.context.evidence);
            }
        }
        match result {
            Ok(output) => (true, output),
            Err(err) => (false, tools::ToolOutput::same(err)),
        }
    }

    /// Run a role in its own context. The main session gets the report and nothing else; the
    /// trajectory goes to the run's  directory.
    fn run_subagent(&mut self, call: &ToolCall) -> Result<String, String> {
        let name = call
            .arg("name")
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or("task needs a role name, e.g. reviewer")?;
        let task = call.arg("task").map(str::trim).unwrap_or_default();
        let limit = if self.depth >= self.max_depth {
            Some(
                "subagents cannot spawn subagents — do this work here or ask the human".to_string(),
            )
        } else if task.is_empty() {
            Some("task needs a task text".to_string())
        } else {
            None
        };
        if let Some(error) = limit {
            // A refused call is still an invocation the screen must explain; recording it is the
            // difference between "nothing happened" and "this was denied by the depth limit".
            let _ = subagents::record_failure(
                &self.context,
                name,
                task,
                self.depth + 1,
                self.model.name(),
                &error,
            );
            return Err(error);
        }

        let tree = &self.tree;
        let role = match subagents::load(tree, &self.context.sub_agents_dir, name) {
            Ok(role) => role,
            Err(error) => {
                let _ = subagents::record_failure(
                    &self.context,
                    name,
                    task,
                    self.depth + 1,
                    self.model.name(),
                    &error,
                );
                return Err(error);
            }
        };
        let invocation = subagents::begin(
            &self.context,
            &role,
            task,
            self.depth + 1,
            self.model.name(),
        )?;
        // The role replaces the persona, not the mechanics: without the tool guidance a subagent
        // does not know the fence protocol at all, and a live run produced exactly that — an
        // analyst reporting "у меня нет инструмента read" while `read` was on its allowlist.
        let system = match tree.get(&format!("tool_descriptions/{}", TOOL_GUIDANCE)) {
            Some(guidance) => format!("{}\n\n# Инструменты\n\n{}", role.body, guidance.trim()),
            None => role.body.clone(),
        };

        let mut steps = Vec::new();
        let result = {
            let Agent {
                model,
                permissions,
                approver,
                context,
                max_steps,
                cancel,
                depth,
                max_depth,
                context_policy,
                editable,
                ..
            } = self;
            let mut nested = Agent {
                model: *model,
                permissions,
                grants: Permissions::default(),
                tree: tree.clone(),
                // A subagent inherits the surface of the run that spawned it: it is one more tool
                // of that run, not a way around its limits.
                editable: editable.clone(),
                approver: &mut **approver,
                context: context.clone(),
                max_steps: (*max_steps).min(DEFAULT_SUBAGENT_STEPS),
                cancel: *cancel,
                depth: *depth + 1,
                max_depth: *max_depth,
                allowed_tools: Some(role.tools.clone()),
                context_policy: context_policy.clone(),
            };
            nested.run(&system, task, |event| {
                if let Event::Step(step) = event {
                    steps.push(step.clone());
                }
            })
        };
        let secrets = self.context.evidence.secrets.clone();
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(error) => {
                let _ =
                    invocation.finish("failed", &steps, None, Some(error.clone()), None, &secrets);
                return Err(error);
            }
        };
        let status = if outcome.interrupted {
            "cancelled"
        } else if outcome.hit_cap {
            "incomplete"
        } else {
            "completed"
        };
        match subagents::record(&self.context, &role, task, &steps, &outcome.final_text) {
            Ok(deliverable) => {
                invocation.finish(
                    status,
                    &steps,
                    Some(&outcome.final_text),
                    None,
                    deliverable,
                    &secrets,
                )?;
                Ok(outcome.final_text)
            }
            Err(error) => {
                let _ = invocation.finish(
                    "failed",
                    &steps,
                    Some(&outcome.final_text),
                    Some(error.clone()),
                    None,
                    &secrets,
                );
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::path::PathBuf;

    /// A model that replays scripted answers and remembers what it was asked.
    struct Scripted {
        answers: RefCell<Vec<String>>,
        seen: RefCell<Vec<Vec<Message>>>,
    }

    impl Scripted {
        fn new(answers: &[&str]) -> Scripted {
            Scripted {
                answers: RefCell::new(answers.iter().rev().map(|a| a.to_string()).collect()),
                seen: RefCell::new(Vec::new()),
            }
        }
    }

    impl Model for Scripted {
        fn chat(&self, messages: &[Message]) -> Result<String, String> {
            self.seen.borrow_mut().push(messages.to_vec());
            self.answers
                .borrow_mut()
                .pop()
                .ok_or_else(|| "no scripted answer left".to_string())
        }
    }

    /// Model for a harness that answers with text and then says the text was cut at the token
    /// ceiling. The reason belongs to the answer that produced it, so it is scripted per answer.
    struct ScriptedReasons {
        answers: RefCell<Vec<String>>,
        reasons: RefCell<Vec<Option<String>>>,
        last: RefCell<Option<String>>,
        seen: RefCell<Vec<Vec<Message>>>,
    }

    impl ScriptedReasons {
        fn new(script: &[(&str, Option<&str>)]) -> ScriptedReasons {
            ScriptedReasons {
                answers: RefCell::new(script.iter().rev().map(|(a, _)| a.to_string()).collect()),
                reasons: RefCell::new(
                    script
                        .iter()
                        .rev()
                        .map(|(_, reason)| reason.map(str::to_string))
                        .collect(),
                ),
                last: RefCell::new(None),
                seen: RefCell::new(Vec::new()),
            }
        }
    }

    impl Model for ScriptedReasons {
        fn chat(&self, messages: &[Message]) -> Result<String, String> {
            self.seen.borrow_mut().push(messages.to_vec());
            let answer = self
                .answers
                .borrow_mut()
                .pop()
                .ok_or_else(|| "no scripted answer left".to_string())?;
            *self.last.borrow_mut() = self.reasons.borrow_mut().pop().flatten();
            Ok(answer)
        }

        fn last_finish_reason(&self) -> Option<String> {
            self.last.borrow().clone()
        }
    }

    /// A model that streams: the pieces it hands over are the answer, in order.
    struct Streaming;

    impl Model for Streaming {
        fn chat(&self, _messages: &[Message]) -> Result<String, String> {
            Err("the blocking path must not be used when streaming works".to_string())
        }

        fn chat_streaming(
            &self,
            _messages: &[Message],
            on_delta: &mut dyn FnMut(&str),
            _cancel: &dyn Fn() -> bool,
        ) -> Result<String, StreamError> {
            on_delta("при");
            on_delta("вет");
            Ok("привет".to_string())
        }
    }

    struct ScriptedApprover {
        answers: Vec<Answer>,
        /// How many times the harness actually asked — the point of a session grant is that this
        /// number stays at one.
        asked: usize,
    }

    impl ScriptedApprover {
        /// The usual case: a list of yes and no, in order.
        fn new(answers: &[bool]) -> ScriptedApprover {
            ScriptedApprover {
                answers: answers
                    .iter()
                    .map(|yes| if *yes { Answer::Run } else { Answer::Skip })
                    .collect(),
                asked: 0,
            }
        }

        fn always() -> ScriptedApprover {
            ScriptedApprover {
                answers: vec![Answer::Always],
                asked: 0,
            }
        }
    }

    impl Approver for ScriptedApprover {
        fn approve(&mut self, _request: &ApprovalRequest<'_>) -> Answer {
            self.asked += 1;
            if self.answers.is_empty() {
                return Answer::Skip;
            }
            self.answers.remove(0)
        }
    }

    fn root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("harness-agent-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp root");
        dir
    }

    fn agent<'a>(
        model: &'a dyn Model,
        permissions: &'a Permissions,
        approver: &'a mut ScriptedApprover,
        root: PathBuf,
    ) -> Agent<'a> {
        let harness_root = root.join(".harness");
        // The turn works with the tree the session loaded; in a test that tree is whatever the
        // fixture wrote, read once and then held for the whole turn.
        let tree = Tree::load(&harness_root).unwrap_or_default();
        Agent {
            model,
            permissions,
            grants: Permissions::default(),
            approver,
            context: ToolContext {
                root,
                harness_root,
                sub_agents_dir: "sub_agents".to_string(),
                evidence_dir: None,
                bash_timeout: crate::tools::DEFAULT_BASH_TIMEOUT,
                cancel: None,
                confine: false,
                blocked_env: Vec::new(),
                evidence: Default::default(),
            },
            max_steps: 5,
            cancel: None,
            depth: 0,
            max_depth: DEFAULT_MAX_DEPTH,
            allowed_tools: None,
            context_policy: None,
            tree,
            editable: None,
        }
    }

    /// A harness root with one role on disk, so `task` has something real to load.
    fn role_root(name: &str, tools: &str) -> PathBuf {
        let dir = root(name);
        let role_dir = dir.join(".harness/sub_agents/reviewer");
        std::fs::create_dir_all(&role_dir).expect("role dir");
        std::fs::write(
            role_dir.join("AGENT.md"),
            format!(
                "---\nmode: subagent\ndescription: Ревью диффа\ntools: {tools}\n---\n\n# reviewer\n\nТы ревьюер.\n"
            ),
        )
        .expect("role file");
        let guidance = dir.join(".harness/tool_descriptions");
        std::fs::create_dir_all(&guidance).expect("guidance dir");
        std::fs::write(
            guidance.join(TOOL_GUIDANCE),
            "Зови инструмент блоком ```tool и JSON внутри.\n",
        )
        .expect("guidance file");
        dir
    }

    /// A project whose harness has one always-on file and a manifest that budgets it. `calc.py` is
    /// on the editable list so a project write reaches the budget guard instead of the scope check.
    fn budget_root(name: &str, max: usize) -> (PathBuf, crate::manifest::Manifest) {
        let dir = root(name);
        let harness = dir.join(".harness");
        std::fs::create_dir_all(harness.join("tool_descriptions")).expect("harness dirs");
        std::fs::write(
            harness.join("harness.yaml"),
            format!(
                "name: budget
always_on:
  - tool_descriptions/tool_guidance.md
always_on_max: {max}
skills_dir: skills
sub_agents_dir: sub_agents
scripts_dir: scripts
project_instructions: AGENTS.md
editable:
  - tool_descriptions/tool_guidance.md
  - calc.py
"
            ),
        )
        .expect("manifest");
        std::fs::write(
            harness.join("tool_descriptions/tool_guidance.md"),
            "short\n",
        )
        .expect("always-on file");
        let manifest = crate::manifest::Manifest::load(&harness).expect("manifest");
        (dir, manifest)
    }

    fn tool_answer(call: serde_json::Value) -> String {
        format!("```tool\n{call}\n```")
    }

    /// The size the same tree assembles to with `content` in the always-on file.
    fn prospective_size(
        dir: &std::path::Path,
        manifest: &crate::manifest::Manifest,
        content: &str,
    ) -> usize {
        let mut tree = Tree::load(&dir.join(".harness")).expect("tree");
        tree.insert("tool_descriptions/tool_guidance.md", content)
            .expect("insert");
        crate::assemble::assemble(&tree, manifest, "").len()
    }

    #[test]
    fn an_over_budget_write_to_an_always_on_file_is_denied_before_it_lands() {
        // The live failure: the tool accepted a tree validation refused two minutes later, and the
        // editor never saw the number it had to cut against.
        let (dir, manifest) = budget_root("budget-write", 100);
        let content = "x".repeat(200);
        let answer = tool_answer(serde_json::json!({
            "name": "write",
            "arguments": {
                "path": ".harness/tool_descriptions/tool_guidance.md",
                "content": content,
            },
        }));
        let model = Scripted::new(&[answer.as_str(), "готово"]);
        let permissions = Permissions {
            allow: vec!["write:*".into(), "edit:*".into()],
            deny: vec![],
        };
        let mut approver = ScriptedApprover::new(&[]);
        let mut turn = agent(&model, &permissions, &mut approver, dir.clone());
        turn.editable = Some(manifest.editable.clone());

        let outcome = turn.run("system", "правь", |_| {}).expect("run");
        let step = outcome.steps.first().expect("step");
        let assembled = prospective_size(&dir, &manifest, &content);
        assert!(!step.ran, "{step:?}");
        assert_eq!(step.verdict, Verdict::Deny);
        assert!(
            step.output.contains(&format!("станет {assembled} байт")),
            "{}",
            step.output
        );
        assert!(step.output.contains("при бюджете 100"), "{}", step.output);
        assert!(
            step.output
                .contains(&format!("сократи хотя бы {} байт", assembled - 100)),
            "{}",
            step.output
        );
        assert_eq!(
            std::fs::read_to_string(dir.join(".harness/tool_descriptions/tool_guidance.md"))
                .expect("file"),
            "short\n",
            "отклонённая правка не оставляет следа на диске"
        );
    }

    #[test]
    fn the_same_write_fits_when_the_budget_is_bigger() {
        let (dir, manifest) = budget_root("budget-write-roomy", 10_000);
        let content = "x".repeat(200);
        let answer = tool_answer(serde_json::json!({
            "name": "write",
            "arguments": {
                "path": ".harness/tool_descriptions/tool_guidance.md",
                "content": content,
            },
        }));
        let model = Scripted::new(&[answer.as_str(), "готово"]);
        let permissions = Permissions {
            allow: vec!["write:*".into()],
            deny: vec![],
        };
        let mut approver = ScriptedApprover::new(&[]);
        let mut turn = agent(&model, &permissions, &mut approver, dir.clone());
        turn.editable = Some(manifest.editable.clone());

        let outcome = turn.run("system", "правь", |_| {}).expect("run");
        assert!(outcome.steps[0].ran, "{:?}", outcome.steps[0]);
        assert_eq!(
            std::fs::read_to_string(dir.join(".harness/tool_descriptions/tool_guidance.md"))
                .expect("file"),
            content
        );
    }

    #[test]
    fn a_project_write_over_budget_is_not_the_budget_guards_business() {
        // The guard is about the always-on document; a project file is not in it.
        let (dir, manifest) = budget_root("budget-project", 100);
        let content = "x".repeat(500);
        let answer = tool_answer(serde_json::json!({
            "name": "write",
            "arguments": {"path": "calc.py", "content": content},
        }));
        let model = Scripted::new(&[answer.as_str(), "готово"]);
        let permissions = Permissions {
            allow: vec!["write:*".into()],
            deny: vec![],
        };
        let mut approver = ScriptedApprover::new(&[]);
        let mut turn = agent(&model, &permissions, &mut approver, dir.clone());
        turn.editable = Some(manifest.editable.clone());

        let outcome = turn.run("system", "правь", |_| {}).expect("run");
        assert!(outcome.steps[0].ran, "{:?}", outcome.steps[0]);
        assert_eq!(
            std::fs::read_to_string(dir.join("calc.py")).expect("file"),
            content
        );
    }

    #[test]
    fn a_session_write_is_not_gated_by_the_always_on_budget() {
        // `editable: None` is the session: the guard exists for a role that is told a budget.
        let (dir, _manifest) = budget_root("budget-session", 100);
        let content = "x".repeat(200);
        let answer = tool_answer(serde_json::json!({
            "name": "write",
            "arguments": {
                "path": ".harness/tool_descriptions/tool_guidance.md",
                "content": content,
            },
        }));
        let model = Scripted::new(&[answer.as_str(), "готово"]);
        let permissions = Permissions {
            allow: vec!["write:*".into()],
            deny: vec![],
        };
        let mut approver = ScriptedApprover::new(&[]);
        let mut turn = agent(&model, &permissions, &mut approver, dir.clone());

        let outcome = turn.run("system", "правь", |_| {}).expect("run");
        assert!(outcome.steps[0].ran, "{:?}", outcome.steps[0]);
    }

    #[test]
    fn an_over_budget_edit_is_denied_and_keeps_the_old_bytes() {
        let (dir, manifest) = budget_root("budget-edit", 100);
        let content = "y".repeat(200);
        let answer = tool_answer(serde_json::json!({
            "name": "edit",
            "arguments": {
                "path": ".harness/tool_descriptions/tool_guidance.md",
                "edits": [{"oldText": "short", "newText": content}],
            },
        }));
        let model = Scripted::new(&[answer.as_str(), "готово"]);
        let permissions = Permissions {
            allow: vec!["edit:*".into()],
            deny: vec![],
        };
        let mut approver = ScriptedApprover::new(&[]);
        let mut turn = agent(&model, &permissions, &mut approver, dir.clone());
        turn.editable = Some(manifest.editable.clone());

        let outcome = turn.run("system", "правь", |_| {}).expect("run");
        let step = outcome.steps.first().expect("step");
        let assembled = prospective_size(&dir, &manifest, &content);
        assert!(!step.ran, "{step:?}");
        assert_eq!(step.verdict, Verdict::Deny);
        assert!(
            step.output.contains(&format!("станет {assembled} байт")),
            "{}",
            step.output
        );
        assert_eq!(
            std::fs::read_to_string(dir.join(".harness/tool_descriptions/tool_guidance.md"))
                .expect("file"),
            "short\n",
            "edit отклонён до записи: байты прежние"
        );
    }

    #[test]
    fn the_second_request_sees_the_first_one() {
        // The window shows a conversation; the model has to get one too. Before this, every
        // request started from the system message and the question alone.
        let root = root("history");
        let permissions = Permissions::default();
        let mut approver = ScriptedApprover::always();
        let model = Scripted::new(&["первый вариант: через HashMap", "второй вариант: через Vec"]);
        let mut agent = agent(&model, &permissions, &mut approver, root);
        let mut conversation = Conversation::default();

        agent
            .run_in(&mut conversation, "система", "сделай вариант", |_| {})
            .expect("first turn");
        agent
            .run_in(
                &mut conversation,
                "система",
                "сделай второй вариант",
                |_| {},
            )
            .expect("second turn");

        let seen = model.seen.borrow();
        let second = seen.last().expect("второй запрос");
        let text: Vec<String> = second.iter().map(|m| m.content.clone()).collect();
        assert!(
            text.iter().any(|t| t.contains("сделай вариант")),
            "прошлый запрос должен быть в контексте: {text:?}"
        );
        assert!(
            text.iter()
                .any(|t| t.contains("первый вариант: через HashMap")),
            "и прошлый ответ тоже: {text:?}"
        );
        assert_eq!(
            second.first().map(|m| m.role.as_str()),
            Some("system"),
            "системное сообщение остаётся первым и одно"
        );
        assert_eq!(
            second.iter().filter(|m| m.role == "system").count(),
            1,
            "системное сообщение не дублируется"
        );
    }

    #[test]
    fn the_system_message_is_refreshed_and_the_talk_is_not() {
        // Between turns the tree may change: the system message has to be the current one, while
        // everything said before stays where it was.
        let root = root("history-system");
        let permissions = Permissions::default();
        let mut approver = ScriptedApprover::always();
        let model = Scripted::new(&["раз", "два"]);
        let mut agent = agent(&model, &permissions, &mut approver, root);
        let mut conversation = Conversation::default();

        agent
            .run_in(&mut conversation, "старая версия", "первый", |_| {})
            .expect("first");
        agent
            .run_in(&mut conversation, "новая версия", "второй", |_| {})
            .expect("second");

        let seen = model.seen.borrow();
        let second = seen.last().expect("второй запрос");
        assert_eq!(second[0].content, "новая версия");
        assert!(second.iter().any(|m| m.content.contains("первый")));
    }

    #[test]
    fn a_restored_history_keeps_its_first_human_turn() {
        // The persisted history has no system message, so `begin` must add one instead of
        // overwriting the first human turn with it.
        let mut conversation =
            Conversation::from_history(vec![Message::user("первый"), Message::assistant("ответ")]);
        conversation.begin("система", "второй");

        let roles: Vec<&str> = conversation
            .messages()
            .iter()
            .map(|message| message.role.as_str())
            .collect();
        assert_eq!(roles, ["system", "user", "assistant", "user"]);
        assert_eq!(conversation.messages()[1].content, "первый");
        assert_eq!(conversation.messages()[2].content, "ответ");
    }

    #[test]
    fn an_undo_is_told_to_the_model_in_the_next_request() {
        let root = root("history-undo");
        let permissions = Permissions::default();
        let mut approver = ScriptedApprover::always();
        let model = Scripted::new(&["после отката"]);
        let mut agent = agent(&model, &permissions, &mut approver, root);
        let mut conversation = Conversation::default();
        conversation.begin("система", "поправь файл");
        conversation.note("файлы возвращены к состоянию до хода 1: правки того хода отменены");

        agent
            .run_in(&mut conversation, "система", "что дальше?", |_| {})
            .expect("turn");

        let seen = model.seen.borrow();
        let last = seen.last().expect("запрос");
        assert!(
            last.iter().any(|m| m.content.contains("отменены")),
            "модель должна знать про откат: {last:?}"
        );
    }

    #[test]
    fn a_candidate_run_does_not_inherit_the_talk() {
        // Two candidates that can read each other are not two candidates.
        let root = root("history-isolated");
        let permissions = Permissions::default();
        let mut approver = ScriptedApprover::always();
        let model = Scripted::new(&["кандидат ответил"]);
        let mut agent = agent(&model, &permissions, &mut approver, root);
        let mut conversation = Conversation::default();
        conversation.begin("система", "прошлая задача");
        conversation.note("прошлый откат");

        agent
            .run("система", "задача кандидата", |_| {})
            .expect("turn");

        let seen = model.seen.borrow();
        let last = seen.last().expect("запрос");
        assert_eq!(last.len(), 2, "только система и текущий запрос: {last:?}");
        assert!(!last.iter().any(|m| m.content.contains("прошлая задача")));
        assert!(!last.iter().any(|m| m.content.contains("прошлый откат")));
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_find_runs_in_the_session_without_a_question() {
        // The shipped rule `bash:find *` was dead: every search went to the human. A read-only
        // search must run, and the rule must be what allows it, not an answer.
        let root = root("find-readonly");
        std::fs::write(root.join("a.py"), "один").expect("write");
        std::fs::write(root.join("b.rs"), "два").expect("write");
        let permissions = Permissions {
            allow: vec!["bash:find *".into()],
            deny: vec!["bash:rm -rf *".into()],
        };
        let mut approver = ScriptedApprover::new(&[]);
        let model = Scripted::new(&[
            "```tool\n{\"name\": \"bash\", \"arguments\": {\"command\": \
             \"find . -name '*.py' -type f\"}}\n```",
            "готово",
        ]);
        let mut agent = agent(&model, &permissions, &mut approver, root);

        let outcome = agent
            .run("система", "найди питоновские файлы", |_| {})
            .expect("turn");

        assert_eq!(outcome.steps.len(), 1);
        assert_eq!(outcome.steps[0].verdict, Verdict::Allow);
        assert!(outcome.steps[0].ran, "{:?}", outcome.steps[0]);
        assert!(
            outcome.steps[0].output.contains("./a.py"),
            "{}",
            outcome.steps[0].output
        );
        assert_eq!(approver.asked, 0, "правило allow не должно спрашивать");
    }

    #[cfg(unix)]
    #[test]
    fn answering_always_stops_the_same_kind_of_call_from_asking_twice() {
        let root = root("grant");
        std::fs::write(root.join("a.txt"), "один").expect("write");
        std::fs::write(root.join("b.txt"), "два").expect("write");
        let permissions = Permissions::default();
        let mut approver = ScriptedApprover::always();
        let model = Scripted::new(&[
            "```tool\n{\"name\": \"bash\", \"arguments\": {\"command\": \"ls -la\"}}\n```\n\
             ```tool\n{\"name\": \"bash\", \"arguments\": {\"command\": \"ls src\"}}\n```",
            "готово",
        ]);
        let mut agent = agent(&model, &permissions, &mut approver, root);

        let outcome = agent
            .run("система", "посмотри, что в каталоге", |_| {})
            .expect("turn");
        assert_eq!(
            outcome.steps.len(),
            2,
            "обе команды выполнены: {:?}",
            outcome.steps
        );
        assert!(
            outcome.steps.iter().all(|step| step.ran),
            "{:?}",
            outcome.steps
        );
        assert_eq!(
            approver.asked, 1,
            "спросили один раз, второй раз — по грану"
        );
    }

    #[test]
    fn a_dropped_dsml_call_is_named_in_the_trace_instead_of_vanishing() {
        // The W05-P2-R4 base answer: two whole invokes and five `parameter` tags with no `invoke`.
        // The two whole calls run; the rest cannot run, and the harness says why instead of leaving
        // a turn that looks like the model chose to do nothing.
        let root = root("dsml-refusal");
        std::fs::write(root.join("a.txt"), "a\n").expect("write");
        std::fs::write(root.join("b.txt"), "b\n").expect("write");
        let permissions = Permissions::default();
        let mut approver = ScriptedApprover::new(&[]);
        // One whole invoke, then a bare parameter with no invoke: the two live faults in one text.
        let answer = concat!(
            "<｜DSML｜ invoke name=\"read\">\n",
            "<｜DSML｜ parameter name=\"path\" string=\"true\">a.txt</｜DSML｜ parameter>\n",
            "</｜DSML｜ invoke>\n",
            "<｜DSML｜ parameter name=\"path\" string=\"true\">b.txt</｜DSML｜ parameter>\n",
            "</｜DSML｜ calls>",
        );
        // The request names no file, so the unbacked-claim guard has nothing to push back on: the
        // second answer ends the turn.
        let model = Scripted::new(&[answer, "готово"]);
        let mut agent = agent(&model, &permissions, &mut approver, root);

        let mut notes: Vec<String> = Vec::new();
        let outcome = agent
            .run("система", "сделай работу", |event| {
                if let Event::Note(note) = event {
                    notes.push(note.clone());
                }
            })
            .expect("turn");

        assert_eq!(
            outcome.steps.len(),
            1,
            "выполнен только целый invoke: {:?}",
            outcome.steps
        );
        assert_eq!(outcome.final_text, "готово");
        assert!(
            notes
                .iter()
                .any(|note| note.contains("ошибка разбора DSML") && note.contains("вне invoke")),
            "потеря названа в трейсе: {notes:?}"
        );
    }

    #[test]
    fn a_recovered_dsml_arguments_call_runs_without_a_refusal_note() {
        // The editor-inv answer of W05-P2-R4: one mangled `arguments` tag, recovered. It must run,
        // and the trace must not carry a refusal it did not make.
        const MANGLED: &str = include_str!(
            "../tests/fixtures/m9d-w05-param/editor-inv-answer-2-malformed-arguments.txt"
        );
        let root = root("dsml-arguments");
        std::fs::create_dir_all(root.join("rollouts")).expect("dirs");
        std::fs::write(root.join("rollouts/001.md"), "x\n").expect("write");
        let permissions = Permissions {
            allow: vec!["read:*".into()],
            deny: vec![],
        };
        let mut approver = ScriptedApprover::new(&[]);
        let model = Scripted::new(&[MANGLED, "готово"]);
        let mut agent = agent(&model, &permissions, &mut approver, root);

        let mut notes: Vec<String> = Vec::new();
        let outcome = agent
            .run("система", "сделай работу", |event| {
                if let Event::Note(note) = event {
                    notes.push(note.clone());
                }
            })
            .expect("turn");

        assert_eq!(
            outcome.steps.len(),
            1,
            "восстановленный вызов должен выполниться: {:?}",
            outcome.steps
        );
        assert!(outcome.steps[0].ran, "{:?}", outcome.steps[0]);
        assert_eq!(outcome.touched, vec!["rollouts/001.md".to_string()]);
        assert!(
            !notes
                .iter()
                .any(|note| note.contains("ошибка разбора DSML")),
            "лишняя ошибка разбора: {notes:?}"
        );
    }

    #[test]
    fn an_answer_about_a_file_nobody_read_is_sent_back_to_read_it() {
        // The live case: 617-line file, answer "34 строки", no steps at all.
        let root = root("guard");
        std::fs::write(root.join("big.txt"), "строка\n".repeat(617)).expect("write");
        let permissions = Permissions::default();
        let mut approver = ScriptedApprover::new(&[true, true]);
        let model = Scripted::new(&[
            "В `big.txt` 34 строки, включая пустые.",
            "```tool\n{\"name\": \"read\", \"arguments\": {\"path\": \"big.txt\"}}\n```",
            "В `big.txt` 617 строк.",
        ]);
        let mut agent = agent(&model, &permissions, &mut approver, root.clone());

        let mut notes: Vec<String> = Vec::new();
        let outcome = agent
            .run(
                "система",
                "Прочитай big.txt и скажи, сколько в нём строк.",
                |event| {
                    if let Event::Note(note) = event {
                        notes.push(note.clone());
                    }
                },
            )
            .expect("turn");

        assert_eq!(outcome.final_text, "В `big.txt` 617 строк.");
        assert!(
            notes
                .iter()
                .any(|note| note.contains("проверка на выдумку")),
            "лента говорит, что ответ не приняли: {notes:?}"
        );
        assert_eq!(
            outcome.steps.len(),
            1,
            "прочитать пришлось один раз: {:?}",
            outcome.steps
        );
        assert_eq!(outcome.touched, vec!["big.txt".to_string()]);
        let asked = model.seen.borrow();
        assert_eq!(
            asked.len(),
            3,
            "три запроса к модели: ответ, нагоняй, ответ"
        );
        let last = asked.last().expect("last request");
        assert!(
            last.iter()
                .any(|message| message.content.contains("не открывал")),
            "модели сказано, что читать: {:?}",
            last.last()
        );
        // "Прочитай" alone was not enough: a live run answered a made-up number, was nudged to
        // read, and replied that it had no read tool — only an image generator. The nudge shows the
        // call it asks for, in the protocol the harness actually speaks.
        let nudge = last
            .iter()
            .find(|message| message.content.contains("не открывал"))
            .expect("нагоняй");
        // The JSON is written compactly and key order is not ours to promise, so the check is on
        // the parts that matter: a tool fence, the tool named read, and the path inside it.
        let compact: String = nudge
            .content
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        // The key has to be the one the parser reads: a nudge showing `tool` taught a call that was
        // silently dropped, and the run looked like it had done nothing.
        assert!(
            compact.contains("```tool")
                && compact.contains("\"name\":\"read\"")
                && compact.contains("\"path\":\"big.txt\""),
            "нагоняй показывает форму вызова: {}",
            nudge.content
        );
    }

    #[test]
    fn an_answer_about_a_file_it_did_read_is_accepted_at_once() {
        let root = root("guard-read");
        std::fs::write(root.join("big.txt"), "строка\n".repeat(617)).expect("write");
        let permissions = Permissions::default();
        let mut approver = ScriptedApprover::new(&[true]);
        let model = Scripted::new(&[
            "```tool\n{\"name\": \"read\", \"arguments\": {\"path\": \"big.txt\"}}\n```",
            "В `big.txt` 617 строк.",
        ]);
        let mut agent = agent(&model, &permissions, &mut approver, root);

        let mut notes: Vec<String> = Vec::new();
        let outcome = agent
            .run(
                "система",
                "Прочитай big.txt и скажи, сколько в нём строк.",
                |event| {
                    if let Event::Note(note) = event {
                        notes.push(note.clone());
                    }
                },
            )
            .expect("turn");

        assert_eq!(outcome.final_text, "В `big.txt` 617 строк.");
        assert!(
            !notes
                .iter()
                .any(|note| note.contains("проверка на выдумку")),
            "придирок нет: {notes:?}"
        );
    }

    #[test]
    fn an_answer_without_file_names_is_never_stopped_by_the_guard() {
        let root = root("guard-plain");
        let permissions = Permissions::default();
        let mut approver = ScriptedApprover::new(&[]);
        let model = Scripted::new(&["Два плюс два — четыре."]);
        let mut agent = agent(&model, &permissions, &mut approver, root);

        let outcome = agent
            .run("система", "сколько будет 2+2?", |_| {})
            .expect("turn");
        assert_eq!(outcome.final_text, "Два плюс два — четыре.");
    }

    #[test]
    fn a_plain_answer_ends_the_loop_without_a_tool() {
        let model = Scripted::new(&["Просто ответ."]);
        let permissions = Permissions::default();
        let mut approver = ScriptedApprover::new(&[]);
        let outcome = agent(&model, &permissions, &mut approver, root("plain"))
            .run("system", "request", |_| {})
            .expect("run");
        assert_eq!(outcome.final_text, "Просто ответ.");
        assert!(outcome.steps.is_empty());
    }

    #[test]
    fn a_truncated_answer_is_continued_and_the_second_answer_is_final() {
        // The live defect: 4096 completion tokens, answer cut mid-block, prefix accepted as the
        // final text. A `length` answer must be continued, and the second answer is the answer.
        let model = ScriptedReasons::new(&[
            ("начало ответа, оборванное на полуслове", Some("length")),
            ("продолжение и конец", Some("stop")),
        ]);
        let permissions = Permissions::default();
        let mut approver = ScriptedApprover::new(&[]);
        let outcome = agent(
            &model,
            &permissions,
            &mut approver,
            root("truncated-refill"),
        )
        .run("system", "ответь", |_| {})
        .expect("turn");

        assert_eq!(outcome.final_text, "продолжение и конец");
        assert_eq!(
            outcome.answers,
            vec!["продолжение и конец".to_string()],
            "оборванный текст не становится ответом: {:?}",
            outcome.answers
        );
        let seen = model.seen.borrow();
        assert_eq!(seen.len(), 2, "один запрос на продолжение: {seen:?}");
        let second = seen.last().expect("второй запрос");
        assert!(
            second.iter().any(|message| message.role == "assistant"
                && message.content.contains("оборванное на полуслове")),
            "оборванный текст остаётся в разговоре как ответ модели: {second:?}"
        );
        assert!(
            second.iter().any(|message| message.role == "user"
                && message.content.contains("finish_reason=length")
                && message.content.contains("Продолжи с места обрыва")),
            "модели сказано, что делать: {second:?}"
        );
    }

    #[test]
    fn a_model_that_always_truncates_fails_the_step_and_never_gets_its_prefix_accepted() {
        // Two continuations, then the step fails. The point is that there is no third answer and
        // the cut text did not silently become the result.
        let model = ScriptedReasons::new(&[
            ("обрывок один", Some("length")),
            ("обрывок два", Some("length")),
            ("обрывок три", Some("length")),
        ]);
        let permissions = Permissions::default();
        let mut approver = ScriptedApprover::new(&[]);
        let error = agent(
            &model,
            &permissions,
            &mut approver,
            root("truncated-always"),
        )
        .run("system", "ответь", |_| {})
        .expect_err("ответ не должен считаться финальным");

        assert!(
            error.contains("finish_reason=length") && error.contains("оборван"),
            "ошибка называет обрезку: {error}"
        );
        assert_eq!(
            model.seen.borrow().len(),
            MAX_CONTINUATIONS + 1,
            "продолжений ровно {MAX_CONTINUATIONS}"
        );
    }

    #[test]
    fn an_empty_length_answer_stops_without_a_second_request() {
        // W07: 200 OK, `finish_reason=length`, every completion token in reasoning, `content`
        // empty. There is no prefix to continue, so the loop must stop after one request.
        let model = ScriptedReasons::new(&[("", Some("length"))]);
        let permissions = Permissions::default();
        let mut approver = ScriptedApprover::new(&[]);
        let error = agent(&model, &permissions, &mut approver, root("empty-length"))
            .run("system", "ответь", |_| {})
            .expect_err("пустой ответ не должен считаться ответом");

        assert!(
            error.contains("finish_reason=length") && error.contains("повторная отправка"),
            "ошибка называет пустой length и отказ от повтора: {error}"
        );
        assert_eq!(
            model.seen.borrow().len(),
            1,
            "ровно одна отправка, без продолжения"
        );
    }

    #[test]
    fn a_truncated_tool_block_is_not_executed_and_stops_without_a_second_request() {
        // The JSON object is complete but its fence is not: the answer was cut inside the call.
        // The write must not run, and the loop must not ask for a continuation.
        let model = ScriptedReasons::new(&[(
            "Начинаю.\n\n```tool\n{\"name\":\"write\",\"arguments\":{\"path\":\"a.txt\",\"content\":\"hi\"}\n",
            Some("length"),
        )]);
        let permissions = Permissions {
            allow: vec!["write:*".into()],
            deny: vec![],
        };
        let mut approver = ScriptedApprover::new(&[]);
        let dir = root("truncated-tool");
        let error = agent(&model, &permissions, &mut approver, dir.clone())
            .run("system", "запиши", |_| {})
            .expect_err("оборванный блок не должен становиться ответом");

        assert!(
            error.contains("оборван") && error.contains("повторная отправка"),
            "ошибка называет обрыв и отказ от повтора: {error}"
        );
        assert!(
            !dir.join("a.txt").exists(),
            "неполный вызов не должен был выполниться"
        );
        assert_eq!(model.seen.borrow().len(), 1, "без повторной отправки");
    }

    #[test]
    fn a_truncated_block_under_stop_also_stops() {
        let model = ScriptedReasons::new(&[(
            "```tool\n{\"name\":\"write\",\"arguments\":{\"path\":\"b.txt\",\"content\":\"hi\"}}",
            Some("stop"),
        )]);
        let permissions = Permissions {
            allow: vec!["write:*".into()],
            deny: vec![],
        };
        let mut approver = ScriptedApprover::new(&[]);
        let dir = root("truncated-stop");
        let error = agent(&model, &permissions, &mut approver, dir.clone())
            .run("system", "запиши", |_| {})
            .expect_err("оборванный блок не должен становиться ответом");
        assert!(error.contains("оборван"), "{error}");
        assert!(!dir.join("b.txt").exists());
        assert_eq!(model.seen.borrow().len(), 1);
    }

    #[test]
    fn a_tool_result_comes_back_to_the_model() {
        let model = Scripted::new(&[
            "```tool\n{\"name\":\"write\",\"arguments\":{\"path\":\"a.txt\",\"content\":\"hi\"}}\n```",
            "Записал.",
        ]);
        let permissions = Permissions {
            allow: vec!["write:*".into()],
            deny: vec![],
        };
        let mut approver = ScriptedApprover::new(&[]);
        let dir = root("round-trip");
        let outcome = agent(&model, &permissions, &mut approver, dir.clone())
            .run("system", "запиши", |_| {})
            .expect("run");

        assert_eq!(outcome.steps.len(), 1);
        assert!(outcome.steps[0].ran);
        assert_eq!(outcome.final_text, "Записал.");
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).expect("file"),
            "hi"
        );

        let seen = model.seen.borrow();
        let last = seen.last().expect("second call");
        assert!(
            last.last()
                .expect("last message")
                .content
                .contains("Tool result (write)")
        );
    }

    #[test]
    fn a_denied_tool_does_not_run_and_the_model_is_told() {
        let model = Scripted::new(&[
            "```tool\n{\"name\":\"bash\",\"arguments\":{\"command\":\"rm -rf /\"}}\n```",
            "Понял, не буду.",
        ]);
        let permissions = Permissions {
            allow: vec![],
            deny: vec!["bash:rm -rf *".into()],
        };
        let mut approver = ScriptedApprover::new(&[true]);
        let outcome = agent(&model, &permissions, &mut approver, root("denied"))
            .run("system", "снеси", |_| {})
            .expect("run");

        assert_eq!(outcome.steps[0].verdict, Verdict::Deny);
        assert!(!outcome.steps[0].ran);
        let seen = model.seen.borrow();
        let last = seen.last().expect("second call");
        assert!(
            last.last()
                .expect("last message")
                .content
                .contains("denied")
        );
    }

    #[test]
    fn an_unruled_tool_asks_and_obeys_the_answer() {
        let model = Scripted::new(&[
            "```tool\n{\"name\":\"bash\",\"arguments\":{\"command\":\"touch x\"}}\n```",
            "Ладно.",
        ]);
        let permissions = Permissions::default();
        let mut approver = ScriptedApprover::new(&[false]);
        let outcome = agent(&model, &permissions, &mut approver, root("ask-no"))
            .run("system", "тронь", |_| {})
            .expect("run");
        assert_eq!(outcome.steps[0].verdict, Verdict::Ask);
        assert!(!outcome.steps[0].ran);
    }

    #[test]
    fn an_answer_asking_for_more_tools_than_the_cap_runs_the_first_few_and_says_so() {
        let block = |path: &str| {
            let fence = "`".repeat(3);
            format!(
                "{fence}tool\n{{\"name\":\"read\",\"arguments\":{{\"path\":\"{path}\"}}}}\n{fence}\n"
            )
        };
        // Two more than the cap, so the truncation is exercised whatever the cap is.
        let names: Vec<String> = (0..MAX_CALLS_PER_ANSWER + 2)
            .map(|index| format!("{index}.txt"))
            .collect();
        let answer: String = names.iter().map(|path| block(path)).collect();
        let model = Scripted::new(&[&answer, "готово"]);
        let permissions = Permissions {
            allow: vec!["read:*".into()],
            deny: vec![],
        };
        let mut approver = ScriptedApprover::new(&[]);
        let dir = root("many-blocks");
        for name in &names {
            std::fs::write(dir.join(name), "x").expect("seed");
        }
        let outcome = agent(&model, &permissions, &mut approver, dir)
            .run("system", "прочти всё", |_| {})
            .expect("run");

        assert_eq!(outcome.steps.len(), MAX_CALLS_PER_ANSWER);
        let seen = model.seen.borrow();
        let last = seen.last().expect("second request");
        let reply = last.last().expect("reply message");
        assert!(
            reply
                .content
                .contains(&format!("carried {} tool blocks", MAX_CALLS_PER_ANSWER + 2)),
            "{}",
            reply.content
        );
    }

    #[test]
    fn an_interrupted_stream_ends_the_turn_and_keeps_the_partial_answer() {
        struct Stopped;
        impl Model for Stopped {
            fn chat(&self, _messages: &[Message]) -> Result<String, String> {
                panic!("обычный запрос не должен запускаться после прерывания");
            }
            fn chat_streaming(
                &self,
                _messages: &[Message],
                on_delta: &mut dyn FnMut(&str),
                _cancel: &dyn Fn() -> bool,
            ) -> Result<String, StreamError> {
                on_delta("начал отвечать");
                Err(StreamError::Interrupted("начал отвечать".to_string()))
            }
        }

        let permissions = Permissions::default();
        let mut approver = RefuseAll;
        let mut agent = Agent {
            model: &Stopped,
            permissions: &permissions,
            grants: Permissions::default(),
            approver: &mut approver,
            context: ToolContext {
                root: std::path::PathBuf::from("."),
                harness_root: std::path::PathBuf::from(".harness"),
                sub_agents_dir: "sub_agents".to_string(),
                evidence_dir: None,
                bash_timeout: crate::tools::DEFAULT_BASH_TIMEOUT,
                cancel: None,
                confine: false,
                blocked_env: Vec::new(),
                evidence: Default::default(),
            },
            max_steps: 4,
            cancel: None,
            depth: 0,
            max_depth: DEFAULT_MAX_DEPTH,
            allowed_tools: None,
            context_policy: None,
            tree: Tree::default(),
            editable: None,
        };

        let outcome = agent.run("система", "вопрос", |_| {}).expect("turn");
        assert!(outcome.interrupted, "ход помечен прерванным");
        assert!(
            outcome.final_text.contains("начал отвечать")
                && outcome.final_text.contains("[прервано]"),
            "недописанный ответ сохраняется: {}",
            outcome.final_text
        );
    }

    #[test]
    fn a_streamed_answer_reaches_the_window_piece_by_piece() {
        let permissions = Permissions {
            allow: vec![],
            deny: vec![],
        };
        let mut approver = ScriptedApprover::new(&[]);
        let harness_root = root("streaming");
        let mut agent = Agent {
            model: &Streaming,
            permissions: &permissions,
            grants: Permissions::default(),
            approver: &mut approver,
            context: ToolContext {
                root: harness_root.clone(),
                harness_root: harness_root.join(".harness"),
                sub_agents_dir: "sub_agents".to_string(),
                evidence_dir: None,
                bash_timeout: crate::tools::DEFAULT_BASH_TIMEOUT,
                cancel: None,
                confine: false,
                blocked_env: Vec::new(),
                evidence: Default::default(),
            },
            max_steps: 3,
            cancel: None,
            depth: 0,
            max_depth: DEFAULT_MAX_DEPTH,
            allowed_tools: None,
            context_policy: None,
            tree: Tree::default(),
            editable: None,
        };

        let mut events = Vec::new();
        let outcome = agent
            .run("system", "поздоровайся", |event| {
                events.push(event.clone())
            })
            .expect("run");

        assert_eq!(outcome.final_text, "привет");
        let deltas: Vec<String> = events
            .iter()
            .filter_map(|event| match event {
                Event::Delta(piece) => Some(piece.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(deltas, vec!["при", "вет"]);
    }

    #[test]
    fn a_model_that_cannot_stream_is_asked_the_plain_way_and_says_why() {
        let model = Scripted::new(&["готово"]);
        let permissions = Permissions {
            allow: vec![],
            deny: vec![],
        };
        let mut approver = ScriptedApprover::new(&[]);
        let mut agent = agent(&model, &permissions, &mut approver, root("no-stream"));

        let mut events = Vec::new();
        let outcome = agent
            .run("system", "скажи", |event| events.push(event.clone()))
            .expect("run");

        assert_eq!(outcome.final_text, "готово");
        let notes: Vec<String> = events
            .iter()
            .filter_map(|event| match event {
                Event::Note(note) => Some(note.clone()),
                _ => None,
            })
            .collect();
        assert!(
            notes.iter().any(|note| note.contains("поток недоступен")),
            "{notes:?}"
        );
    }

    #[test]
    fn a_long_turn_folds_the_middle_and_says_so() {
        let blocks: Vec<String> = (0..6)
            .map(|index| {
                let fence = "`".repeat(3);
                format!(
                    "{fence}tool\n{{\"name\":\"read\",\"arguments\":{{\"path\":\"f{index}.txt\"}}}}\n{fence}"
                )
            })
            .collect();
        let mut answers: Vec<&str> = blocks.iter().map(String::as_str).collect();
        answers.push("готово");
        let model = Scripted::new(&answers);
        let permissions = Permissions {
            allow: vec!["read:*".into()],
            deny: vec![],
        };
        let mut approver = ScriptedApprover::new(&[]);
        let dir = root("folding");
        for index in 0..6 {
            std::fs::write(dir.join(format!("f{index}.txt")), "x").expect("seed");
        }

        let mut agent = agent(&model, &permissions, &mut approver, dir);
        agent.max_steps = 8;
        agent.context_policy = Some(context::Policy {
            budget_tokens: 40,
            keep_recent: 2,
            digest_share: 0.9,
        });

        let mut events = Vec::new();
        let outcome = agent
            .run("system", "прочти всё", |event| {
                events.push(event.clone())
            })
            .expect("run");
        assert_eq!(outcome.final_text, "готово");

        let folded = events
            .iter()
            .filter(|event| matches!(event, Event::Compacted { .. }))
            .count();
        assert!(folded > 0, "сжатие не случилось: {events:?}");

        let seen = model.seen.borrow();
        let last = seen.last().expect("last request");
        assert_eq!(
            last[0].content, "system",
            "системное сообщение должно остаться"
        );
        assert_eq!(last[1].content, "прочти всё", "запрос должен остаться");
        assert!(
            last[2].content.contains("Сводка предыдущих шагов"),
            "{}",
            last[2].content
        );
    }

    #[test]
    fn the_step_cap_ends_a_loop_that_never_converges() {
        let answer = "```tool\n{\"name\":\"read\",\"arguments\":{\"path\":\"a.txt\"}}\n```";
        let answers: Vec<&str> = vec![answer; 5];
        let model = Scripted::new(&answers);
        let permissions = Permissions {
            allow: vec!["read:*".into()],
            deny: vec![],
        };
        let mut approver = ScriptedApprover::new(&[]);
        let dir = root("cap");
        std::fs::write(dir.join("a.txt"), "x").expect("seed");
        let outcome = agent(&model, &permissions, &mut approver, dir)
            .run("system", "крутись", |_| {})
            .expect("run");
        assert!(outcome.hit_cap);
        assert_eq!(outcome.steps.len(), 5);
        assert!(outcome.final_text.contains("without a final answer"));
    }

    #[test]
    fn a_subagent_runs_in_its_own_context_and_only_the_report_returns() {
        let model = Scripted::new(&[
            "```tool\n{\"name\":\"task\",\"arguments\":{\"name\":\"reviewer\",\"task\":\"проверь дифф\"}}\n```",
            "Нашёл одну проблему.",
            "Отчёт ревьюера: одна проблема.",
        ]);
        let permissions = Permissions {
            allow: vec!["task:*".into()],
            deny: vec![],
        };
        let mut approver = ScriptedApprover::new(&[]);
        let outcome = agent(
            &model,
            &permissions,
            &mut approver,
            role_root("subagent", "read"),
        )
        .run("system", "сделай ревью", |_| {})
        .expect("run");

        assert_eq!(outcome.steps.len(), 1);
        assert!(outcome.steps[0].ran, "{:?}", outcome.steps[0]);
        assert_eq!(outcome.steps[0].output, "Нашёл одну проблему.");
        assert_eq!(outcome.final_text, "Отчёт ревьюера: одна проблема.");

        let seen = model.seen.borrow();
        // Second call is the subagent's: it gets the role body, not the session's system prompt —
        // plus the tool protocol, which nothing else in its context would tell it.
        let nested = &seen[1];
        assert!(
            nested[0].content.starts_with("# reviewer\n\nТы ревьюер."),
            "тело роли первым: {}",
            nested[0].content
        );
        assert!(
            nested[0].content.contains("# Инструменты"),
            "субагент знает протокол инструментов: {}",
            nested[0].content
        );
        assert!(
            !nested[0].content.contains("системный промпт харнесса"),
            "промпт сессии не подмешивается: {}",
            nested[0].content
        );
        assert_eq!(nested[1].content, "проверь дифф");
        // Third call is the parent again, with the report as a tool result.
        let parent = &seen[2];
        assert!(
            parent
                .last()
                .expect("last")
                .content
                .contains("Tool result (task):\nНашёл одну проблему."),
            "{:?}",
            parent.last()
        );
    }

    #[test]
    fn a_subagent_may_not_use_a_tool_its_role_does_not_list() {
        let model = Scripted::new(&[
            "```tool\n{\"name\":\"task\",\"arguments\":{\"name\":\"reviewer\",\"task\":\"проверь\"}}\n```",
            "```tool\n{\"name\":\"bash\",\"arguments\":{\"command\":\"ls\"}}\n```",
            "Ладно, без bash.",
            "Готово.",
        ]);
        let permissions = Permissions {
            allow: vec!["task:*".into(), "bash:*".into()],
            deny: vec![],
        };
        let mut approver = ScriptedApprover::new(&[]);
        let outcome = agent(
            &model,
            &permissions,
            &mut approver,
            role_root("role-tools", "read"),
        )
        .run("system", "проверь", |_| {})
        .expect("run");

        assert!(outcome.steps[0].ran);
        let seen = model.seen.borrow();
        let after_bash = &seen[2];
        assert!(
            after_bash
                .last()
                .expect("last")
                .content
                .contains("not allowed in this role"),
            "{:?}",
            after_bash.last()
        );
    }

    #[test]
    fn a_subagent_reads_the_role_from_the_turn_tree_not_from_disk() {
        // One version per turn: if the role were re-read from disk mid-turn, the session and its
        // subagent could work with two different harnesses and nothing would say so.
        let model = Scripted::new(&[
            "```tool\n{\"name\":\"task\",\"arguments\":{\"name\":\"reviewer\",\"task\":\"проверь\"}}\n```",
            "Отчёт.",
            "Готово.",
        ]);
        let permissions = Permissions {
            allow: vec!["task:*".into()],
            deny: vec![],
        };
        let mut approver = ScriptedApprover::new(&[]);
        let root = role_root("subagent-tree", "read");
        let mut agent = agent(&model, &permissions, &mut approver, root);
        // The tree this turn works with differs from what is on disk.
        agent
            .tree
            .insert(
                "sub_agents/reviewer/AGENT.md",
                "---\nmode: subagent\ndescription: Ревью диффа\ntools: read\n---\n\n# reviewer\n\nТы ревьюер из дерева.\n",
            )
            .expect("insert");

        agent.run("system", "сделай ревью", |_| {}).expect("run");

        let seen = model.seen.borrow();
        let nested = &seen[1];
        assert!(
            nested[0].content.contains("Ты ревьюер из дерева."),
            "роль берётся из версии хода: {}",
            nested[0].content
        );
        assert!(!nested[0].content.contains("Ты ревьюер.\n"), "и не с диска");
    }

    #[test]
    fn a_subagent_cannot_spawn_a_subagent() {
        let model = Scripted::new(&[
            "```tool\n{\"name\":\"task\",\"arguments\":{\"name\":\"reviewer\",\"task\":\"проверь\"}}\n```",
            "```tool\n{\"name\":\"task\",\"arguments\":{\"name\":\"reviewer\",\"task\":\"ещё\"}}\n```",
            "Сам справлюсь.",
            "Итог.",
        ]);
        let permissions = Permissions {
            allow: vec!["task:*".into()],
            deny: vec![],
        };
        let mut approver = ScriptedApprover::new(&[]);
        let outcome = agent(
            &model,
            &permissions,
            &mut approver,
            role_root("depth", "task"),
        )
        .run("system", "проверь", |_| {})
        .expect("run");

        assert!(outcome.steps[0].ran);
        let seen = model.seen.borrow();
        let refusal = &seen[2].last().expect("last").content;
        assert!(refusal.contains("cannot spawn subagents"), "{refusal}");
    }

    #[test]
    fn a_missing_role_is_reported_as_a_failed_step_not_a_crash() {
        let model = Scripted::new(&[
            "```tool\n{\"name\":\"task\",\"arguments\":{\"name\":\"ghost\",\"task\":\"проверь\"}}\n```",
            "Понял, роли нет.",
        ]);
        let permissions = Permissions {
            allow: vec!["task:*".into()],
            deny: vec![],
        };
        let mut approver = ScriptedApprover::new(&[]);
        let outcome = agent(
            &model,
            &permissions,
            &mut approver,
            role_root("no-role", "read"),
        )
        .run("system", "проверь", |_| {})
        .expect("run");

        assert!(!outcome.steps[0].ran);
        assert!(
            outcome.steps[0]
                .output
                .contains("sub_agents/ghost/AGENT.md"),
            "{:?}",
            outcome.steps[0]
        );
    }
}
