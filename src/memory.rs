//! Memory in three layers: facts that ride in every request, an archive read on demand, and
//! lessons with a cue to find them by.
//!
//! The agent proposes a write through the `remember` tool; whether it happens is the permission
//! rules' business, which by default means a human says yes.

use serde_json::Value;

use crate::assemble::assemble;
use crate::manifest::Manifest;
use crate::tools::ToolContext;
use crate::tree::Tree;

/// Facts live in the always-on document, so a fact costs bytes on every request.
pub const FACTS_FILE: &str = "LongTermMEMORY.md";
pub const NOTES_DIR: &str = "notes";
pub const LIBRARY_DIR: &str = "library";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    /// `LongTermMEMORY.md` — always in context, so it has to stay small and general.
    Facts,
    /// `notes/<date>.md` — the archive, read when a request needs the history.
    Notes,
    /// `library/<domain>/<slug>.md` — a lesson with a cue, found by searching.
    Library,
}

impl Layer {
    fn parse(text: &str) -> Result<Layer, String> {
        match text.trim() {
            "facts" => Ok(Layer::Facts),
            "notes" => Ok(Layer::Notes),
            "library" => Ok(Layer::Library),
            other => Err(format!(
                "remember needs layer facts, notes or library — got {other:?}"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Layer::Facts => "facts",
            Layer::Notes => "notes",
            Layer::Library => "library",
        }
    }
}

/// What the agent wants to do with the entry it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Write a new entry.
    Add,
    /// Find the entry and put `with` in its place.
    Replace,
    /// Find the entry and drop it.
    Forget,
}

impl Action {
    fn parse(text: &str) -> Result<Action, String> {
        match text.trim() {
            "add" | "" => Ok(Action::Add),
            "replace" => Ok(Action::Replace),
            "forget" => Ok(Action::Forget),
            other => Err(format!(
                "remember needs action add, replace or forget — got {other:?}"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Action::Add => "add",
            Action::Replace => "replace",
            Action::Forget => "forget",
        }
    }
}

/// One proposed memory write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub layer: Layer,
    pub action: Action,
    /// The entry to write, or — for `replace` and `forget` — the phrase that finds it.
    pub text: String,
    /// Replace only: what the entry becomes.
    pub with: Option<String>,
    /// Library only: which shelf this belongs on.
    pub domain: Option<String>,
    /// Library only: the phrase that should bring this record back.
    pub cue: Option<String>,
}

impl Record {
    pub fn from_arguments(arguments: &Value) -> Result<Record, String> {
        let layer = Layer::parse(
            arguments
                .get("layer")
                .and_then(Value::as_str)
                .ok_or("remember needs a layer")?,
        )?;
        let action = Action::parse(
            arguments
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("add"),
        )?;
        let with = arguments
            .get("with")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string);
        if action == Action::Replace && with.is_none() {
            return Err("remember replace needs `with` — what the entry becomes".to_string());
        }
        let text = arguments
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .ok_or("remember needs text")?;
        let domain = arguments
            .get("domain")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let cue = arguments
            .get("cue")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        Ok(Record {
            layer,
            action,
            text: text.to_string(),
            with,
            domain,
            cue,
        })
    }

