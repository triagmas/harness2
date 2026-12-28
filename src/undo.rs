//! Returning the files to how they were before a turn.
//!
//! A turn can be wrong: the model edits the wrong file, a command rewrites a directory, a test run
//! leaves debris. Undo is the answer to that, and it has to see what the turn did — which means it
//! cannot be a list of the tool calls the harness happened to run: `bash` can do anything.
//!
//! So the snapshot is taken of the whole working tree, before the turn. In a git repository that is
//! a commit object built in a side index: it captures tracked changes, new files and deletions
//! without touching `HEAD`, the real index, or any branch. Outside a git repository the tree is
//! copied aside instead — smaller in reach (no history, no ignores) but it still works.
//!
//! What undo restores is files. Evidence of the turn stays: it is a record of what happened, and a
//! record that edits itself is a lie.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Where snapshots are kept inside the harness root.
pub const UNDO_DIR: &str = "undo";

/// A copy snapshot records the bytes it holds, so a replaced or half-written snapshot is refused
/// instead of restored. The manifest sits beside the snapshot directory, never inside it: a file
/// inside would be restored into the project as if the turn had created it.
pub const MANIFEST_SUFFIX: &str = ".manifest.json";

/// How many files a preview names. Totals stay exact; the list is cut so one huge tree cannot turn
/// a confirmation dialog into a wall of paths.
pub const MAX_PREVIEW_FILES: usize = 500;

/// The list of snapshots, one line each, oldest first. It is what a human picks from, and it
/// survives the process: `harness undo` in a later run reads this file.
pub const INDEX_FILE: &str = "index";

/// How many turns can be undone. Older snapshots are dropped together with their storage: a list
/// nobody can read is not a choice.
pub const MAX_SNAPSHOTS: usize = 20;

/// Reference namespace for git snapshots.
pub const REF_PREFIX: &str = "refs/harness/undo";

/// Directories that are never part of a snapshot: they are outputs, archives, or the snapshot itself.
const SKIP: [&str; 5] = [".git", "target", "runs", "node_modules", "undo"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mechanism {
    /// A commit object under `refs/harness/undo/<id>`.
    Git,
    /// A directory of copies under `.harness/undo/<id>`.
    Copies,
}

impl Mechanism {
    pub fn name(&self) -> &'static str {
        match self {
            Mechanism::Git => "git",
            Mechanism::Copies => "copies",
        }
    }

    fn parse(text: &str) -> Option<Mechanism> {
        match text {
            "git" => Some(Mechanism::Git),
            "copies" => Some(Mechanism::Copies),
            _ => None,
        }
    }
}

/// What the files looked like before a turn, and how to get back there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub mechanism: Mechanism,
    /// The stable name of the point in the list. It sorts by time and names the git reference, so
    /// a client that lists snapshots can ask for exactly this one instead of a moving number.
    pub label: String,
    /// The commit id, or the name of the copy directory.
    pub id: String,
    pub root: PathBuf,
}

impl Snapshot {
    pub fn line(&self) -> String {
        match self.mechanism {
            Mechanism::Git => format!("снимок хода: git {}", short(&self.id)),
            Mechanism::Copies => format!("снимок хода: копии {}", self.id),
        }
    }
}

/// One snapshot in the list: what turn it was, and how to get back to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub label: String,
    pub mechanism: Mechanism,
    pub id: String,
    /// When the turn started, in the shape `2026-11-01T21-39-12`.
    pub when: String,
    /// The first line of the request, so the list says what each point is about.
    pub request: String,
}

impl Entry {
    pub fn snapshot(&self, root: &Path) -> Snapshot {
        Snapshot {
            mechanism: self.mechanism.clone(),
            label: self.label.clone(),
            id: self.id.clone(),
            root: root.to_path_buf(),
        }
    }

    /// How one line of the list reads: `3. 2026-11-01T21-39-12 — допиши в demo.txt строку`.
    pub fn line(&self, number: usize) -> String {
        format!("{number}. {} — {}", self.when, self.request)
    }
}

/// What an undo did, in numbers the human can check.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub restored: usize,
    pub removed: usize,
}

impl Report {
    pub fn line(&self) -> String {
        if self.restored == 0 && self.removed == 0 {
            return "откат: файлы уже были как в снимке".to_string();
        }
        format!(
            "откат: {} {}, {} {}",
            files(self.restored),
            done(self.restored, "восстановлен", "восстановлено"),
            files(self.removed),
            done(self.removed, "удалён", "удалено"),
        )
    }
}

/// A count with the right word: 1 файл, 2 файла, 5 файлов.
fn files(count: usize) -> String {
    let word = match (count % 10, count % 100) {
        (1, hundred) if hundred != 11 => "файл",
        (2..=4, hundred) if !(12..=14).contains(&hundred) => "файла",
        _ => "файлов",
    };
    format!("{count} {word}")
}

/// The participle agrees with the count: 1 файл восстановлен, 2 файла восстановлено.
fn done(count: usize, singular: &str, plural: &str) -> String {
    if count % 10 == 1 && count % 100 != 11 {
        singular.to_string()
    } else {
        plural.to_string()
    }
}

/// Snapshot the working tree before a turn and put it in the list.
pub fn take(root: &Path, harness_root: &Path, request: &str) -> Result<Snapshot, String> {
    // The list is read-modify-write. Two concurrent runs in one server would otherwise append to
    // the same `index` and one snapshot would silently vanish from the list.
    static TAKE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _take = TAKE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (label, when) = stamp_now();
    let snapshot = if is_git_repo(root) {
        Snapshot {
            mechanism: Mechanism::Git,
            label: label.clone(),
            id: git_snapshot(root, &label)?,
            root: root.to_path_buf(),
        }
    } else {
        Snapshot {
            mechanism: Mechanism::Copies,
            label: label.clone(),
            id: copy_tree(root, harness_root, &label)?,
            root: root.to_path_buf(),
        }
    };
    if snapshot.mechanism == Mechanism::Copies
        && let Err(err) = write_manifest(root, harness_root, &label)
    {
        // A copy nobody can verify is not a snapshot this transport may offer. Do not leave it
        // behind as if it were one.
        let _ = std::fs::remove_dir_all(copies_dir(root, &label));
        return Err(err);
    }
    let entry = Entry {
        label,
        mechanism: snapshot.mechanism.clone(),
        id: snapshot.id.clone(),
        when,
        request: one_line(request),
    };
    record(harness_root, &entry)?;
    prune(harness_root);
    Ok(snapshot)
}

/// The snapshots still on offer, oldest first.
pub fn entries(harness_root: &Path) -> Vec<Entry> {
    let path = index_path(harness_root);
    if let Ok(metadata) = std::fs::symlink_metadata(&path)
        && (is_link(&metadata) || !metadata.is_file())
    {
        return Vec::new();
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines().filter_map(parse_entry).collect()
}

/// One listed point by its exact label. A client that names a snapshot must get that snapshot or
/// nothing: a number is a position in a list that a later turn can shift.
pub fn find(harness_root: &Path, label: &str) -> Option<Entry> {
    entries(harness_root)
        .into_iter()
        .find(|entry| entry.label == label)
}

/// A fingerprint of the list as it is now. A restore names the revision it was previewed against,
/// so a snapshot added or dropped in between is a stale request, not a surprise overwrite.
pub fn index_revision(harness_root: &Path) -> String {
    let path = index_path(harness_root);
    if let Ok(metadata) = std::fs::symlink_metadata(&path)
        && (is_link(&metadata) || !metadata.is_file())
    {
        return format!("{:016x}", fnv1a(&[]));
    }
    let bytes = std::fs::read(path).unwrap_or_default();
    format!("{:016x}", fnv1a(&bytes))
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// What one file of a preview will do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewAction {
    /// The snapshot has this file and the working tree does not, or has different bytes.
    Restore,
    /// The working tree has this file and the snapshot does not: the turn created it.
    Remove,
}

impl PreviewAction {
    pub fn as_str(self) -> &'static str {
        match self {
            PreviewAction::Restore => "restore",
            PreviewAction::Remove => "remove",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewFile {
    pub path: String,
    pub action: PreviewAction,
}

/// The honest composition of an undo, worked out before anything is written.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Preview {
    pub restored: usize,
    pub removed: usize,
    /// Every affected path; the HTTP response shows at most [`MAX_PREVIEW_FILES`] of them, while
    /// the token still covers all of them.
    pub files: Vec<PreviewFile>,
    /// A digest of this composition and of the current working-tree state of every affected path.
    /// A restore repeats it, so bytes that changed after the preview are refused before a write.
    pub token: String,
    /// Symbolic links are never restored or deleted through: they are left as they are.
    pub skipped_links: usize,
    pub truncated: bool,
    pub notes: Vec<String>,
}

/// A cheap structural check for the list: does the storage exist and does it still match the
/// record? Content verification is [`check`], which the detail and the restore use.
pub fn quick_check(entry: &Entry, root: &Path) -> Result<(), String> {
    match entry.mechanism {
        Mechanism::Git => check_git(entry, root),
        Mechanism::Copies => {
            let dir = copies_dir(root, &entry.label);
            let metadata =
                std::fs::symlink_metadata(&dir).map_err(|_| missing_snapshot(&entry.label))?;
            if is_link(&metadata) || !metadata.is_dir() {
                return Err(format!(
                    "снимок {}: {} is not a real directory",
                    entry.label,
                    dir.display()
                ));
            }
            let manifest = read_manifest(root, &entry.label)?;
            let actual = count_regular_files(&dir)?;
            if actual != manifest.files.len() {
                return Err(format!(
                    "снимок {} изменён: {} файлов вместо {}",
                    entry.label,
                    actual,
                    manifest.files.len()
                ));
            }
            Ok(())
        }
    }
}

/// Prove that the snapshot still is what the list says: the git object and reference, or every
/// copied byte against the manifest. Anything else is refused before a single file is written.
pub fn check(entry: &Entry, root: &Path) -> Result<(), String> {
    match entry.mechanism {
        Mechanism::Git => check_git(entry, root),
        Mechanism::Copies => verify_copies(entry, root),
    }
}

fn check_git(entry: &Entry, root: &Path) -> Result<(), String> {
    let reference = format!("{REF_PREFIX}/{}", entry.label);
    let found = git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{reference}^{{commit}}"),
        ],
    )
    .map_err(|_| missing_snapshot(&entry.label))?;
    if found.trim() != entry.id {
        return Err(format!(
            "снимок {}: ссылка указывает на другой объект",
            entry.label
        ));
    }
    git(
        root,
        &["cat-file", "-e", &format!("{}^{{commit}}", entry.id)],
    )?;
    Ok(())
}

