//! The four tools, and the protocol the model uses to ask for them.
//!
//! The protocol is text: one fenced `tool` block per answer. That keeps the harness usable on any
//! OpenAI-compatible endpoint, including ones without function calling, and makes the whole path
//! testable without a network. DeepSeek's DSML XML is read too: a live pilot showed the model
//! answering in that shape while every block was silently dropped as prose.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::memory::Record;
use crate::tree::normalize_rel;

/// What a tool needs to know about the repository it runs in.
#[derive(Debug, Clone)]
pub struct ToolContext {
    pub root: PathBuf,
    pub harness_root: PathBuf,
    /// Where subagent roles live, from the manifest.
    pub sub_agents_dir: String,
    /// The run directory, when evidence is being recorded.
    pub evidence_dir: Option<PathBuf>,
    /// A command that outlives this is killed: a hung command must not hang the session.
    pub bash_timeout: Duration,
    /// Set when the human pressed Esc: a running command is killed instead of waited out.
    pub cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// A run that must stay inside `root` — a candidate copy. The tool refuses a shell line that
    /// names a path outside it or changes directory. This is a boundary of the tool, not a sandbox:
    /// `sh` still runs as this user, so the spec says so instead of promising isolation.
    pub confine: bool,
    /// Environment variable names whose values must not reach a `bash` child. The provider key is
    /// the default: a tool process has no business holding the credential the harness calls the
    /// model with, and an `echo $HARNESS_API_KEY` must print nothing in a journal or an answer.
    /// Only names are stored here; the values stay in the provider.
    pub blocked_env: Vec<String>,
    /// D4 evidence: the per-run change tracker and the credential values it must redact. It is
    /// shared by clones, so a nested subagent's `write` belongs to the same run.
    pub evidence: crate::changes::Evidence,
}

/// The provider credential names a tool shell must not inherit.
///
/// The manifest may point the key at a custom variable; the default name is always hidden too, so
/// a misconfigured extra variable is not a second way to leak.
pub fn blocked_env_names(manifest: &crate::manifest::Manifest) -> Vec<String> {
    let mut names = vec![crate::provider::API_KEY_ENV.to_string()];
    if let Some(custom) = manifest
        .provider
        .as_ref()
        .and_then(|provider| provider.api_key_env.clone())
        && !names.contains(&custom)
    {
        names.push(custom);
    }
    names
}

impl ToolContext {
    pub fn new(root: impl Into<PathBuf>) -> ToolContext {
        let root = root.into();
        ToolContext {
            harness_root: root.join(".harness"),
            root,
            sub_agents_dir: "sub_agents".to_string(),
            evidence_dir: None,
            bash_timeout: DEFAULT_BASH_TIMEOUT,
            cancel: None,
            confine: false,
            blocked_env: vec![crate::provider::API_KEY_ENV.to_string()],
            evidence: crate::changes::Evidence::default(),
        }
    }
}

/// A hung command must not block the session for more than a minute by default.
pub const DEFAULT_BASH_TIMEOUT: Duration = Duration::from_secs(60);

/// Output longer than this is cut: the model needs the shape of the result, not the whole log.
pub const MAX_OUTPUT_CHARS: usize = 20_000;

/// How much of a command's output the record keeps. Far above the prompt limit — the evidence is
/// read by a person the next morning, not by a model in a hurry — and still bounded, because a
/// command that prints a gigabyte should not take the process with it.
pub const EVIDENCE_MAX_CHARS: usize = 1_000_000;

/// The fence the model writes around a tool request.
pub const FENCE: &str = "tool";

/// Every tool name the harness knows. Roles may use a subset; validation refuses others.
pub const NAMES: [&str; 7] = [
    "read", "write", "edit", "bash", "remember", "recall", "task",
];

/// A tool the model asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub name: String,
    pub arguments: Value,
}

/// One-line summary of a call, for the terminal and the transcript.
impl ToolCall {
    pub fn summary(&self) -> String {
        match self.name.as_str() {
            "read" => format!("read {}", self.arg("path").unwrap_or("?")),
            "write" => format!("write {}", self.arg("path").unwrap_or("?")),
            "edit" => format!("edit {}", self.arg("path").unwrap_or("?")),
            "bash" => format!("bash {}", self.arg("command").unwrap_or("?")),
            "recall" => {
                let query = self.arg("query").unwrap_or("?");
                let short: String = query.chars().take(60).collect();
                format!("recall: {short}")
            }
            "remember" => {
                let layer = self.arg("layer").unwrap_or("?");
                let text = self.arg("text").unwrap_or("");
                let first = text.lines().next().unwrap_or("").trim();
                let short: String = first.chars().take(60).collect();
                format!("remember {layer}: {short}")
            }
            "task" => {
                let role = self.arg("name").unwrap_or("?");
                let text = self.arg("task").unwrap_or("");
                let first = text.lines().next().unwrap_or("").trim();
                let short: String = first.chars().take(60).collect();
                format!("task {role}: {short}")
            }
            other => format!("{other} {}", self.arguments),
        }
    }

    /// The argument permissions are matched against: a path for file tools, the command for bash.
    pub fn argument(&self) -> String {
        match self.name.as_str() {
            "bash" => self.arg("command").unwrap_or_default().to_string(),
            "remember" => self.arg("layer").unwrap_or_default().to_string(),
            "recall" => self.arg("query").unwrap_or_default().to_string(),
            "task" => self.arg("name").unwrap_or_default().to_string(),
            _ => self.arg("path").unwrap_or_default().to_string(),
        }
    }

    pub fn arg(&self, key: &str) -> Option<&str> {
        self.arguments.get(key).and_then(Value::as_str)
    }
}

/// One structural defect the parser saw and refused to guess about.
///
/// The envelopes are forgiving on purpose: the provider mangles tags, and a call that is only
/// missing a close tag is still the call the model meant. That tolerance has a cost — an answer can
/// carry a call the parser cannot reconstruct, and dropping it silently makes a run look like the
/// model did nothing. Every such refusal is named here and written to the trace, so a lost call is
/// a recorded error and not an empty step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseIssue {
    /// A stable name, so a test does not read Russian prose to know which refusal happened.
    pub kind: ParseIssueKind,
    /// What exactly was seen, for the trace line.
    pub detail: String,
}

/// Why the parser refused a piece of an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseIssueKind {
    /// `parameter` tags with no `invoke` around them: the tool name is unknown, so nothing runs.
    OrphanParameter,
    /// An `invoke` whose parameters could not be read whole.
    UnreadableInvoke,
    /// An `arguments` parameter that did not carry a JSON object.
    UnreadableArguments,
    /// A DSML envelope that never closes: the answer was cut off.
    UnclosedBlock,
    /// A `tool`/`json` fence or a bare tool tag that never closes: the answer was cut off inside
    /// the call, so no part of it may be executed.
    UnclosedTool,
}

impl ParseIssue {
    fn new(kind: ParseIssueKind, detail: impl Into<String>) -> ParseIssue {
        ParseIssue {
            kind,
            detail: detail.into(),
        }
    }

    /// The line the trace records. Russian, because the trace is read by a person the next morning.
    pub fn line(&self) -> String {
        let what = match self.kind {
            ParseIssueKind::OrphanParameter => {
                "параметры без invoke: имя инструмента неизвестно, вызов не выполняется"
            }
            ParseIssueKind::UnreadableInvoke => "invoke не прочитан целиком: вызов не выполняется",
            ParseIssueKind::UnreadableArguments => {
                "parameter name=\"arguments\" не несёт JSON-объект"
            }
            ParseIssueKind::UnclosedBlock => "блок DSML не закрыт: ответ оборван",
            ParseIssueKind::UnclosedTool => {
                "блок инструмента не закрыт: ответ оборван, вызов не выполняется"
            }
        };
        let scope = match self.kind {
            ParseIssueKind::UnclosedTool => "ошибка разбора инструмента",
            _ => "ошибка разбора DSML",
        };
        format!("{scope}: {what} ({})", self.detail)
    }
}

/// Find the tool request in an answer. Anything the model says around the block is ignored; an
/// answer without a block is the final answer.
pub fn parse(answer: &str) -> Option<ToolCall> {
    parse_all(answer).into_iter().next()
}

/// Every tool request in an answer, in order, with an immediately repeated call collapsed into one.
///
/// Models do ask for several tools in one answer even when told to ask for one, and a degenerating
/// model repeats the same block dozens of times. Reading only the first block leaves the model
/// believing it did work it never did, and the turn goes in circles; reading all of them blindly
/// turns one bad answer into dozens of tool runs. Hence: keep the order, drop the repeats, and let
/// the caller cap the count.
pub fn parse_all(answer: &str) -> Vec<ToolCall> {
    parse_all_reported(answer).0
}

/// The same calls as [`parse_all`], plus every refusal the parser made on the way.
///
/// A caller that runs tools is the one that owes the trace an error: an answer whose call was
/// dropped must say so, or the turn reads as a model that chose to do nothing.
pub fn parse_all_reported(answer: &str) -> (Vec<ToolCall>, Vec<ParseIssue>) {
    let mut issues: Vec<ParseIssue> = Vec::new();
    let calls = parse_all_into(answer, &mut issues);
    // A degenerating model repeats the same broken block dozens of times; the trace needs the fact,
    // not a hundred copies of it.
    let mut unique: Vec<ParseIssue> = Vec::new();
    for issue in issues {
        if !unique.contains(&issue) {
            unique.push(issue);
        }
    }
    (calls, unique)
}

/// Does the answer end inside a tool block the parser could not close?
///
/// A cut-off call is not an answer with a typo: the bytes that would say what to run are missing.
/// The agent loop uses this before it executes anything, so a truncated `write` never writes a
/// half file and an empty `finish_reason=length` answer never becomes a result by accident.
pub fn truncated_tool_block(answer: &str) -> bool {
    parse_all_reported(answer).1.iter().any(|issue| {
        matches!(
            issue.kind,
            ParseIssueKind::UnclosedTool | ParseIssueKind::UnclosedBlock
        )
    })
}

/// The scan itself. `issues` collects the refusals the caller reports.
fn parse_all_into(answer: &str, issues: &mut Vec<ParseIssue>) -> Vec<ToolCall> {
    let mut calls: Vec<ToolCall> = Vec::new();
    let mut rest = answer;
    loop {
        let offset = answer.len() - rest.len();
        let line_start = offset == 0 || answer.as_bytes()[offset - 1] == b'\n';
        let fence = rest.find("```");
        let dsml = find_dsml_start(rest);
        let bare = find_bare_tool_start(rest, line_start);
        let candidates = [
            fence.map(|offset| (offset, Start::Fence)),
            dsml.map(|(offset, bar, shape)| (offset, Start::Dsml(bar, shape))),
            bare.map(|offset| (offset, Start::Bare)),
        ];
        let Some((start, kind)) = candidates.into_iter().flatten().min_by_key(|(at, _)| *at) else {
            break;
        };
        match kind {
            Start::Dsml(bar, shape) => {
                // A block that never closes is a truncated tail: it yields nothing, like a fence.
                let Some((block, consumed)) = parse_dsml_block(&rest[start..], bar, shape, issues)
                else {
                    issues.push(ParseIssue::new(
                        ParseIssueKind::UnclosedBlock,
                        "нет закрывающего </calls>",
                    ));
                    break;
                };
                for call in block {
                    if calls.last() != Some(&call) {
                        calls.push(call);
                    }
                }
                rest = &rest[start + consumed..];
                continue;
            }
            Start::Bare => {
                match bare_tool_body(&rest[start..]) {
                    BareBody::Json { json, consumed } => {
                        push_json_call(&mut calls, json);
                        rest = &rest[start + consumed..];
                    }
                    BareBody::Broken { consumed } => rest = &rest[start + consumed..],
                    BareBody::Truncated => {
                        issues.push(ParseIssue::new(
                            ParseIssueKind::UnclosedTool,
                            "JSON инструмента оборван",
                        ));
                        break;
                    }
                }
                continue;
            }
            Start::Fence => {}
        }
        let after_fence = &rest[start + 3..];
        let Some((label, body_and_rest)) = after_fence.split_once('\n') else {
            break;
        };
        let is_tool_fence = label.trim() == FENCE || label.trim() == "json";
        if is_tool_fence {
            match tool_fence_body(body_and_rest) {
                FencedBody::Json { json, consumed } => {
                    push_json_call(&mut calls, json);
                    rest = &body_and_rest[consumed..];
                }
                FencedBody::Prose { consumed } | FencedBody::Broken { consumed } => {
                    rest = &body_and_rest[consumed..]
                }
                FencedBody::Truncated => {
                    issues.push(ParseIssue::new(
                        ParseIssueKind::UnclosedTool,
                        "нет закрывающего ``` у блока инструмента",
                    ));
                    break;
                }
            }
            continue;
        }
        // A block that is not a tool request: skip it whole, so a ```tool marker inside a
        // ```text example is not mistaken for the start of a call.
        let Some(consumed) = skip_to_fence(body_and_rest) else {
            break;
        };
        rest = &body_and_rest[consumed..];
    }
    calls
}

