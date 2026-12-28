//! The terminal interface: one window with the feed, the confirm bar, the input line and a status
//! line. The agent runs on a worker thread so the window keeps drawing while a request is in
//! flight, and `Esc` stops the turn between steps.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::Duration;

use crossterm::event::{self, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Wrap};

use crate::agent::{Agent, Answer, ApprovalRequest, Approver, Event, RefuseAll, Step};
use crate::provider::Provider;
use crate::router::{Selection, describe};
use crate::runs::Run;
use crate::session::Session;
use crate::tools::ToolContext;

/// How many feed lines are kept. Everything older falls off the top; the transcript belongs in
/// `runs/`, not in a scrollback nobody scrolls.
const FEED_LINES: usize = 2_000;

/// What the worker sends back to the window.
#[derive(Debug)]
pub enum WorkerEvent {
    /// One line about the routing decision.
    Routed(String),
    /// A line that is neither a step nor an answer: cost, warnings.
    Note(String),
    /// A piece of the answer as it is generated.
    Delta(String),
    /// A tool step finished.
    Step(Step),
    /// The turn's final answer.
    Assistant(String),
    /// The turn was stopped by Esc; the text is what the model managed to write.
    Interrupted(String),
    /// A tool needs a human answer before it may run.
    Ask {
        summary: String,
        reply: Sender<Answer>,
    },
    /// Something went wrong; the turn is over.
    Error(String),
    /// The turn is over, whatever its outcome.
    Finished,
}

/// What a key press asks the main loop to do.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Submit(String),
    Interrupt,
    /// Show the turns that can be undone.
    UndoList,
    /// Put the files back the way turn `n` found them, counting the newest as 1.
    UndoAt(usize),
    Quit,
    None,
}

/// The window is either taking a message or taking the number of a turn to undo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Chat,
    PickUndo,
}

const CHAT_STATUS: &str =
    "Enter — отправить, Esc — прервать, PgUp/PgDn — прокрутка, Ctrl+R — откат, Ctrl+C — выход";

/// How far one PageUp moves the window. A page is a number of feed lines, not of screen rows:
/// rows depend on wrapping, which the key handler does not know.
const SCROLL_PAGE: usize = 10;
const PICK_STATUS: &str = "номер хода и Enter, Esc — отмена";

struct Pending {
    summary: String,
    reply: Sender<Answer>,
}

pub struct App {
    pub mode: Mode,
    feed: Vec<Line<'static>>,
    input: String,
    status: String,
    busy: bool,
    /// The answer as it is being written. Shown under the feed and replaced by the final answer.
    stream: String,
    /// When the current turn started waiting. A slow channel must look like waiting with a number,
    /// not like a frozen window — the difference is the whole question when a request takes minutes.
    waiting_since: Option<std::time::Instant>,
    pending: Option<Pending>,
    /// How many lines up from the newest one the window starts. Zero follows the tail; anything
    /// else means the human is reading history and the window must not jump back.
    scroll: usize,
    quit: bool,
}

impl Default for App {
    fn default() -> Self {
        App::new()
    }
}

impl App {
    pub fn new() -> App {
        App {
            feed: Vec::new(),
            input: String::new(),
            mode: Mode::Chat,
            status: CHAT_STATUS.to_string(),
            waiting_since: None,
            stream: String::new(),
            busy: false,
            pending: None,
            scroll: 0,
            quit: false,
        }
    }

    /// The status line while the window is above the tail: the human has to know that new
    /// output is arriving below and how to get back to it.
    fn scrolled_status(&self) -> String {
        if self.scroll == 0 {
            return CHAT_STATUS.to_string();
        }
        format!(
            "прокрутка вверх — End вернёт к концу{}",
            if self.busy { ", ход идёт" } else { "" }
        )
    }