fn verify_copies(entry: &Entry, root: &Path) -> Result<(), String> {
    let dir = copies_dir(root, &entry.label);
    let metadata = std::fs::symlink_metadata(&dir).map_err(|_| missing_snapshot(&entry.label))?;
    if is_link(&metadata) || !metadata.is_dir() {
        return Err(format!(
            "снимок {}: {} is not a real directory",
            entry.label,
            dir.display()
        ));
    }
    let manifest = read_manifest(root, &entry.label)?;
    let mut seen = HashSet::new();
    for file in &manifest.files {
        let rel = checked_rel(&file.path)?;
        let full = join_existing(&dir, &rel)?;
        let metadata = std::fs::symlink_metadata(&full)
            .map_err(|_| format!("снимок {}: {} пропал", entry.label, file.path))?;
        if is_link(&metadata) || !metadata.is_file() {
            return Err(format!("снимок {}: {} подменён", entry.label, file.path));
        }
        let bytes = std::fs::read(&full)
            .map_err(|err| format!("снимок {}: {}: {err}", entry.label, file.path))?;
        if bytes.len() as u64 != file.size || sha256_hex(&bytes) != file.sha256 {
            return Err(format!(
                "снимок {}: содержимое {} не совпадает с записью",
                entry.label, file.path
            ));
        }
        seen.insert(file.path.clone());
    }
    for path in regular_files_under(&dir)? {
        if !seen.contains(&path) {
            return Err(format!("снимок {}: лишний файл {path}", entry.label));
        }
    }
    Ok(())
}

fn missing_snapshot(label: &str) -> String {
    format!("снимка {label} больше нет")
}

/// The files this undo would restore or remove. Reading only: nothing on disk changes.
pub fn preview(entry: &Entry, root: &Path) -> Result<Preview, String> {
    let mut composition = match entry.mechanism {
        Mechanism::Git => preview_git(entry, root)?,
        Mechanism::Copies => preview_copies(entry, root)?,
    };
    composition.token = preview_token(entry, root, &composition)?;
    Ok(composition)
}

/// A restore refused because the working tree no longer matches the preview the human confirmed.
#[derive(Debug)]
pub enum RestoreFailure {
    /// The composition, or the bytes of an affected path, changed after the preview.
    Stale(String),
    /// The snapshot, a path, or the filesystem could not be verified.
    Failed(String),
}

/// Check, then put the files back. A failed check means no file is touched; a path that the undo
/// could not safely write is found before the first write, not halfway through the restore.
///
/// The composition and its token are recomputed under the caller's single-writer guard. A stale
/// token is refused before [`preflight`] and before any write.
pub fn restore_checked(
    entry: &Entry,
    root: &Path,
    expected_preview_token: &str,
) -> Result<Report, RestoreFailure> {
    check(entry, root).map_err(RestoreFailure::Failed)?;
    let composition = preview(entry, root).map_err(RestoreFailure::Stale)?;
    if composition.token != expected_preview_token {
        return Err(RestoreFailure::Stale(
            "рабочее дерево изменилось после предпросмотра; откат не начат".to_string(),
        ));
    }
    preflight(entry, root, &composition).map_err(RestoreFailure::Failed)?;
    restore_entry(entry, root).map_err(RestoreFailure::Failed)
}

const PREVIEW_TOKEN_SCHEMA: &str = "harness.undo.preview.v1";

/// Hash one length-prefixed field, so path and link-target bytes cannot run into each other.
fn token_field(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn token_hex(hasher: Sha256) -> String {
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The token binds a preview to the exact state it described. It covers every affected path,
/// including files beyond [`MAX_PREVIEW_FILES`], each action, and the current bytes or link target
/// of every path. The reading is streamed; a path that cannot be read fails the preview closed.
fn preview_token(entry: &Entry, root: &Path, composition: &Preview) -> Result<String, String> {
    let mut hasher = Sha256::new();
    token_field(&mut hasher, PREVIEW_TOKEN_SCHEMA.as_bytes());
    token_field(&mut hasher, entry.label.as_bytes());
    token_field(&mut hasher, entry.id.as_bytes());
    token_field(&mut hasher, entry.mechanism.name().as_bytes());
    token_field(&mut hasher, &composition.restored.to_le_bytes());
    token_field(&mut hasher, &composition.removed.to_le_bytes());
    token_field(&mut hasher, &composition.skipped_links.to_le_bytes());

    let mut ordered: Vec<&PreviewFile> = composition.files.iter().collect();
    ordered.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then_with(|| left.action.as_str().cmp(right.action.as_str()))
    });
    for file in ordered {
        token_field(&mut hasher, file.path.as_bytes());
        token_field(&mut hasher, file.action.as_str().as_bytes());
        let state = working_tree_state(root, &file.path)?;
        token_field(&mut hasher, state.as_bytes());
    }
    Ok(token_hex(hasher))
}

/// Describe exactly what is at an affected path without following a link. `absent`, `file:size:sha`,
/// `dir`, `link:target`, and `blocked` (a non-directory on a parent component) all differ, so a
/// type change, a rename, a link or a content rewrite after the preview changes the token.
fn working_tree_state(root: &Path, relative: &str) -> Result<String, String> {
    let rel = checked_rel(relative)?;
    let count = rel.components().count();
    let mut current = root.to_path_buf();
    for (index, component) in rel.components().enumerate() {
        let Component::Normal(name) = component else {
            return Err(format!("недопустимый путь в снимке: {relative}"));
        };
        current.push(name);
        let metadata = match std::fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok("absent".to_string());
            }
            Err(err) => return Err(format!("{}: {err}", current.display())),
        };
        if is_link(&metadata) {
            let target = std::fs::read_link(&current)
                .map_err(|err| format!("{}: {err}", current.display()))?;
            let target = target.to_string_lossy().into_owned();
            return Ok(format!("link:{target}"));
        }
        let last = index + 1 == count;
        if !last {
            if !metadata.is_dir() {
                return Ok("blocked".to_string());
            }
            continue;
        }
        if !metadata.is_file() {
            return Ok(if metadata.is_dir() { "dir" } else { "other" }.to_string());
        }
        let mut file =
            std::fs::File::open(&current).map_err(|err| format!("{}: {err}", current.display()))?;
        let mut file_hasher = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        let mut size = 0u64;
        loop {
            let read = file
                .read(&mut buffer)
                .map_err(|err| format!("{}: {err}", current.display()))?;
            if read == 0 {
                break;
            }
            size = size.saturating_add(read as u64);
            file_hasher.update(&buffer[..read]);
        }
        return Ok(format!("file:{size}:{}", token_hex(file_hasher)));
    }
    Ok("absent".to_string())
}