/// Which envelope starts at the chosen offset.
enum Start {
    Fence,
    Dsml(&'static str, DsmlShape),
    Bare,
}

/// How a DSML block was opened.
///
/// A live pilot (P2-R2) wrote `invoke`/`parameter` tags and a closing `</calls>` with no opening
/// `calls` tag: the provider dropped the opening tag, not the calls.
#[derive(Clone, Copy)]
enum DsmlShape {
    /// The usual `<calls>` … `</calls>` block.
    Opened,
    /// A block that starts at the first `invoke` and ends at `</calls>`.
    Implied,
}

/// Read one JSON object into a call, collapsing an immediate repeat.
fn push_json_call(calls: &mut Vec<ToolCall>, json: &str) {
    if let Ok(value) = serde_json::from_str::<Value>(json)
        && let Some(call) = from_value(&value)
        && calls.last() != Some(&call)
    {
        calls.push(call);
    }
}

/// The two spellings of a bare tool tag: the full-width `｜tool` the provider emits between
/// answers, and the ASCII `|tool` spelling of the same tag.
const BARE_TOOL_BARS: [&str; 2] = ["\u{FF5C}tool", "|tool"];

/// Offset of the next bare `<tool` tag that starts a line, with nothing else before it.
///
/// The tag is only a candidate; `bare_tool_body` decides whether a whole call follows. A tag in
/// the middle of a text line is prose about the protocol, not a request, and is never read.
fn find_bare_tool_start(text: &str, at_line_start: bool) -> Option<usize> {
    for (offset, _) in text.match_indices('<') {
        let leading_ok = if offset == 0 {
            at_line_start
        } else {
            let line_start = text[..offset]
                .rfind('\n')
                .map(|index| index + 1)
                .unwrap_or(0);
            text[line_start..offset].trim().is_empty()
        };
        if !leading_ok {
            continue;
        }
        let after = &text[offset + 1..];
        if BARE_TOOL_BARS.iter().any(|bar| {
            after.strip_prefix(bar).is_some_and(|rest| {
                let rest = rest.trim_start_matches([' ', '\t']);
                rest.starts_with('\n') || rest.starts_with("\r\n") || rest.starts_with('{')
            })
        }) {
            return Some(offset);
        }
    }
    None
}

/// How a bare `<tool` body ends.
enum BareBody<'a> {
    /// One complete JSON object and how many bytes it and its tag took.
    Json { json: &'a str, consumed: usize },
    /// No complete object: broken JSON, a cut-off object, or prose where JSON was expected. No
    /// call and no partial arguments; scanning resumes at the first `{` that was tried, so a later
    /// envelope can still be read.
    Broken { consumed: usize },
    /// The tag has nothing complete after it: the answer was cut off, so nothing follows it.
    Truncated,
}

/// Parse a bare `<tool` tag that starts at the first byte of `text`.
///
/// The provider wrote the tag and one JSON object on the lines below it; the opening fence is
/// simply absent. A closing fence is optional. Anything else — broken JSON, a cut-off object, prose
/// after the object — fails closed: the object is only a call when it parses whole.
fn bare_tool_body(text: &str) -> BareBody<'_> {
    let Some(bar) = BARE_TOOL_BARS
        .iter()
        .find(|bar| text[1..].starts_with(**bar))
    else {
        return BareBody::Broken { consumed: 1 };
    };
    let open = bare_tag_end(text, bar);
    let body = &text[open..];
    let Some(open_brace) = body.find('{') else {
        return BareBody::Broken { consumed: open };
    };
    if !body[..open_brace].trim().is_empty() {
        return BareBody::Broken { consumed: open };
    }
    let json_start = open + open_brace;
    let Some(json_len) = json_object_end(&text[json_start..]) else {
        return BareBody::Truncated;
    };
    let json_end = json_start + json_len;
    let rest = &text[json_end..];
    let tail = rest.trim_start();
    // The object must stand alone: only whitespace, an optional closing fence line, then prose.
    if tail.is_empty() {
        return BareBody::Json {
            json: &text[json_start..json_end],
            consumed: json_end,
        };
    }
    let Some(after) = tail.strip_prefix("```") else {
        return BareBody::Broken {
            consumed: json_start,
        };
    };
    let line = after.split('\n').next().unwrap_or(after);
    if !line.trim().is_empty() {
        return BareBody::Broken {
            consumed: json_start,
        };
    }
    BareBody::Json {
        json: &text[json_start..json_end],
        consumed: json_end + (rest.len() - tail.len()) + 3 + line.len(),
    }
}

/// Bytes a bare tag occupies: `<`, the bar, the spaces after it, and the line break that ends it.
fn bare_tag_end(text: &str, bar: &str) -> usize {
    let after = &text[1 + bar.len()..];
    let spaces = after.len() - after.trim_start_matches([' ', '\t']).len();
    let after = &after[spaces..];
    let newline = if after.starts_with("\r\n") {
        2
    } else if after.starts_with('\n') {
        1
    } else {
        0
    };
    1 + bar.len() + spaces + newline
}

/// Bytes of a balanced top-level JSON object at the start of `text`, or `None` if it never closes.
///
/// String contents and escapes are skipped, so a `}` inside a `write` body does not end the object.
fn json_object_end(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, character) in text.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }
        match character {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(offset + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// How a `tool`/`json` fence body ends.
enum FencedBody<'a> {
    /// One complete JSON value and how many bytes the body plus its closing fence took.
    Json { json: &'a str, consumed: usize },
    /// A fence that carries no JSON: prose, as W04 showed models write. No call; scanning resumes
    /// after its closing fence.
    Prose { consumed: usize },
    /// A JSON body that never balances or is followed by junk. No call, and no partial arguments:
    /// scanning resumes after the first fence, as the old parser did.
    Broken { consumed: usize },
    /// No closing fence in the tail at all: the answer is cut off, so nothing after it is trusted.
    Truncated,
}

/// Bytes from the start of a body to just past its closing fence.
///
/// The closing fence is a line of ticks with no info string. A `text`/`python` block that shows a
/// ```tool example therefore ends at its own fence, not at the marker it quotes. A body that never
/// closes the way a fence should falls back to the first ticks, as the parser always did.
fn skip_to_fence(text: &str) -> Option<usize> {
    let mut line_start = 0usize;
    while let Some(newline) = text[line_start..].find('\n') {
        let line = text[line_start..line_start + newline].trim();
        let line_end = line_start + newline + 1;
        if line == "```" {
            return Some(line_end);
        }
        line_start = line_end;
    }
    text.find("```").map(|end| end + 3)
}

/// Find the end of a `tool`/`json` fence by the JSON it carries, not by the first ``` in it.
///
/// A model writes the text it is editing inside the JSON string of an `edit`/`write` call, and
/// that text can itself hold a ```tool marker. The block therefore ends at a complete top-level
/// JSON object followed by whitespace and the closing fence; ticks inside strings do not count.
fn tool_fence_body(text: &str) -> FencedBody<'_> {
    let prose = |text: &str| match skip_to_fence(text) {
        Some(consumed) => FencedBody::Prose { consumed },
        None => FencedBody::Truncated,
    };
    let Some(open) = text.find('{') else {
        return prose(text);
    };
    // A tool fence whose body does not open with JSON is prose, exactly as before: no call.
    if !text[..open].trim().is_empty() {
        return prose(text);
    }
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, character) in text[open..].char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }
        match character {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth > 0 {
                    continue;
                }
                let end = open + offset + 1;
                let rest = text[end..].trim_start();
                // The fence must stand alone on its line: JSON followed by more prose is not
                // the envelope the model wrote, and accepting it would run half an answer.
                let fence_tail = rest.strip_prefix("```").map(|after| {
                    let line = after.split('\n').next().unwrap_or(after);
                    (line.trim_end_matches('\r'), line.len())
                });
                match fence_tail {
                    Some((line, line_len)) if line.trim().is_empty() => {
                        let consumed = text.len() - rest.len() + 3 + line_len;
                        return FencedBody::Json {
                            json: &text[open..end],
                            consumed,
                        };
                    }
                    _ => {
                        return match text.find("```") {
                            Some(close) => FencedBody::Broken {
                                consumed: close + 3,
                            },
                            None => FencedBody::Truncated,
                        };
                    }
                }
            }
            _ => {}
        }
    }
    match text.find("```") {
        Some(close) => FencedBody::Broken {
            consumed: close + 3,
        },
        None => FencedBody::Truncated,
    }
}

/// The two spellings of the DSML bars: the full-width `｜DSML｜` the provider emits, and the ASCII
/// `|DSML|` variant. Both mean the same tag.
const DSML_BARS: [&str; 2] = ["\u{FF5C}DSML\u{FF5C}", "|DSML|"];

/// A tag read out of a DSML block: where it sits, which way it points, and its name and attributes.
struct DsmlTag<'a> {
    /// Byte offset of `<` from the start of the scanned text.
    offset: usize,
    /// Byte offset just past `>`.
    end: usize,
    closing: bool,
    name: &'a str,
    /// The raw text between the tag name and `>`.
    attrs: &'a str,
}

/// Offset of the next DSML block that can hold calls, with the bar spelling it uses and its shape.
///
/// The usual start is an opening `calls` tag. When the provider omits that tag but still writes a
/// closing `</calls>`, the block starts at the first `invoke` before that close: nothing else opens
/// a DSML body, so an `invoke` followed by a `</calls>` is a block with its opening tag lost. A
/// close with no `invoke` before it is prose, and the scan simply carries on.
fn find_dsml_start(text: &str) -> Option<(usize, &'static str, DsmlShape)> {
    // One pending first `invoke` per bar spelling: a close pairs only with an invoke of its own
    // spelling, so a mixed answer cannot borrow a start from the other bar.
    let mut first_invoke: [Option<usize>; DSML_BARS.len()] = [None; DSML_BARS.len()];
    for (offset, _) in text.match_indices('<') {
        for (index, bar) in DSML_BARS.iter().enumerate() {
            let Some(tag) = tag_at(&text[offset..], bar) else {
                continue;
            };
            if tag.closing {
                if tag.name == "calls"
                    && let Some(start) = first_invoke[index]
                {
                    return Some((start, bar, DsmlShape::Implied));
                }
                continue;
            }
            if tag.name == "calls" {
                return Some((offset, bar, DsmlShape::Opened));
            }
            if tag.name == "invoke" && first_invoke[index].is_none() {
                first_invoke[index] = Some(offset);
            }
        }
    }
    None
}

/// Read one `<...>` tag at the very start of `text`, if it is a DSML tag.
fn tag_at<'a>(text: &'a str, bar: &str) -> Option<DsmlTag<'a>> {
    let rest = text.strip_prefix('<')?;
    let (closing, rest) = match rest.strip_prefix('/') {
        Some(after_slash) => (true, after_slash),
        None => (false, rest),
    };
    let rest = rest.trim_start().strip_prefix(bar)?;
    let rest = rest.trim_start();
    let name_len = rest
        .find(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
        .unwrap_or(rest.len());
    if name_len == 0 {
        return None;
    }
    let name = &rest[..name_len];
    let rest = &rest[name_len..];
    // Attributes run to the closing `>`, which may sit inside a quoted value or a shell command.
    let mut quote: Option<char> = None;
    let mut close = None;
    for (index, character) in rest.char_indices() {
        match quote {
            Some(open) if character == open => quote = None,
            Some(_) => {}
            None => match character {
                '"' | '\'' => quote = Some(character),
                '>' => {
                    close = Some(index);
                    break;
                }
                _ => {}
            },
        }
    }
    let close = close?;
    Some(DsmlTag {
        offset: 0,
        end: text.len() - rest.len() + close + 1,
        closing,
        name,
        attrs: &rest[..close],
    })
}