    /// What the human is shown before saying yes. A change to memory is shown with both sides:
    /// "yes" to a rewrite means something different from "yes" to a new note.
    pub fn preview(&self) -> String {
        match self.action {
            Action::Add => format!(
                "remember {}: {}",
                self.layer.as_str(),
                first_line(&self.text)
            ),
            Action::Forget => format!("forget {}: {}", self.layer.as_str(), first_line(&self.text)),
            Action::Replace => format!(
                "remember {}: {} → {}",
                self.layer.as_str(),
                first_line(&self.text),
                first_line(self.with.as_deref().unwrap_or(""))
            ),
        }
    }
}

/// How many entries one recall may return, and how much of each. Memory is read to answer a
/// question, not to fill the window: a recall that returns everything is a slower `read` of the
/// whole archive.
pub const RECALL_HITS: usize = 5;
pub const RECALL_CHARS: usize = 600;

/// Look through memory for entries that mention `query`.
///
/// This is the half that was missing: facts ride in every request, but the archive and the library
/// were written and never read — a lesson filed under a cue could not be found by that cue.
///
/// Matching is by **words**, not by the whole phrase: a live run asked "повторный запуск тестов"
/// and the entry said "тесты запускаем один раз", so a literal search found nothing. Entries are
/// scored by how many query words they contain and the best ones come first, because memory is
/// asked questions in human language and filed in human language, never in the same words twice.
pub fn recall(context: &ToolContext, query: &str, layer: Option<&str>) -> Result<String, String> {
    let query = query.trim();
    if query.is_empty() {
        return Err("recall needs a query — what to look for".to_string());
    }
    let words = search_words(query);
    let layers: Vec<Layer> = match layer.map(str::trim).filter(|name| !name.is_empty()) {
        None | Some("all") => vec![Layer::Facts, Layer::Notes, Layer::Library],
        Some(name) => vec![Layer::parse(name)?],
    };

    let mut hits: Vec<(usize, String)> = Vec::new();
    for layer in layers {
        match layer {
            Layer::Facts => recall_facts(context, &words, &mut hits),
            Layer::Notes => recall_notes(context, &words, &mut hits),
            Layer::Library => recall_library(context, &words, &mut hits),
        }
    }
    // Best match first: an entry that shares three words with the question is more likely the one
    // than an entry that shares one.
    hits.sort_by_key(|(score, _)| std::cmp::Reverse(*score));

    if hits.is_empty() {
        return Ok(format!("в памяти нет записей с «{query}»"));
    }
    let total = hits.len();
    hits.truncate(RECALL_HITS);
    let mut answer = format!("найдено записей: {total}\n");
    for (_, hit) in hits {
        answer.push_str(&format!("\n{hit}\n"));
    }
    if total > RECALL_HITS {
        answer.push_str(&format!(
            "\nпоказаны первые {RECALL_HITS} из {total} — уточни запрос"
        ));
    }
    Ok(answer)
}

fn recall_facts(context: &ToolContext, words: &[String], hits: &mut Vec<(usize, String)>) {
    let path = context.harness_root.join(FACTS_FILE);
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    for line in text.lines() {
        if !line.starts_with("- ") {
            continue;
        }
        let score = score(line, words);
        if score > 0 {
            hits.push((
                score,
                format!("facts: .harness/{FACTS_FILE}\n  {}", line.trim()),
            ));
        }
    }
}

fn recall_notes(context: &ToolContext, words: &[String], hits: &mut Vec<(usize, String)>) {
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(context.root.join(NOTES_DIR))
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    for path in files {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let rel = relative(&context.root, &path);
        for section in sections(&text) {
            let score = score(&section, words);
            if score > 0 {
                hits.push((score, format!("{rel}\n{}", clip(&section))));
            }
        }
    }
}

fn recall_library(context: &ToolContext, words: &[String], hits: &mut Vec<(usize, String)>) {
    let library = context.root.join(LIBRARY_DIR);
    let mut paths: Vec<std::path::PathBuf> = Vec::new();
    for domain in std::fs::read_dir(&library).into_iter().flatten().flatten() {
        for file in std::fs::read_dir(domain.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = file.path();
            if path.extension().is_none_or(|ext| ext != "md")
                || path.file_name().is_some_and(|name| name == "INDEX.md")
            {
                continue;
            }
            paths.push(path);
        }
    }
    paths.sort();
    for path in paths {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let score = score(&text, words);
        if score == 0 {
            continue;
        }
        let rel = relative(&context.root, &path);
        let cue = text
            .split_once("cue: ")
            .and_then(|(_, rest)| rest.lines().next())
            .map(|cue| cue.trim().to_string())
            .unwrap_or_default();
        let body = text
            .split_once("---\n")
            .and_then(|(_, rest)| rest.split_once("---\n"))
            .map(|(_, body)| body.trim().to_string())
            .unwrap_or_else(|| text.clone());
        hits.push((score, format!("{rel} (cue: {cue})\n  {}", clip(&body))));
    }
}

/// Words worth searching by: lowercased, long enough to mean something, without the ones that
/// appear in every question. A query of only short words falls back to the whole phrase.
fn search_words(query: &str) -> Vec<String> {
    let words: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric())
        .map(|word| word.to_lowercase())
        .filter(|word| word.chars().count() >= 4 && !NOISE.contains(&word.as_str()))
        .collect();
    if words.is_empty() {
        vec![query.to_lowercase()]
    } else {
        words
    }
}

/// Words that carry no meaning of their own in a question.
const NOISE: [&str; 12] = [
    "что",
    "как",
    "чем",
    "для",
    "если",
    "было",
    "были",
    "есть",
    "этот",
    "этом",
    "наши",
    "тесты",
];

/// How many of the query words the text contains.
fn score(text: &str, words: &[String]) -> usize {
    let text = text.to_lowercase();
    words
        .iter()
        .filter(|word| text.contains(word.as_str()))
        .count()
}

/// The library entries that are about this text, best first: what earlier iterations learned.
///
/// The editors and the composer read this before proposing anything. It is the second level of the
/// recursion — the part that keeps a later task from starting at zero — and it is deliberately
/// separate from the always-on facts: a lesson that was true once is not a rule for every request.
pub fn relevant(root: &std::path::Path, query: &str, limit: usize) -> Vec<String> {
    let words = search_words(query);
    if words.is_empty() {
        return Vec::new();
    }
    let library = root.join(LIBRARY_DIR);
    let mut paths: Vec<std::path::PathBuf> = Vec::new();
    for domain in std::fs::read_dir(&library).into_iter().flatten().flatten() {
        for file in std::fs::read_dir(domain.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = file.path();
            if path.extension().is_none_or(|ext| ext != "md")
                || path.file_name().is_some_and(|name| name == "INDEX.md")
            {
                continue;
            }
            paths.push(path);
        }
    }
    paths.sort();
    let mut hits: Vec<(usize, String)> = Vec::new();
    for path in paths {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let hit = score(&text, &words);
        if hit == 0 {
            continue;
        }
        let rel = relative(root, &path);
        hits.push((hit, format!("{rel}:\n{}", clip(&text))));
    }
    hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    hits.into_iter().take(limit).map(|(_, text)| text).collect()
}