/// Find a target the restore would have to write through a link or over a directory, before any
/// file is changed. The check is best-effort against concurrent filesystem changes; the write
/// itself refuses links too.
fn preflight(entry: &Entry, root: &Path, composition: &Preview) -> Result<(), String> {
    for file in &composition.files {
        if file.action == PreviewAction::Remove {
            continue;
        }
        let rel = checked_rel(&file.path)?;
        let Some(parent) = rel.parent() else {
            return Err(format!("недопустимый путь в снимке: {}", file.path));
        };
        let mut current = root.to_path_buf();
        for component in parent.components() {
            let Component::Normal(name) = component else {
                return Err(format!("недопустимый путь в снимке: {}", file.path));
            };
            current.push(name);
            match std::fs::symlink_metadata(&current) {
                Ok(metadata) if is_link(&metadata) || !metadata.is_dir() => {
                    return Err(format!(
                        "снимок {}: {} — не каталог проекта, откат не пишет сквозь ссылку",
                        entry.label, file.path
                    ));
                }
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
                Err(err) => return Err(format!("{}: {err}", current.display())),
            }
        }
        let full = root.join(&rel);
        if let Ok(metadata) = std::fs::symlink_metadata(&full)
            && (is_link(&metadata) || metadata.is_dir())
        {
            return Err(format!(
                "снимок {}: {} — ссылка или каталог, откат не пишет поверх неё",
                entry.label, file.path
            ));
        }
    }
    Ok(())
}

/// Put the files back the way the chosen snapshot found them.
pub fn restore_entry(entry: &Entry, root: &Path) -> Result<Report, String> {
    let snapshot = entry.snapshot(root);
    match snapshot.mechanism {
        Mechanism::Git => restore_git(&snapshot.root, &snapshot.id),
        // The label is the directory, checked as a label when the index was read. Never use the
        // storage id here: on a damaged index it is a second, unvalidated path.
        Mechanism::Copies => restore_copies(&snapshot.root, &snapshot.label),
    }
}

fn preview_git(entry: &Entry, root: &Path) -> Result<Preview, String> {
    let mut preview = Preview::default();
    let listing = git_bytes(root, &["ls-tree", "-r", "-z", &entry.id])?;
    let mut known: HashMap<String, String> = HashMap::new();
    for item in split_nul(&listing) {
        let Some((meta, path)) = item.split_once('\t') else {
            continue;
        };
        let mut fields = meta.split_whitespace();
        let mode = fields.next().unwrap_or_default();
        let kind = fields.next().unwrap_or_default();
        if kind != "blob" || is_service_path(path) {
            continue;
        }
        known.insert(path.to_string(), mode.to_string());
    }

    // `git diff <commit>` compares the snapshot tree with the working tree (index included), so a
    // file the turn staged or committed still shows up. Untracked files do not, and are added
    // below from `ls-files -o`.
    let diff = git_bytes(root, &["diff", "--name-status", "-z", &entry.id, "--"])?;
    let parts = split_nul(&diff);
    let mut index = 0;
    while index < parts.len() {
        let status = parts[index].clone();
        index += 1;
        if status.starts_with('R') || status.starts_with('C') {
            let (Some(old), Some(new)) = (parts.get(index), parts.get(index + 1)) else {
                break;
            };
            index += 2;
            if let Some(mode) = known.get(old) {
                if mode == "120000" {
                    preview.skipped_links += 1;
                } else {
                    push_preview(&mut preview, old, PreviewAction::Restore);
                }
            }
            if !known.contains_key(new) && !is_service_path(new) {
                push_preview(&mut preview, new, PreviewAction::Remove);
            }
            continue;
        }
        let Some(path) = parts.get(index) else {
            break;
        };
        index += 1;
        if status.starts_with('A') {
            if !known.contains_key(path) && !is_service_path(path) {
                push_preview(&mut preview, path, PreviewAction::Remove);
            }
        } else if status.starts_with('D') || status.starts_with('M') || status.starts_with('T') {
            match known.get(path) {
                Some(mode) if mode == "120000" => preview.skipped_links += 1,
                Some(_) => push_preview(&mut preview, path, PreviewAction::Restore),
                None => {}
            }
        }
    }

    // Untracked files are exactly the ones git's tree comparison cannot see. A link is not the
    // turn's file to delete: it is reported as skipped, never removed through.
    for path in untracked_paths(root)? {
        if known.contains_key(&path) || is_service_path(&path) {
            continue;
        }
        if is_link_at(root, &path)? {
            preview.skipped_links += 1;
        } else {
            push_preview(&mut preview, &path, PreviewAction::Remove);
        }
    }
    if preview.skipped_links > 0 {
        preview.notes.push(format!(
            "{} символических ссылок не восстанавливаются и не удаляются",
            preview.skipped_links
        ));
    }
    Ok(preview)
}

fn preview_copies(entry: &Entry, root: &Path) -> Result<Preview, String> {
    let source = copies_dir(root, &entry.label);
    let mut preview = Preview::default();
    let mut known = HashSet::new();
    for path in regular_files_under(&source)? {
        known.insert(path.clone());
        let snapshot_bytes = std::fs::read(source.join(&path))
            .map_err(|err| format!("снимок {}: {path}: {err}", entry.label))?;
        let current = read_regular(root, &path);
        let same = match current {
            Ok(Some(bytes)) => bytes == snapshot_bytes,
            Ok(None) => false,
            Err(err) => return Err(err),
        };
        if !same {
            push_preview(&mut preview, &path, PreviewAction::Restore);
        }
    }
    let harness_root = root.join(crate::manifest::HARNESS_DIR);
    for path in project_files(root, &harness_root.join(UNDO_DIR))? {
        if !known.contains(&path) && !is_service_path(&path) {
            push_preview(&mut preview, &path, PreviewAction::Remove);
        }
    }
    // A copy snapshot never contains a link, so every link in the tree is outside the undo. It is
    // left in place and reported: silently keeping it would make the preview claim more than it does.
    for path in project_links(root, &harness_root.join(UNDO_DIR))? {
        if !is_service_path(&path) {
            preview.skipped_links += 1;
        }
    }
    if preview.skipped_links > 0 {
        preview.notes.push(format!(
            "{} символических ссылок оставлены как есть: откат не пишет сквозь них и не удаляет их",
            preview.skipped_links
        ));
    }
    Ok(preview)
}

fn push_preview(preview: &mut Preview, path: &str, action: PreviewAction) {
    match action {
        PreviewAction::Restore => preview.restored += 1,
        PreviewAction::Remove => preview.removed += 1,
    }
    preview.files.push(PreviewFile {
        path: path.to_string(),
        action,
    });
    if preview.files.len() > MAX_PREVIEW_FILES {
        preview.truncated = true;
    }
}

/// The manifest of a copy snapshot: every path with the size and digest it had when it was taken.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Manifest {
    schema: String,
    snapshot_id: String,
    files: Vec<ManifestFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ManifestFile {
    path: String,
    size: u64,
    sha256: String,
}

fn manifest_path(harness_root: &Path, label: &str) -> PathBuf {
    harness_root
        .join(UNDO_DIR)
        .join(format!("{label}{MANIFEST_SUFFIX}"))
}

fn write_manifest(root: &Path, _harness_root: &Path, label: &str) -> Result<(), String> {
    let snapshot = copies_dir(root, label);
    let dir = ensure_dir(root, &undo_dir_rel())?;
    let mut files = Vec::new();
    for path in regular_files_under(&snapshot)? {
        let bytes = std::fs::read(snapshot.join(&path))
            .map_err(|err| format!("снимок {label}: {path}: {err}"))?;
        files.push(ManifestFile {
            path,
            size: bytes.len() as u64,
            sha256: sha256_hex(&bytes),
        });
    }
    let manifest = Manifest {
        schema: "harness.undo.manifest.v1".to_string(),
        snapshot_id: label.to_string(),
        files,
    };
    let text = serde_json::to_string_pretty(&manifest).map_err(|err| err.to_string())?;
    let path = dir.join(format!("{label}{MANIFEST_SUFFIX}"));
    write_text_atomic(&path, &text).map_err(|err| format!("манифест снимка {label}: {err}"))
}