    fn push(&mut self, style: Style, text: &str) {
        for line in text.lines() {
            self.feed
                .push(Line::from(Span::styled(line.to_string(), style)));
        }
        if self.feed.len() > FEED_LINES {
            self.feed.drain(..self.feed.len() - FEED_LINES);
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        if let Some(pending) = &self.pending {
            match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    let _ = pending.reply.send(Answer::Run);
                    self.pending = None;
                    self.status = "выполняю…".to_string();
                    return Action::None;
                }
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    let _ = pending.reply.send(Answer::Always);
                    self.pending = None;
                    self.status = "выполняю… (больше не спрошу про такие вызовы)".to_string();
                    return Action::None;
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    let _ = pending.reply.send(Answer::Skip);
                    self.pending = None;
                    self.status = "отказано".to_string();
                    return Action::None;
                }
                KeyCode::Char('c') if ctrl => {
                    let _ = pending.reply.send(Answer::Skip);
                    self.quit = true;
                    return Action::Quit;
                }
                _ => return Action::None,
            }
        }

        if ctrl && matches!(key.code, KeyCode::Char('c')) {
            self.quit = true;
            return Action::Quit;
        }

        // Undo is only offered when nothing is running: half a turn cannot be undone, and the
        // snapshot of the running turn is not the one the human means.
        if ctrl && matches!(key.code, KeyCode::Char('r')) {
            if self.busy {
                return Action::None;
            }
            if self.mode == Mode::PickUndo {
                self.mode = Mode::Chat;
                self.input.clear();
                self.status = CHAT_STATUS.to_string();
                return Action::None;
            }
            return Action::UndoList;
        }

        if self.mode == Mode::PickUndo {
            return match key.code {
                KeyCode::Char(c) if c.is_ascii_digit() && self.input.len() < 2 => {
                    self.input.push(c);
                    Action::None
                }
                KeyCode::Backspace => {
                    self.input.pop();
                    Action::None
                }
                KeyCode::Esc => {
                    self.mode = Mode::Chat;
                    self.input.clear();
                    self.status = CHAT_STATUS.to_string();
                    Action::None
                }
                KeyCode::Enter => {
                    let Ok(number) = self.input.trim().parse::<usize>() else {
                        return Action::None;
                    };
                    self.input.clear();
                    self.mode = Mode::Chat;
                    self.status = "откатываю…".to_string();
                    Action::UndoAt(number)
                }
                _ => Action::None,
            };
        }

        match key.code {
            KeyCode::PageUp => {
                self.scroll = self.scroll.saturating_add(SCROLL_PAGE);
                self.status = self.scrolled_status();
                return Action::None;
            }
            KeyCode::PageDown => {
                self.scroll = self.scroll.saturating_sub(SCROLL_PAGE);
                self.status = self.scrolled_status();
                return Action::None;
            }
            KeyCode::Home => {
                self.scroll = usize::MAX;
                self.status = self.scrolled_status();
                return Action::None;
            }
            KeyCode::End => {
                self.scroll = 0;
                self.status = CHAT_STATUS.to_string();
                return Action::None;
            }
            _ => {}
        }

        match key.code {
            KeyCode::Enter => {
                let message = self.input.trim().to_string();
                if self.busy || message.is_empty() {
                    return Action::None;
                }
                self.input.clear();
                // Sending means "show me what happens next", so the window follows the tail again.
                self.scroll = 0;
                self.busy = true;
                self.status = "думаю…".to_string();
                self.waiting_since = Some(std::time::Instant::now());
                self.push(
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                    &format!("› {message}"),
                );
                Action::Submit(message)
            }
            KeyCode::Esc => {
                if self.busy {
                    self.status = "прерываю…".to_string();
                    Action::Interrupt
                } else {
                    self.input.clear();
                    Action::None
                }
            }
            KeyCode::Backspace => {
                self.input.pop();
                Action::None
            }
            KeyCode::Char(c) if !self.busy => {
                self.input.push(c);
                Action::None
            }
            _ => Action::None,
        }
    }

    pub fn apply(&mut self, event: WorkerEvent) {
        match event {
            WorkerEvent::Routed(line) => {
                self.push(Style::default().fg(Color::Magenta), &line);
            }
            WorkerEvent::Note(line) => {
                self.push(Style::default().fg(Color::DarkGray), &line);
            }
            WorkerEvent::Delta(piece) => {
                self.stream.push_str(&piece);
            }
            WorkerEvent::Step(step) => {
                // A step arrives after it has run, so the model is being asked again right now.
                // Without this the window kept saying "выполняю…" for the whole wait — a live run
                // showed "выполняю… 865 с" while nothing was running at all.
                self.status = "думаю…".to_string();
                let mark = if step.ran { "→" } else { "✕" };
                self.push(
                    Style::default().fg(if step.ran { Color::Green } else { Color::Red }),
                    &format!(
                        "{mark} {}  [{}]",
                        step.summary,
                        crate::permissions::describe(step.verdict)
                    ),
                );
                if step.ran && !step.output.is_empty() {
                    self.push(
                        Style::default().fg(Color::DarkGray),
                        &first_lines(&step.output, 6),
                    );
                }
            }
            WorkerEvent::Interrupted(partial) => {
                self.stream.clear();
                self.busy = false;
                self.waiting_since = None;
                if !partial.trim().is_empty() {
                    self.push(Style::default().fg(Color::DarkGray), partial.trim_end());
                }
                self.push(
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                    "прервано — ответ не дописан",
                );
                self.status = CHAT_STATUS.to_string();
            }
            WorkerEvent::Assistant(text) => {
                self.stream.clear();
                self.push(Style::default(), "");
                self.push(Style::default(), &text);
            }
            WorkerEvent::Ask { summary, reply } => {
                self.status = "нужно подтверждение".to_string();
                self.pending = Some(Pending { summary, reply });
            }
            WorkerEvent::Error(err) => {
                self.push(Style::default().fg(Color::Red), &format!("ошибка: {err}"));
                self.busy = false;
                self.status = "ошибка — Enter отправить снова".to_string();
            }
            WorkerEvent::Finished => {
                self.busy = false;
                if self.pending.is_none() {
                    self.status = CHAT_STATUS.to_string();
                    self.waiting_since = None;
                }
            }
        }
    }

    pub fn quit(&self) -> bool {
        self.quit
    }

    pub fn input(&self) -> &str {
        &self.input
    }
}