/// A path as the model should write it: relative to the repository root.
fn relative(root: &std::path::Path, path: &std::path::Path) -> String {
    let rel = path
        .strip_prefix(root)
        .map(|rel| rel.display().to_string())
        .unwrap_or_else(|_| path.display().to_string());
    // Everything else in the harness names paths with `/`; a Windows `\` would read as another convention.
    rel.replace('\\', "/")
}

/// A record as `recall` shows it: the start of it, and above all its own summary.
///
/// A library record is longer than the window a hit gets, and its lesson sits near the top but not
/// at it — below the heading, the cue and the paths. Clipping from the front is how a lesson
/// becomes a file path: the reader gets the metadata of a page whose point was on the next line.
fn clip(text: &str) -> String {
    let text = text.trim();
    let summary = text
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("урок:"));
    match summary {
        Some(summary) => {
            let room = RECALL_CHARS.saturating_sub(summary.chars().count() + 2);
            // The head carries the same line further down; repeating it wastes the room the head
            // is there for.
            let body: String = text
                .lines()
                .filter(|line| line.trim() != summary)
                .collect::<Vec<_>>()
                .join("\n");
            let head: String = body.chars().take(room).collect::<String>();
            format!("{summary}\n\n{}…", head.trim_end())
        }
        None if text.chars().count() > RECALL_CHARS => {
            text.chars().take(RECALL_CHARS).collect::<String>() + "…"
        }
        None => text.replace('\n', "\n  "),
    }
}

/// Write a record and report where it landed. A fact that would push the always-on document over
/// its budget is refused and rolled back: memory must not break the next start.
pub fn remember(context: &ToolContext, record: &Record) -> Result<String, String> {
    match record.action {
        Action::Add => match record.layer {
            Layer::Facts => remember_fact(context, record),
            Layer::Notes => remember_note(context, record),
            Layer::Library => remember_lesson(context, record),
        },
        Action::Forget | Action::Replace => change(context, record),
    }
}

/// Rewrite or drop the one entry that contains `record.text`.
///
/// An entry is what the layer treats as a unit: a `- …` line in the always-on facts, a dated
/// section in the archive, a whole file in the library. Matching is a plain substring, and it has
/// to land on exactly one entry — "подходит три записи" is a question for the human, not a licence
/// to rewrite all three.
fn change(context: &ToolContext, record: &Record) -> Result<String, String> {
    match record.layer {
        Layer::Facts => change_fact(context, record),
        Layer::Notes => change_note(context, record),
        Layer::Library => change_lesson(context, record),
    }
}

/// The verb for the report: memory is not only written, so the sentence has to say which.
fn done(record: &Record) -> &'static str {
    match record.action {
        Action::Replace => "заменено в",
        _ => "забыто из",
    }
}

fn change_fact(context: &ToolContext, record: &Record) -> Result<String, String> {
    let path = context.harness_root.join(FACTS_FILE);
    let before = std::fs::read_to_string(&path).unwrap_or_default();
    let lines: Vec<&str> = before.lines().collect();
    let hits: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.starts_with("- ") && line.contains(record.text.as_str()))
        .map(|(index, _)| index)
        .collect();
    let index = only(hits, &before, record)?;
    let mut after_lines: Vec<String> = lines.iter().map(|line| line.to_string()).collect();
    match record.action {
        Action::Forget => {
            after_lines.remove(index);
        }
        _ => {
            after_lines[index] = format!("- {}", record.with.as_deref().unwrap_or(""));
        }
    }
    let after = format!("{}\n", after_lines.join("\n").trim_end());
    std::fs::write(&path, &after).map_err(|err| format!("{FACTS_FILE}: {err}"))?;

    let size = always_on_size(context)?;
    let budget = Manifest::load(&context.harness_root)?.always_on_max;
    if size > budget {
        std::fs::write(&path, &before).map_err(|err| format!("{FACTS_FILE}: {err}"))?;
        return Err(format!(
            "отказано: правка вывела бы always-on документ за бюджет ({size} > {budget} байт)"
        ));
    }
    Ok(format!(
        "{} facts: .harness/{FACTS_FILE} (always-on {size} из {budget} байт)",
        done(record)
    ))
}