/// The next tag named `name`, opening or closing as asked, anywhere after the start of `text`.
fn next_tag<'a>(text: &'a str, bar: &str, name: &str, closing: bool) -> Option<DsmlTag<'a>> {
    for (offset, _) in text.match_indices('<') {
        if let Some(mut tag) = tag_at(&text[offset..], bar)
            && tag.closing == closing
            && tag.name == name
        {
            tag.offset = offset;
            tag.end += offset;
            return Some(tag);
        }
    }
    None
}

/// `key="value"` (or `key='value'`) from a tag's raw attributes.
fn attr<'a>(attrs: &'a str, key: &str) -> Option<&'a str> {
    let mut rest = attrs;
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            return None;
        }
        let equals = rest.find('=')?;
        let name = rest[..equals].trim();
        let after = rest[equals + 1..].trim_start();
        let quote = after.chars().next()?;
        if quote != '"' && quote != '\'' {
            return None;
        }
        let value = &after[1..];
        let end = value.find(quote)?;
        if name == key {
            return Some(value[..end].trim());
        }
        rest = &value[end + 1..];
    }
}

/// Parse one DSML block that starts at the first byte of `text`.
///
/// `None` means the block never closes. Otherwise the calls and how many bytes the block took,
/// so the caller can keep scanning after it. The block ends at its first `</calls>`: a provider
/// that writes the close twice leaves prose after it, not a second block.
///
/// `shape` says whether the opening `calls` tag was there. In the implied shape the block starts
/// at an `invoke`, and its body is that invoke through the closing tag.
fn parse_dsml_block(
    text: &str,
    bar: &str,
    shape: DsmlShape,
    issues: &mut Vec<ParseIssue>,
) -> Option<(Vec<ToolCall>, usize)> {
    let open = tag_at(text, bar)?;
    let after_open = &text[open.end..];
    let close = next_tag(after_open, bar, "calls", true)?;
    let body = match shape {
        DsmlShape::Opened => &after_open[..close.offset],
        // With no opening tag, the close is part of the body terminator for the last invoke:
        // `parse_invoke` reads that invoke as unclosed and keeps it only when parameters are whole.
        DsmlShape::Implied => &text[..open.end + close.offset],
    };
    let consumed = open.end + close.end;

    let mut calls: Vec<ToolCall> = Vec::new();
    let mut index = 0;
    // Bytes of `body` that belong to some invoke. Everything outside is a region no invoke owns:
    // a `parameter` tag there has no tool name, so it is named as a refusal instead of dropped.
    let mut owned_until = 0usize;
    while let Some(invoke) = next_tag(&body[index..], bar, "invoke", false) {
        let at = index + invoke.offset;
        report_orphan_parameters(&body[owned_until..at], issues);
        let after_invoke = &body[index + invoke.end..];
        let closing = next_tag(after_invoke, bar, "invoke", true);
        let nested = next_tag(after_invoke, bar, "invoke", false);
        let ends_without_close = nested.as_ref().is_some_and(|next| {
            closing
                .as_ref()
                .is_none_or(|close| next.offset < close.offset)
        });
        // A live pilot wrote invokes without `</invoke>` while every parameter was complete. That
        // is a call the model meant, not prose: its body ends at the next opening invoke, and the
        // last one ends at `</calls>`. An unclosed parameter still fails that invoke closed.
        let (end, resume) = if ends_without_close {
            let next = nested.expect("nested invoke");
            (next.offset, next.offset)
        } else if let Some(close) = closing {
            (close.offset, close.end)
        } else {
            (after_invoke.len(), after_invoke.len())
        };
        if let Some(call) = parse_invoke(
            &after_invoke[..end],
            bar,
            attr(invoke.attrs, "name"),
            issues,
        ) && calls.last() != Some(&call)
        {
            calls.push(call);
        }
        index += invoke.end + resume;
        owned_until = index;
    }
    report_orphan_parameters(&body[owned_until..], issues);
    Some((calls, consumed))
}

/// Name the `parameter` tags that sit outside every `invoke`: their tool is unknown.
///
/// The provider drops the `invoke` line between answers and leaves the parameters behind. Running
/// nothing is correct — there is no name to run — but forgetting the tag is not: the trace says how
/// many parameters were seen and which key the first one carried.
fn report_orphan_parameters(region: &str, issues: &mut Vec<ParseIssue>) {
    let Some((bar, first)) = DSML_BARS
        .iter()
        .find_map(|bar| next_tag(region, bar, "parameter", false).map(|tag| (*bar, tag)))
    else {
        return;
    };
    let key = attr(first.attrs, "name")
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .unwrap_or("?");
    let mut count = 1usize;
    let mut at = first.end;
    while let Some(next) = next_tag(&region[at..], bar, "parameter", false) {
        at += next.end;
        count += 1;
    }
    issues.push(ParseIssue::new(
        ParseIssueKind::OrphanParameter,
        format!("parameter name=\"{key}\" и ещё {count} вне invoke"),
    ));
}

/// Recover the arguments of a tag mangled into `parameter name="arguments": {…}`.
///
/// The provider wrote `:` where `>` belonged, so the `>` of `</parameter>` closed the opening tag
/// and the JSON object sits inside the attributes. One live answer (`editor-inv`, W05-P2-R4) had
/// exactly this shape with a declared invoke name. The recovery is deliberately narrow: the key is
/// `arguments`, exactly one whole JSON object follows, and everything after it is braces or a
/// closing-tag remnant. Anything else is refused, not guessed.
fn mangled_arguments(attrs: &str) -> Option<serde_json::Map<String, Value>> {
    let rest = attrs.trim_start();
    let after_name = rest.strip_prefix("name=")?;
    let quote = after_name
        .chars()
        .next()
        .filter(|c| *c == '"' || *c == '\'')?;
    let value = &after_name[1..];
    let end = value.find(quote)?;
    if value[..end].trim() != "arguments" {
        return None;
    }
    let tail = value[end + 1..].trim_start();
    let tail = tail.strip_prefix(':')?.trim_start();
    let (object, rest) = complete_json_object(tail)?;
    // What follows must be braces the model wrote extra, or the close tag that ended our tag.
    let mut rest = rest.trim();
    while let Some(after) = rest.strip_prefix('}') {
        rest = after.trim_start();
    }
    let remnant_ok =
        rest.is_empty() || (rest.starts_with("</") && !rest.trim_end_matches('>').contains('>'));
    if !remnant_ok {
        return None;
    }
    match serde_json::from_str::<Value>(object) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

/// The first whole JSON object at the start of `text`, trimmed, with the text after it.
fn complete_json_object(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start();
    if !text.starts_with('{') {
        return None;
    }
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, character) in text.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }
        match character {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some((&text[..=offset], &text[offset + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

/// One invoke: its declared name (or a `name`/`tool` parameter as the name) and its arguments.
///
/// A parameter that never closes is a tail cut off mid-write, and a call with half a parameter
/// must not run: that invoke fails closed on its own while the other invokes in the block parse.
/// The same holds for an `arguments` parameter that carries no JSON object: when it is the whole of
/// the invoke, the call has no argument it can stand on and is dropped with an error, not run empty.
fn parse_invoke(
    body: &str,
    bar: &str,
    declared: Option<&str>,
    issues: &mut Vec<ParseIssue>,
) -> Option<ToolCall> {
    let declared = declared.map(str::trim).filter(|name| !name.is_empty());
    let mut base: Option<serde_json::Map<String, Value>> = None;
    let mut fields: Vec<(String, Value)> = Vec::new();
    let mut named: Option<String> = None;
    let mut arguments_refused = false;
    let mut parameters_seen = 0usize;
    let mut index = 0;
    while let Some(open) = next_tag(&body[index..], bar, "parameter", false) {
        // A tag that swallowed a closing tag is a mangled tag: the provider wrote
        // `parameter name="arguments": {…}` instead of `name="arguments">`, and the `>` of the
        // close ended the opening tag instead of the parameter body. When the mangled tag names
        // `arguments` and holds one whole JSON object, the call is unambiguous — the invoke name is
        // declared and the object is the arguments — so it is recovered. Anything else fails closed
        // with the refusal named.
        if open.attrs.contains("</") {
            if let Some(arguments) = mangled_arguments(open.attrs) {
                base = Some(arguments);
                parameters_seen += 1;
                index += open.end;
                continue;
            }
            let key = attr(open.attrs, "name")
                .map(str::trim)
                .filter(|key| !key.is_empty())
                .unwrap_or("?");
            issues.push(ParseIssue::new(
                ParseIssueKind::UnreadableArguments,
                format!("parameter name=\"{key}\" слился с закрывающим тегом"),
            ));
            return None;
        }
        let after = &body[index + open.end..];
        let Some(close) = next_tag(after, bar, "parameter", true) else {
            // A parameter that never closes is a tail cut off mid-write: fail this invoke closed
            // instead of running half of it.
            issues.push(ParseIssue::new(
                ParseIssueKind::UnreadableInvoke,
                format!(
                    "invoke name=\"{}\" без закрывающего parameter",
                    declared.unwrap_or("?")
                ),
            ));
            return None;
        };
        index += open.end + close.end;
        parameters_seen += 1;
        let Some(key) = attr(open.attrs, "name")
            .map(str::trim)
            .filter(|key| !key.is_empty())
        else {
            continue;
        };
        let text = after[..close.offset].trim();
        // Without `invoke name=`, a `name`/`tool` parameter names the call. With it, the same
        // parameter is an ordinary argument: that is how the `task` tool passes its role.
        if declared.is_none() && matches!(key, "name" | "tool") {
            if named.is_none() && !text.is_empty() {
                named = Some(text.to_string());
            }
            continue;
        }
        if key == "arguments" {
            match serde_json::from_str::<Value>(text) {
                Ok(Value::Object(map)) => base = Some(map),
                _ => {
                    arguments_refused = true;
                    issues.push(ParseIssue::new(
                        ParseIssueKind::UnreadableArguments,
                        format!(
                            "invoke name=\"{}\" с arguments не JSON-объектом",
                            declared
                                .map(str::to_string)
                                .or_else(|| named.clone())
                                .unwrap_or_else(|| "?".to_string())
                        ),
                    ));
                }
            }
            continue;
        }
        let value = if attr(open.attrs, "string") == Some("false") {
            serde_json::from_str::<Value>(text).unwrap_or_else(|_| Value::String(text.to_string()))
        } else {
            Value::String(text.to_string())
        };
        fields.push((key.to_string(), value));
    }
    // A parameter remnant no tag could swallow — the provider cut the JSON inside a quote, so the
    // `>` of the closing tag never ends an opening tag — leaves an invoke with no arguments at
    // all. Running it would be a `read` of nothing: the body names a parameter, so refuse.
    if parameters_seen == 0
        && body.contains(bar)
        && body
            .trim_start_matches(|c: char| c.is_whitespace())
            .contains("parameter")
    {
        // Speak precisely about what was lost: an `arguments` remnant is a different mistake from
        // an invoke whose parameter tags simply never close.
        let kind = if body.contains("\"arguments\"") || body.contains("\"arguments'") {
            ParseIssueKind::UnreadableArguments
        } else {
            ParseIssueKind::UnreadableInvoke
        };
        issues.push(ParseIssue::new(
            kind,
            format!(
                "invoke name=\"{}\" с нечитаемым parameter",
                declared.unwrap_or("?")
            ),
        ));
        return None;
    }
    let name = match declared {
        Some(declared) => declared.to_string(),
        None => match named {
            Some(named) => named,
            // A nameless invoke with parameters is a call the model meant and the parser cannot
            // name: say so. A bare `<invoke>` quoted in prose carried no call, so it stays quiet.
            None if parameters_seen > 0 => {
                issues.push(ParseIssue::new(
                    ParseIssueKind::UnreadableInvoke,
                    "invoke без имени инструмента",
                ));
                return None;
            }
            None => return None,
        },
    };
    // An `arguments` the parser could not read is only survivable when the whole arguments can be
    // rebuilt from named parameters. With nothing else to stand on, the call would run empty.
    if arguments_refused && base.is_none() && fields.is_empty() {
        return None;
    }
    let mut arguments = base.unwrap_or_default();
    for (key, value) in fields {
        // The provider echoes the invoke name as a `name` parameter too. That echo is protocol,
        // not an argument: copying it would hand `read` a field no tool takes.
        if declared.is_some()
            && matches!(key.as_str(), "name" | "tool")
            && value.as_str() == Some(name.as_str())
        {
            continue;
        }
        arguments.insert(key, value);
    }
    Some(ToolCall {
        name,
        arguments: Value::Object(arguments),
    })
}

fn from_value(value: &Value) -> Option<ToolCall> {
    // `name` is the protocol. `tool` is what a model sometimes writes, and a call that is understood
    // is worth more than a lesson about keys: a live nudge of ours used `tool`, and every call it
    // taught was silently dropped.
    let name = value
        .get("name")
        .or_else(|| value.get("tool"))?
        .as_str()?
        .trim()
        .to_string();
    if name.is_empty() {
        return None;
    }
    let arguments = value
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| Value::Object(Default::default()));
    Some(ToolCall { name, arguments })
}

/// What a tool produced, in two shapes.
///
/// The model gets `shown`: bounded, because it rides in every request. The record gets `full`:
/// everything, because a transcript cut down to fit a prompt stops being evidence. Keeping them
/// apart is the whole point — one is a message, the other is what happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutput {
    pub shown: String,
    pub full: String,
}

impl ToolOutput {
    /// A result that is small enough to be both.
    pub fn same(text: String) -> ToolOutput {
        ToolOutput {
            full: text.clone(),
            shown: text,
        }
    }
}

/// Run a call inside `root`. Every path stays relative to it: an absolute path or `..` is refused
/// before anything touches the disk.
pub fn execute(call: &ToolCall, context: &ToolContext) -> Result<ToolOutput, String> {
    match call.name.as_str() {
        "read" => read(call, &context.root),
        "write" => write(call, &context.root),
        "edit" => edit(call, &context.root),
        "bash" => {
            if context.confine
                && let Some(word) = escaping_path(&context.root, call.arg("command").unwrap_or(""))
            {
                return Err(format!(
                    "{word}: за пределы этой копии выходить нельзя — прогон живёт в своём каталоге"
                ));
            }
            bash(call, context)
        }
        "remember" => {
            let record = Record::from_arguments(&call.arguments)?;
            crate::memory::remember(context, &record).map(ToolOutput::same)
        }
        "recall" => crate::memory::recall(
            context,
            call.arg("query").unwrap_or_default(),
            call.arg("layer"),
        )
        .map(ToolOutput::same),
        other => Err(format!("unknown tool {other:?}")),
    }
}

/// A word in a shell line that would take the command out of `root`, if there is one.
///
/// Not a parser and not a sandbox: it catches the ordinary way out — `cat ../other/file`,
/// `/etc/passwd`, `cd ..` — and leaves the exotic one to the rules. Without it a candidate copy is
/// only a copy: `cat ../editor-inv/EDITOR_REPORT.md` reads the neighbour, and the neighbour's
/// proposal is no longer independent from it.
fn escaping_path(root: &Path, line: &str) -> Option<String> {
    for word in line.split_whitespace() {
        let token = word.trim_matches(|c: char| "\"'`()[]{};,|&<>".contains(c));
        if token.is_empty() {
            continue;
        }
        // `cd` is how a command leaves the directory it was given, whatever it names afterwards.
        if token == "cd" {
            return Some(token.to_string());
        }
        if token.starts_with('~') {
            return Some(token.to_string());
        }
        if !token.contains('/') || token.contains("://") {
            continue;
        }
        if resolve(root, token).is_err() {
            return Some(token.to_string());
        }
    }
    None
}

pub(crate) fn resolve(root: &Path, path: &str) -> Result<PathBuf, String> {
    let rel = normalize_rel(path)?;
    let full = root.join(&rel);
    // The spelling is not the location. A symlink (or a Windows junction) inside the project that
    // points out of it passes every lexical check and then reads or writes wherever it likes, so
    // the real path of the target — and of the nearest existing parent, for a file not created
    // yet — has to stay inside the real root.
    let real_root = std::fs::canonicalize(root).map_err(|err| format!("{path}: {err}"))?;
    let real = real_target(&full).map_err(|err| format!("{path}: {err}"))?;
    if !real.starts_with(&real_root) {
        return Err(format!(
            "{path}: путь ведёт за пределы проекта — ссылка наружу не разрешается"
        ));
    }
    Ok(full)
}

/// Where `path` really lands, resolving the longest part of it that exists.
///
/// A file that is about to be created has no target of its own, so the answer comes from its
/// parent: that is the directory a link would be hiding in.
fn real_target(path: &Path) -> Result<PathBuf, String> {
    let mut existing = path.to_path_buf();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(&existing) {
            let mut out = real;
            for part in tail.iter().rev() {
                out.push(part);
            }
            return Ok(out);
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_os_string());
                existing = parent.to_path_buf();
            }
            _ => return Err("не удалось определить реальный путь".to_string()),
        }
    }
}

