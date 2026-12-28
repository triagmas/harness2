//! Keeping a long session inside the provider's window.
//!
//! A turn sends the whole history every step, so a long task eventually stops fitting. The
//! harness folds the middle of the history — never the request, never the last exchanges — into a
//! digest. The digest is mechanical by default: what was asked of the tools and what came back,
//! derived from the messages themselves, with no extra request. When even that digest would take
//! too much of the budget, the model is asked for a short summary instead.
//!
//! Why not summarise everything with the model: every compaction would cost a request, and its
//! result would be unpredictable — a summariser that quietly drops "the tests failed" is worse
//! than a crude list that keeps it.

use crate::agent::Model;
use crate::provider::Message;
use crate::tools;

/// Rough tokens per message on top of its text: role markers and separators.
const MESSAGE_OVERHEAD: u64 = 4;

/// Above this share of the budget a mechanical digest is replaced by a model summary.
pub const DEFAULT_DIGEST_SHARE: f64 = 0.25;

/// How much of the digest is kept when it is cut: enough to see the shape of the work, not the log.
const DIGEST_MAX_CHARS: usize = 4_000;

/// What the digest shows of one message.
const EXCERPT_CHARS: usize = 120;

const SUMMARY_SYSTEM: &str = "Ты сжимаешь историю работы агента, чтобы она поместилась в контекст.\n\
Сохрани: что просили, какие файлы читались и менялись, что проверяли и чем это кончилось, \
какие решения приняты и какие вопросы остались открытыми.\n\
Не выдумывай, не хвали работу, не добавляй советов. Пиши списком, не больше 200 слов.";

/// When to fold, and how much of the recent work to keep untouched.
#[derive(Debug, Clone, PartialEq)]
pub struct Policy {
    pub budget_tokens: u64,
    /// Messages at the end of the history that are never folded.
    pub keep_recent: usize,
    /// Share of the budget the digest may take before the model is asked to shorten it.
    pub digest_share: f64,
}

impl Default for Policy {
    fn default() -> Policy {
        Policy {
            budget_tokens: crate::manifest::DEFAULT_CONTEXT_BUDGET_TOKENS,
            keep_recent: crate::manifest::DEFAULT_CONTEXT_KEEP_RECENT,
            digest_share: DEFAULT_DIGEST_SHARE,
        }
    }
}

/// The history after folding, plus what happened — the caller shows it, evidence records it.
#[derive(Debug, Clone, PartialEq)]
pub struct Compaction {
    pub messages: Vec<Message>,
    pub dropped: usize,
    pub digest_tokens: u64,
    /// True when the model wrote the summary instead of the mechanical digest.
    pub summarised: bool,
    /// Characters cut out of a single oversized message. A short history can still be over budget
    /// — one `read` of a large file is enough — and there is nothing to fold then.
    pub trimmed: usize,
}

impl Compaction {
    /// One line for the window and the transcript.
    pub fn line(&self) -> String {
        let how = if self.summarised {
            "сводка моделью"
        } else {
            "механическая сводка"
        };
        format!(
            "сжатие контекста: {} → {how}, {} токенов",
            counted(self.dropped),
            self.digest_tokens
        )
    }
}

/// `1 сообщение`, `2 сообщения`, `5 сообщений` — the count agrees with the word.
pub fn counted(count: usize) -> String {
    let word = match (count % 10, count % 100) {
        (1, hundred) if hundred != 11 => "сообщение",
        (2..=4, hundred) if !(12..=14).contains(&hundred) => "сообщения",
        _ => "сообщений",
    };
    format!("{count} {word}")
}

/// Estimate of what a message costs. No tokenizer and no dependency: three characters per token is
/// close for mixed Russian and Rust, and errs on the safe side.
pub fn estimate_tokens(text: &str) -> u64 {
    let chars = text.chars().count() as u64;
    chars.div_ceil(3)
}

/// Estimate of what the whole history costs.
pub fn total_tokens(messages: &[Message]) -> u64 {
    messages
        .iter()
        .map(|message| estimate_tokens(&message.content) + MESSAGE_OVERHEAD)
        .sum()
}

/// Whether the history is big enough to fold.
pub fn needed(messages: &[Message], policy: &Policy) -> bool {
    total_tokens(messages) > policy.budget_tokens
}