fn change_note(context: &ToolContext, record: &Record) -> Result<String, String> {
    let notes_dir = context.root.join(NOTES_DIR);
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&notes_dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();

    let mut found: Vec<(std::path::PathBuf, usize, String)> = Vec::new();
    for path in &files {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        for (index, section) in sections(&text).into_iter().enumerate() {
            if section.contains(record.text.as_str()) {
                found.push((path.clone(), index, text.clone()));
            }
        }
    }
    if found.len() > 1 {
        return Err(format!(
            "подходит {} записей в notes — уточни фразу, я не правлю несколько сразу",
            found.len()
        ));
    }
    let Some((path, index, text)) = found.into_iter().next() else {
        return Err(format!(
            "не нашёл в notes записи с «{}»",
            first_line(&record.text)
        ));
    };

    let mut pieces = sections(&text);
    match record.action {
        Action::Forget => {
            pieces.remove(index);
        }
        _ => {
            let heading = pieces[index].lines().next().unwrap_or("## ").to_string();
            pieces[index] = format!("{heading}\n\n{}\n", record.with.as_deref().unwrap_or(""));
        }
    }
    let head = text.split("\n## ").next().unwrap_or("# notes");
    let mut after = format!("{}\n", head.trim_end());
    for piece in pieces {
        after.push_str(&format!("\n{}\n", piece.trim_end()));
    }
    std::fs::write(&path, after).map_err(|err| format!("{}: {err}", path.display()))?;
    let rel = path
        .strip_prefix(&context.root)
        .map(|rel| rel.display().to_string())
        .unwrap_or_else(|_| path.display().to_string());
    Ok(format!("{} notes: {rel}", done(record)))
}

fn change_lesson(context: &ToolContext, record: &Record) -> Result<String, String> {
    let library = context.root.join(LIBRARY_DIR);
    let mut hits: Vec<std::path::PathBuf> = Vec::new();
    for domain in std::fs::read_dir(&library).into_iter().flatten().flatten() {
        for file in std::fs::read_dir(domain.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = file.path();
            if path.extension().is_none_or(|ext| ext != "md")
                || path.file_name().is_some_and(|name| name == "INDEX.md")
            {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            if text.contains(record.text.as_str()) {
                hits.push(path);
            }
        }
    }
    hits.sort();
    if hits.len() > 1 {
        return Err(format!(
            "подходит {} записей в library — уточни фразу, я не правлю несколько сразу",
            hits.len()
        ));
    }
    let Some(path) = hits.into_iter().next() else {
        return Err(format!(
            "не нашёл в library записи с «{}»",
            first_line(&record.text)
        ));
    };

    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let rel = path
        .strip_prefix(&context.root)
        .map(|rel| rel.display().to_string())
        .unwrap_or_else(|_| path.display().to_string());
    match record.action {
        Action::Forget => {
            std::fs::remove_file(&path).map_err(|err| format!("{rel}: {err}"))?;
            let index = path.parent().map(|dir| dir.join("INDEX.md"));
            if let Some(index) = index
                && let Ok(lines) = std::fs::read_to_string(&index)
            {
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_default();
                let kept: Vec<&str> = lines.lines().filter(|line| !line.contains(&name)).collect();
                std::fs::write(&index, format!("{}\n", kept.join("\n")))
                    .map_err(|err| format!("{}: {err}", index.display()))?;
            }
        }
        _ => {
            let front = text
                .split_once("---\n")
                .and_then(|(_, rest)| rest.split_once("---\n"))
                .map(|(front, _)| front.to_string())
                .unwrap_or_default();
            let body = format!(
                "---\n{front}---\n\n{}\n",
                record.with.as_deref().unwrap_or("")
            );
            std::fs::write(&path, body).map_err(|err| format!("{rel}: {err}"))?;
        }
    }
    Ok(format!("{} library: {rel}", done(record)))
}

/// The one hit, or an explanation of why there is none or too many.
fn only(hits: Vec<usize>, text: &str, record: &Record) -> Result<usize, String> {
    match hits.len() {
        1 => Ok(hits[0]),
        0 => Err(format!(
            "не нашёл в facts записи с «{}»",
            first_line(&record.text)
        )),
        count => {
            let _ = text;
            Err(format!(
                "подходит {count} записей в facts — уточни фразу, я не правлю несколько сразу"
            ))
        }
    }
}

/// A notes file as a title plus dated sections, so an entry can be dropped whole.
fn sections(text: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    for line in text.lines() {
        if line.starts_with("## ") {
            parts.push(String::new());
        }
        if let Some(current) = parts.last_mut() {
            if !current.is_empty() {
                current.push('\n');
            }
            current.push_str(line);
        }
    }
    parts
}

fn remember_fact(context: &ToolContext, record: &Record) -> Result<String, String> {
    let path = context.harness_root.join(FACTS_FILE);
    let before = std::fs::read_to_string(&path).unwrap_or_default();
    let mut after = before.clone();
    if !after.ends_with('\n') && !after.is_empty() {
        after.push('\n');
    }
    after.push_str(&format!("\n- {}\n", record.text));
    std::fs::write(&path, &after).map_err(|err| format!("{FACTS_FILE}: {err}"))?;

    let size = always_on_size(context)?;
    let budget = Manifest::load(&context.harness_root)?.always_on_max;
    if size > budget {
        std::fs::write(&path, &before).map_err(|err| format!("{FACTS_FILE}: {err}"))?;
        return Err(format!(
            "отказано: факт вывел бы always-on документ за бюджет ({size} > {budget} байт) — \
             сократи другое или запиши в notes"
        ));
    }
    Ok(format!(
        "запомнено в facts: .harness/{FACTS_FILE} (always-on {size} из {budget} байт)"
    ))
}

fn remember_note(context: &ToolContext, record: &Record) -> Result<String, String> {
    let stamp = crate::runs::timestamp_now();
    let date = stamp.split('T').next().unwrap_or("notes");
    let time = stamp.split('T').nth(1).unwrap_or("00-00-00");
    let rel = format!("{NOTES_DIR}/{date}.md");
    let path = context.root.join(&rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("{rel}: {err}"))?;
    }
    let mut text = std::fs::read_to_string(&path).unwrap_or_else(|_| format!("# {date}\n"));
    text.push_str(&format!("\n## {time}\n\n{}\n", record.text));
    std::fs::write(&path, text).map_err(|err| format!("{rel}: {err}"))?;
    Ok(format!("запомнено в notes: {rel}"))
}

