//! Permissions: what may run without asking, what may never run, and what needs a human.
//!
//! Two kinds of rule exist for `bash`, and they are not interchangeable:
//!
//! - `bash:<glob>` allows command lines by shape. Because a glob never saw the arguments it will
//!   carry, such a rule is only trusted when the line is [`plain`]: no substitutions, no
//!   redirection, no subshells, and no wrapper program (`sh`, `timeout`, `python3`, …) that runs
//!   its own arguments. That wrapper guard stays exactly as strict as it was; nothing here relaxes
//!   it.
//! - `bash-exact:<command>` allows one command line, plus at most one closed, read-only check
//!   tail: `2>&1`, `| head -<N>`, `2>&1 | head -<N>`, and the same with `tail -<N>` for `1..=9999`.
//!   The tail is enumerated, not parsed loosely, so a second pipe, a redirection, a substitution
//!   or an argument after `<N>` is not part of it and the line is not allowed. `deny` is still
//!   evaluated first with the ordinary matcher, so `bash:rm -rf *` beats `bash-exact:rm -rf /tmp/x`.
//!
//! The exact kind exists for one job: a pilot plan declares the check command for its task, and
//! the agent must be able to run exactly that line — not whatever else starts with the same word.

use serde::Deserialize;

/// The permissions file, resolved inside the harness root.
pub const PERMISSIONS_FILE: &str = "permissions.yaml";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Matched an `allow` rule: run it.
    Allow,
    /// Matched a `deny` rule: refuse, and tell the model.
    Deny,
    /// Matched nothing: ask the human.
    Ask,
}

/// Rules as written in the harness: `<tool>:<glob>` per line. Deny always wins over allow, and
/// anything unmatched is a question — the safe default is the absence of a rule, not its presence.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Permissions {
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub deny: Vec<String>,
}

/// The prefix that marks a rule as exact rather than glob-shaped.
pub const EXACT_RULE_PREFIX: &str = "bash-exact:";

impl Permissions {
    /// The rules a run inside a copy works with: it may write inside that copy.
    ///
    /// A candidate tree is a copy of the project, and a role that cannot write its own copy can
    /// propose nothing — the shipped rules carry no `write` at all, because a session asks the
    /// human instead, and a copy has nobody to ask. This is not a wider surface: `deny` still
    /// wins, the tool still refuses paths outside the copy, and `editable` still names the files
    /// an editor may touch.
    pub fn editing(&self) -> Permissions {
        let mut copy = self.clone();
        copy.allow.push("write:*".to_string());
        copy.allow.push("edit:*".to_string());
        // A rule about a file is about the file, not about one way of reaching it. The shipped
        // rules say `write:.env*` and `write:*id_rsa*`; an allowance for `edit` that did not carry
        // those bans over would hand back exactly what they forbid.
        for rule in &self.deny {
            if let Some(rest) = rule.strip_prefix("write:") {
                copy.deny.push(format!("edit:{rest}"));
            }
        }
        copy
    }