fn read_manifest(root: &Path, label: &str) -> Result<Manifest, String> {
    let harness_root = root.join(crate::manifest::HARNESS_DIR);
    let path = manifest_path(&harness_root, label);
    if let Ok(metadata) = std::fs::symlink_metadata(&path)
        && (is_link(&metadata) || !metadata.is_file())
    {
        return Err(format!(
            "снимок {label}: запись о содержимом {} — ссылка или не файл",
            path.display()
        ));
    }
    let text = std::fs::read_to_string(&path).map_err(|_| {
        format!(
            "снимок {label} не проверяем: запись о содержимом {} отсутствует",
            path.display()
        )
    })?;
    let manifest: Manifest = serde_json::from_str(&text)
        .map_err(|err| format!("снимок {label}: запись о содержимом повреждена: {err}"))?;
    if manifest.schema != "harness.undo.manifest.v1" || manifest.snapshot_id != label {
        return Err(format!("снимок {label}: запись о содержимом чужая"));
    }
    Ok(manifest)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut text = String::with_capacity(64);
    for byte in digest {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

/// Drop this point and every newer one. Undoing to a point makes everything after it describe a
/// world that no longer exists, and leaving those in the list would offer an undo that silently
/// wipes the work done since.
pub fn forget_from(harness_root: &Path, label: &str) -> Result<(), String> {
    let path = index_path(harness_root);
    if let Ok(metadata) = std::fs::symlink_metadata(&path)
        && (is_link(&metadata) || !metadata.is_file())
    {
        return Err(format!(
            "{} — ссылка или не файл; список отката не обновлён",
            path.display()
        ));
    }
    let all = entries(harness_root);
    let Some(cut) = all.iter().position(|entry| entry.label == label) else {
        return Ok(());
    };
    for entry in &all[cut..] {
        drop_storage(harness_root, entry);
    }
    write_index(harness_root, &all[..cut])
}

fn record(harness_root: &Path, entry: &Entry) -> Result<(), String> {
    let root = harness_root.parent().unwrap_or(Path::new("."));
    let dir = ensure_dir(root, &undo_dir_rel())?;
    let path = dir.join(INDEX_FILE);
    if let Ok(metadata) = std::fs::symlink_metadata(&path)
        && (is_link(&metadata) || !metadata.is_file())
    {
        return Err(format!(
            "{} — ссылка или не файл; запись списка отменена",
            path.display()
        ));
    }
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    text.push_str(&format!(
        "{}\t{}\t{}\t{}\t{}\n",
        entry.label,
        entry.mechanism.name(),
        entry.id,
        entry.when,
        entry.request
    ));
    write_text_atomic(&path, &text)
}

/// Keep the list short: the oldest points go, storage and all.
fn prune(harness_root: &Path) {
    let mut all = entries(harness_root);
    if all.len() <= MAX_SNAPSHOTS {
        return;
    }
    let cut = all.len() - MAX_SNAPSHOTS;
    for entry in &all[..cut] {
        drop_storage(harness_root, entry);
    }
    all.drain(..cut);
    let _ = write_index(harness_root, &all);
}

fn drop_storage(harness_root: &Path, entry: &Entry) {
    match entry.mechanism {
        Mechanism::Git => {
            let root = harness_root.parent().unwrap_or(Path::new("."));
            let reference = format!("{REF_PREFIX}/{}", entry.label);
            let _ = git(root, &["update-ref", "-d", &reference]);
        }
        Mechanism::Copies => {
            let path = harness_root.join(UNDO_DIR).join(&entry.label);
            match std::fs::symlink_metadata(&path) {
                Ok(metadata) if is_link(&metadata) => {
                    let _ = std::fs::remove_file(&path);
                }
                Ok(metadata) if metadata.is_dir() => {
                    let _ = std::fs::remove_dir_all(&path);
                }
                _ => {}
            }
            let _ = std::fs::remove_file(manifest_path(harness_root, &entry.label));
        }
    }
}

fn write_index(harness_root: &Path, all: &[Entry]) -> Result<(), String> {
    let root = harness_root.parent().unwrap_or(Path::new("."));
    let path = ensure_dir(root, &undo_dir_rel())?.join(INDEX_FILE);
    let text: String = all
        .iter()
        .map(|entry| {
            format!(
                "{}\t{}\t{}\t{}\t{}\n",
                entry.label,
                entry.mechanism.name(),
                entry.id,
                entry.when,
                entry.request
            )
        })
        .collect();
    write_text_atomic(&path, &text)
}

fn index_path(harness_root: &Path) -> PathBuf {
    harness_root.join(UNDO_DIR).join(INDEX_FILE)
}

/// Replace one small file without ever following a link at the temporary name. `create_new` makes
/// a planted link an error instead of a write outside the project; rename then replaces the target
/// entry itself, so a link at the final name is not followed either.
fn write_text_atomic(path: &Path, text: &str) -> Result<(), String> {
    use std::io::Write;

    let parent = path
        .parent()
        .ok_or_else(|| format!("{}: нет каталога", path.display()))?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_nanos())
        .unwrap_or(0);
    let tmp = parent.join(format!(".{name}.tmp-{}-{stamp}", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|err| format!("{}: {err}", tmp.display()))?;
    if let Err(err) = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
    {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{}: {err}", tmp.display()));
    }
    drop(file);
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(err) => {
            // Windows cannot replace an existing file with rename; Unix can, so there the error is
            // real and the old file must survive. The temporary file is removed only after the
            // fallback had its chance.
            #[cfg(windows)]
            {
                let _ = err;
                std::fs::remove_file(path).map_err(|err| format!("{}: {err}", path.display()))?;
                match std::fs::rename(&tmp, path) {
                    Ok(()) => Ok(()),
                    Err(err) => {
                        let _ = std::fs::remove_file(&tmp);
                        Err(format!("{}: {err}", path.display()))
                    }
                }
            }
            #[cfg(not(windows))]
            {
                let _ = std::fs::remove_file(&tmp);
                Err(format!("{}: {err}", path.display()))
            }
        }
    }
}

fn valid_label(label: &str) -> bool {
    !label.is_empty()
        && label != "."
        && label != ".."
        && label
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn parse_entry(line: &str) -> Option<Entry> {
    let mut fields = line.split('\t');
    let label = fields.next()?.to_string();
    let mechanism = Mechanism::parse(fields.next()?)?;
    let id = fields.next()?.to_string();
    let when = fields.next()?.to_string();
    let request = fields.next().unwrap_or_default().to_string();
    // The label and the storage id are read from a project file and both can name a path. A copy
    // snapshot's id is its directory, so it must be the label exactly; a git id is a full object
    // name. Anything else is not a snapshot this code may restore or delete.
    let storage_ok = match mechanism {
        Mechanism::Copies => id == label,
        Mechanism::Git => {
            (id.len() == 40 || id.len() == 64) && id.bytes().all(|byte| byte.is_ascii_hexdigit())
        }
    };
    if !valid_label(&label) || !storage_ok {
        return None;
    }
    Some(Entry {
        label,
        mechanism,
        id,
        when,
        request,
    })
}

/// A label that sorts by time and a stamp for humans. The sub-second part keeps two turns in the
/// same second apart, which matters because the label names a git reference.
fn stamp_now() -> (String, String) {
    let now = std::time::SystemTime::now();
    let nanos = now
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_nanos())
        .unwrap_or(0);
    let stamp = crate::runs::timestamp_now();
    (format!("{stamp}.{:09}", nanos % 1_000_000_000), stamp)
}

/// The request as one line: the list is read, not parsed.
fn one_line(request: &str) -> String {
    let flat: String = request.split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = flat.chars().take(70).collect();
    if short.chars().count() < flat.chars().count() {
        format!("{short}…")
    } else {
        short
    }
}

fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

fn is_git_repo(root: &Path) -> bool {
    match git(root, &["rev-parse", "--is-inside-work-tree"]) {
        Ok(text) => text.trim() == "true",
        Err(_) => false,
    }
}

fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|err| format!("git {}: {err}", args.join(" ")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git {}: {}", args.join(" "), stderr.trim()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// Build a commit that describes the working tree, using an index of its own so the repository's
/// index and `HEAD` stay as the user left them.
fn git_snapshot(root: &Path, label: &str) -> Result<String, String> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_nanos())
        .unwrap_or(0);
    let index = std::env::temp_dir().join(format!(
        "harness-index-{}-{label}-{stamp}",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&index);
    let index_arg = index.to_string_lossy().to_string();

    let staged = std::process::Command::new("git")
        .env("GIT_INDEX_FILE", &index_arg)
        .arg("-C")
        .arg(root)
        .args(["add", "-A"])
        .output()
        .map_err(|err| format!("git add -A: {err}"))?;
    if !staged.status.success() {
        return Err(format!(
            "git add -A: {}",
            String::from_utf8_lossy(&staged.stderr).trim()
        ));
    }

    let tree = std::process::Command::new("git")
        .env("GIT_INDEX_FILE", &index_arg)
        .arg("-C")
        .arg(root)
        .args(["write-tree"])
        .output()
        .map_err(|err| format!("git write-tree: {err}"))?;
    let _ = std::fs::remove_file(&index);
    if !tree.status.success() {
        return Err(format!(
            "git write-tree: {}",
            String::from_utf8_lossy(&tree.stderr).trim()
        ));
    }
    let tree = String::from_utf8_lossy(&tree.stdout).trim().to_string();

    let parent = git(root, &["rev-parse", "HEAD"]).ok();
    let mut commit_args = vec!["commit-tree".to_string(), tree];
    if let Some(parent) = parent.as_deref() {
        commit_args.push("-p".to_string());
        commit_args.push(parent.trim().to_string());
    }
    commit_args.push("-m".to_string());
    commit_args.push(format!("harness undo snapshot {label}"));
    let borrowed: Vec<&str> = commit_args.iter().map(String::as_str).collect();
    let commit = git(root, &borrowed)?;
    let commit = commit.trim().to_string();

    let reference = format!("{REF_PREFIX}/{label}");
    git(root, &["update-ref", &reference, &commit])?;
    Ok(commit)
}

fn restore_git(root: &Path, commit: &str) -> Result<Report, String> {
    // Files come back blob by blob, never through the index or `HEAD`: undo restores the working
    // tree, and a checkout through the index would silently restage the whole snapshot.
    // NUL-separated, because a Cyrillic name or a space comes back quoted and escaped otherwise:
    // `"\320\272..."` is not a path and never matches anything on disk.
    let listing = git_bytes(root, &["ls-tree", "-r", "-z", commit])?;
    let mut known = std::collections::HashSet::new();
    let mut report = Report::default();
    for entry in split_nul(&listing) {
        let Some((meta, path)) = entry.split_once('\t') else {
            continue;
        };
        let mut fields = meta.split_whitespace();
        let mode = fields.next().unwrap_or_default();
        let kind = fields.next().unwrap_or_default();
        let blob = fields.next().unwrap_or_default();
        if kind != "blob" || is_service_path(path) {
            // A submodule is a commit pointer, not a file: it is not ours to write.
            continue;
        }
        known.insert(path.to_string());
        if mode == "120000" {
            // A link is restored by nobody: writing its target text as a file would corrupt the
            // tree, and following it is exactly what the transport promises never to do. It stays
            // out of the restore and out of the sweep.
            continue;
        }
        let content = git_bytes(root, &["cat-file", "-p", blob])?;
        let same = read_regular(root, path)?
            .map(|now| now == content)
            .unwrap_or(false);
        if same {
            continue;
        }
        write_regular(root, path, &content, mode == "100755")?;
        report.restored += 1;
    }

    // Whatever the turn created is what the snapshot does not know. That is decided against the
    // snapshot, not against `git status`: a created file stops being `??` the moment it is staged
    // or committed, and then it survived the undo as if the turn had never made it.
    for path in current_paths(root)? {
        if !known.contains(&path) && remove_file(root, &path)? {
            report.removed += 1;
        }
    }
    Ok(report)
}

#[cfg(unix)]
fn set_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(metadata) = std::fs::metadata(path) {
        let mut permissions = metadata.permissions();
        permissions.set_mode(0o755);
        let _ = std::fs::set_permissions(path, permissions);
    }
}