fn remember_lesson(context: &ToolContext, record: &Record) -> Result<String, String> {
    let domain = record
        .domain
        .clone()
        .ok_or("remember in library needs a domain, e.g. rust or process")?;
    let cue = record
        .cue
        .clone()
        .unwrap_or_else(|| first_line(&record.text));
    let slug = slugify(&cue);
    let dir_rel = format!("{LIBRARY_DIR}/{}", slugify(&domain));
    let rel = format!("{dir_rel}/{slug}.md");
    let dir = context.root.join(&dir_rel);
    std::fs::create_dir_all(&dir).map_err(|err| format!("{dir_rel}: {err}"))?;

    let body = format!("---\ncue: {cue}\n---\n\n{}\n", record.text);
    std::fs::write(context.root.join(&rel), body).map_err(|err| format!("{rel}: {err}"))?;

    let index = dir.join("INDEX.md");
    let mut lines = std::fs::read_to_string(&index).unwrap_or_else(|_| {
        format!(
            "# {}\n\nЗаписи: `cue` — фраза, по которой запись находится.\n\n",
            slugify(&domain)
        )
    });
    if !lines.ends_with('\n') {
        lines.push('\n');
    }
    lines.push_str(&format!("- [{slug}]({slug}.md) — {cue}\n"));
    std::fs::write(&index, lines).map_err(|err| format!("{dir_rel}/INDEX.md: {err}"))?;
    Ok(format!("запомнено в library: {rel}"))
}

/// Size of the document that rides in every request, computed the same way startup does.
fn always_on_size(context: &ToolContext) -> Result<usize, String> {
    let manifest = Manifest::load(&context.harness_root)?;
    let tree = Tree::load(&context.harness_root)?;
    let project_path = context.root.join(&manifest.project_instructions);
    let project = std::fs::read_to_string(project_path).unwrap_or_default();
    Ok(assemble(&tree, &manifest, &project).len())
}

fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    if line.chars().count() > 80 {
        line.chars().take(80).collect::<String>() + "…"
    } else {
        line.to_string()
    }
}