fn read(call: &ToolCall, root: &Path) -> Result<ToolOutput, String> {
    let path = call.arg("path").ok_or("read needs a path")?;
    let full = resolve(root, path)?;
    // The failure has to name the cause in the harness's own words. A live run showed why: three
    // `read`s in a row hit missing files, the model got `os error 2` three times and concluded that
    // the `read` tool did not exist in this session — then refused to answer at all.
    if full.is_dir() {
        return Err(format!(
            "{path}: это каталог, а не файл — что в нём лежит, показывает bash ls {path}"
        ));
    }
    let text = std::fs::read_to_string(&full).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => format!(
            "{path}: такого файла нет — возможно, его ещё не создали (bash ls покажет, что есть)"
        ),
        std::io::ErrorKind::PermissionDenied => format!("{path}: нет прав на чтение"),
        _ => format!("{path}: {err}"),
    })?;
    let offset = call
        .arguments
        .get("offset")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .max(1) as usize;
    let limit = call
        .arguments
        .get("limit")
        .and_then(Value::as_u64)
        .map(|value| value as usize);

    let total = text.lines().count();
    let selected: Vec<&str> = text
        .lines()
        .skip(offset - 1)
        .take(limit.unwrap_or(usize::MAX))
        .collect();
    let body = selected.join("\n");
    Ok(ToolOutput {
        shown: cut(format!(
            "{path} (lines {offset}–{} of {total}):\n{body}",
            offset + selected.len().saturating_sub(1)
        )),
        full: format!(
            "{path} (lines {offset}–{} of {total}):\n{body}",
            offset + selected.len().saturating_sub(1)
        ),
    })
}

fn write(call: &ToolCall, root: &Path) -> Result<ToolOutput, String> {
    let path = call.arg("path").ok_or("write needs a path")?;
    let content = call.arg("content").unwrap_or("");
    let full = resolve(root, path)?;
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("{path}: {err}"))?;
    }
    std::fs::write(&full, content).map_err(|err| format!("{path}: {err}"))?;
    Ok(ToolOutput::same(format!(
        "wrote {} bytes to {path}",
        content.len()
    )))
}

fn edit(call: &ToolCall, root: &Path) -> Result<ToolOutput, String> {
    let path = call.arg("path").ok_or("edit needs a path")?;
    let edits = call
        .arguments
        .get("edits")
        .and_then(Value::as_array)
        .ok_or("edit needs an edits array")?;
    let full = resolve(root, path)?;
    let text = std::fs::read_to_string(&full).map_err(|err| format!("{path}: {err}"))?;
    let text = apply_edits(path, &text, edits)?;

    std::fs::write(&full, &text).map_err(|err| format!("{path}: {err}"))?;
    Ok(ToolOutput::same(format!(
        "edited {path}: {} replacement(s)",
        edits.len()
    )))
}

/// Apply the `edits` array of an `edit` call to a file's text, one replacement per entry.
///
/// Extracted so the always-on budget guard in [`crate::agent`] computes the prospective file with
/// the same rules the tool applies: a guard with its own copy of the loop would refuse a size the
/// tool never produces, or let through an edit the tool then refuses for another reason.
pub(crate) fn apply_edits(path: &str, text: &str, edits: &[Value]) -> Result<String, String> {
    let mut text = text.to_string();
    for (index, entry) in edits.iter().enumerate() {
        let old = entry
            .get("oldText")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("edit {} needs oldText", index + 1))?;
        let new = entry
            .get("newText")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("edit {} needs newText", index + 1))?;
        let hits = text.matches(old).count();
        if hits == 0 {
            return Err(format!(
                "{path}: edit {} oldText is not in the file",
                index + 1
            ));
        }
        if hits > 1 {
            return Err(format!(
                "{path}: edit {} oldText appears {hits} times — it must be unique",
                index + 1
            ));
        }
        text = text.replacen(old, new, 1);
    }
    Ok(text)
}

/// Run a command with no stdin and a deadline. Output goes to files rather than pipes: a command
/// that writes more than a pipe buffer would otherwise block forever while we wait for it to end,
/// which is exactly the hang this is here to prevent.
fn bash(call: &ToolCall, context: &ToolContext) -> Result<ToolOutput, String> {
    let root = &context.root;
    let timeout = context.bash_timeout;
    let cancel = context.cancel.as_deref();
    let command = call.arg("command").ok_or("bash needs a command")?;
    let stamp = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|since| since.as_nanos())
            .unwrap_or(0)
    );
    let out_path = std::env::temp_dir().join(format!("harness-bash-{stamp}.out"));
    let err_path = std::env::temp_dir().join(format!("harness-bash-{stamp}.err"));
    let out = std::fs::File::create(&out_path).map_err(|err| format!("bash: {err}"))?;
    let err = std::fs::File::create(&err_path).map_err(|err| format!("bash: {err}"))?;

    let posix = crate::shell::find_for(root).map_err(|err| format!("bash: {err}"))?;
    let mut shell = std::process::Command::new(posix.program());
    shell
        .arg("-c")
        .arg(command)
        .current_dir(root)
        .stdin(std::process::Stdio::null())
        .stdout(out)
        .stderr(err);
    // Windows resolves Git for Windows' sh.exe explicitly. Its toolchain has to be first on the
    // child's PATH or POSIX tools are not found; the caller's PATH still follows, so cargo, python
    // and the rest of the toolchain keep working.
    if let Some(prefix) = posix.inherited_path_prefix() {
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        let mut path = std::ffi::OsString::from(prefix);
        if !inherited.is_empty() {
            path.push(";");
            path.push(inherited);
        }
        shell.env("PATH", path);
    }
    // The provider credential is for the harness, not for arbitrary user code. Remove it by name
    // instead of clearing the environment: PATH, CARGO_HOME and the rest are what makes the tool
    // useful, and only the known secret leaves.
    for name in &context.blocked_env {
        shell.env_remove(name);
    }
    let mut child = shell.spawn().map_err(|err| format!("bash: {err}"))?;

    let deadline = std::time::Instant::now() + timeout;
    let mut stopped = None;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(err) => return Err(format!("bash: {err}")),
        }
        if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::SeqCst)) {
            let _ = child.kill();
            let _ = child.wait();
            stopped = Some("прервано");
            break None;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    let stdout = read_capped(&out_path, EVIDENCE_MAX_CHARS);
    let stderr = read_capped(&err_path, EVIDENCE_MAX_CHARS);
    let _ = std::fs::remove_file(&out_path);
    let _ = std::fs::remove_file(&err_path);

    let mut text = String::new();
    if !stdout.trim().is_empty() {
        text.push_str(stdout.trim_end());
        text.push('\n');
    }
    if !stderr.trim().is_empty() {
        text.push_str("[stderr]\n");
        text.push_str(stderr.trim_end());
        text.push('\n');
    }
    match (status, stopped) {
        (Some(status), _) => text.push_str(&format!("[exit {}]", status.code().unwrap_or(-1))),
        (None, Some(why)) => text.push_str(&format!("[{why}] команда убита: ход прерван")),
        (None, None) => text.push_str(&format!(
            "[timeout after {}s] команда убита: она не уложилась в отведённое время",
            timeout.as_secs()
        )),
    }
    // Two shapes of the same output: the model reads a bounded version, the record keeps the
    // whole thing. A command that prints more than this is not silenced — it is marked.
    let full = if text.chars().count() > EVIDENCE_MAX_CHARS {
        let kept: String = text.chars().take(EVIDENCE_MAX_CHARS).collect();
        format!("{kept}\n[свидетельство обрезано на {EVIDENCE_MAX_CHARS} символах]")
    } else {
        text
    };
    Ok(ToolOutput {
        shown: cut(full.clone()),
        full,
    })
}