fn first_lines(text: &str, count: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut out: String = lines
        .iter()
        .take(count)
        .map(|line| format!("  {line}\n"))
        .collect();
    if lines.len() > count {
        out.push_str(&format!("  … {} more line(s)", lines.len() - count));
    }
    out.trim_end().to_string()
}

/// How many rows a feed line takes once wrapped at `width` columns.
fn wrapped_rows(text: &str, width: usize) -> usize {
    let chars = text.chars().count();
    if chars == 0 {
        return 1;
    }
    chars.div_ceil(width.max(1)).max(1)
}

/// A text cut to fit, with an ellipsis so the cut is visible: a line that just stops looks like
/// a complete request that happens to end mid-word.
fn fit(text: &str, room: usize) -> String {
    if room == 0 {
        return String::new();
    }
    let count = text.chars().count();
    if count <= room {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(room.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// The end of a long text, so a preview that outgrows the window still shows its newest part.
fn last_chars(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        return text.to_string();
    }
    text.chars().skip(count - limit).collect()
}

/// Where to start rendering so that the last rows of the feed are the rows you see. Counting lines
/// is not enough: a long tool result wraps, and a slice that ignores wrapping hides the newest
/// lines behind the bottom edge — including the final answer.
///
/// `skip` is how many rows up from the newest one the window starts: scrolling is counted from the
/// tail, so new output never moves what is on screen.
fn feed_start(feed: &[Line], visible: usize, width: usize, skip: usize) -> usize {
    let mut start = feed.len();
    let mut used = 0;
    let mut skipped = 0;
    while start > 0 {
        let text = feed[start - 1]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();
        let rows = wrapped_rows(&text, width);
        if skipped < skip {
            skipped += rows;
            start -= 1;
            continue;
        }
        if used + rows > visible {
            break;
        }
        used += rows;
        start -= 1;
    }
    start
}

/// The whole feed in rows, so that scrolling can be clamped to its beginning.
fn feed_rows(feed: &[Line], width: usize) -> usize {
    feed.iter()
        .map(|line| {
            let text = line
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>();
            wrapped_rows(&text, width)
        })
        .sum()
}

pub fn draw(frame: &mut Frame, app: &App) {
    let confirm = if app.pending.is_some() { 1 } else { 0 };
    let chunks = Layout::vertical([
        Constraint::Min(3),
        Constraint::Length(confirm),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(frame.area());

    // The window shows the end of the feed, not its beginning: a line that just happened must be
    // the line you see. Wrapping makes the count approximate, so keep a little slack.
    let visible = chunks[0].height.saturating_sub(2) as usize;
    let width = chunks[0].width.saturating_sub(2).max(1) as usize;
    // The answer being written takes its rows first: it is what the eye is on while it arrives.
    // A scrolled window shows history: the answer still being written belongs to the tail.
    let preview = if app.stream.is_empty() || app.scroll > 0 {
        String::new()
    } else {
        last_chars(&app.stream, visible * width)
    };
    let preview_rows = if preview.is_empty() {
        0
    } else {
        wrapped_rows(&preview, width)
    };
    let room = visible.saturating_sub(preview_rows);
    let skip = app
        .scroll
        .min(feed_rows(&app.feed, width).saturating_sub(room));
    let mut tail: Vec<Line> = app.feed[feed_start(&app.feed, room, width, skip)..].to_vec();
    if !preview.is_empty() {
        tail.push(Line::styled(
            preview,
            Style::default().fg(Color::Cyan).add_modifier(Modifier::DIM),
        ));
    }
    let feed = Paragraph::new(tail)
        .wrap(Wrap { trim: false })
        .block(Block::bordered().title(" harness "));
    frame.render_widget(feed, chunks[0]);

    if let Some(pending) = &app.pending {
        // The keys come first in the budget: a request cut mid-word is annoying, a bar that hides
        // how to answer it is useless. `a` is the answer nobody would guess exists.
        let keys = "[y] да   [a] всегда   [n] нет";
        let room = (chunks[1].width as usize).saturating_sub(keys.chars().count() + 2);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    format!("run {}  ", fit(&pending.summary, room)),
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(keys),
            ])),
            chunks[1],
        );
    }

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("› ", Style::default().fg(Color::Cyan)),
            Span::raw(app.input.clone()),
        ])),
        chunks[2],
    );

    let status = match app.waiting_since {
        Some(since) if app.busy => format!("{} {} с", app.status, since.elapsed().as_secs()),
        _ => app.status.clone(),
    };
    frame.render_widget(
        Paragraph::new(status).style(Style::default().fg(Color::DarkGray)),
        chunks[3],
    );
}