/// Fold the middle of the history. The system message and the original request always survive, and
/// so do the last `keep_recent` messages: the model must keep seeing what it is doing right now.
/// Cut the largest message down to a share of the budget, keeping its head and its tail: the end
/// of a tool output is usually the verdict, and the beginning is usually the context.
fn trim_largest(messages: &mut [Message], budget_tokens: u64, head: usize) -> usize {
    let keep_chars = (budget_tokens as usize * 3 / 2).max(400);
    let Some((index, largest)) = messages
        .iter()
        .enumerate()
        .skip(head)
        .map(|(index, message)| (index, message.content.chars().count()))
        .max_by_key(|(_, chars)| *chars)
    else {
        return 0;
    };
    if largest <= keep_chars {
        return 0;
    }
    let content = &messages[index].content;
    let chars: Vec<char> = content.chars().collect();
    let head_chars = keep_chars * 2 / 3;
    let tail_chars = keep_chars - head_chars;
    let cut = largest - keep_chars;
    let mut text: String = chars[..head_chars].iter().collect();
    text.push_str(&format!("\n… [сокращено {cut} символов] …\n"));
    text.extend(&chars[largest - tail_chars..]);
    messages[index].content = text;
    cut
}

pub fn compact(
    messages: &[Message],
    policy: &Policy,
    model: &dyn Model,
) -> Result<Compaction, String> {
    let head = 2; // system + request
    if messages.len() <= head + policy.keep_recent {
        // Nothing to fold, but the budget still applies: the biggest message is cut down to fit.
        let mut kept = messages.to_vec();
        let trimmed = trim_largest(&mut kept, policy.budget_tokens, head);
        return Ok(Compaction {
            messages: kept,
            dropped: 0,
            digest_tokens: 0,
            summarised: false,
            trimmed,
        });
    }

    let split = messages.len() - policy.keep_recent;
    let middle = &messages[head..split];
    let mut digest = digest(middle);
    let mut summarised = false;

    let allowed = (policy.budget_tokens as f64 * policy.digest_share) as u64;
    if estimate_tokens(&digest) > allowed {
        let request = format!(
            "Сожми историю работы агента в короткую сводку.\n\n{digest}\n\n\
             Повтори только то, что видно в записи."
        );
        match model.complete(SUMMARY_SYSTEM, &request) {
            Ok(summary) if !summary.trim().is_empty() => {
                digest = summary.trim().to_string();
                summarised = true;
            }
            // A failed summariser is not a reason to lose the history: the crude digest stays.
            _ => {}
        }
    }

    let mut folded = Vec::with_capacity(head + 1 + policy.keep_recent);
    folded.push(messages[0].clone());
    folded.push(messages[1].clone());
    folded.push(Message::user(format!(
        "Сводка предыдущих шагов ({} свёрнуты):\n{}",
        counted(middle.len()),
        digest
    )));
    folded.extend_from_slice(&messages[split..]);

    Ok(Compaction {
        digest_tokens: estimate_tokens(&digest),
        dropped: middle.len(),
        messages: folded,
        summarised,
        trimmed: 0,
    })
}

/// A list of what the folded messages did: which tools were asked for, what came back, and how it
/// ended. Repeats are counted rather than repeated — a degenerating model produces dozens.
pub fn digest(messages: &[Message]) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut counts: Vec<(String, usize)> = Vec::new();

    for message in messages {
        let line = match message.role.as_str() {
            "assistant" => {
                let calls = tools::parse_all(&message.content);
                if calls.is_empty() {
                    format!("ответ: {}", excerpt(&message.content))
                } else {
                    let asked: Vec<String> = calls.iter().map(|call| call.summary()).collect();
                    format!("шаг: {}", asked.join("; "))
                }
            }
            "user" => format!("результат: {}", first_line(&message.content)),
            _ => continue,
        };

        match counts.iter_mut().find(|(seen, _)| *seen == line) {
            Some((_, count)) => *count += 1,
            None => counts.push((line, 1)),
        }
    }

    for (line, count) in counts {
        if count > 1 {
            lines.push(format!("- {line} (×{count})"));
        } else {
            lines.push(format!("- {line}"));
        }
    }

    let mut text = lines.join("\n");
    if text.chars().count() > DIGEST_MAX_CHARS {
        text = text.chars().take(DIGEST_MAX_CHARS).collect::<String>();
        text.push_str("\n… (список обрезан)");
    }
    text
}

fn excerpt(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = flat.chars().take(EXCERPT_CHARS).collect();
    if flat.chars().count() > EXCERPT_CHARS {
        format!("{short}…")
    } else {
        short
    }
}