/// A file-name-safe slug: lowercase, letters and digits kept, everything else becomes one dash.
pub fn slugify(text: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = true;
    for c in text.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            slug.push(c);
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
        if slug.chars().count() >= 60 {
            break;
        }
    }
    let trimmed = slug.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "record".to_string()
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("harness-memory-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".harness")).expect("harness dir");
        std::fs::write(
            dir.join(".harness/harness.yaml"),
            "name: test\nalways_on:\n  - systemprompt.md\nalways_on_max: 8000\n\
             skills_dir: skills\nsub_agents_dir: sub_agents\nscripts_dir: scripts\n\
             project_instructions: AGENTS.md\n",
        )
        .expect("manifest");
        std::fs::write(
            dir.join(".harness/systemprompt.md"),
            "Ты работаешь в одном репозитории.\n",
        )
        .expect("systemprompt");
        dir
    }

    fn context(root: &Path) -> ToolContext {
        ToolContext {
            root: root.to_path_buf(),
            harness_root: root.join(".harness"),
            sub_agents_dir: "sub_agents".to_string(),
            evidence_dir: None,
            bash_timeout: crate::tools::DEFAULT_BASH_TIMEOUT,
            cancel: None,
            confine: false,
            blocked_env: Vec::new(),
            evidence: Default::default(),
        }
    }

    fn record(layer: Layer, text: &str) -> Record {
        Record {
            layer,
            action: Action::Add,
            text: text.to_string(),
            with: None,
            domain: None,
            cue: None,
        }
    }

    #[test]
    fn a_fact_lands_in_the_always_on_document() {
        let root = temp_root("facts");
        let note = remember(
            &context(&root),
            &record(Layer::Facts, "Провайдер — OpenAI-совместимый API."),
        )
        .expect("remember");
        assert!(note.contains("facts"), "{note}");
        let facts =
            std::fs::read_to_string(root.join(".harness/LongTermMEMORY.md")).expect("facts");
        assert!(
            facts.contains("- Провайдер — OpenAI-совместимый API."),
            "{facts}"
        );
    }

    fn change_record(layer: Layer, action: Action, text: &str, with: Option<&str>) -> Record {
        Record {
            layer,
            action,
            text: text.to_string(),
            with: with.map(str::to_string),
            domain: Some("rust".to_string()),
            cue: Some(text.to_string()),
        }
    }

    #[test]
    fn a_fact_can_be_rewritten_and_forgotten() {
        let root = temp_root("facts-change");
        let ctx = context(&root);
        remember(
            &ctx,
            &record(Layer::Facts, "Провайдер — OpenAI-совместимый API."),
        )
        .expect("add");
        remember(&ctx, &record(Layer::Facts, "Память в трёх слоях.")).expect("add");

        let note = remember(
            &ctx,
            &change_record(
                Layer::Facts,
                Action::Replace,
                "OpenAI-совместимый",
                Some("Провайдер — любой OpenAI-совместимый HTTP API."),
            ),
        )
        .expect("replace");
        assert!(note.contains("заменено в facts"), "{note}");
        let facts =
            std::fs::read_to_string(root.join(".harness/LongTermMEMORY.md")).expect("facts");
        assert!(
            facts.contains("- Провайдер — любой OpenAI-совместимый HTTP API."),
            "{facts}"
        );
        assert!(
            facts.contains("- Память в трёх слоях."),
            "соседняя запись цела"
        );
        assert!(
            !facts.contains("- Провайдер — OpenAI-совместимый API.\n"),
            "{facts}"
        );

        let note = remember(
            &ctx,
            &change_record(Layer::Facts, Action::Forget, "трёх слоях", None),
        )
        .expect("forget");
        assert!(note.contains("забыто из facts"), "{note}");
        let facts =
            std::fs::read_to_string(root.join(".harness/LongTermMEMORY.md")).expect("facts");
        assert!(!facts.contains("трёх слоях"), "{facts}");
    }

    #[test]
    fn a_forget_that_matches_nothing_or_everything_explains_itself() {
        let root = temp_root("facts-ambiguous");
        let ctx = context(&root);
        remember(&ctx, &record(Layer::Facts, "Первая запись про провайдера.")).expect("add");
        remember(&ctx, &record(Layer::Facts, "Вторая запись про провайдера.")).expect("add");

        let missing = remember(
            &ctx,
            &change_record(Layer::Facts, Action::Forget, "такого нет", None),
        )
        .expect_err("нечего забывать");
        assert!(missing.contains("не нашёл"), "{missing}");

        let many = remember(
            &ctx,
            &change_record(Layer::Facts, Action::Forget, "запись про провайдера", None),
        )
        .expect_err("подходит две");
        assert!(many.contains("подходит 2"), "{many}");
        let facts =
            std::fs::read_to_string(root.join(".harness/LongTermMEMORY.md")).expect("facts");
        assert_eq!(
            facts.matches("провайдера").count(),
            2,
            "при неоднозначности не тронуто ничего: {facts}"
        );
    }

    #[test]
    fn a_note_section_can_be_rewritten_and_forgotten() {
        let root = temp_root("notes-change");
        let ctx = context(&root);
        remember(&ctx, &record(Layer::Notes, "Решили не делать стриминг.")).expect("add");

        let note = remember(
            &ctx,
            &change_record(
                Layer::Notes,
                Action::Replace,
                "не делать стриминг",
                Some("Стриминг сделали."),
            ),
        )
        .expect("replace");
        assert!(note.contains("заменено в notes"), "{note}");
        let text = std::fs::read_to_string(note_file(&root)).expect("note");
        assert!(text.contains("Стриминг сделали."), "{text}");
        assert!(!text.contains("не делать стриминг"), "{text}");
        assert!(text.contains("## "), "заголовок раздела остался: {text}");

        remember(
            &ctx,
            &change_record(Layer::Notes, Action::Forget, "Стриминг сделали", None),
        )
        .expect("forget");
        let text = std::fs::read_to_string(note_file(&root)).expect("note");
        assert!(!text.contains("Стриминг сделали"), "{text}");
    }

    #[test]
    fn a_lesson_file_can_be_rewritten_and_forgotten_with_its_index_line() {
        let root = temp_root("library-change");
        let ctx = context(&root);
        remember(
            &ctx,
            &change_record(
                Layer::Library,
                Action::Add,
                "Не запускай тесты дважды.",
                None,
            ),
        )
        .expect("add");

        remember(
            &ctx,
            &change_record(
                Layer::Library,
                Action::Replace,
                "Не запускай тесты дважды.",
                Some("Запускай тесты один раз, но перед коммитом."),
            ),
        )
        .expect("replace");
        let file = root.join("library/rust/не-запускай-тесты-дважды.md");
        let text = std::fs::read_to_string(&file).expect("lesson");
        assert!(text.contains("перед коммитом"), "{text}");
        assert!(
            text.starts_with("---\ncue:"),
            "фронтматтер на месте: {text}"
        );

        remember(
            &ctx,
            &change_record(Layer::Library, Action::Forget, "перед коммитом", None),
        )
        .expect("forget");
        assert!(!file.exists(), "файл записи удалён");
        let index = std::fs::read_to_string(root.join("library/rust/INDEX.md")).expect("index");
        assert!(
            !index.contains("не-запускай-тесты-дважды"),
            "строка индекса убрана: {index}"
        );
    }

    #[test]
    fn recall_finds_a_lesson_by_its_cue_and_by_its_body() {
        let root = temp_root("recall-library");
        let ctx = context(&root);
        remember(
            &ctx,
            &change_record(
                Layer::Library,
                Action::Add,
                "Не запускай тесты дважды: второй прогон ничего не проверяет.",
                None,
            ),
        )
        .expect("add");

        let by_cue = recall(&ctx, "Не запускай тесты", None).expect("recall");
        assert!(by_cue.contains("library/rust/"), "{by_cue}");
        assert!(
            by_cue.contains("cue:"),
            "видно, по какой фразе находится: {by_cue}"
        );

        let by_body = recall(&ctx, "второй прогон", None).expect("recall");
        assert!(by_body.contains("library/rust/"), "{by_body}");
    }

    #[test]
    fn recall_reads_the_archive_and_the_facts() {
        let root = temp_root("recall-all");
        let ctx = context(&root);
        remember(
            &ctx,
            &record(Layer::Facts, "Провайдер — OpenAI-совместимый API."),
        )
        .expect("fact");
        remember(&ctx, &record(Layer::Notes, "Решили не делать стриминг.")).expect("note");

        let facts = recall(&ctx, "OpenAI", Some("facts")).expect("recall facts");
        assert!(facts.contains(".harness/LongTermMEMORY.md"), "{facts}");

        let notes = recall(&ctx, "стриминг", Some("notes")).expect("recall notes");
        assert!(notes.contains("notes/"), "{notes}");

        let all = recall(&ctx, "решили", None).expect("recall all");
        assert!(all.contains("notes/"), "{all}");
        assert!(
            !all.contains("OpenAI"),
            "запрос не про факты — их в выдаче нет: {all}"
        );
    }

    #[test]
    fn recall_that_finds_nothing_says_so_instead_of_failing() {
        let root = temp_root("recall-empty");
        let ctx = context(&root);
        let answer = recall(&ctx, "такого в памяти нет", None).expect("recall");
        assert!(answer.contains("нет записей"), "{answer}");
    }

    #[test]
    fn recall_stops_at_five_hits_and_says_how_many_there_were() {
        let root = temp_root("recall-cap");
        let ctx = context(&root);
        for index in 0..8 {
            remember(
                &ctx,
                &record(
                    Layer::Facts,
                    &format!("Общий факт номер {index} про сборку."),
                ),
            )
            .expect("fact");
        }
        let answer = recall(&ctx, "общий факт", Some("facts")).expect("recall");
        assert!(answer.contains("найдено записей: 8"), "{answer}");
        assert_eq!(answer.matches("facts:").count(), RECALL_HITS, "{answer}");
        assert!(answer.contains("показаны первые 5 из 8"), "{answer}");
    }

    #[test]
    fn recall_finds_an_entry_asked_about_in_other_words() {
        // The live case: the question said "повторный запуск тестов", the entry said
        // "Тесты запускаем один раз". A literal search found nothing and the answer was "нет".
        let root = temp_root("recall-words");
        let ctx = context(&root);
        remember(
            &ctx,
            &change_record(
                Layer::Library,
                Action::Add,
                "Тесты запускаем один раз перед коммитом.",
                None,
            ),
        )
        .expect("add");

        let answer = recall(&ctx, "повторный запуск тестов", None).expect("recall");
        assert!(
            answer.contains("library/rust/"),
            "нашлось по словам, а не по фразе: {answer}"
        );
    }

    #[test]
    fn the_best_match_comes_first() {
        let root = temp_root("recall-order");
        let ctx = context(&root);
        remember(&ctx, &record(Layer::Facts, "Тесты гоняем перед коммитом.")).expect("fact");
        remember(
            &ctx,
            &record(
                Layer::Facts,
                "Коммит пишется в одном стиле на весь репозиторий.",
            ),
        )
        .expect("fact");

        let answer = recall(&ctx, "тесты коммит", Some("facts")).expect("recall");
        let first = answer
            .lines()
            .position(|line| line.starts_with("  - "))
            .expect("первая запись");
        let best = answer.lines().nth(first).expect("строка");
        assert!(
            best.contains("Тесты гоняем"),
            "сверху более близкая: {answer}"
        );
    }

    #[test]
    fn recall_needs_a_query_and_a_known_layer() {
        let root = temp_root("recall-args");
        let ctx = context(&root);
        assert!(recall(&ctx, "  ", None).is_err());
        let error = recall(&ctx, "что-то", Some("склад")).expect_err("нет такого слоя");
        assert!(error.contains("facts, notes or library"), "{error}");
    }

    #[test]
    fn replace_without_with_is_refused_before_anything_is_touched() {
        let arguments = serde_json::json!({
            "layer": "facts",
            "action": "replace",
            "text": "старое"
        });
        let error = Record::from_arguments(&arguments).expect_err("нет with");
        assert!(error.contains("with"), "{error}");
    }

    #[test]
    fn the_preview_of_a_change_shows_both_sides() {
        let add = change_record(Layer::Facts, Action::Add, "новое", None);
        assert_eq!(add.preview(), "remember facts: новое");
        let forget = change_record(Layer::Facts, Action::Forget, "старое", None);
        assert_eq!(forget.preview(), "forget facts: старое");
        let replace = change_record(Layer::Facts, Action::Replace, "старое", Some("новое"));
        assert_eq!(replace.preview(), "remember facts: старое → новое");
    }

    fn note_file(root: &Path) -> std::path::PathBuf {
        std::fs::read_dir(root.join("notes"))
            .expect("notes dir")
            .next()
            .expect("one note")
            .expect("entry")
            .path()
    }

    #[test]
    fn a_fact_that_breaks_the_budget_is_refused_and_rolled_back() {
        let root = temp_root("budget");
        std::fs::write(
            root.join(".harness/harness.yaml"),
            "name: test\nalways_on:\n  - systemprompt.md\nalways_on_max: 60\n\
             skills_dir: skills\nsub_agents_dir: sub_agents\nscripts_dir: scripts\n\
             project_instructions: AGENTS.md\n",
        )
        .expect("manifest");
        let error = remember(
            &context(&root),
            &record(Layer::Facts, "x".repeat(200).as_str()),
        )
        .expect_err("must refuse");
        assert!(error.contains("бюджет"), "{error}");
        assert!(
            !root.join(".harness/LongTermMEMORY.md").exists()
                || std::fs::read_to_string(root.join(".harness/LongTermMEMORY.md"))
                    .expect("facts")
                    .is_empty()
        );
    }

    #[test]
    fn a_note_lands_in_the_archive_under_todays_date() {
        let root = temp_root("notes");
        let note = remember(
            &context(&root),
            &record(Layer::Notes, "Решили не делать стриминг."),
        )
        .expect("remember");
        assert!(note.contains("notes/"), "{note}");
        let dir = root.join("notes");
        let file = std::fs::read_dir(&dir)
            .expect("notes dir")
            .next()
            .expect("one note")
            .expect("entry")
            .path();
        let text = std::fs::read_to_string(&file).expect("note");
        assert!(text.contains("Решили не делать стриминг."), "{text}");
    }

    #[test]
    fn a_lesson_gets_a_cue_and_an_index_line() {
        let root = temp_root("library");
        let lesson = Record {
            layer: Layer::Library,
            action: Action::Add,
            with: None,
            text: "serde_norway вместо serde_yml: второй помечен DEPRECATED.".to_string(),
            domain: Some("Rust".to_string()),
            cue: Some("выбор YAML-крейта".to_string()),
        };
        let note = remember(&context(&root), &lesson).expect("remember");
        assert!(note.contains("library/rust/"), "{note}");

        let entry = root.join("library/rust/выбор-yaml-крейта.md");
        let text = std::fs::read_to_string(&entry).expect("entry");
        assert!(text.contains("cue: выбор YAML-крейта"), "{text}");
        assert!(text.contains("serde_norway"), "{text}");

        let index = std::fs::read_to_string(root.join("library/rust/INDEX.md")).expect("index");
        assert!(index.contains("— выбор YAML-крейта"), "{index}");
    }

    #[test]
    fn a_lesson_without_a_domain_is_refused() {
        let root = temp_root("no-domain");
        let error =
            remember(&context(&root), &record(Layer::Library, "что-то")).expect_err("must refuse");
        assert!(error.contains("domain"), "{error}");
    }

    #[test]
    fn arguments_are_parsed_and_bad_ones_refused() {
        let ok = Record::from_arguments(&serde_json::json!({
            "layer": "notes", "text": "  что-то  "
        }))
        .expect("parse");
        assert_eq!(ok.layer, Layer::Notes);
        assert_eq!(ok.text, "что-то");

        assert!(
            Record::from_arguments(&serde_json::json!({"layer": "wat", "text": "x"}))
                .unwrap_err()
                .contains("facts, notes or library")
        );
        assert!(
            Record::from_arguments(&serde_json::json!({"layer": "notes", "text": "  "}))
                .unwrap_err()
                .contains("text")
        );
    }

    #[test]
    fn slugs_are_file_name_safe() {
        assert_eq!(slugify("Выбор YAML-крейта"), "выбор-yaml-крейта");
        assert_eq!(slugify("  ...  "), "record");
        assert_eq!(slugify("a/b:c*d"), "a-b-c-d");
    }
}