    /// Read `permissions.yaml` from the harness root; a missing file means "ask about everything".
    pub fn load(harness_root: &std::path::Path) -> Result<Permissions, String> {
        let path = harness_root.join(PERMISSIONS_FILE);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Permissions::default());
            }
            Err(err) => return Err(format!("{}: {err}", path.display())),
        };
        serde_norway::from_str(&text).map_err(|err| format!("{}: {err}", path.display()))
    }

    pub fn decide(&self, tool: &str, argument: &str) -> Verdict {
        // An exact rule is about the whole line, so it is matched before the line is split into
        // pieces. It is only a fallback for a verdict that would otherwise be a question: `deny`
        // is decided below, on the same pieces as ever, and wins over it.
        let exact = tool == "bash" && self.exact_allowed(argument);
        // A shell line is a chain, not a word: `pwd && ls` asks today because the whole line
        // matches no rule, while both halves are harmless. Each piece is decided on its own, and
        // the strictest verdict wins — one denied piece denies the line.
        let parts = if tool == "bash" {
            commands(argument)
        } else {
            vec![argument.to_string()]
        };
        if parts.is_empty() {
            return Verdict::Ask;
        }
        let mut verdict = Verdict::Allow;
        for part in &parts {
            if self.matches(&self.deny, tool, part) {
                return Verdict::Deny;
            }
            // A denied command hidden inside a substitution still denies the whole line: `deny` is
            // about what runs, and `$(rm -rf build)` runs.
            if tool == "bash"
                && nested_commands(part)
                    .iter()
                    .any(|inner| self.matches(&self.deny, tool, inner))
            {
                return Verdict::Deny;
            }
            if !self.matches(&self.allow, tool, part) {
                verdict = Verdict::Ask;
            } else if tool == "bash" && !plain(part) {
                // The rule matched the text, but the shell reads the same text differently:
                // `echo $(rm -rf ~)` and `echo x > y` both start with an allowed word and do
                // something the rule never agreed to. Such a piece goes to the human instead.
                verdict = Verdict::Ask;
            }
        }
        if verdict == Verdict::Ask && exact {
            // The line is fixed by the plan and equal character for character; there is nothing
            // to add and so nothing for the wrapper guard to protect. See the module docs.
            return Verdict::Allow;
        }
        verdict
    }

    /// Remember an answer for the rest of the session: `bash:cargo *` for a command, the exact
    /// argument for everything else. Never written back to the tree — a session grant is not a rule.
    pub fn grant(&mut self, tool: &str, argument: &str) {
        let rule = if tool == "bash" {
            let first = argument.split_whitespace().next().unwrap_or_default();
            if first.is_empty() {
                return;
            }
            format!("bash:{first} *")
        } else {
            format!("{tool}:{argument}")
        };
        if !self.allow.contains(&rule) {
            self.allow.push(rule);
        }
    }

    fn matches(&self, rules: &[String], tool: &str, argument: &str) -> bool {
        rules.iter().any(|rule| rule_matches(rule, tool, argument))
    }

    /// Does an `allow` rule of the exact kind name this whole line?
    ///
    /// The line is the command itself, or the command followed by exactly one closed and
    /// read-only check tail: `2>&1`, `| head -<N>`, `2>&1 | head -<N>`, and the same with `tail`.
    /// The tail is a fixed set of shapes, not a shell parse: anything after `<N>`, a second pipe,
    /// `| tee`, `| sh`, a redirection to a file, a substitution or a backtick is outside it.
    fn exact_allowed(&self, argument: &str) -> bool {
        let argument = argument.trim();
        if argument.is_empty() {
            return false;
        }
        self.allow.iter().any(|rule| {
            let Some(command) = rule.strip_prefix(EXACT_RULE_PREFIX) else {
                return false;
            };
            let command = command.trim();
            if command.is_empty() {
                return false;
            }
            if command == argument {
                return true;
            }
            let Some(rest) = argument.strip_prefix(command) else {
                return false;
            };
            matches_check_tail(rest)
        })
    }
}

/// Is `rest` one of the closed check tails, with nothing after it?
fn matches_check_tail(rest: &str) -> bool {
    let rest = match rest.strip_prefix(" 2>&1") {
        Some("") => return true,
        Some(after) => after,
        None => rest,
    };
    let Some(page) = rest.strip_prefix(" | ") else {
        return false;
    };
    let Some(count) = page
        .strip_prefix("head -")
        .or_else(|| page.strip_prefix("tail -"))
    else {
        return false;
    };
    page_number(count)
}

/// The page size of `head`/`tail`: digits only, 1..=9999, and nothing after them.
fn page_number(text: &str) -> bool {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    text.parse::<u32>()
        .is_ok_and(|value| (1..=9999).contains(&value))
}

/// The commands of a shell line: `&&`, `||`, `;`, `|` and newlines separate them, and quoting
/// is respected so that `echo "a | b"` stays one command.
fn commands(line: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(open) => {
                current.push(c);
                if c == open {
                    quote = None;
                }
            }
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    current.push(c);
                }
                '&' | '|' | ';' | '\n' => {
                    // `&&` and `||` are one separator, not two.
                    if matches!(c, '&' | '|') && chars.peek() == Some(&c) {
                        chars.next();
                    }
                    let piece = current.trim();
                    if !piece.is_empty() {
                        parts.push(piece.to_string());
                    }
                    current.clear();
                }
                _ => current.push(c),
            },
        }
    }
    let piece = current.trim();
    if !piece.is_empty() {
        parts.push(piece.to_string());
    }
    parts
}