/// What the window sends to the agent thread: a request, or the news that the human rolled the
/// files back. The second one is not a request — it is something the model has to be told.
enum Job {
    Say(String),
    Undone(String),
}

/// The agent's side of the window: it runs turns on its own thread and asks for approval through
/// the event channel instead of the terminal.
pub struct Worker {
    jobs: Sender<Job>,
    events: Receiver<WorkerEvent>,
    cancel: Arc<AtomicBool>,
}

impl Worker {
    pub fn spawn(session: Session, provider: Provider, settings: Settings) -> Worker {
        let (job_tx, job_rx) = mpsc::channel::<Job>();
        let (event_tx, event_rx) = mpsc::channel::<WorkerEvent>();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();

        std::thread::spawn(move || {
            let mut evidence: Option<Run> = None;
            let mut session = session;
            while let Ok(job) = job_rx.recv() {
                // An undo the human chose in the window is a fact the model has to know: it will
                // otherwise go on editing files as if the reverted work were still in them.
                let message = match job {
                    Job::Undone(line) => {
                        session.conversation.note(&line);
                        let _ = event_tx.send(WorkerEvent::Note(line));
                        let _ = event_tx.send(WorkerEvent::Finished);
                        continue;
                    }
                    Job::Say(message) => message,
                };
                worker_cancel.store(false, Ordering::SeqCst);
                if evidence.is_none() {
                    match Run::start(&session.root, &provider.model, &session.tree) {
                        Ok(run) => evidence = Some(run),
                        Err(err) => {
                            let _ = event_tx.send(WorkerEvent::Routed(format!(
                                "свидетельства недоступны: {err}"
                            )));
                        }
                    }
                }
                let result = run_turn(
                    &mut session,
                    &provider,
                    &message,
                    &worker_cancel,
                    settings,
                    &event_tx,
                    evidence.as_mut(),
                );
                if let Err(err) = result {
                    let _ = event_tx.send(WorkerEvent::Error(err));
                }
                let _ = event_tx.send(WorkerEvent::Finished);
            }
        });

        Worker {
            jobs: job_tx,
            events: event_rx,
            cancel,
        }
    }

    pub fn submit(&self, message: String) -> Result<(), String> {
        self.jobs
            .send(Job::Say(message))
            .map_err(|_| "the agent thread is gone".to_string())
    }

    /// Tell the model that the files it was working on were put back. Nothing is asked; the turn
    /// loop only appends the note to the history, so the next request starts from the truth.
    pub fn undone(&self, line: String) {
        let _ = self.jobs.send(Job::Undone(line));
    }