#[cfg(not(unix))]
fn set_executable(_path: &Path) {}

fn git_bytes(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|err| format!("git {}: {err}", args.join(" ")))?;
    if !output.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout)
}

/// Every file git knows about: what is in the index, plus what is untracked but not ignored.
///
/// Ignored files are left out on purpose — the snapshot does not contain them either, and sweeping
/// `target/` because it is not in the snapshot would delete a build, not a turn.
/// Paths that belong to the harness, not to the turn: snapshots, the run archive and the state a
/// turn must never delete. These are not part of the sweep, whatever the snapshot contains.
const SERVICE: [&str; 5] = [
    ".harness/undo/",
    "runs/",
    ".harness/sessions/",
    ".harness/profile/",
    ".harness/keys/",
];

fn current_paths(root: &Path) -> Result<Vec<String>, String> {
    let mut paths = Vec::new();
    for args in [
        vec!["ls-files", "-z"],
        vec!["ls-files", "-o", "--exclude-standard", "-z"],
    ] {
        let borrowed: Vec<&str> = args.clone();
        let out = git_bytes(root, &borrowed)?;
        for path in split_nul(&out) {
            // The harness's own bookkeeping is not the turn's work. In a repository that ignores
            // it this never comes up; in one that does not, the sweep would eat the very index it
            // is reading.
            if SERVICE.iter().any(|prefix| path.starts_with(prefix)) {
                continue;
            }
            paths.push(path);
        }
    }
    Ok(paths)
}

/// Split git's `-z` output. Paths are bytes; a name that is not UTF-8 is compared lossily rather
/// than dropped, which is the same thing `git` itself does when it prints it.
fn split_nul(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect()
}

fn remove_file(root: &Path, path: &str) -> Result<bool, String> {
    remove_regular(root, path)
}

/// True when metadata names a symbolic link or a Windows reparse point (a junction included).
fn is_link(metadata: &std::fs::Metadata) -> bool {
    crate::runs::is_link_or_reparse(metadata)
}

fn copies_dir(root: &Path, label: &str) -> PathBuf {
    root.join(crate::manifest::HARNESS_DIR)
        .join(UNDO_DIR)
        .join(label)
}

fn undo_dir_rel() -> PathBuf {
    Path::new(crate::manifest::HARNESS_DIR).join(UNDO_DIR)
}

/// A path from a snapshot or from git, as a relative path made of ordinary components. `..`, an
/// absolute prefix, a drive letter or a root component are not names a file of this project can
/// have, so they are refused before any join.
fn checked_rel(path: &str) -> Result<PathBuf, String> {
    if path.is_empty() {
        return Err("пустой путь в снимке".to_string());
    }
    if path.contains('\0') {
        return Err(format!("NUL в пути снимка: {path:?}"));
    }
    let rel = PathBuf::from(path);
    for component in rel.components() {
        if !matches!(component, Component::Normal(_)) {
            return Err(format!("недопустимый путь в снимке: {path}"));
        }
    }
    Ok(rel)
}

/// Join under a snapshot directory, checking that no existing component is a link: the undo path
/// must never be redirected outside the directory it verified.
fn join_existing(root: &Path, rel: &Path) -> Result<PathBuf, String> {
    let mut current = root.to_path_buf();
    for component in rel.components() {
        let Component::Normal(name) = component else {
            return Err(format!("недопустимый путь: {}", rel.display()));
        };
        current.push(name);
        if let Ok(metadata) = std::fs::symlink_metadata(&current)
            && is_link(&metadata)
        {
            return Err(format!(
                "{} — символическая ссылка; откат не идёт сквозь неё",
                current.display()
            ));
        }
    }
    Ok(root.join(rel))
}

/// Create a relative directory chain inside the project, refusing any existing link or file in the
/// way. Returns the final absolute directory.
fn ensure_dir(root: &Path, rel: &Path) -> Result<PathBuf, String> {
    let mut current = root.to_path_buf();
    for component in rel.components() {
        let Component::Normal(name) = component else {
            return Err(format!("недопустимый путь: {}", rel.display()));
        };
        current.push(name);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if is_link(&metadata) || !metadata.is_dir() {
                    return Err(format!(
                        "{} — не каталог проекта; запись сквозь ссылку запрещена",
                        current.display()
                    ));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&current)
                    .map_err(|err| format!("{}: {err}", current.display()))?;
            }
            Err(err) => return Err(format!("{}: {err}", current.display())),
        }
    }
    Ok(current)
}

/// Write a regular file inside the project, creating missing parents one at a time and refusing a
/// path that passes through a symbolic link, a junction or a non-directory. This is the only write
/// the restore uses, so "no writes outside the project through a link" is one decision, not a
/// property every call site has to remember.
fn write_regular(
    root: &Path,
    relative: &str,
    content: &[u8],
    executable: bool,
) -> Result<(), String> {
    let rel = checked_rel(relative)?;
    let Some(parent) = rel.parent() else {
        return Err(format!("недопустимый путь в снимке: {relative}"));
    };
    let parent = ensure_dir(root, parent)?;
    let full = parent.join(rel.file_name().unwrap_or_default());
    match std::fs::symlink_metadata(&full) {
        Ok(metadata) if is_link(&metadata) || metadata.is_dir() => {
            return Err(format!(
                "{} — ссылка или каталог; откат не пишет поверх неё",
                full.display()
            ));
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("{}: {err}", full.display())),
    }
    // Prove the target is still inside the project after the parents were created. The check is
    // against the canonical root, so a parent swapped for a link is caught even on case-insensitive
    // filesystems, where a string prefix would lie.
    let canonical_root = root
        .canonicalize()
        .map_err(|err| format!("{}: {err}", root.display()))?;
    let canonical_parent = full
        .parent()
        .unwrap_or(root)
        .canonicalize()
        .map_err(|err| format!("{}: {err}", full.display()))?;
    if !canonical_parent.starts_with(&canonical_root) {
        return Err(format!("{} выходит за пределы проекта", full.display()));
    }

    std::fs::write(&full, content).map_err(|err| format!("{}: {err}", full.display()))?;
    if executable {
        set_executable(&full);
    }
    Ok(())
}