fn first_line(text: &str) -> String {
    let first = text.lines().next().unwrap_or("").trim();
    let exit = text.lines().rev().find(|line| {
        line.trim_start().starts_with("[exit") || line.trim_start().starts_with("[timeout")
    });
    match exit {
        Some(code) if !first.contains("[exit") && !first.contains("[timeout") => {
            format!("{} {}", excerpt(first), code.trim())
        }
        _ => excerpt(first),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Silent;

    impl Model for Silent {
        fn chat(&self, _messages: &[Message]) -> Result<String, String> {
            Err("the summariser must not be called here".to_string())
        }
    }

    struct Echo;

    impl Model for Echo {
        fn chat(&self, _messages: &[Message]) -> Result<String, String> {
            Ok("Сводка моделью.".to_string())
        }
    }

    fn history(steps: usize) -> Vec<Message> {
        let mut messages = vec![Message::system("система"), Message::user("почини таймаут")];
        for index in 0..steps {
            messages.push(Message::assistant(format!(
                "```tool\n{{\"name\":\"read\",\"arguments\":{{\"path\":\"src/{index}.rs\"}}}}\n```"
            )));
            messages.push(Message::user(format!(
                "Tool result (read):\nфайл {index}\n[exit 0]"
            )));
        }
        messages
    }

    #[test]
    fn the_estimate_counts_characters_not_bytes() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("абв"), 1);
        assert_eq!(estimate_tokens("abcdef"), 2);
    }

    #[test]
    fn one_huge_output_is_cut_down_when_there_is_no_middle_to_fold() {
        // The live case: one read of a big file, four messages, budget 3000. Nothing can be folded,
        // and before this the budget was silently exceeded.
        let big = "строка вывода\n".repeat(4000);
        let messages = vec![
            Message::system("система"),
            Message::user("прочитай файл"),
            Message::assistant("```tool\n{\"name\":\"read\"}\n```"),
            Message::user(big),
        ];
        let policy = Policy {
            budget_tokens: 3000,
            keep_recent: 4,
            digest_share: 0.25,
        };

        let compaction = compact(&messages, &policy, &Silent).expect("compact");
        assert_eq!(compaction.dropped, 0, "свёрнутых сообщений нет");
        assert!(compaction.trimmed > 0, "вывод сокращён: {compaction:?}");
        assert!(
            total_tokens(&compaction.messages) <= policy.budget_tokens,
            "бюджет соблюдён: {}",
            total_tokens(&compaction.messages)
        );

        let cut = &compaction.messages[3].content;
        assert!(cut.contains("[сокращено"), "видно, что вывод урезан");
        assert!(cut.starts_with("строка вывода"), "начало вывода сохранено");
        assert!(cut.ends_with("строка вывода\n"), "и конец тоже");
        assert!(
            compaction.messages[0].content == "система"
                && compaction.messages[1].content == "прочитай файл",
            "система и запрос не трогаются"
        );
    }

    #[test]
    fn a_short_history_is_left_alone() {
        let messages = history(2);
        let policy = Policy {
            budget_tokens: 100_000,
            keep_recent: 6,
            digest_share: DEFAULT_DIGEST_SHARE,
        };
        assert!(!needed(&messages, &policy));
        let compaction = compact(&messages, &policy, &Silent).expect("compact");
        assert_eq!(compaction.dropped, 0);
        assert_eq!(compaction.messages, messages);
    }

    #[test]
    fn folding_keeps_the_request_and_the_recent_steps() {
        let messages = history(10);
        let policy = Policy {
            budget_tokens: 10,
            keep_recent: 4,
            digest_share: DEFAULT_DIGEST_SHARE,
        };
        assert!(needed(&messages, &policy));
        let compaction = compact(&messages, &policy, &Silent).expect("compact");

        assert_eq!(compaction.dropped, messages.len() - 2 - 4);
        assert_eq!(compaction.messages[0].content, "система");
        assert_eq!(compaction.messages[1].content, "почини таймаут");
        assert!(
            compaction.messages[2]
                .content
                .contains("Сводка предыдущих шагов")
        );
        assert_eq!(
            compaction.messages[3..],
            messages[messages.len() - 4..],
            "свежие шаги должны остаться как были"
        );
        assert!(!compaction.summarised);
    }

    #[test]
    fn the_digest_names_the_tools_and_counts_repeats() {
        let mut messages = history(1);
        for _ in 0..3 {
            messages.push(Message::assistant(
                "```tool\n{\"name\":\"read\",\"arguments\":{\"path\":\"src/0.rs\"}}\n```",
            ));
        }
        let text = digest(&messages);
        assert!(text.contains("шаг: read src/0.rs (×4)"), "{text}");
        assert!(text.contains("результат: Tool result (read):"), "{text}");
    }

    #[test]
    fn a_digest_that_is_too_big_asks_the_model_instead() {
        let messages = history(40);
        let policy = Policy {
            budget_tokens: 120,
            keep_recent: 2,
            digest_share: 0.1,
        };
        let compaction = compact(&messages, &policy, &Echo).expect("compact");
        assert!(compaction.summarised, "модель должна была написать сводку");
        assert!(compaction.messages[2].content.contains("Сводка моделью."));
    }

    #[test]
    fn a_failed_summary_keeps_the_mechanical_digest() {
        let messages = history(40);
        let policy = Policy {
            budget_tokens: 120,
            keep_recent: 2,
            digest_share: 0.1,
        };
        let compaction = compact(&messages, &policy, &Silent).expect("compact");
        assert!(!compaction.summarised);
        assert!(compaction.messages[2].content.contains("шаг: read"));
    }
}