/// Is this piece a command that means what it says?
///
/// Only then may a rule allow it without asking. An unquoted `$` or backtick runs a program inside
/// the line, `>` and `<` touch files the rule never named, parentheses and braces open subshells
/// and expand lists, and a backslash can hide any of them from a reader. Quoted text is ignored:
/// `cargo run -- --pattern 'a | b'` is one harmless command with a pipe character in an argument.
///
/// Single quotes are text: `'$(rm -rf ~)'` is a string. Double quotes are not — the shell still
/// expands `$` and backticks inside them, so `echo "$(touch /tmp/x)"` runs `touch` and
/// `cat "$HOME/.ssh/id_rsa"` opens a file the rule never named. Only `"…"` that neither expands
/// nor substitutes is one harmless command with an argument in it.
///
/// The first word matters too: `timeout 5 rm -rf build` starts with a word nobody fears and runs
/// `rm`. These are the wrappers — programs whose whole job is to run their arguments. `find` is
/// not one of them: it is a wrapper only through `-exec` and its kin, so its own arguments are
/// read instead of the whole program being refused (see [`find_is_read_only`]).
fn plain(piece: &str) -> bool {
    let words = shell_words(piece);
    if let Some(first) = words.first() {
        if is_find(first) {
            if !find_is_read_only(&words) {
                return false;
            }
        } else if wrapper(first) {
            return false;
        }
    }
    let mut quote: Option<char> = None;
    for c in piece.chars() {
        match quote {
            Some(open) => {
                if c == open {
                    quote = None;
                } else if open == '"' && (c == '$' || c == '`') {
                    return false;
                }
            }
            None => match c {
                '\'' | '"' => quote = Some(c),
                '$' | '`' | '>' | '<' | '(' | ')' | '{' | '}' | '\\' => return false,
                _ => {}
            },
        }
    }
    quote.is_none()
}

/// The words of one command as the shell hands them over: quotes are removed and glued to their
/// neighbours, so `-e"xec"` is the same word as `-exec`.
fn shell_words(piece: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    for c in piece.chars() {
        match quote {
            Some(open) => {
                if c == open {
                    quote = None;
                } else {
                    word.push(c);
                }
            }
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    started = true;
                }
                c if c.is_whitespace() => {
                    if started {
                        words.push(std::mem::take(&mut word));
                        started = false;
                    }
                }
                c => {
                    word.push(c);
                    started = true;
                }
            },
        }
    }
    if started {
        words.push(word);
    }
    words
}

/// Is this word `find`, possibly by an absolute path?
fn is_find(word: &str) -> bool {
    word.rsplit('/').next().unwrap_or(word) == "find"
}

/// Is this `find` line one that only reads?
///
/// `find` is a wrapper only while it carries a predicate that runs a program or writes a file:
/// `-exec`, `-execdir`, `-ok`, `-okdir`, `-delete`, `-fprint`, `-fls` and everything else outside
/// the read-only list. Any such predicate is a question. The list is deliberately closed: a new
/// `find` flag is not allowed merely because nobody has abused it yet.
fn find_is_read_only(words: &[String]) -> bool {
    const READ_ONLY: [&str; 16] = [
        "-name",
        "-iname",
        "-path",
        "-type",
        "-maxdepth",
        "-mindepth",
        "-mtime",
        "-size",
        "-newer",
        "-print",
        "-not",
        "-a",
        "-o",
        "!",
        "(",
        ")",
    ];
    words
        .iter()
        .skip(1)
        .all(|word| !word.starts_with('-') || READ_ONLY.contains(&word.as_str()))
}