/// Read a file only when every component is a real file or directory inside the project. Missing
/// is `Ok(None)`; a link or a directory is also `Ok(None)`, because the caller's decision is
/// "different, so restore it", and [`write_regular`] will refuse the unsafe target itself.
fn read_regular(root: &Path, relative: &str) -> Result<Option<Vec<u8>>, String> {
    let rel = checked_rel(relative)?;
    let mut current = root.to_path_buf();
    for (index, component) in rel.components().enumerate() {
        let Component::Normal(name) = component else {
            return Err(format!("недопустимый путь в снимке: {relative}"));
        };
        current.push(name);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if is_link(&metadata) {
                    return Ok(None);
                }
                let last = index + 1 == rel.components().count();
                if last && !metadata.is_file() {
                    return Ok(None);
                }
                if !last && !metadata.is_dir() {
                    return Ok(None);
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(format!("{}: {err}", current.display())),
        }
    }
    std::fs::read(&current)
        .map(Some)
        .map_err(|err| format!("{}: {err}", current.display()))
}

/// Remove a regular file, never a link and never through one. A symbolic link the turn created is
/// left where it is: deleting the link is not restoring the files it pointed at.
fn remove_regular(root: &Path, relative: &str) -> Result<bool, String> {
    let rel = checked_rel(relative)?;
    let mut current = root.to_path_buf();
    let count = rel.components().count();
    for (index, component) in rel.components().enumerate() {
        let Component::Normal(name) = component else {
            return Err(format!("недопустимый путь в снимке: {relative}"));
        };
        current.push(name);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if is_link(&metadata) {
                    return Ok(false);
                }
                let last = index + 1 == count;
                if last && !metadata.is_file() {
                    return Ok(false);
                }
                if !last && !metadata.is_dir() {
                    return Ok(false);
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(format!("{}: {err}", current.display())),
        }
    }
    std::fs::remove_file(&current).map_err(|err| format!("{}: {err}", current.display()))?;
    Ok(true)
}

/// Every regular file below a directory, as relative `/`-separated paths. Links are neither
/// followed nor listed.
fn regular_files_under(dir: &Path) -> Result<Vec<String>, String> {
    let mut files = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), String::new())];
    while let Some((current, prefix)) = stack.pop() {
        for entry in
            std::fs::read_dir(&current).map_err(|err| format!("{}: {err}", current.display()))?
        {
            let entry = entry.map_err(|err| format!("{err}"))?;
            let name = entry.file_name().to_string_lossy().to_string();
            let path = entry.path();
            let metadata = std::fs::symlink_metadata(&path)
                .map_err(|err| format!("{}: {err}", path.display()))?;
            let relative = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            if is_link(&metadata) {
                continue;
            }
            if metadata.is_dir() {
                stack.push((path, relative));
            } else if metadata.is_file() {
                files.push(relative);
            }
        }
    }
    files.sort();
    Ok(files)
}

fn count_regular_files(dir: &Path) -> Result<usize, String> {
    Ok(regular_files_under(dir)?.len())
}

/// The project's own files, for the copy mechanism: the same skip list the snapshot uses, plus the
/// undo directory itself. Links are not followed.
fn project_files(root: &Path, exclude: &Path) -> Result<Vec<String>, String> {
    let mut files = Vec::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((current, prefix)) = stack.pop() {
        for entry in
            std::fs::read_dir(&current).map_err(|err| format!("{}: {err}", current.display()))?
        {
            let entry = entry.map_err(|err| format!("{err}"))?;
            let name = entry.file_name().to_string_lossy().to_string();
            let path = entry.path();
            if path.starts_with(exclude) || (current == root && SKIP.contains(&name.as_str())) {
                continue;
            }
            let metadata = std::fs::symlink_metadata(&path)
                .map_err(|err| format!("{}: {err}", path.display()))?;
            let relative = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            if is_link(&metadata) {
                continue;
            }
            if is_service_path(&relative) {
                continue;
            }
            if metadata.is_dir() {
                stack.push((path, relative));
            } else if metadata.is_file() {
                files.push(relative);
            }
        }
    }
    files.sort();
    Ok(files)
}

/// Every symbolic link or junction in the tree, as a relative path. Links are never followed.
fn project_links(root: &Path, exclude: &Path) -> Result<Vec<String>, String> {
    let mut links = Vec::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((current, prefix)) = stack.pop() {
        for entry in
            std::fs::read_dir(&current).map_err(|err| format!("{}: {err}", current.display()))?
        {
            let entry = entry.map_err(|err| format!("{err}"))?;
            let name = entry.file_name().to_string_lossy().to_string();
            let path = entry.path();
            if path.starts_with(exclude) || (current == root && SKIP.contains(&name.as_str())) {
                continue;
            }
            let metadata = std::fs::symlink_metadata(&path)
                .map_err(|err| format!("{}: {err}", path.display()))?;
            let relative = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if is_link(&metadata) {
                links.push(relative);
            } else if metadata.is_dir() {
                stack.push((path, relative));
            }
        }
    }
    links.sort();
    Ok(links)
}

/// Untracked files, without the harness's own bookkeeping.
fn untracked_paths(root: &Path) -> Result<Vec<String>, String> {
    let out = git_bytes(root, &["ls-files", "-o", "--exclude-standard", "-z"])?;
    Ok(split_nul(&out)
        .into_iter()
        .filter(|path| !is_service_path(path))
        .collect())
}

fn is_service_path(path: &str) -> bool {
    let path = path.replace('\\', "/");
    SERVICE.iter().any(|prefix| path.starts_with(prefix))
}

/// The service check for an absolute path below `root`. Lexical on purpose: a missing directory has
/// no canonical form, and the path was built by joining ordinary components.
fn service_relative(root: &Path, path: &Path) -> bool {
    path.strip_prefix(root)
        .map(|relative| is_service_path(&relative.to_string_lossy()))
        .unwrap_or(false)
}