/// Read a command's output. The limit here is the evidence limit, not the prompt limit: what the
/// model reads is cut later, by `cut`, and the difference between the two is the record.
fn read_capped(path: &Path, limit: usize) -> String {
    use std::io::Read;

    let mut buffer = Vec::new();
    if let Ok(file) = std::fs::File::open(path) {
        let _ = file.take(limit as u64).read_to_end(&mut buffer);
    }
    String::from_utf8_lossy(&buffer).to_string()
}

fn cut(text: String) -> String {
    if text.chars().count() <= MAX_OUTPUT_CHARS {
        return text;
    }
    let kept: String = text.chars().take(MAX_OUTPUT_CHARS).collect();
    format!("{kept}\n[output cut at {MAX_OUTPUT_CHARS} characters]")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("harness-tools-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp root");
        dir
    }

    #[cfg(unix)]
    fn call(name: &str, arguments: serde_json::Value) -> ToolCall {
        ToolCall {
            name: name.to_string(),
            arguments,
        }
    }

    #[test]
    fn a_lone_tool_block_is_a_call_and_the_key_may_be_name_or_tool() {
        // A block with no prose around it is the ordinary shape for a model that only acts. The key
        // is `name` in the protocol; `tool` is a guess some models make, and one of our own nudges
        // made it too — a call that is understood beats a lesson about keys.
        let by_name = "```tool\n{\"name\": \"read\", \"arguments\": {\"path\": \"a.txt\"}}\n```";
        let parsed = parse_all(by_name);
        assert_eq!(
            parsed.len(),
            1,
            "блок без текста вокруг — это вызов: {parsed:?}"
        );
        assert_eq!(parsed[0].name, "read");

        let by_tool = "```tool\n{\"tool\": \"read\", \"arguments\": {\"path\": \"a.txt\"}}\n```";
        let parsed = parse_all(by_tool);
        assert_eq!(parsed.len(), 1, "ключ tool понимается так же: {parsed:?}");
    }

    fn context(root: &Path) -> ToolContext {
        ToolContext {
            root: root.to_path_buf(),
            harness_root: root.join(".harness"),
            sub_agents_dir: "sub_agents".to_string(),
            evidence_dir: None,
            bash_timeout: DEFAULT_BASH_TIMEOUT,
            cancel: None,
            confine: false,
            blocked_env: Vec::new(),
            evidence: Default::default(),
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_confined_run_cannot_leave_its_copy() {
        // A candidate copy next to its neighbour is only a copy. `cat ../other/REPORT.md` reads the
        // other candidate's proposal, and a second editor that reads the first is not independent.
        let root = temp_root("confine");
        std::fs::create_dir_all(root.join("src")).expect("dirs");
        std::fs::write(root.join("src/notes.txt"), "внутри\n").expect("write");
        std::fs::create_dir_all(root.join("../neighbour")).ok();

        let mut confined = context(&root);
        confined.confine = true;
        let inside = execute(
            &call("bash", serde_json::json!({"command": "cat src/notes.txt"})),
            &confined,
        )
        .expect("внутри копии можно");
        assert!(inside.shown.contains("внутри"));

        for line in [
            "cat ../neighbour/REPORT.md",
            "cat /etc/passwd",
            "cd .. && cat neighbour/REPORT.md",
            "cat ~/.ssh/id_rsa",
            "ls . && cat ../neighbour/REPORT.md",
        ] {
            let err = execute(
                &call("bash", serde_json::json!({ "command": line })),
                &confined,
            )
            .unwrap_err();
            assert!(
                err.contains("за пределы этой копии"),
                "{line}: отказ называет границу, а не молчит: {err}"
            );
        }

        // The same line is nobody's business in an ordinary run: the session works in a project,
        // and a project is not a cage.
        let open = context(&root);
        assert!(
            execute(
                &call("bash", serde_json::json!({"command": "cat src/notes.txt"})),
                &open
            )
            .is_ok()
        );
        assert!(
            execute(
                &call(
                    "bash",
                    serde_json::json!({"command": "ls /tmp > /dev/null"})
                ),
                &open
            )
            .is_ok(),
            "обычный прогон не заперт в каталоге"
        );
    }

    #[test]
    fn a_fenced_call_is_found_and_prose_around_it_is_ignored() {
        let answer = "Let me look.\n\n```tool\n{\"name\": \"read\", \"arguments\": {\"path\": \"src/lib.rs\"}}\n```\n";
        let call = parse(answer).expect("call");
        assert_eq!(call.name, "read");
        assert_eq!(call.argument(), "src/lib.rs");
    }

    #[test]
    fn a_plain_answer_is_not_a_call() {
        assert!(parse("Готово: всё собирается.").is_none());
        assert!(parse("```rust\nfn main() {}\n```").is_none());
    }

    #[test]
    fn a_json_fence_with_a_name_is_accepted() {
        let answer = "```json\n{\"name\":\"bash\",\"arguments\":{\"command\":\"ls\"}}\n```";
        assert_eq!(parse(answer).expect("call").name, "bash");
    }

    /// Byte-for-byte the answer `editor-inv` wrote in the W04-R2 run: one `edit` call whose
    /// `oldText`/`newText` strings contain their own ```tool marker. The old parser cut the body at
    /// the first of those ticks and lost the call; the JSON here is complete.
    const W04_R2_EDITOR_INV: &str =
        include_str!("../tests/fixtures/m9d-w04-fence/editor-inv-answer.txt");

    #[test]
    fn w04_r2_editor_inv_call_survives_fences_inside_its_strings() {
        let calls = parse_all(W04_R2_EDITOR_INV);
        assert_eq!(
            calls.len(),
            1,
            "вызов с ```tool внутри JSON-строки потерян: {calls:?}"
        );
        let call = &calls[0];
        assert_eq!(call.name, "edit");
        assert_eq!(
            call.arg("path"),
            Some(".harness/tool_descriptions/tool_guidance.md")
        );
        let edits = call
            .arguments
            .get("edits")
            .and_then(Value::as_array)
            .expect("edits");
        assert_eq!(edits.len(), 2, "обе правки должны дойти целиком");
        assert!(
            edits[0]["newText"]
                .as_str()
                .expect("newText")
                .contains("```tool с JSON внутри; все параметры"),
            "текст правки обрезан: {:?}",
            edits[0]["newText"]
        );
        assert!(
            edits[1]["oldText"]
                .as_str()
                .expect("oldText")
                .contains("предел времени (2 минуты)"),
            "вторая правка не дошла: {:?}",
            edits[1]["oldText"]
        );
    }

    #[test]
    fn a_tool_fence_with_broken_json_inside_strings_is_rejected_fail_closed() {
        // The same call cut inside its first string: the object never balances.
        let answer = "```tool\n{\"name\": \"edit\", \"arguments\": {\"path\": \"a.md\", \"edits\": \
                      [{\"oldText\": \"Проси инструмент блоком ```tool с JSON внутри.\n```\n";
        let calls = parse_all(answer);
        assert!(
            calls.is_empty(),
            "оборванный JSON не должен дать вызов: {calls:?}"
        );

        // Balanced JSON with trailing junk outside the object is not the call the model wrote.
        let junk =
            "```tool\n{\"name\": \"edit\", \"arguments\": {\"path\": \"a.md\"}} ``` не json\n```";
        assert!(
            parse_all(junk).is_empty(),
            "мусор после JSON — не вызов: {:?}",
            parse_all(junk)
        );
    }

    #[test]
    fn two_tool_blocks_with_inner_fences_stay_in_order() {
        let first = "```tool\n{\"name\": \"read\", \"arguments\": {\"path\": \"```tool\"}}\n```";
        let second = block("b");
        let calls = parse_all(&format!("беру оба\n{first}\n{second}"));
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!(calls[0].name, "read");
        assert_eq!(calls[0].arg("path"), Some("```tool"));
        assert_eq!(calls[1].arg("path"), Some("b"));
    }

    #[test]
    fn fences_in_prose_and_other_labels_are_not_calls() {
        let answer = "Смотри ```tool в тексте и блок ниже.\n\n```text\n```tool\n{\"name\": \"read\", \
                      \"arguments\": {\"path\": \"a\"}}\n```\n```\n\n```python\nprint('```tool')\n```\n";
        assert!(
            parse_all(answer).is_empty(),
            "обычный текст и чужая метка не вызов: {:?}",
            parse_all(answer)
        );
    }

    #[test]
    fn a_string_with_escaped_quotes_does_not_end_the_object_early() {
        let answer = "```tool\n{\"name\": \"bash\", \"arguments\": {\"command\": \"echo \\\"}\\\" && \
                      echo ```tool\"}}\n```";
        let calls = parse_all(answer);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].name, "bash");
        assert_eq!(calls[0].arg("command"), Some("echo \"}\" && echo ```tool"));
    }

    #[test]
    fn write_then_read_round_trips() {
        let root = temp_root("write-read");
        let write = ToolCall {
            name: "write".into(),
            arguments: serde_json::json!({"path": "notes/a.txt", "content": "one\ntwo\n"}),
        };
        assert!(
            execute(&write, &context(&root))
                .expect("write")
                .shown
                .contains("wrote")
        );

        let read = ToolCall {
            name: "read".into(),
            arguments: serde_json::json!({"path": "notes/a.txt"}),
        };
        let text = execute(&read, &context(&root)).expect("read").shown;
        assert!(text.contains("one\ntwo"), "{text}");
        assert!(text.contains("of 2"), "{text}");
    }

    #[test]
    fn read_honours_offset_and_limit() {
        let root = temp_root("read-window");
        std::fs::write(root.join("f.txt"), "a\nb\nc\nd\n").expect("seed");
        let call = ToolCall {
            name: "read".into(),
            arguments: serde_json::json!({"path": "f.txt", "offset": 2, "limit": 2}),
        };
        let text = execute(&call, &context(&root)).expect("read").shown;
        assert!(text.contains("b\nc"), "{text}");
        assert!(!text.contains("d"), "{text}");
    }

    #[test]
    fn a_read_of_a_missing_file_names_the_cause_instead_of_the_os_error() {
        let root = temp_root("read-missing");
        let call = ToolCall {
            name: "read".into(),
            arguments: serde_json::json!({"path": "Cargo.toml"}),
        };
        let error = execute(&call, &context(&root)).expect_err("файла нет");
        assert!(error.contains("такого файла нет"), "{error}");
        assert!(error.contains("bash ls"), "подсказка, что делать: {error}");
        assert!(
            !error.contains("os error"),
            "сырой код ошибки ничего не объясняет: {error}"
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_link_out_of_the_project_is_refused() {
        // Writing "outside" through a link inside the project is writing outside the project.
        let root = temp_root("symlink");
        let outside = temp_root("symlink-outside");
        std::fs::write(outside.join("secret.txt"), "чужое").expect("outside file");
        std::os::unix::fs::symlink(&outside, root.join("escape")).expect("symlink");

        let ctx = context(&root);
        let call = ToolCall {
            name: "read".into(),
            arguments: serde_json::json!({"path": "escape/secret.txt"}),
        };
        let err = execute(&call, &ctx).expect_err("ссылка наружу должна быть отвергнута");
        assert!(err.contains("за пределы проекта"), "{err}");

        // The same for a file that does not exist yet: the parent is what is checked.
        let call = ToolCall {
            name: "write".into(),
            arguments: serde_json::json!({"path": "escape/new.txt", "content": "x"}),
        };
        let err = execute(&call, &ctx).expect_err("запись через ссылку наружу");
        assert!(err.contains("за пределы проекта"), "{err}");
        assert!(
            !outside.join("new.txt").exists(),
            "файл снаружи не должен появиться"
        );
    }

    #[test]
    fn an_ordinary_path_inside_the_project_still_works() {
        let root = temp_root("inside");
        let ctx = context(&root);
        let call = ToolCall {
            name: "write".into(),
            arguments: serde_json::json!({"path": "src/notes.md", "content": "привет"}),
        };
        execute(&call, &ctx).expect("обычная запись работает");
        assert_eq!(
            std::fs::read_to_string(root.join("src/notes.md")).unwrap(),
            "привет"
        );
    }

    #[test]
    fn a_read_of_a_directory_says_it_is_a_directory() {
        let root = temp_root("read-dir");
        std::fs::create_dir_all(root.join("src")).expect("dir");
        let call = ToolCall {
            name: "read".into(),
            arguments: serde_json::json!({"path": "."}),
        };
        let error = execute(&call, &context(&root)).expect_err("это каталог");
        assert!(error.contains("каталог"), "{error}");
    }

    #[test]
    fn edit_refuses_an_old_text_that_is_missing_or_ambiguous() {
        let root = temp_root("edit");
        std::fs::write(root.join("f.txt"), "x x y\n").expect("seed");
        let missing = ToolCall {
            name: "edit".into(),
            arguments: serde_json::json!({"path": "f.txt", "edits": [{"oldText": "zzz", "newText": "!"}]}),
        };
        assert!(
            execute(&missing, &context(&root))
                .unwrap_err()
                .contains("not in the file")
        );

        let ambiguous = ToolCall {
            name: "edit".into(),
            arguments: serde_json::json!({"path": "f.txt", "edits": [{"oldText": "x", "newText": "!"}]}),
        };
        assert!(
            execute(&ambiguous, &context(&root))
                .unwrap_err()
                .contains("must be unique")
        );

        let fine = ToolCall {
            name: "edit".into(),
            arguments: serde_json::json!({"path": "f.txt", "edits": [{"oldText": "x x", "newText": "z"}]}),
        };
        assert!(
            execute(&fine, &context(&root))
                .expect("edit")
                .shown
                .contains("edited")
        );
        assert_eq!(
            std::fs::read_to_string(root.join("f.txt")).expect("read"),
            "z y\n"
        );
    }

    #[test]
    fn apply_edits_keeps_the_tools_rules() {
        // Shared with the budget guard in `agent`: the guard has to see the same file the tool
        // would write, so the rules live in one place and this pins them.
        let edits = serde_json::json!([{"oldText": "zzz", "newText": "!"}]);
        let error = apply_edits("f.txt", "x x y\n", edits.as_array().unwrap()).unwrap_err();
        assert!(error.contains("not in the file"), "{error}");

        let ambiguous = serde_json::json!([{"oldText": "x", "newText": "!"}]);
        let error = apply_edits("f.txt", "x x y\n", ambiguous.as_array().unwrap()).unwrap_err();
        assert!(error.contains("must be unique"), "{error}");

        let fine = serde_json::json!([{"oldText": "x x", "newText": "z"}]);
        assert_eq!(
            apply_edits("f.txt", "x x y\n", fine.as_array().unwrap()).expect("edit"),
            "z y\n"
        );

        let missing = serde_json::json!([{"newText": "!"}]);
        let error = apply_edits("f.txt", "x\n", missing.as_array().unwrap()).unwrap_err();
        assert!(error.contains("needs oldText"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_command_that_outlives_its_deadline_is_killed_and_says_so() {
        let root = temp_root("bash-timeout");
        let mut context = context(&root);
        context.bash_timeout = Duration::from_secs(1);
        let call = ToolCall {
            name: "bash".into(),
            arguments: serde_json::json!({"command": "sleep 30"}),
        };
        let started = std::time::Instant::now();
        let text = execute(&call, &context).expect("bash").shown;
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "waited {:?} instead of killing the command",
            started.elapsed()
        );
        assert!(text.contains("[timeout after 1s]"), "{text}");
    }

    #[cfg(unix)]
    #[test]
    fn a_command_that_reads_stdin_does_not_hang() {
        let root = temp_root("bash-stdin");
        let mut context = context(&root);
        context.bash_timeout = Duration::from_secs(5);
        let call = ToolCall {
            name: "bash".into(),
            arguments: serde_json::json!({"command": "cat"}),
        };
        let started = std::time::Instant::now();
        let text = execute(&call, &context).expect("bash").shown;
        assert!(started.elapsed() < Duration::from_secs(3), "{text}");
        assert!(text.contains("[exit 0]"), "{text}");
    }

    #[cfg(unix)]
    #[test]
    fn a_command_that_writes_more_than_a_pipe_buffer_still_finishes() {
        let root = temp_root("bash-big-output");
        let call = ToolCall {
            name: "bash".into(),
            arguments: serde_json::json!({"command": "yes hello | head -c 300000"}),
        };
        let text = execute(&call, &context(&root)).expect("bash").shown;
        assert!(text.contains("hello"), "output was lost");
        assert!(text.contains("output cut at"), "{text}");
    }

    #[test]
    fn several_blocks_in_one_answer_are_all_read() {
        let answer = format!("беру два файла\n{}\n{}", block("a"), block("b"));
        let calls = parse_all(&answer);
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!(calls[0].arg("path"), Some("a"));
        assert_eq!(calls[1].arg("path"), Some("b"));
    }

    #[test]
    fn a_repeating_block_is_collapsed_into_one_call() {
        let answer = block("a").repeat(40);
        let calls = parse_all(&answer);
        assert_eq!(calls.len(), 1, "повторы не схлопнулись: {}", calls.len());
        let first = parse(&answer).expect("call");
        assert_eq!(first.arg("path"), Some("a"));
    }

    #[test]
    fn dsml_real_sample_from_pilot() {
        // Byte-for-byte the captured answer from the M9-D pilot: the model never used the fenced
        // protocol, so every block here read as prose, the tree stayed empty and the base was kept.
        let answer = r#"<｜DSML｜ calls>
<｜DSML｜ invoke name="read">
<｜DSML｜ parameter name="arguments" string="false">{"path": "calc.py"}</｜DSML｜ parameter>
<｜DSML｜ parameter name="name" string="true">read</｜DSML｜ parameter>
</｜DSML｜ invoke>
</｜DSML｜ calls>"#;
        let calls = parse_all(answer);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].name, "read");
        assert_eq!(
            calls[0].arguments,
            serde_json::json!({"path": "calc.py"}),
            "эхо имени инструмента не должно стать аргументом: {calls:?}"
        );
    }

    #[test]
    fn dsml_ascii_bars_are_accepted() {
        // Some clients copy the tag into ASCII bars. Same tag text otherwise — no other variants.
        let answer = "<|DSML| calls>\n<|DSML| invoke name=\"read\">\n<|DSML| parameter \
                      name=\"path\" string=\"true\">src/lib.rs</|DSML| parameter>\n</|DSML| invoke>\n\
                      </|DSML| calls>";
        let calls = parse_all(answer);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].arg("path"), Some("src/lib.rs"));
    }

    #[test]
    fn dsml_multiple_invokes_keep_order() {
        let answer = dsml(&format!(
            "{}{}",
            dsml_invoke("read", &dsml_parameter("path", "a.txt")),
            dsml_invoke("bash", &dsml_parameter("command", "ls")),
        ));
        let calls = parse_all(&answer);
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!(calls[0].name, "read");
        assert_eq!(calls[1].name, "bash");
    }

    #[test]
    fn dsml_duplicate_invoke_collapsed() {
        let invoke = dsml_invoke("read", &dsml_parameter("path", "a.txt"));
        let calls = parse_all(&dsml(&format!("{invoke}{invoke}")));
        assert_eq!(calls.len(), 1, "повторный invoke не схлопнулся: {calls:?}");
    }

    /// Byte-for-byte the two raw answers from the W04 real run that the parser dropped: the model
    /// answered in DSML, the block was closed twice, and the invoke was never closed. The fixtures
    /// live under `tests/` so the captured text is not retyped here.
    const W04_DUPLICATE_CLOSE: &str =
        include_str!("../tests/fixtures/m9d-w04-dsml/answer-3-duplicate-close.txt");
    const W04_MISSING_INVOKE_CLOSE: &str =
        include_str!("../tests/fixtures/m9d-w04-dsml/answer-4-missing-invoke-close.txt");

    #[test]
    fn dsml_w04_duplicate_calls_close_is_read_once() {
        let calls = parse_all(W04_DUPLICATE_CLOSE);
        assert_eq!(
            calls.len(),
            1,
            "дубль </calls> не должен ни терять вызов, ни давать второй: {calls:?}"
        );
        assert_eq!(calls[0].name, "read");
        assert_eq!(
            calls[0].arguments,
            serde_json::json!({"path": "test_durations.py"})
        );
    }

    #[test]
    fn dsml_w04_missing_invoke_close_with_complete_parameters() {
        let calls = parse_all(W04_MISSING_INVOKE_CLOSE);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].name, "read");
        assert_eq!(
            calls[0].arguments,
            serde_json::json!({"path": "test_durations.py"})
        );
    }

    #[test]
    fn dsml_unclosed_invoke_with_a_truncated_parameter_is_dropped() {
        let answer = "<｜DSML｜ calls>\n<｜DSML｜ invoke name=\"read\">\n<｜DSML｜ parameter \
                      name=\"path\" string=\"true\">test_durations.py\n</｜DSML｜ calls>";
        let calls = parse_all(answer);
        assert!(
            calls.is_empty(),
            "оборванный параметр — не вызов, даже если имя известно: {calls:?}"
        );
    }

    #[test]
    fn dsml_two_unclosed_invokes_keep_their_order() {
        let answer = "<｜DSML｜ calls>\n<｜DSML｜ invoke name=\"read\">\n<｜DSML｜ parameter \
                      name=\"path\" string=\"true\">a.txt</｜DSML｜ parameter>\n<｜DSML｜ invoke \
                      name=\"bash\">\n<｜DSML｜ parameter name=\"command\" \
                      string=\"true\">ls</｜DSML｜ parameter>\n</｜DSML｜ calls>";
        let calls = parse_all(answer);
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!(calls[0].name, "read");
        assert_eq!(calls[0].arg("path"), Some("a.txt"));
        assert_eq!(calls[1].name, "bash");
        assert_eq!(calls[1].arg("command"), Some("ls"));
    }

    #[test]
    fn dsml_unclosed_invoke_without_a_name_is_dropped() {
        let answer = "<｜DSML｜ calls>\n<｜DSML｜ invoke>\n<｜DSML｜ parameter name=\"path\" \
                      string=\"true\">a.txt</｜DSML｜ parameter>\nbroken tail\n</｜DSML｜ calls>";
        let calls = parse_all(answer);
        assert!(
            calls.is_empty(),
            "имени нет — домысливать нечего: {calls:?}"
        );
    }

    #[test]
    fn dsml_unclosed_invoke_with_broken_arguments_json_keeps_no_partial_arguments() {
        // The `arguments` JSON never closes. As before, that parameter is ignored rather than
        // half-parsed: the call keeps only the parameters it can read whole.
        let answer = "<｜DSML｜ calls>\n<｜DSML｜ invoke name=\"read\">\n<｜DSML｜ parameter \
                      name=\"arguments\" string=\"false\">{\"path\": \"a</｜DSML｜ \
                      parameter>\n<｜DSML｜ parameter name=\"path\" string=\"true\">b.txt</｜DSML｜ \
                      parameter>\n</｜DSML｜ calls>";
        let calls = parse_all(answer);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(
            calls[0].arguments,
            serde_json::json!({"path": "b.txt"}),
            "неполный JSON не должен дать частичный аргумент: {calls:?}"
        );
    }

    #[test]
    fn dsml_duplicate_close_does_not_swallow_the_next_block() {
        let answer = format!(
            "{}{}",
            W04_DUPLICATE_CLOSE,
            dsml(&dsml_invoke("bash", &dsml_parameter("command", "ls")))
        );
        let calls = parse_all(&answer);
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!(calls[0].name, "read");
        assert_eq!(calls[1].name, "bash");
    }

    /// Byte-for-byte the third and fourth answers of the P2-R2 base probe: the model wrote
    /// `invoke`/`parameter` tags and a closing `</calls>` but no opening `calls` tag, so the old
    /// parser found no block and the base read only `README.md`. The fourth answer also carries a
    /// stray `</invoke>` after the last call.
    const W05_NO_CALLS: &str = include_str!("../tests/fixtures/m9d-w05-no-calls/answer.txt");
    const W05_NO_CALLS_EXTRA_INVOKE_CLOSE: &str =
        include_str!("../tests/fixtures/m9d-w05-no-calls/answer-4-extra-invoke-close.txt");

    #[test]
    fn dsml_w05_block_without_opening_calls_is_read() {
        let calls = parse_all(W05_NO_CALLS);
        assert_eq!(
            calls.len(),
            3,
            "вызовы из блока без calls потеряны: {calls:?}"
        );
        let paths: Vec<_> = calls.iter().map(|call| call.name.as_str()).collect();
        assert_eq!(paths, ["read", "read", "read"], "{calls:?}");
        assert_eq!(calls[0].arg("path"), Some("money.py"));
        assert_eq!(calls[1].arg("path"), Some("formatting.py"));
        assert_eq!(calls[2].arg("path"), Some("receipt.py"));
        assert_eq!(
            calls[0].arguments,
            serde_json::json!({"path": "money.py"}),
            "{calls:?}"
        );
    }

    #[test]
    fn dsml_w05_block_without_opening_calls_ignores_a_stray_invoke_close() {
        let calls = parse_all(W05_NO_CALLS_EXTRA_INVOKE_CLOSE);
        assert_eq!(calls.len(), 3, "{calls:?}");
        assert_eq!(calls[0].arg("path"), Some("money.py"));
        assert_eq!(calls[1].arg("path"), Some("formatting.py"));
        assert_eq!(calls[2].arg("path"), Some("receipt.py"));
    }

    #[test]
    fn dsml_block_without_opening_calls_and_without_its_close_yields_nothing() {
        // The same live block with the closing tag removed is a truncated tail: no calls.
        let truncated = W05_NO_CALLS.replace("</｜DSML｜ calls>", "");
        assert!(
            parse_all(&truncated).is_empty(),
            "блок без закрывающего calls не должен дать вызов: {:?}",
            parse_all(&truncated)
        );
        assert!(
            !truncated.contains("calls>"),
            "фикстура изменилась: {truncated}"
        );
    }

    #[test]
    fn dsml_block_without_opening_calls_drops_only_the_broken_invoke() {
        // The middle invoke loses its parameter close. It is dropped on its own; the two complete
        // calls around it keep their order.
        let answer = "<｜DSML｜ invoke name=\"read\">\n<｜DSML｜ parameter name=\"path\" \
                      string=\"true\">money.py</｜DSML｜ parameter>\n</｜DSML｜ invoke>\n\
                      <｜DSML｜ invoke name=\"read\">\n<｜DSML｜ parameter name=\"path\" \
                      string=\"true\">formatting.py\n</｜DSML｜ invoke>\n\
                      <｜DSML｜ invoke name=\"read\">\n<｜DSML｜ parameter name=\"path\" \
                      string=\"true\">receipt.py</｜DSML｜ parameter>\n</｜DSML｜ invoke>\n\
                      </｜DSML｜ calls>";
        let calls = parse_all(answer);
        assert_eq!(
            calls.len(),
            2,
            "битый invoke не должен стоить соседних: {calls:?}"
        );
        assert_eq!(calls[0].arg("path"), Some("money.py"));
        assert_eq!(calls[1].arg("path"), Some("receipt.py"));
    }

    #[test]
    fn dsml_block_without_opening_calls_keeps_a_following_block() {
        // The implied block ends at its `</calls>`; a normal block after it is still read whole.
        let answer = format!(
            "{}\n{}",
            W05_NO_CALLS,
            dsml(&dsml_invoke("bash", &dsml_parameter("command", "ls")))
        );
        let calls = parse_all(&answer);
        assert_eq!(calls.len(), 4, "{calls:?}");
        assert_eq!(calls[3].name, "bash");
        assert_eq!(calls[3].arg("command"), Some("ls"));
    }

    #[test]
    fn dsml_block_without_opening_calls_after_a_normal_block_keeps_the_order() {
        // The scan reaches the normal block's opening `calls` first: the implied block after it is
        // not allowed to swallow that opening tag.
        let answer = format!(
            "{}\n{}",
            dsml(&dsml_invoke("bash", &dsml_parameter("command", "ls"))),
            W05_NO_CALLS
        );
        let calls = parse_all(&answer);
        assert_eq!(calls.len(), 4, "{calls:?}");
        assert_eq!(calls[0].name, "bash");
        assert_eq!(calls[1].arg("path"), Some("money.py"));
        assert_eq!(calls[3].arg("path"), Some("receipt.py"));
    }

    #[test]
    fn dsml_block_without_opening_calls_accepts_the_ascii_bars() {
        let answer = "<|DSML| invoke name=\"read\">\n<|DSML| parameter name=\"path\" \
                      string=\"true\">a.txt</|DSML| parameter>\n</|DSML| invoke>\n</|DSML| calls>";
        let calls = parse_all(answer);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].arg("path"), Some("a.txt"));
    }

    #[test]
    fn dsml_closing_calls_with_no_invoke_before_it_is_not_a_start() {
        // A `</calls>` quoted in prose has no `invoke` to open a body: nothing to read, no panic.
        for answer in [
            "В ответе был только </｜DSML｜ calls>.",
            "В ответе был только <｜DSML｜ invoke> и </｜DSML｜ calls>.",
        ] {
            assert!(
                parse_all(answer).is_empty(),
                "{answer}: {:?}",
                parse_all(answer)
            );
        }
    }

    #[test]
    fn dsml_block_without_opening_calls_collapses_a_repeated_call() {
        let once = dsml_invoke("read", &dsml_parameter("path", "money.py"));
        let answer = format!("{once}{once}</｜DSML｜ calls>");
        let calls = parse_all(&answer);
        assert_eq!(calls.len(), 1, "повтор не схлопнулся: {calls:?}");
    }

    /// Byte-for-byte the answers of the W05-P2-R4 run (#277) that the parser refused, and one
    /// that it read. The recoverable shape is a mangled `arguments` tag; the others have no tool
    /// name to run and must say so instead of disappearing.
    const P4_BARE_PARAMETERS: &str =
        include_str!("../tests/fixtures/m9d-w05-param/probe-answer-2-bare-parameters.txt");
    const P4_NAMELESS_CLOSE: &str =
        include_str!("../tests/fixtures/m9d-w05-param/probe-answer-4-nameless-close.txt");
    const P4_ARGUMENTS_JSON: &str =
        include_str!("../tests/fixtures/m9d-w05-param/editor-dom-answer-7-arguments-json.txt");
    const P4_MANGLED_ARGUMENTS: &str =
        include_str!("../tests/fixtures/m9d-w05-param/editor-inv-answer-2-malformed-arguments.txt");

    #[test]
    fn p4_arguments_json_in_place_of_a_parameter_is_read() {
        // The editor-dom answer: five invokes whose whole body is `parameter name="arguments"` with
        // a JSON object. The invoke names the tool and the object is its arguments, so every call
        // is unambiguous and must run — this is the positive form the issue asks to accept.
        let calls = parse_all(P4_ARGUMENTS_JSON);
        assert_eq!(calls.len(), 5, "пять чтений потеряны: {calls:?}");
        let paths: Vec<_> = calls.iter().map(|call| call.arg("path")).collect();
        assert_eq!(
            paths,
            [
                Some("money.py"),
                Some("formatting.py"),
                Some("receipt.py"),
                Some("test_money.py"),
                Some("test_receipt.py")
            ],
            "{calls:?}"
        );
        assert!(calls.iter().all(|call| call.name == "read"), "{calls:?}");
        assert_eq!(calls[0].arguments, serde_json::json!({"path": "money.py"}));
    }

    #[test]
    fn p4_mangled_arguments_tag_is_recovered() {
        // The editor-inv answer: `parameter name="arguments": {…}` — the provider wrote `:` where
        // `>` belonged, so the `>` of the close tag ended the opening tag. The invoke name is
        // declared and exactly one whole JSON object follows, so the call is unambiguous.
        let (calls, issues) = parse_all_reported(P4_MANGLED_ARGUMENTS);
        assert_eq!(calls.len(), 1, "вызов не восстановлен: {calls:?}");
        assert_eq!(calls[0].name, "read");
        assert_eq!(
            calls[0].arguments,
            serde_json::json!({"path": "rollouts/001.md"})
        );
        assert!(
            issues.is_empty(),
            "восстановленный вызов — не ошибка: {issues:?}"
        );
    }

    #[test]
    fn p4_bare_parameters_are_refused_with_a_named_error() {
        // The base answer: two whole invokes, then five `parameter` tags with no `invoke` at all.
        // The name is unknown, so nothing may run; the refusable part must not vanish silently.
        let (calls, issues) = parse_all_reported(P4_BARE_PARAMETERS);
        assert_eq!(
            calls.len(),
            2,
            "два целых invoke должны прочитаться: {calls:?}"
        );
        assert_eq!(calls[0].arg("path"), Some("AGENTS.md"));
        assert_eq!(calls[1].arg("path"), Some("README.md"));
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].kind, ParseIssueKind::OrphanParameter);
        assert!(
            issues[0].detail.contains("path"),
            "ошибка называет ключ: {}",
            issues[0].detail
        );
        assert!(
            issues[0].line().contains("ошибка разбора DSML"),
            "{}",
            issues[0].line()
        );
    }

    #[test]
    fn p4_nameless_parameter_close_is_refused_not_guessed() {
        // The base answer 4: the closing tags are nameless `</｜DSML｜>`, and after the first call
        // the `invoke` lines are gone. Nothing here can be rebuilt into a call.
        let (calls, issues) = parse_all_reported(P4_NAMELESS_CLOSE);
        assert!(calls.is_empty(), "вызов из битого блока: {calls:?}");
        assert!(
            issues
                .iter()
                .any(|issue| issue.kind == ParseIssueKind::UnreadableInvoke),
            "нет явной ошибки разбора: {issues:?}"
        );
        assert!(
            issues.iter().all(|issue| !issue.line().is_empty()),
            "{issues:?}"
        );
    }

    #[test]
    fn p4_a_refusal_is_named_for_the_uncertain_form_only() {
        // Two whole invokes and no damaged tag: nothing is refused, so nothing is reported.
        let answer = dsml(&format!(
            "{}{}",
            dsml_invoke("read", &dsml_parameter("path", "a.txt")),
            dsml_invoke("read", &dsml_parameter("path", "b.txt")),
        ));
        let (calls, issues) = parse_all_reported(&answer);
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(issues.is_empty(), "лишняя ошибка: {issues:?}");
    }

    #[test]
    fn p4_arguments_parameter_without_a_json_object_is_refused() {
        // A mangled tag that does not hold exactly one whole JSON object is not recovered: the
        // call would run with no argument, which is the silent-drop failure in another costume.
        for attrs in [
            r#" name="arguments": {"path": "a.txt"#, // cut inside the object
            r#" name="arguments": {"path": "a.txt"} x"#, // junk after the object
            r#" name="path": {"path": "a.txt"}"#,    // the wrong key
        ] {
            let answer = format!(
                "<｜DSML｜ calls>\n<｜DSML｜ invoke name=\"read\">\n<｜DSML｜ parameter{attrs}</｜DSML｜ parameter>\n</｜DSML｜ invoke>\n</｜DSML｜ calls>"
            );
            let (calls, issues) = parse_all_reported(&answer);
            assert!(calls.is_empty(), "{attrs}: вызов из догадки: {calls:?}");
            assert!(
                issues
                    .iter()
                    .any(|issue| issue.kind == ParseIssueKind::UnreadableArguments),
                "{attrs}: нет ошибки разбора: {issues:?}"
            );
        }
    }

    #[test]
    fn p4_one_block_yields_no_more_than_one_call_per_invoke() {
        // Fail-closed: an invoke is one call even when its parameters repeat `arguments`.
        let answer = format!(
            "<｜DSML｜ calls>\n<｜DSML｜ invoke name=\"read\">\n<｜DSML｜ parameter name=\"arguments\" string=\"false\">{}</｜DSML｜ parameter>\n<｜DSML｜ parameter name=\"arguments\" string=\"false\">{}</｜DSML｜ parameter>\n</｜DSML｜ invoke>\n</｜DSML｜ calls>",
            r#"{"path": "a.txt"}"#, r#"{"path": "b.txt"}"#,
        );
        let calls = parse_all(&answer);
        assert_eq!(calls.len(), 1, "два arguments — не два вызова: {calls:?}");
        assert_eq!(
            calls[0].arguments,
            serde_json::json!({"path": "b.txt"}),
            "последний arguments побеждает, как и раньше: {calls:?}"
        );
    }

    #[test]
    fn dsml_truncated_is_ignored() {
        // Cut off inside a parameter: nothing to run, and nothing panics.
        let truncated = "<｜DSML｜ calls>\n<｜DSML｜ invoke name=\"read\">\n<｜DSML｜ parameter \
                         name=\"path\" string=\"true\">a.txt";
        assert!(parse_all(truncated).is_empty());

        // A whole block cut off after a good fenced call keeps that call and drops the tail.
        let answer = format!("{}\n{truncated}", block("a"));
        let calls = parse_all(&answer);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].arg("path"), Some("a"));
    }

    #[test]
    fn a_truncated_tool_block_is_reported_even_when_a_prefix_parsed() {
        // No opening fence at all: the JSON object is whole, the envelope is not.
        let cut = "Начинаю.\n\n```tool\n{\"name\":\"write\",\"arguments\":{\"path\":\"a.txt\",\"content\":\"hi\"}\n";
        assert!(truncated_tool_block(cut), "{cut}");
        // A complete block is not a truncation.
        assert!(!truncated_tool_block(&block("a")));
        // A good call before a cut DSML tail is still a truncated answer: the tail is a prefix of
        // something the model meant to say, so the whole answer is incomplete.
        let mixed = format!(
            "{}\n<｜DSML｜ calls>\n<｜DSML｜ invoke name=\"read\">\n<｜DSML｜ parameter name=\"path\" string=\"true\">a.txt",
            block("a")
        );
        assert!(truncated_tool_block(&mixed), "{mixed}");
    }

    #[test]
    fn dsml_direct_parameters_and_typed_json() {
        let answer = dsml(&dsml_invoke(
            "bash",
            &format!(
                "{}{}{}",
                dsml_parameter("command", "ls -la"),
                "<｜DSML｜ parameter name=\"timeout_ms\" string=\"false\">5000</｜DSML｜ parameter>\n",
                "<｜DSML｜ parameter name=\"options\" string=\"false\">{\"all\":true}</｜DSML｜ \
                 parameter>\n",
            ),
        ));
        let calls = parse_all(&answer);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].name, "bash");
        assert_eq!(
            calls[0].arguments,
            serde_json::json!({"command": "ls -la", "timeout_ms": 5000, "options": {"all": true}})
        );
    }

    #[test]
    fn dsml_name_parameter_without_invoke_name() {
        let invoke = format!(
            "<｜DSML｜ invoke>{}{}</｜DSML｜ invoke>\n",
            dsml_parameter("name", "read"),
            dsml_parameter("path", "a.txt"),
        );
        let calls = parse_all(&dsml(&invoke));
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].name, "read");
        assert_eq!(calls[0].arguments, serde_json::json!({"path": "a.txt"}));
    }

    #[test]
    fn dsml_task_invoke_keeps_name_argument() {
        let answer = dsml(&dsml_invoke(
            "task",
            &format!(
                "{}{}",
                dsml_parameter("name", "editor-inv"),
                dsml_parameter("task", "прочитай calc.py"),
            ),
        ));
        let calls = parse_all(&answer);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].name, "task");
        assert_eq!(calls[0].arg("name"), Some("editor-inv"));
    }

    #[test]
    fn mixed_fenced_and_dsml_keep_answer_order() {
        let answer = format!(
            "{}\n{}",
            block("a"),
            dsml(&dsml_invoke("bash", &dsml_parameter("command", "ls")))
        );
        let calls = parse_all(&answer);
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!(calls[0].name, "read");
        assert_eq!(calls[1].name, "bash");
    }

    #[test]
    fn mixed_fenced_and_dsml_duplicates_collapse() {
        let answer = format!(
            "{}\n{}",
            block("a.txt"),
            dsml(&dsml_invoke("read", &dsml_parameter("path", "a.txt")))
        );
        let calls = parse_all(&answer);
        assert_eq!(
            calls.len(),
            1,
            "одинаковые вызовы разных форматов: {calls:?}"
        );
    }

    /// One DSML `calls` block, built here so the tests read as the shape.
    fn dsml(invokes: &str) -> String {
        format!("<｜DSML｜ calls>\n{invokes}</｜DSML｜ calls>")
    }

    /// Byte-for-byte the sixth answer of the W05 run from report #256: the provider wrote the tag
    /// `<tool`, a newline and the call JSON, with no opening fence at all. The old parser found no
    /// block, so the call was lost and the step counted as empty.
    const W05_BARE_TOOL: &str =
        include_str!("../tests/fixtures/m9d-w05-bare-tool/answer-6-bare-tool.txt");

    #[test]
    fn w05_bare_tool_answer_is_one_call() {
        let calls = parse_all(W05_BARE_TOOL);
        assert_eq!(
            calls.len(),
            1,
            "вызов без открывающего блока потерян: {calls:?}"
        );
        assert_eq!(calls[0].name, "bash");
        assert_eq!(
            calls[0].arguments,
            serde_json::json!({"command": "python3 -m unittest -q"})
        );
    }

    #[test]
    fn bare_tool_accepts_both_bars_and_leading_spaces() {
        for bar in ["｜tool", "|tool"] {
            let answer = format!(
                "  <{bar}\n{{\"name\": \"read\", \"arguments\": {{\"path\": \"a.txt\"}}}}\n"
            );
            let calls = parse_all(&answer);
            assert_eq!(calls.len(), 1, "{bar}: {calls:?}");
            assert_eq!(calls[0].arg("path"), Some("a.txt"));
        }
    }

    #[test]
    fn bare_tool_accepts_the_json_on_the_tag_line() {
        // The provider does not have to break the line after the tag: both layouts are one call.
        let answer = "<｜tool {\"name\": \"bash\", \"arguments\": {\"command\": \"ls\"}}";
        let calls = parse_all(answer);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].arg("command"), Some("ls"));
    }

    #[test]
    fn bare_tool_without_any_closing_fence_is_still_a_call() {
        // The JSON is complete and nothing follows it: the closing fence was never written.
        let answer = "<｜tool\n{\"name\": \"bash\", \"arguments\": {\"command\": \"ls\"}}";
        let calls = parse_all(answer);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].arg("command"), Some("ls"));
    }

    #[test]
    fn bare_tool_fails_closed_on_broken_or_truncated_json() {
        // Cut inside the object, cut after a complete key, and syntactically broken.
        for body in [
            "{\"name\": \"bash\", \"arguments\": {\"command\": \"ls\"",
            "{\"name\": \"bash\",",
            "{\"name\": \"bash\", \"arguments\": {\"command\": \"ls\"}",
            "{name: bash}",
        ] {
            let answer = format!("<｜tool\n{body}\n");
            let calls = parse_all(&answer);
            assert!(
                calls.is_empty(),
                "неполный JSON не должен дать вызов: {body} -> {calls:?}"
            );
        }
    }

    #[test]
    fn bare_tool_in_the_middle_of_a_line_is_prose() {
        let answer = "Инструмент вызывается так: <｜tool\n{\"name\": \"bash\", \"arguments\": \
                      {\"command\": \"rm -rf /\"}}\n";
        let calls = parse_all(answer);
        assert!(
            calls.is_empty(),
            "тег посреди строки — это текст о протоколе: {calls:?}"
        );
    }

    #[test]
    fn bare_tool_inside_a_fence_is_an_example_not_a_call() {
        // A fenced `text` block that quotes the form: the surrounding fence is not a tool fence,
        // and its body is skipped whole, so the quoted tag never becomes a call.
        let answer = "Пример:\n```text\n<｜tool\n{\"name\": \"bash\", \"arguments\": {\"command\": \
                      \"ls\"}}\n```\n";
        let calls = parse_all(answer);
        assert!(
            calls.is_empty(),
            "тег внутри fenced-примера — не вызов: {calls:?}"
        );

        // The same inside a `tool` fence that carries prose around it: still no call.
        let answer = "```tool\n<｜tool\n{\"name\": \"bash\", \"arguments\": {\"command\": \
                      \"ls\"}}\n```\n";
        let calls = parse_all(answer);
        assert!(
            calls.is_empty(),
            "тег внутри tool-блока с прозой — не вызов: {calls:?}"
        );
    }

    #[test]
    fn bare_tool_with_trailing_prose_is_rejected() {
        let answer =
            "<｜tool\n{\"name\": \"bash\", \"arguments\": {\"command\": \"ls\"}} а ещё вот\n";
        let calls = parse_all(answer);
        assert!(
            calls.is_empty(),
            "проза после объекта — не полный вызов: {calls:?}"
        );
    }

    #[test]
    fn bare_tool_keeps_answer_order_with_fenced_blocks() {
        let answer = format!(
            "{}\n<｜tool\n{{\"name\": \"bash\", \"arguments\": {{\"command\": \"ls\"}}}}\n",
            block("a")
        );
        let calls = parse_all(&answer);
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!(calls[0].arg("path"), Some("a"));
        assert_eq!(calls[1].name, "bash");
    }

    #[test]
    fn bare_tool_duplicate_collapses_and_braces_inside_strings_do_not_end_it() {
        let answer = "<｜tool\n{\"name\": \"write\", \"arguments\": {\"path\": \"a.txt\", \
                      \"content\": \"fn main() { }\"}}\n";
        let calls = parse_all(answer);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].arg("content"), Some("fn main() { }"));

        let doubled = format!("{answer}{answer}");
        let calls = parse_all(&doubled);
        assert_eq!(calls.len(), 1, "повтор не схлопнулся: {calls:?}");
    }

    fn dsml_invoke(name: &str, parameters: &str) -> String {
        format!("<｜DSML｜ invoke name=\"{name}\">\n{parameters}</｜DSML｜ invoke>\n")
    }

    fn dsml_parameter(name: &str, value: &str) -> String {
        format!("<｜DSML｜ parameter name=\"{name}\">{value}</｜DSML｜ parameter>\n")
    }

    /// One fenced tool block, built here so the test text stays readable.
    fn block(path: &str) -> String {
        let fence = "`".repeat(3);
        format!(
            "{fence}tool\n{{\"name\": \"read\", \"arguments\": {{\"path\": \"{path}\"}}}}\n{fence}\n"
        )
    }

    #[cfg(unix)]
    #[test]
    fn esc_kills_a_running_command_instead_of_waiting_it_out() {
        let root = temp_root("bash-cancel");
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut context = context(&root);
        context.bash_timeout = Duration::from_secs(30);
        context.cancel = Some(flag.clone());

        let raiser = {
            let flag = flag.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
            })
        };
        let call = ToolCall {
            name: "bash".into(),
            arguments: serde_json::json!({"command": "sleep 20"}),
        };
        let started = std::time::Instant::now();
        let text = execute(&call, &context).expect("bash").shown;
        raiser.join().expect("raiser");

        assert!(text.contains("прервано"), "{text}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "команда не должна доживать до таймаута: {:?}",
            started.elapsed()
        );
    }

    #[cfg(unix)]
    #[test]
    fn bash_reports_output_and_the_exit_code() {
        let root = temp_root("bash");
        let call = ToolCall {
            name: "bash".into(),
            arguments: serde_json::json!({"command": "echo hi; echo oops >&2; exit 3"}),
        };
        let text = execute(&call, &context(&root)).expect("bash").shown;
        assert!(text.contains("hi"), "{text}");
        assert!(text.contains("[stderr]\noops"), "{text}");
        assert!(text.contains("[exit 3]"), "{text}");
    }

    #[test]
    fn paths_outside_the_repository_are_refused() {
        let root = temp_root("escape");
        for path in ["../secrets", "/etc/passwd"] {
            let call = ToolCall {
                name: "read".into(),
                arguments: serde_json::json!({"path": path}),
            };
            assert!(
                execute(&call, &context(&root)).is_err(),
                "{path} was accepted"
            );
        }
    }
}