    pub fn interrupt(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    fn drain(&self) -> Vec<WorkerEvent> {
        let mut events = Vec::new();
        loop {
            match self.events.try_recv() {
                Ok(event) => events.push(event),
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => return events,
            }
        }
    }
}

/// How a turn is allowed to run: the two knobs the command line sets.
#[derive(Clone, Copy)]
pub struct Settings {
    pub no_ask: bool,
    pub max_steps: usize,
}

fn run_turn(
    session: &mut Session,
    provider: &Provider,
    message: &str,
    cancel: &Arc<AtomicBool>,
    settings: Settings,
    events: &Sender<WorkerEvent>,
    mut evidence: Option<&mut Run>,
) -> Result<(), String> {
    // Between turns the tree may have changed: a fact was written, a skill was accepted, a rule
    // was edited. Re-reading it here is what makes "the change is picked up by the next turn" true
    // rather than hoped for. A broken update keeps the last working version and says why.
    if let Err(err) = session.refresh() {
        let _ = events.send(WorkerEvent::Note(format!(
            "харнесс не перечитан — работаю с прошлой версией: {err}"
        )));
    }
    let selection = match session.route(provider, message) {
        Ok(selection) => selection,
        Err(err) => {
            let _ = events.send(WorkerEvent::Routed(format!(
                "router недоступен: {err} — иду без скиллов"
            )));
            Selection::default()
        }
    };
    let routed = describe(&selection);
    let _ = events.send(WorkerEvent::Routed(routed.clone()));
    if let Some(run) = evidence.as_deref_mut() {
        run.begin_turn(message)?;
        run.routed(&routed)?;
    }

    let loaded = session.load_skills(&selection.names());
    let context = session.context(&loaded);

    let mut approver: Box<dyn Approver> = if settings.no_ask {
        Box::new(RefuseAll)
    } else {
        Box::new(WindowApprover {
            events: events.clone(),
            cancel: cancel.clone(),
        })
    };

    // The snapshot is taken before the model does anything: an undo has to return the files to
    // what they were when the human asked, not to what they were after the first step.
    let mut record_error: Option<String> = None;
    match crate::undo::take(&session.root, &session.harness_root, message) {
        Ok(snapshot) => {
            if let Some(run) = evidence.as_deref_mut()
                && let Err(err) = run.snapshot(&snapshot)
            {
                record_error = Some(err);
            }
        }
        Err(err) => {
            let _ = events.send(WorkerEvent::Note(format!("снимок хода не сделан: {err}")));
        }
    }

    let mut agent = Agent {
        model: provider,
        permissions: &session.permissions,
        // The grants the human already gave outlive this turn; the turn hands them back below.
        grants: std::mem::take(&mut session.grants),
        approver: approver.as_mut(),
        context: tool_context(session, evidence.as_deref(), cancel),
        max_steps: settings.max_steps,
        cancel: Some(cancel),
        depth: 0,
        max_depth: crate::agent::DEFAULT_MAX_DEPTH,
        allowed_tools: None,
        context_policy: session.manifest.context_policy(),
        tree: session.tree.clone(),
        editable: None,
    };

    provider.reset_usage();
    let outcome =
        match agent.run_in(
            &mut session.conversation,
            &context,
            message,
            |event| match event {
                Event::Step(step) => {
                    let _ = events.send(WorkerEvent::Step(step.clone()));
                    if let Some(run) = evidence.as_deref_mut()
                        && let Err(err) = run.step(step)
                    {
                        record_error = Some(err);
                    }
                }
                Event::Delta(piece) => {
                    let _ = events.send(WorkerEvent::Delta(piece.clone()));
                }
                Event::Note(note) => {
                    let _ = events.send(WorkerEvent::Note(note.clone()));
                    if let Some(run) = evidence.as_deref_mut()
                        && let Err(err) = run.note(note)
                    {
                        record_error = Some(err);
                    }
                }
                Event::Compacted {
                    dropped,
                    digest_tokens,
                    summarised,
                    trimmed,
                } => {
                    let _ = events.send(WorkerEvent::Note(event.line()));
                    if let Some(run) = evidence.as_deref_mut()
                        && let Err(err) =
                            run.compacted(*dropped, *digest_tokens, *summarised, *trimmed)
                    {
                        record_error = Some(err);
                    }
                }
            },
        ) {
            Ok(outcome) => outcome,
            Err(why) => {
                session.grants = std::mem::take(&mut agent.grants);
                // The evidence has to say what went wrong: an empty rollout reads like a turn that
                // never happened, and the morning after it is the only record left.
                if let Some(run) = evidence {
                    let _ = run.failed(&why);
                }
                return Err(why);
            }
        };
    session.grants = std::mem::take(&mut agent.grants);
    if let Some(run) = evidence {
        run.answers(&outcome.answers)?;
        run.end_turn(&outcome.final_text)?;
        if outcome.interrupted
            && let Err(err) = run.interrupted()
        {
            record_error = Some(err);
        }
    }
    // An interrupted turn keeps what was written: throwing it away would leave the human with no
    // trace of what the model had already said when they stopped it.
    let _ = events.send(if outcome.interrupted {
        WorkerEvent::Interrupted(outcome.final_text)
    } else {
        WorkerEvent::Assistant(outcome.final_text)
    });
    if let Some(err) = record_error {
        let _ = events.send(WorkerEvent::Routed(format!("свидетельства: {err}")));
    }
    let usage = provider.usage();
    let _ = events.send(WorkerEvent::Note(format!("расход хода: {}", usage.line())));
    Ok(())
}

fn tool_context(
    session: &Session,
    evidence: Option<&Run>,
    cancel: &Arc<AtomicBool>,
) -> ToolContext {
    ToolContext {
        root: session.root.clone(),
        harness_root: session.harness_root.clone(),
        sub_agents_dir: session.manifest.sub_agents_dir.clone(),
        evidence_dir: evidence.map(|run| run.dir.clone()),
        bash_timeout: crate::tools::DEFAULT_BASH_TIMEOUT,
        cancel: Some(cancel.clone()),
        confine: false,
        blocked_env: crate::tools::blocked_env_names(&session.manifest),
        evidence: Default::default(),
    }
}

struct WindowApprover {
    events: Sender<WorkerEvent>,
    cancel: Arc<AtomicBool>,
}

impl Approver for WindowApprover {
    fn approve(&mut self, request: &ApprovalRequest<'_>) -> Answer {
        let (reply_tx, reply_rx) = mpsc::channel();
        let ask = WorkerEvent::Ask {
            summary: request.summary.to_string(),
            reply: reply_tx,
        };
        if self.events.send(ask).is_err() {
            return Answer::Skip;
        }
        loop {
            if self.cancel.load(Ordering::SeqCst) {
                return Answer::Skip;
            }
            match reply_rx.recv_timeout(Duration::from_millis(100)) {
                Ok(answer) => return answer,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Answer::Skip,
            }
        }
    }
}

/// Run the window until the user leaves it.
pub fn run(session: Session, provider: Provider, settings: Settings) -> Result<(), String> {
    let harness_root = session.harness_root.clone();
    let root = session.root.clone();
    let worker = Worker::spawn(session, provider, settings);
    let mut app = App::new();
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut app, &worker, &harness_root, &root);
    ratatui::restore();
    result
}

fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
    worker: &Worker,
    harness_root: &std::path::Path,
    root: &std::path::Path,
) -> Result<(), String> {
    loop {
        terminal
            .draw(|frame| draw(frame, app))
            .map_err(|err| format!("draw: {err}"))?;

        for event in worker.drain() {
            app.apply(event);
        }
        if app.quit() {
            return Ok(());
        }

        let ready = event::poll(Duration::from_millis(50)).map_err(|err| format!("poll: {err}"))?;
        if !ready {
            continue;
        }
        let event::Event::Key(key) = event::read().map_err(|err| format!("read: {err}"))? else {
            continue;
        };
        match app.handle_key(key) {
            Action::Submit(message) => {
                if let Err(err) = worker.submit(message) {
                    app.apply(WorkerEvent::Error(err));
                }
            }
            Action::Interrupt => worker.interrupt(),
            Action::UndoList => {
                let all = crate::undo::entries(harness_root);
                if all.is_empty() {
                    app.apply(WorkerEvent::Note(
                        "нет снимков ходов — откатывать нечего".to_string(),
                    ));
                } else {
                    app.apply(WorkerEvent::Note(
                        "ходы, к которым можно вернуться:".to_string(),
                    ));
                    for (number, entry) in all.iter().rev().enumerate() {
                        app.apply(WorkerEvent::Note(entry.line(number + 1)));
                    }
                    app.mode = Mode::PickUndo;
                    app.status = PICK_STATUS.to_string();
                }
            }
            Action::UndoAt(number) => {
                let all = crate::undo::entries(harness_root);
                let line = match all.iter().rev().nth(number.saturating_sub(1)) {
                    Some(entry) => match crate::undo::restore_entry(entry, root) {
                        Ok(report) => {
                            let _ = crate::undo::forget_from(harness_root, &entry.label);
                            let line = format!("откат к {}: {}", entry.line(number), report.line());
                            // The model is told, not only the window: a turn that goes on editing
                            // files it believes are still changed is working in a world that no
                            // longer exists.
                            worker.undone(format!(
                                "файлы возвращены к состоянию до хода {number} — правки того хода отменены, \
                                 считай их несуществующими. {line}"
                            ));
                            line
                        }
                        Err(err) => format!("откат не удался: {err}"),
                    },
                    None => format!("хода {number} нет в списке"),
                };
                app.apply(WorkerEvent::Note(line));
                app.apply(WorkerEvent::Finished);
            }
            Action::Quit => return Ok(()),
            Action::None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permissions::Verdict;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn typed(app: &mut App, text: &str) {
        for c in text.chars() {
            app.handle_key(key(KeyCode::Char(c)));
        }
    }

    #[test]
    fn undo_is_offered_only_when_nothing_is_running() {
        let mut app = App::new();
        let undo = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert_eq!(app.handle_key(undo), Action::UndoList);

        typed(&mut app, "проверь сборку");
        app.handle_key(key(KeyCode::Enter));
        assert!(app.busy, "после отправки ход идёт");
        assert_eq!(
            app.handle_key(undo),
            Action::None,
            "половину хода откатывать нельзя"
        );
    }

    #[test]
    fn the_turn_number_is_typed_after_the_list_and_esc_cancels_it() {
        let mut app = App::new();
        let undo = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL);
        app.handle_key(undo);
        app.mode = Mode::PickUndo;

        typed(&mut app, "2");
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::UndoAt(2));
        assert_eq!(app.mode, Mode::Chat);

        app.mode = Mode::PickUndo;
        typed(&mut app, "7");
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.mode, Mode::Chat, "Esc выходит из выбора");
        assert!(app.input.is_empty(), "набранный номер забыт");
    }

    #[test]
    fn letters_are_ignored_while_picking_a_turn() {
        let mut app = App::new();
        app.mode = Mode::PickUndo;
        typed(&mut app, "нет");
        assert!(app.input.is_empty(), "в выборе хода только цифры");
        assert_eq!(app.mode, Mode::PickUndo, "буква не отправляет запрос");
    }

    #[test]
    fn an_interrupted_turn_keeps_the_partial_text_and_says_so() {
        let mut app = App::new();
        app.busy = true;
        app.apply(WorkerEvent::Delta("половина от".to_string()));
        app.apply(WorkerEvent::Interrupted("половина от".to_string()));

        let feed: Vec<String> = app.feed.iter().map(|line| line.to_string()).collect();
        let text = feed.join("\n");
        assert!(
            text.contains("половина от"),
            "текст остаётся в ленте: {text}"
        );
        assert!(text.contains("прервано"), "и подписан: {text}");
        assert!(app.stream.is_empty(), "превью уступает ленте");
        assert!(!app.busy, "окно снова свободно");
    }

    #[test]
    fn the_answer_grows_in_the_preview_until_it_is_final() {
        let mut app = App::new();
        app.apply(WorkerEvent::Delta("```tool\n".to_string()));
        app.apply(WorkerEvent::Delta("{\"name\": \"read\"}".to_string()));
        assert_eq!(app.stream, "```tool\n{\"name\": \"read\"}");

        app.apply(WorkerEvent::Assistant("итог".to_string()));
        assert!(
            app.stream.is_empty(),
            "превью должно уступить финальному ответу"
        );
    }

    #[test]
    fn a_waiting_turn_shows_how_long_it_has_been_waiting() {
        let mut app = App::new();
        typed(&mut app, "проверь сборку");
        app.handle_key(key(KeyCode::Enter));
        assert!(app.waiting_since.is_some(), "часы должны идти с отправки");

        app.apply(WorkerEvent::Finished);
        assert!(app.waiting_since.is_none(), "часы должны останавливаться");
    }

    #[test]
    fn a_long_wrapped_line_does_not_push_the_newest_lines_out_of_view() {
        let line = |text: &str| Line::from(text.to_string());
        let feed = vec![line("старое"), line(&"x".repeat(120)), line("свежий ответ")];

        // Four rows of room: the wrapped line takes three, the answer takes the fourth.
        let start = feed_start(&feed, 4, 40, 0);
        assert_eq!(start, 1, "начали слишком рано и обрезали хвост");

        // Two rows of room: only the answer fits.
        assert_eq!(feed_start(&feed, 2, 40, 0), 2);
    }

    #[test]
    fn a_feed_that_fits_is_rendered_from_the_top() {
        let feed: Vec<Line> = vec![Line::from("раз"), Line::from("два")];
        assert_eq!(feed_start(&feed, 10, 40, 0), 0);
        assert_eq!(feed_start(&feed, 0, 40, 0), 2);
    }

    #[test]
    fn scrolling_up_moves_the_window_and_end_brings_it_back() {
        let mut app = App::new();
        for i in 0..40 {
            app.push(Style::default(), &format!("строка {i}"));
        }
        assert_eq!(app.scroll, 0, "сначала окно идёт за хвостом");

        app.handle_key(key(KeyCode::PageUp));
        assert_eq!(app.scroll, SCROLL_PAGE);
        assert!(
            app.status.contains("прокрутка"),
            "статус говорит, что окно выше хвоста: {}",
            app.status
        );

        app.handle_key(key(KeyCode::Home));
        assert_eq!(
            app.scroll,
            usize::MAX,
            "Home уходит в начало, отсечёт рисование"
        );

        app.handle_key(key(KeyCode::End));
        assert_eq!(app.scroll, 0);
        assert_eq!(app.status, CHAT_STATUS);
    }

    #[test]
    fn sending_a_message_returns_the_window_to_the_tail() {
        let mut app = App::new();
        app.push(Style::default(), "старое");
        app.handle_key(key(KeyCode::PageUp));
        assert_eq!(app.scroll, SCROLL_PAGE);

        typed(&mut app, "дальше");
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.scroll, 0, "после отправки видно, что происходит");
    }

    #[test]
    fn a_scrolled_window_starts_higher_in_the_feed() {
        let line = |text: &str| Line::from(text.to_string());
        let feed: Vec<Line> = (0..20).map(|i| line(&format!("строка {i}"))).collect();
        assert_eq!(feed_start(&feed, 4, 40, 0), 16, "хвост из четырёх строк");
        assert_eq!(feed_start(&feed, 4, 40, 4), 12, "четыре строки выше");
        assert_eq!(feed_start(&feed, 4, 40, 100), 0, "выше начала не уехать");
        assert_eq!(feed_rows(&feed, 40), 20);
    }

    #[test]
    fn typing_then_enter_submits_and_clears_the_line() {
        let mut app = App::new();
        typed(&mut app, "проверь сборку");
        assert_eq!(app.input(), "проверь сборку");
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Action::Submit("проверь сборку".to_string())
        );
        assert_eq!(app.input(), "");
    }

    #[test]
    fn enter_on_an_empty_line_or_while_busy_does_nothing() {
        let mut app = App::new();
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);

        typed(&mut app, "x");
        app.handle_key(key(KeyCode::Enter));
        typed(&mut app, "y");
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
    }

    #[test]
    fn escape_interrupts_only_while_a_turn_is_running() {
        let mut app = App::new();
        typed(&mut app, "x");
        assert_eq!(app.handle_key(key(KeyCode::Esc)), Action::None);
        assert_eq!(app.input(), "");

        typed(&mut app, "x");
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.handle_key(key(KeyCode::Esc)), Action::Interrupt);
    }

    #[test]
    fn ctrl_c_quits() {
        let mut app = App::new();
        assert_eq!(
            app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            Action::Quit
        );
        assert!(app.quit());
    }

    #[test]
    fn a_confirm_bar_takes_y_and_n_and_sends_the_answer() {
        for (code, expected) in [
            (KeyCode::Char('y'), Answer::Run),
            (KeyCode::Char('a'), Answer::Always),
            (KeyCode::Char('n'), Answer::Skip),
        ] {
            let mut app = App::new();
            let (tx, rx) = mpsc::channel();
            app.apply(WorkerEvent::Ask {
                summary: "bash touch x".to_string(),
                reply: tx,
            });
            app.handle_key(key(code));
            assert_eq!(rx.recv().expect("answer"), expected);
            assert!(app.pending.is_none());
        }
    }

    #[test]
    fn a_long_request_is_cut_with_a_visible_ellipsis() {
        assert_eq!(fit("коротко", 20), "коротко");
        assert_eq!(fit("длинный запрос целиком", 8), "длинный…");
        assert_eq!(fit("что угодно", 0), "");
    }

    #[test]
    fn a_confirm_bar_swallows_other_keys() {
        let mut app = App::new();
        let (tx, _rx) = mpsc::channel();
        app.apply(WorkerEvent::Ask {
            summary: "bash touch x".to_string(),
            reply: tx,
        });
        // y, a and n are answers now, so the typing test uses letters that are not.
        typed(&mut app, "qw");
        assert_eq!(app.input(), "");
    }

    #[test]
    fn events_land_in_the_feed_and_free_the_window_when_finished() {
        let mut app = App::new();
        app.apply(WorkerEvent::Routed("router → cargo-checks".to_string()));
        app.apply(WorkerEvent::Step(Step {
            summary: "read src/lib.rs".to_string(),
            verdict: Verdict::Allow,
            ran: true,
            output: "line one\nline two".to_string(),
            full_output: "line one\nline two".to_string(),
            arguments: serde_json::json!({"path": "src/lib.rs"}),
        }));
        app.apply(WorkerEvent::Assistant("Готово.".to_string()));
        app.apply(WorkerEvent::Finished);
        assert!(!app.busy);
        let text: Vec<String> = app.feed.iter().map(|line| line.to_string()).collect();
        assert!(
            text.iter()
                .any(|line| line.contains("router → cargo-checks"))
        );
        assert!(text.iter().any(|line| line.contains("→ read src/lib.rs")));
        assert!(text.iter().any(|line| line.contains("Готово.")));
    }

    #[test]
    fn the_window_renders_the_feed_the_confirm_bar_and_the_input() {
        let mut app = App::new();
        typed(&mut app, "дальше");
        app.apply(WorkerEvent::Assistant("Привет из ленты".to_string()));
        let (tx, _rx) = mpsc::channel();
        app.apply(WorkerEvent::Ask {
            summary: "bash touch x".to_string(),
            reply: tx,
        });

        let mut terminal = Terminal::new(TestBackend::new(60, 12)).expect("terminal");
        terminal.draw(|frame| draw(frame, &app)).expect("draw");
        let buffer = terminal.backend().buffer().clone();
        let rendered: String = buffer.content().iter().map(|cell| cell.symbol()).collect();

        assert!(rendered.contains("harness"), "{rendered}");
        assert!(rendered.contains("Привет из ленты"), "{rendered}");
        assert!(rendered.contains("bash touch x"), "{rendered}");
        assert!(rendered.contains("дальше"), "{rendered}");
    }
}