fn is_link_at(root: &Path, relative: &str) -> Result<bool, String> {
    let rel = checked_rel(relative)?;
    let full = root.join(rel);
    match std::fs::symlink_metadata(&full) {
        Ok(metadata) => Ok(is_link(&metadata)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(format!("{}: {err}", full.display())),
    }
}

/// Copy every file of the tree aside. The reach is smaller than git's — no history, no ignores —
/// but it needs nothing installed.
fn copy_tree(root: &Path, harness_root: &Path, label: &str) -> Result<String, String> {
    let target = ensure_dir(root, &undo_dir_rel())?.join(label);
    match std::fs::symlink_metadata(&target) {
        Ok(metadata) if is_link(&metadata) => {
            std::fs::remove_file(&target).map_err(|err| format!("{}: {err}", target.display()))?;
        }
        Ok(metadata) if metadata.is_dir() => {
            std::fs::remove_dir_all(&target)
                .map_err(|err| format!("{}: {err}", target.display()))?;
        }
        Ok(_) => {
            std::fs::remove_file(&target).map_err(|err| format!("{}: {err}", target.display()))?;
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("{}: {err}", target.display())),
    }
    std::fs::create_dir(&target).map_err(|err| format!("{}: {err}", target.display()))?;
    // The whole undo directory is excluded, not just the snapshot being written: snapshots live
    // inside the tree they describe, and a snapshot that copies its neighbours doubles in size
    // with every turn until the disk is gone.
    copy_into(root, &target, root, &harness_root.join(UNDO_DIR))?;
    Ok(label.to_string())
}

/// Copy the tree, never descending into the snapshots: they live inside the tree they describe.
/// Links are skipped rather than followed, so a snapshot cannot reach outside the project and the
/// restore never has to write through one.
fn copy_into(from: &Path, to: &Path, root: &Path, exclude: &Path) -> Result<(), String> {
    for entry in std::fs::read_dir(from).map_err(|err| format!("{}: {err}", from.display()))? {
        let entry = entry.map_err(|err| format!("{err}"))?;
        let path = entry.path();
        let name = entry.file_name();
        if path.starts_with(exclude) {
            continue;
        }
        if from == root && SKIP.contains(&name.to_string_lossy().as_ref()) {
            continue;
        }
        // Harness state is not the turn's tree: a snapshot must not resurrect sessions, profile
        // or keys, and a restore must not remove a file the turn created there.
        if service_relative(root, &path) {
            continue;
        }
        let metadata =
            std::fs::symlink_metadata(&path).map_err(|err| format!("{}: {err}", path.display()))?;
        if is_link(&metadata) {
            continue;
        }
        let target = to.join(&name);
        if metadata.is_dir() {
            std::fs::create_dir_all(&target)
                .map_err(|err| format!("{}: {err}", target.display()))?;
            copy_into(&path, &target, root, exclude)?;
        } else if metadata.is_file() {
            std::fs::copy(&path, &target).map_err(|err| format!("{}: {err}", path.display()))?;
        }
    }
    Ok(())
}

fn restore_copies(root: &Path, id: &str) -> Result<Report, String> {
    let harness_root = root.join(crate::manifest::HARNESS_DIR);
    let source = harness_root.join(UNDO_DIR).join(id);
    if !source.is_dir() {
        return Err(format!("снимка {} больше нет", source.display()));
    }

    let mut report = Report::default();
    // Remove what the turn created: files that the copy does not have. The undo directory itself
    // is never part of the tree being restored.
    remove_extras(
        root,
        &source,
        root,
        &harness_root.join(UNDO_DIR),
        "",
        &mut report,
    )?;
    copy_back(&source, root, "", &mut report)?;
    Ok(report)
}

fn remove_extras(
    from: &Path,
    snapshot: &Path,
    root: &Path,
    exclude: &Path,
    prefix: &str,
    report: &mut Report,
) -> Result<(), String> {
    for entry in std::fs::read_dir(from).map_err(|err| format!("{}: {err}", from.display()))? {
        let entry = entry.map_err(|err| format!("{err}"))?;
        let path = entry.path();
        let name = entry.file_name();
        if from == root && SKIP.contains(&name.to_string_lossy().as_ref()) {
            continue;
        }
        if path.starts_with(exclude) {
            continue;
        }
        let relative = if prefix.is_empty() {
            name.to_string_lossy().to_string()
        } else {
            format!("{prefix}/{}", name.to_string_lossy())
        };
        if is_service_path(&relative) {
            continue;
        }
        let metadata =
            std::fs::symlink_metadata(&path).map_err(|err| format!("{}: {err}", path.display()))?;
        if is_link(&metadata) {
            continue;
        }
        if metadata.is_dir() {
            remove_extras(
                &path,
                &snapshot.join(&name),
                root,
                exclude,
                &relative,
                report,
            )?;
        } else if metadata.is_file()
            && !snapshot.join(&name).exists()
            && remove_regular(root, &relative)?
        {
            report.removed += 1;
        }
    }
    Ok(())
}

fn copy_back(from: &Path, to: &Path, prefix: &str, report: &mut Report) -> Result<(), String> {
    for entry in std::fs::read_dir(from).map_err(|err| format!("{}: {err}", from.display()))? {
        let entry = entry.map_err(|err| format!("{err}"))?;
        let path = entry.path();
        let name = entry.file_name();
        let metadata =
            std::fs::symlink_metadata(&path).map_err(|err| format!("{}: {err}", path.display()))?;
        if is_link(&metadata) {
            continue;
        }
        let relative = if prefix.is_empty() {
            name.to_string_lossy().to_string()
        } else {
            format!("{prefix}/{}", name.to_string_lossy())
        };
        if is_service_path(&relative) {
            continue;
        }
        if metadata.is_dir() {
            ensure_dir(to, Path::new(&relative))?;
            copy_back(&path, to, &relative, report)?;
        } else if metadata.is_file() {
            let content =
                std::fs::read(&path).map_err(|err| format!("{}: {err}", path.display()))?;
            let same = read_regular(to, &relative)?
                .map(|now| now == content)
                .unwrap_or(false);
            if !same {
                write_regular(to, &relative, &content, false)?;
                report.restored += 1;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("harness-undo-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".harness")).expect("temp root");
        dir
    }

    #[cfg(unix)]
    fn init_repo(root: &Path) {
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "harness@example.invalid"],
            vec!["config", "user.name", "harness"],
        ] {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(root)
                .args(&args)
                .status()
                .expect("git");
            assert!(status.success(), "git {args:?}");
        }
    }

    fn write(root: &Path, path: &str, text: &str) {
        let full = root.join(path);
        std::fs::create_dir_all(full.parent().expect("parent")).expect("dirs");
        std::fs::write(full, text).expect("write");
    }

    fn read(root: &Path, path: &str) -> String {
        std::fs::read_to_string(root.join(path)).unwrap_or_default()
    }

    #[test]
    fn a_hostile_index_label_is_not_a_snapshot() {
        let root = temp_root("hostile-index");
        let harness_root = root.join(".harness");
        std::fs::create_dir_all(harness_root.join("undo")).expect("undo dir");
        // A project file is not a trusted command. `..` would name `.harness`, and `a/b` would
        // leave the snapshot directory, so neither may become a restore or deletion target.
        std::fs::write(
            harness_root.join("undo/index"),
            "..\tcopies\tdeadbeef\t2026-01-01T00-00-00.0\tзлой\n\
             a/b\tcopies\tdeadbeef\t2026-01-01T00-00-00.1\tзлой\n\
             /abs\tcopies\tdeadbeef\t2026-01-01T00-00-00.2\tзлой\n\
             safe-1\tcopies\tsafe-1\t2026-01-01T00-00-00.3\tнормальный\n\
             safe-2\tcopies\t../../../outside\t2026-01-01T00-00-00.4\tзлой id\n",
        )
        .expect("index");
        let all = entries(&harness_root);
        assert_eq!(all.len(), 1, "{all:?}");
        assert_eq!(all[0].label, "safe-1");
        assert!(find(&harness_root, "..").is_none());
        assert!(find(&harness_root, "a/b").is_none());
        assert!(find(&harness_root, "safe-2").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_index_is_not_followed_and_is_not_written() {
        let root = temp_root("linked-index");
        let harness_root = root.join(".harness");
        let index = harness_root.join("undo/index");
        std::fs::create_dir_all(index.parent().expect("parent")).expect("undo dir");
        let outside = std::env::temp_dir().join("harness-undo-linked-index-target");
        std::fs::write(&outside, "outside").expect("outside");
        std::os::unix::fs::symlink(&outside, &index).expect("link");
        let entry = Entry {
            label: "safe".to_string(),
            mechanism: Mechanism::Copies,
            id: "safe".to_string(),
            when: "2026-01-01T00-00-00.0".to_string(),
            request: "нормальный".to_string(),
        };
        let err = record(&harness_root, &entry).expect_err("linked index must be refused");
        assert!(err.contains("ссылк"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&outside).expect("outside"),
            "outside"
        );
        assert!(
            std::fs::symlink_metadata(&index)
                .expect("index")
                .file_type()
                .is_symlink()
        );
        assert!(entries(&harness_root).is_empty());
        assert!(forget_from(&harness_root, "safe").is_err());
        assert_eq!(
            std::fs::read_to_string(&outside).expect("outside"),
            "outside"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_manifest_is_not_read_as_a_snapshot() {
        let root = temp_root("linked-manifest");
        let harness_root = root.join(".harness");
        std::fs::create_dir_all(harness_root.join("undo")).expect("undo dir");
        let outside = std::env::temp_dir().join("harness-undo-linked-manifest-target");
        std::fs::write(&outside, "outside").expect("outside");
        let path = manifest_path(&harness_root, "safe");
        std::os::unix::fs::symlink(&outside, &path).expect("link");
        let err = read_manifest(&root, "safe").expect_err("linked manifest must be refused");
        assert!(err.contains("ссылк"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&outside).expect("outside"),
            "outside"
        );
    }

    #[test]
    fn copies_bring_back_edited_files_and_remove_created_ones() {
        let root = temp_root("copies");
        write(&root, "src/lib.rs", "старое");
        let harness_root = root.join(".harness");

        let snapshot = take(&root, &harness_root, "поправь lib").expect("snapshot");
        assert_eq!(snapshot.mechanism, Mechanism::Copies);

        write(&root, "src/lib.rs", "испорченное");
        write(&root, "src/new.rs", "лишнее");
        std::fs::remove_file(root.join("src/lib.rs")).expect("delete");

        let entry = entries(&harness_root).pop().expect("entry");
        let report = restore_entry(&entry, &root).expect("restore");
        assert_eq!(read(&root, "src/lib.rs"), "старое");
        assert!(
            !root.join("src/new.rs").exists(),
            "созданный файл должен уйти"
        );
        assert!(report.removed >= 1, "{report:?}");
    }

    #[test]
    fn the_list_survives_the_process_and_says_what_each_turn_was() {
        let root = temp_root("list");
        write(&root, "a.txt", "x");
        let harness_root = root.join(".harness");
        take(&root, &harness_root, "допиши\nвторую строку").expect("snapshot");

        let all = entries(&harness_root);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].mechanism, Mechanism::Copies);
        assert_eq!(
            all[0].request, "допиши вторую строку",
            "запрос становится одной строкой"
        );
        assert_eq!(
            all[0].line(1),
            format!("1. {} — допиши вторую строку", all[0].when)
        );
    }

    #[test]
    fn without_snapshots_the_list_is_empty() {
        let root = temp_root("empty");
        assert!(entries(&root.join(".harness")).is_empty());
    }

    #[test]
    fn undoing_to_a_point_drops_it_and_every_newer_one() {
        let root = temp_root("forget");
        write(&root, "a.txt", "исходное");
        let harness_root = root.join(".harness");
        take(&root, &harness_root, "первый").expect("snapshot");
        write(&root, "a.txt", "после первого");
        take(&root, &harness_root, "второй").expect("snapshot");

        let all = entries(&harness_root);
        assert_eq!(all.len(), 2);
        let older = &all[0];
        let newer = &all[1];

        restore_entry(older, &root).expect("restore");
        forget_from(&harness_root, &older.label).expect("forget");

        let left = entries(&harness_root);
        assert!(left.is_empty(), "оба хода после отката больше не в списке");
        assert!(
            !harness_root.join(UNDO_DIR).join(&newer.label).exists(),
            "хранилище забытого снимка убрано"
        );
        assert_eq!(read(&root, "a.txt"), "исходное");
    }

    #[test]
    fn only_the_last_twenty_points_stay() {
        let root = temp_root("prune");
        write(&root, "a.txt", "x");
        let harness_root = root.join(".harness");
        for number in 0..MAX_SNAPSHOTS + 3 {
            write(&root, "a.txt", &format!("шаг {number}"));
            take(&root, &harness_root, &format!("ход {number}")).expect("snapshot");
        }

        let all = entries(&harness_root);
        assert_eq!(all.len(), MAX_SNAPSHOTS);
        assert_eq!(all[0].request, "ход 3", "старые точки уходят");
        let kept: Vec<bool> = all
            .iter()
            .map(|entry| harness_root.join(UNDO_DIR).join(&entry.label).exists())
            .collect();
        assert!(
            kept.iter().all(|present| *present),
            "хранилище живых точек цело"
        );
        assert!(
            !harness_root.join(UNDO_DIR).join("ход 0").exists(),
            "хранилища забытых точек нет"
        );
    }

    #[test]
    fn a_long_request_becomes_one_short_line() {
        let text = format!("первая строка\nвторая\tтретья {}", "слово ".repeat(30));
        let line = one_line(&text);
        assert!(!line.contains('\n') && !line.contains('\t'), "{line:?}");
        assert!(line.chars().count() <= 71, "{line:?}");
        assert!(line.ends_with('…'), "{line:?}");
    }

    #[test]
    fn the_report_counts_in_russian() {
        let report = Report {
            restored: 1,
            removed: 1,
        };
        assert_eq!(report.line(), "откат: 1 файл восстановлен, 1 файл удалён");
        let report = Report {
            restored: 3,
            removed: 21,
        };
        assert_eq!(
            report.line(),
            "откат: 3 файла восстановлено, 21 файл удалён"
        );
        let report = Report {
            restored: 0,
            removed: 0,
        };
        assert_eq!(report.line(), "откат: файлы уже были как в снимке");
    }

    #[cfg(unix)]
    #[test]
    fn git_snapshots_restore_edits_new_files_and_deletions() {
        let root = temp_root("git");
        init_repo(&root);
        write(&root, "src/lib.rs", "старое");
        write(&root, "src/gone.rs", "исчезнет");
        git(&root, &["add", "-A"]).expect("add");
        git(&root, &["commit", "-qm", "начало"]).expect("commit");
        let harness_root = root.join(".harness");

        let snapshot = take(&root, &harness_root, "поправь lib").expect("snapshot");
        assert_eq!(snapshot.mechanism, Mechanism::Git);

        write(&root, "src/lib.rs", "испорченное");
        write(&root, "src/new.rs", "лишнее");
        std::fs::remove_file(root.join("src/gone.rs")).expect("delete");
        let head_before = git(&root, &["rev-parse", "HEAD"]).expect("head");

        let entry = entries(&harness_root).pop().expect("entry");
        let report = restore_entry(&entry, &root).expect("restore");
        assert_eq!(read(&root, "src/lib.rs"), "старое");
        assert_eq!(read(&root, "src/gone.rs"), "исчезнет");
        assert!(
            !root.join("src/new.rs").exists(),
            "созданный файл должен уйти"
        );
        assert!(report.removed >= 1, "{report:?}");
        assert_eq!(
            git(&root, &["rev-parse", "HEAD"]).expect("head"),
            head_before,
            "откат не должен двигать ветку"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_file_the_turn_staged_or_committed_is_still_the_turns_file() {
        // `??` was the old test for "created by the turn", and it stops being true the moment the
        // model stages or commits its own work — then the undo left the file behind.
        for stage in ["add", "commit"] {
            let root = temp_root(&format!("git-{stage}"));
            init_repo(&root);
            write(&root, "src/lib.rs", "старое");
            git(&root, &["add", "-A"]).expect("add");
            git(&root, &["commit", "-qm", "начало"]).expect("commit");
            let harness_root = root.join(".harness");

            take(&root, &harness_root, "поправь lib").expect("snapshot");
            write(&root, "src/сделано ходом.rs", "лишнее");
            write(&root, "src/с пробелом.rs", "тоже лишнее");
            git(&root, &["add", "-A"]).expect("add");
            if stage == "commit" {
                git(&root, &["commit", "-qm", "ход"]).expect("commit");
            }

            let entry = entries(&harness_root).pop().expect("entry");
            let report = restore_entry(&entry, &root).expect("restore");
            assert!(
                !root.join("src/сделано ходом.rs").exists(),
                "{stage}: созданный файл должен уйти и после git {stage}"
            );
            assert!(
                !root.join("src/с пробелом.rs").exists(),
                "{stage}: имя с пробелом тоже"
            );
            assert_eq!(report.removed, 2, "{stage}: {report:?}");
            assert_eq!(read(&root, "src/lib.rs"), "старое");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_cyrillic_name_comes_back_from_the_snapshot_too() {
        // git quotes non-ASCII paths unless asked for `-z`; an unparsed `"\320\272..."` matches
        // nothing on disk, so the file was silently left as the turn made it.
        let root = temp_root("git-cyrillic");
        init_repo(&root);
        write(&root, "заметки/старое имя.md", "как было");
        git(&root, &["add", "-A"]).expect("add");
        git(&root, &["commit", "-qm", "начало"]).expect("commit");
        let harness_root = root.join(".harness");

        take(&root, &harness_root, "перепиши заметку").expect("snapshot");
        write(&root, "заметки/старое имя.md", "испорченное");
        write(&root, "заметки/новое имя.md", "лишнее");

        let entry = entries(&harness_root).pop().expect("entry");
        restore_entry(&entry, &root).expect("restore");
        assert_eq!(read(&root, "заметки/старое имя.md"), "как было");
        assert!(!root.join("заметки/новое имя.md").exists());
    }

    #[cfg(unix)]
    #[test]
    fn git_snapshots_leave_the_real_index_alone() {
        let root = temp_root("git-index");
        init_repo(&root);
        write(&root, "a.txt", "один");
        git(&root, &["add", "-A"]).expect("add");
        git(&root, &["commit", "-qm", "начало"]).expect("commit");
        write(&root, "b.txt", "два");
        let before = git(&root, &["diff", "--cached", "--name-only"]).expect("index");

        let harness_root = root.join(".harness");
        take(&root, &harness_root, "поправь a").expect("snapshot");

        assert_eq!(
            git(&root, &["diff", "--cached", "--name-only"]).expect("index"),
            before,
            "снимок не должен трогать реальный индекс"
        );

        write(&root, "a.txt", "испорчено");
        let entry = entries(&harness_root).pop().expect("entry");
        restore_entry(&entry, &root).expect("restore");
        assert_eq!(
            git(&root, &["diff", "--cached", "--name-only"]).expect("index"),
            before,
            "и откат не должен ставить снимок в индекс"
        );
    }
}