/// Programs that run other programs, so that allowing the wrapper allows everything it carries.
fn wrapper(word: &str) -> bool {
    const WRAPPERS: [&str; 16] = [
        "sh", "bash", "zsh", "dash", "eval", "exec", "xargs", "env", "nohup", "timeout", "nice",
        "watch", "sudo", "su", "awk", "perl",
    ];
    let name = word.rsplit('/').next().unwrap_or(word);
    WRAPPERS.contains(&name)
        || ["python", "node", "ruby", "perl", "lua", "php"]
            .iter()
            .any(|lang| name == *lang || name.starts_with(&format!("{lang}3")))
}

/// The commands hidden inside `$( … )` and backticks. Not a parser: enough to see that a denied
/// command is in there, because the rest of the piece will be a question anyway.
fn nested_commands(piece: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = piece;
    while let Some(start) = rest.find("$(") {
        rest = &rest[start + 2..];
        let end = rest.find(')').unwrap_or(rest.len());
        out.push(rest[..end].trim().to_string());
        rest = &rest[end..];
    }
    let mut rest = piece;
    while let Some(start) = rest.find('`') {
        rest = &rest[start + 1..];
        let end = rest.find('`').unwrap_or(rest.len());
        out.push(rest[..end].trim().to_string());
        rest = &rest[end..];
    }
    out
}

/// A glob rule is `<tool>:<glob>`; the tool part is matched exactly (or by `*`), the rest as a
/// glob against the argument — the path for file tools, the command line for `bash`.
///
/// `bash-exact:` is a different kind and is not a glob: [`Permissions::exact_allowed`] reads it,
/// and this matcher never sees it as a rule for `bash`.
fn rule_matches(rule: &str, tool: &str, argument: &str) -> bool {
    let Some((rule_tool, pattern)) = rule.split_once(':') else {
        return false;
    };
    let rule_tool = rule_tool.trim();
    if rule_tool != "*" && rule_tool != tool {
        return false;
    }
    glob_matches(pattern.trim(), argument)
}

/// `*` matches any run of characters, everything else matches itself.
pub fn glob_matches(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0usize, 0usize);
    // Where to resume if the current `*` turns out to have matched too little.
    let mut star: Option<(usize, usize)> = None;

    while t < text.len() {
        if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if p < pattern.len() && pattern[p] == text[t] {
            p += 1;
            t += 1;
        } else if let Some((star_p, star_t)) = star {
            p = star_p + 1;
            t = star_t + 1;
            star = Some((star_p, star_t + 1));
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

/// One line for the terminal and the transcript.
pub fn describe(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Allow => "allow",
        Verdict::Deny => "deny",
        Verdict::Ask => "ask",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ban_on_a_file_survives_the_allowance_for_another_tool() {
        // The shipped rules forbid `write:.env*` and say nothing about `edit`: an editor that was
        // handed `edit:*` without the ban would reach the same file by the other door.
        let rules = Permissions {
            allow: vec!["read:*".into()],
            deny: vec!["write:.env*".into(), "write:.git/*".into()],
        };
        let editing = rules.editing();
        assert_eq!(editing.decide("write", ".env"), Verdict::Deny);
        assert_eq!(editing.decide("edit", ".env"), Verdict::Deny);
        assert_eq!(editing.decide("edit", ".env.local"), Verdict::Deny);
        assert_eq!(editing.decide("edit", ".git/config"), Verdict::Deny);
        // Everything else is still allowed: the copy has to be editable, or nothing is proposed.
        assert_eq!(editing.decide("edit", "systemprompt.md"), Verdict::Allow);
        assert_eq!(editing.decide("write", "guardrails.md"), Verdict::Allow);
        // A `deny` that is not about writing is carried over untouched, and never mirrored.
        let other = Permissions {
            allow: vec![],
            deny: vec!["bash:rm -rf *".into()],
        };
        let editing = other.editing();
        assert_eq!(editing.decide("bash", "rm -rf build"), Verdict::Deny);
        assert!(!editing.deny.iter().any(|rule| rule.starts_with("edit:")));
    }

    #[test]
    fn a_compound_command_is_allowed_only_when_every_piece_is() {
        let rules = shell();
        // The live case: `pwd && ls -la` asked because the whole line matched no rule.
        assert_eq!(rules.decide("bash", "ls -la && pwd"), Verdict::Allow);
        assert_eq!(rules.decide("bash", "ls; pwd"), Verdict::Allow);
        assert_eq!(rules.decide("bash", "ls | wc -l"), Verdict::Allow);
    }

    #[test]
    fn one_denied_piece_denies_the_whole_line() {
        let rules = shell();
        assert_eq!(rules.decide("bash", "ls && rm -rf build"), Verdict::Deny);
        assert_eq!(
            rules.decide("bash", "cargo test; sudo reboot"),
            Verdict::Deny
        );
    }

    #[test]
    fn an_allowed_word_does_not_allow_what_it_carries() {
        // The whole point: `echo` is on the list, but these lines do not echo.
        let mut rules = shell();
        rules.allow.push("bash:echo *".into());
        assert_eq!(rules.decide("bash", "echo привет"), Verdict::Allow);
        assert_eq!(rules.decide("bash", "echo $(rm -rf build)"), Verdict::Deny);
        assert_eq!(rules.decide("bash", "echo `whoami`"), Verdict::Ask);
        assert_eq!(rules.decide("bash", "echo x > notes.txt"), Verdict::Ask);
        assert_eq!(rules.decide("bash", "echo x >> notes.txt"), Verdict::Ask);
        assert_eq!(rules.decide("bash", "cat < notes.txt"), Verdict::Ask);
        assert_eq!(rules.decide("bash", "ls {a,b}"), Verdict::Ask);
        assert_eq!(rules.decide("bash", "ls \\; rm -rf build"), Verdict::Deny);
    }

    #[test]
    fn a_read_only_find_is_a_plain_command() {
        // The live failure: `bash:find *` matched, but `find` was refused as a wrapper, so every
        // search in the pilot went to the human. Reading a tree is reading.
        let rules = find_rules();
        for line in [
            "find . -name '*.py' -type f",
            "find . -type f -name \"*.rs\"",
            "find src -maxdepth 2 -type d -print",
            "find . -name a -o -name b",
            "find . ! -name '*.tmp'",
            "find . -name '*.py' -newer Cargo.toml",
            "find . '(' -name '*.py' -o -name '*.rs' ')' -type f",
        ] {
            assert_eq!(rules.decide("bash", line), Verdict::Allow, "{line}");
        }
    }

    #[test]
    fn a_find_that_runs_or_writes_is_still_a_question() {
        // The wrapper guard is not relaxed: only the read-only predicate list is plain.
        let rules = find_rules();
        for line in [
            "find . -exec rm -rf build \\;",
            "find . -execdir rm -rf build \\;",
            "find . -ok rm {} \\;",
            "find . -okdir rm {} \\;",
            "find . -delete",
            "find . -fprint out.txt",
            "find . -fls out.txt",
            "find . -name x > out.txt",
            "find . -name x | sh",
            "find . $(rm -rf build)",
            "find . -e\"xec\" rm -rf build",
            "find . \"-exec\" rm -rf build",
            "find . -e\\xec rm -rf build",
            "find -L . -name '*.py'",
        ] {
            let verdict = rules.decide("bash", line);
            assert!(
                matches!(verdict, Verdict::Ask | Verdict::Deny),
                "{line}: {verdict:?}"
            );
        }
    }

    #[test]
    fn a_wrapper_does_not_lend_its_permission_to_its_arguments() {
        // `timeout` and `env` are on the allowlist in no time at all, and then `rm` is too.
        let mut rules = shell();
        for wrapper in ["timeout *", "env *", "xargs *", "find *", "sudo *"] {
            rules.allow.push(format!("bash:{wrapper}"));
        }
        assert_eq!(rules.decide("bash", "timeout 5 rm -rf build"), Verdict::Ask);
        assert_eq!(rules.decide("bash", "env rm -rf build"), Verdict::Ask);
        assert_eq!(
            rules.decide("bash", "find . -exec rm -rf build"),
            Verdict::Ask
        );
        // An explicit deny still wins outright.
        assert_eq!(rules.decide("bash", "sudo rm -rf build"), Verdict::Deny);
    }

    #[test]
    fn a_substitution_inside_double_quotes_is_not_plain() {
        // A quoted pipe is text; a quoted `$( )` is a program. Both look quoted to a naive reader,
        // and `echo *` is exactly the rule that would let the second one through.
        let mut rules = shell();
        rules.allow.push("bash:echo *".into());
        rules.allow.push("bash:cat *".into());
        for line in [
            "echo \"$(touch /tmp/marker)\"",
            "echo \"`touch /tmp/marker`\"",
            "echo \"${HOME}\"",
        ] {
            assert_eq!(
                rules.decide("bash", line),
                Verdict::Ask,
                "строка должна идти вопросом: {line}"
            );
        }
        // A denied command inside double quotes is still denied — the ban is about what runs.
        assert_eq!(
            rules.decide("bash", "echo \"a\" && echo \"$(rm -rf build)\""),
            Verdict::Deny
        );
        // Single quotes are text, and so is a quote with nothing to expand in it.
        assert_eq!(
            rules.decide("bash", "echo '$(touch /tmp/marker)'"),
            Verdict::Allow
        );
        assert_eq!(rules.decide("bash", "echo \"just words\""), Verdict::Allow);
    }

    #[test]
    fn a_quoted_pipe_is_still_one_harmless_command() {
        // The rule against metacharacters must not turn ordinary quoted arguments into questions.
        let mut rules = shell();
        rules.allow.push("bash:grep *".into());
        assert_eq!(
            rules.decide("bash", "grep -n 'a | b' src/main.rs"),
            Verdict::Allow
        );
        assert_eq!(
            rules.decide("bash", "grep -n \"x > y\" src/main.rs"),
            Verdict::Allow
        );
    }

    #[test]
    fn a_piece_nobody_covered_still_asks() {
        let rules = shell();
        assert_eq!(rules.decide("bash", "ls && touch x"), Verdict::Ask);
        // A pipe into a shell is not made harmless by the first half being allowed.
        assert_eq!(rules.decide("bash", "cat notes.txt | sh"), Verdict::Ask);
    }

    #[test]
    fn a_quoted_separator_is_not_a_separator() {
        let rules = shell();
        assert_eq!(
            rules.decide("bash", "cargo run -- --pattern 'a | b'"),
            Verdict::Allow
        );
    }

    #[test]
    fn a_session_grant_covers_the_same_kind_of_call_and_nothing_else() {
        let mut rules = shell();
        assert_eq!(rules.decide("bash", "rg TODO src"), Verdict::Ask);
        rules.grant("bash", "rg TODO src");
        assert_eq!(rules.decide("bash", "rg TODO src"), Verdict::Allow);
        assert_eq!(rules.decide("bash", "rg other src"), Verdict::Allow);
        assert_eq!(rules.decide("bash", "touch x"), Verdict::Ask);
        assert_eq!(rules.decide("bash", "rm -rf build"), Verdict::Deny);
    }

    #[test]
    fn an_exact_rule_allows_exactly_that_line() {
        // The pilot case: the plan declares `python3 -m unittest -q`, and the editor must be able
        // to run it even though `python3` is a wrapper that no glob rule may safely allow.
        let rules = Permissions {
            allow: vec!["bash-exact:python3 -m unittest -q".into()],
            deny: vec![],
        };
        assert_eq!(
            rules.decide("bash", "python3 -m unittest -q"),
            Verdict::Allow
        );
        // It is not a glob: a different line is not covered.
        assert_eq!(rules.decide("bash", "python3 -m unittest -v"), Verdict::Ask);
        assert_eq!(
            rules.decide("bash", "python3 -m unittest -q extra"),
            Verdict::Ask
        );
    }

    #[test]
    fn an_exact_rule_refuses_a_line_with_anything_appended() {
        let rules = Permissions {
            allow: vec!["bash-exact:python3 -m unittest -q".into()],
            deny: vec!["bash:rm -rf *".into(), "bash:sudo *".into()],
        };
        let line = "python3 -m unittest -q";
        for (tail, why) in [
            ("; rm -rf /", "a second command"),
            (" && sudo reboot", "a chained command"),
            (" | tee out.txt", "a pipe"),
            (" > out.txt", "a redirection"),
            ("; echo done", "a trailing command"),
            (" $(touch x)", "a substitution"),
            (" `touch x`", "a backtick"),
        ] {
            let sent = format!("{line}{tail}");
            assert_ne!(
                rules.decide("bash", &sent),
                Verdict::Allow,
                "добавленный хвост не должен разрешаться ({why}): {sent}"
            );
        }
        assert_eq!(
            rules.decide("bash", "python3 -m unittest -q; rm -rf /"),
            Verdict::Deny
        );
    }

    #[test]
    fn deny_wins_over_an_exact_rule() {
        // "Exactly this line" is still not a licence for a line the tree forbids.
        let rules = Permissions {
            allow: vec!["bash-exact:rm -rf /tmp/x".into()],
            deny: vec!["bash:rm -rf *".into()],
        };
        assert_eq!(rules.decide("bash", "rm -rf /tmp/x"), Verdict::Deny);
    }

    #[test]
    fn an_exact_rule_allows_one_closed_check_tail() {
        // W05-P2-R3: the plan declared `python3 -m unittest -q`, the agent ran
        // `python3 -m unittest -q 2>&1 | head -60`, and the whole turn stopped on the `ask`.
        // A check read through `2>&1` and a pager is the same check: no second program, no write.
        let rules = Permissions {
            allow: vec!["bash-exact:python3 -m unittest -q".into()],
            deny: vec![],
        };
        let command = "python3 -m unittest -q";
        for tail in [
            " 2>&1",
            " | head -60",
            " 2>&1 | head -60",
            " | tail -20",
            " 2>&1 | tail -9999",
            " | head -1",
        ] {
            let sent = format!("{command}{tail}");
            assert_eq!(
                rules.decide("bash", &sent),
                Verdict::Allow,
                "безвредный хвост проверки: {sent}"
            );
        }
        // The command itself is unchanged, and so is every other line.
        assert_eq!(rules.decide("bash", command), Verdict::Allow);
        assert_eq!(rules.decide("bash", &format!("{command} -v")), Verdict::Ask);
    }

    #[test]
    fn an_exact_rule_refuses_a_tail_outside_the_closed_set() {
        // The tail is an enumerated shape, not a shell parse: whatever is not one of the allowed
        // tails is a different line and goes to the human, exactly as before.
        let rules = Permissions {
            allow: vec!["bash-exact:python3 -m unittest -q".into()],
            deny: vec!["bash:rm -rf *".into(), "bash:sudo *".into()],
        };
        let command = "python3 -m unittest -q";
        for (tail, why) in [
            (" | head", "head with no count"),
            (" | head -60 extra", "an argument after the count"),
            (" | head -0", "a zero count"),
            (" | head -10000", "a count above the range"),
            (" | head -60 | wc -l", "a second pipe"),
            (" | tee out.txt", "tee"),
            (" | sh", "a shell"),
            (" > out.txt", "a redirection to a file"),
            ("; echo done", "a second command"),
            (" && echo done", "a chained command"),
            (" $(touch x)", "a substitution"),
            (" `touch x`", "a backtick"),
            (" 2>&1 extra", "text after the stream merge"),
            (" 2>&1 | tee out.txt", "tee behind the stream merge"),
            (" | he\"ad\" -60", "a quoted word where the pager should be"),
            (" -e\"xec\"", "a quoted flag after the command"),
        ] {
            let sent = format!("{command}{tail}");
            assert_ne!(
                rules.decide("bash", &sent),
                Verdict::Allow,
                "хвост вне закрытого набора ({why}): {sent}"
            );
        }
        // `deny` still decides first, on the ordinary matcher.
        assert_eq!(
            rules.decide("bash", &format!("{command} 2>&1 | head -60; rm -rf /")),
            Verdict::Deny
        );
    }

    #[test]
    fn a_glob_rule_for_a_wrapper_still_does_not_allow_what_it_carries() {
        // The wrapper guard is unchanged: `bash:python3 *` matches the text and is still refused,
        // because `python3` runs its arguments. Only the exact kind is exempt, and only for the
        // one line the plan fixed.
        let rules = Permissions {
            allow: vec!["bash:python3 *".into()],
            deny: vec![],
        };
        assert_eq!(rules.decide("bash", "python3 -m unittest -q"), Verdict::Ask);
    }

    #[test]
    fn an_exact_rule_compares_after_trimming_whitespace() {
        let rules = Permissions {
            allow: vec!["bash-exact:python3 -m unittest -q".into()],
            deny: vec![],
        };
        assert_eq!(
            rules.decide("bash", "  python3 -m unittest -q  "),
            Verdict::Allow
        );
        assert_eq!(
            rules.decide("bash", "python3  -m unittest -q"),
            Verdict::Ask,
            "внутренние пробелы значимы: сравнение побайтовое"
        );
        // A rule with no command matches nothing.
        let empty = Permissions {
            allow: vec!["bash-exact:".into(), "bash-exact:   ".into()],
            deny: vec![],
        };
        assert_eq!(empty.decide("bash", ""), Verdict::Ask);
        assert_eq!(empty.decide("bash", "   "), Verdict::Ask);
    }

    fn rules() -> Permissions {
        Permissions {
            allow: vec!["read:*".into(), "bash:cargo *".into(), "write:src/*".into()],
            deny: vec!["bash:rm -rf *".into(), "write:.git/*".into()],
        }
    }

    /// The shell rules the harness actually ships with, cut down to what the chain tests need.
    fn shell() -> Permissions {
        Permissions {
            allow: vec![
                "bash:cargo *".into(),
                "bash:ls*".into(),
                "bash:pwd*".into(),
                "bash:wc *".into(),
                "bash:cat *".into(),
            ],
            deny: vec!["bash:rm -rf *".into(), "bash:sudo *".into()],
        }
    }

    /// The shipped rules that matter to `find`: the allow that used to be dead, and the bans
    /// that still have to win.
    fn find_rules() -> Permissions {
        Permissions {
            allow: vec!["bash:find *".into()],
            deny: vec!["bash:rm -rf *".into(), "bash:sudo *".into()],
        }
    }

    #[test]
    fn an_allowed_tool_runs_without_a_question() {
        assert_eq!(rules().decide("read", "src/lib.rs"), Verdict::Allow);
        assert_eq!(rules().decide("bash", "cargo test"), Verdict::Allow);
    }

    #[test]
    fn deny_beats_allow_even_when_both_match() {
        let permissions = Permissions {
            allow: vec!["write:*".into()],
            deny: vec!["write:.git/*".into()],
        };
        assert_eq!(permissions.decide("write", ".git/config"), Verdict::Deny);
        assert_eq!(permissions.decide("write", "src/lib.rs"), Verdict::Allow);
    }

    #[test]
    fn anything_unmatched_is_a_question() {
        assert_eq!(rules().decide("bash", "curl example.com"), Verdict::Ask);
        assert_eq!(rules().decide("edit", "src/lib.rs"), Verdict::Ask);
    }

    #[test]
    fn globs_match_the_way_people_expect() {
        assert!(glob_matches("*", "anything at all"));
        assert!(glob_matches("cargo *", "cargo clippy --all-targets"));
        assert!(glob_matches("src/*", "src/deep/nested.rs"));
        assert!(!glob_matches("cargo *", "rustup update"));
        assert!(!glob_matches("src/*", "tests/x.rs"));
        assert!(glob_matches("*.rs", "main.rs"));
        assert!(!glob_matches("*.rs", "main.rs.bak"));
    }

    #[test]
    fn a_rule_without_a_tool_part_matches_nothing() {
        let permissions = Permissions {
            allow: vec!["everything".into()],
            deny: vec![],
        };
        assert_eq!(permissions.decide("read", "x"), Verdict::Ask);
    }

    #[test]
    fn a_missing_file_means_ask_about_everything() {
        let dir = std::env::temp_dir().join("harness-permissions-missing");
        let permissions = Permissions::load(&dir).expect("load");
        assert_eq!(permissions.decide("read", "x"), Verdict::Ask);
    }
}
