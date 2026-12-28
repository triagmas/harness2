//! M9-F R06: the owner authority, built into the `harness` process.
//!
//! There is no separate Promoter program, no Unix socket, no daemon and no second OS principal.
//! The owner acts once, with the owner password: `harness mode set full-auto` reads it from stdin
//! and verifies it against an Argon2id hash at `~/.harness/owner.argon2` (`0600`). Only the hash is
//! stored; the password itself never reaches argv, the environment or a log.
//!
//! Full Auto is an explicit opt-in of the owner. Manual stays the default and every promotion
//! still runs the frozen-bundle contract in this process: verify, atomic apply, rollback, audit.
//! The authority boundary is knowledge of the password, not an OS separation; see
//! `docs/m9f-inprocess-promotion-r01.md` for the model and its limits.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use argon2::{Algorithm, Argon2, Params, Version};
use serde::{Deserialize, Serialize};

use crate::policy::{Mode, OwnerPolicy, POLICY_SCHEMA_VERSION, Status};

/// Relocates the owner home. It *locates* a store; it never grants authority, because the password
/// still has to match the hash in that store. Tests and alternate profiles use it.
pub const OWNER_HOME_ENV: &str = "HARNESS_OWNER_HOME";
/// The default owner directory inside the home directory.
pub const OWNER_HOME_DIR: &str = ".harness";
pub const PASSWORD_FILE: &str = "owner.argon2";
pub const POLICY_FILE: &str = "owner-policy.json";
pub const AUDIT_FILE: &str = "audit.jsonl";
pub const UNDO_DIR: &str = "undo";
pub const OUTCOME_FILE: &str = "last-outcome.json";

/// The owner hash and policy are present and valid.
pub const OWNER_AUTH_CONFIGURED: &str = "OWNER_AUTH_CONFIGURED";
/// No owner password hash has been provisioned yet.
pub const OWNER_AUTH_NOT_CONFIGURED: &str = "OWNER_AUTH_NOT_CONFIGURED";
/// The password does not match the stored hash.
pub const OWNER_AUTH_FAILED: &str = "OWNER_AUTH_FAILED";
/// The owner directory or a file in it is unsafe (symlink, wrong mode, inside the project).
pub const OWNER_STORE_INVALID: &str = "OWNER_STORE_INVALID";
/// The owner policy document is malformed or outside its limits.
pub const OWNER_POLICY_INVALID: &str = "OWNER_POLICY_INVALID";
/// The home directory cannot be resolved.
pub const OWNER_HOME_UNAVAILABLE: &str = "OWNER_HOME_UNAVAILABLE";

const MAX_PASSWORD_BYTES: usize = 1024;
const MAX_POLICY_BYTES: u64 = 64 * 1024;

/// A stable, sanitized owner-authority error. The message never contains the password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerError {
    pub code: &'static str,
    pub message: String,
}

impl OwnerError {
    pub fn new(code: &'static str, message: impl Into<String>) -> OwnerError {
        OwnerError {
            code,
            message: message.into(),
        }
    }

    fn io(code: &'static str, what: &str, err: impl std::fmt::Display) -> OwnerError {
        OwnerError::new(code, format!("{what}: {err}"))
    }
}

impl std::fmt::Display for OwnerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for OwnerError {}

pub type Result<T> = std::result::Result<T, OwnerError>;

/// One append-only audit line. It records the owner act, never a credential.
#[derive(Debug, Serialize, Deserialize)]
pub struct AuditEntry<'a> {
    pub at: String,
    pub actor: &'a str,
    pub action: &'a str,
    pub outcome: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_id: Option<&'a str>,
    pub detail: &'a str,
}

/// `~/.harness` (or `$HARNESS_OWNER_HOME`), the only persistent owner state.
pub fn default_home() -> Result<PathBuf> {
    if let Some(value) = std::env::var_os(OWNER_HOME_ENV) {
        let path = PathBuf::from(value);
        if path.as_os_str().is_empty() {
            return Err(OwnerError::new(
                OWNER_HOME_UNAVAILABLE,
                "HARNESS_OWNER_HOME is empty",
            ));
        }
        return Ok(path);
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            OwnerError::new(
                OWNER_HOME_UNAVAILABLE,
                "neither HOME nor USERPROFILE is set; the owner store cannot be located",
            )
        })?;
    Ok(PathBuf::from(home).join(OWNER_HOME_DIR))
}

/// The validated owner store for one project tree.
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    /// Open the default owner store and prove it is safe to read.
    pub fn open(project: &Path) -> Result<Store> {
        Store::open_at(&default_home()?, project)
    }

    /// Open an owner store at an explicit directory. Tests use this to avoid the real home.
    pub fn open_at(dir: &Path, project: &Path) -> Result<Store> {
        validate_dir(dir, project)?;
        Store::open_unchecked(dir, project)
    }

    /// Open the owner store without a project-relative refusal. Only the read-only `configured`
    /// probe uses it: it must not depend on the current working directory.
    fn open_unchecked(dir: &Path, _project: &Path) -> Result<Store> {
        let store = Store {
            dir: std::fs::canonicalize(dir)
                .map_err(|err| OwnerError::io(OWNER_STORE_INVALID, "owner home", err))?,
        };
        Ok(store)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn undo_dir(&self) -> PathBuf {
        self.dir.join(UNDO_DIR)
    }

    fn password_path(&self) -> PathBuf {
        self.dir.join(PASSWORD_FILE)
    }

    fn policy_path(&self) -> PathBuf {
        self.dir.join(POLICY_FILE)
    }

    fn audit_path(&self) -> PathBuf {
        self.dir.join(AUDIT_FILE)
    }

    fn outcome_path(&self) -> PathBuf {
        self.dir.join(OUTCOME_FILE)
    }

    /// The password hash, or `OWNER_AUTH_NOT_CONFIGURED` when the owner never provisioned one.
    pub fn read_password_hash(&self) -> Result<String> {
        let bytes = read_owned_file(
            &self.password_path(),
            MAX_PASSWORD_BYTES as u64,
            "owner.argon2",
        )?;
        let text = String::from_utf8(bytes)
            .map_err(|_| OwnerError::new(OWNER_POLICY_INVALID, "owner.argon2 is not UTF-8"))?;
        let text = text.trim().to_string();
        if !text.starts_with("$argon2id$") {
            return Err(OwnerError::new(
                OWNER_POLICY_INVALID,
                "owner.argon2 is not an Argon2id PHC string",
            ));
        }
        Ok(text)
    }

    /// `true` when a usable hash and policy exist. Read-only and fail-closed.
    pub fn configured(&self) -> bool {
        self.read_password_hash().is_ok() && self.read_policy().is_ok()
    }

    /// Verify the owner password. The hash is read on every call, so revoking it takes effect at
    /// once.
    pub fn verify(&self, password: &str) -> Result<()> {
        if password.is_empty() || password.len() > MAX_PASSWORD_BYTES {
            return Err(OwnerError::new(
                OWNER_AUTH_FAILED,
                "the owner password is empty or too long",
            ));
        }
        let phc = self.read_password_hash()?;
        match verify_password(&phc, password)? {
            true => Ok(()),
            false => Err(OwnerError::new(
                OWNER_AUTH_FAILED,
                "the owner password does not match the stored hash",
            )),
        }
    }

    /// The owner policy; a missing document is the Manual laboratory default, not an error.
    pub fn read_policy(&self) -> Result<OwnerPolicy> {
        let path = self.policy_path();
        match std::fs::symlink_metadata(&path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                Ok(OwnerPolicy::lab_default())
            }
            Err(err) => Err(OwnerError::io(
                OWNER_STORE_INVALID,
                "owner-policy.json",
                err,
            )),
            Ok(_) => {
                let bytes = read_owned_file(&path, MAX_POLICY_BYTES, "owner-policy.json")?;
                let policy: OwnerPolicy = serde_json::from_slice(&bytes).map_err(|err| {
                    OwnerError::new(
                        OWNER_POLICY_INVALID,
                        format!("owner-policy.json is not valid strict JSON: {err}"),
                    )
                })?;
                policy.validate().map_err(|err| {
                    OwnerError::new(OWNER_POLICY_INVALID, format!("owner-policy.json: {err}"))
                })?;
                Ok(policy)
            }
        }
    }

    pub fn write_policy(&self, policy: &OwnerPolicy) -> Result<()> {
        policy
            .validate()
            .map_err(|err| OwnerError::new(OWNER_POLICY_INVALID, err))?;
        let bytes = serde_json::to_vec_pretty(policy)
            .map_err(|err| OwnerError::new(OWNER_POLICY_INVALID, err.to_string()))?;
        write_private_atomic(&self.policy_path(), &bytes, 0o600)
    }

    fn write_password_hash(&self, phc: &str) -> Result<()> {
        write_private_atomic(&self.password_path(), phc.trim().as_bytes(), 0o600)
    }

    /// Append one audit line. The file is created `0600`; its directory is already `0700`.
    pub fn audit(&self, entry: &AuditEntry<'_>) -> Result<()> {
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;

            // Request the mode at creation: `restrict_file` below then covers a pre-existing file
            // without ever leaving a new one at a umask-derived `0644`.
            options.mode(0o600);
        }
        let mut file = options
            .open(self.audit_path())
            .map_err(|err| OwnerError::io(OWNER_STORE_INVALID, "audit.jsonl", err))?;
        restrict_file(&file, 0o600);
        let line = serde_json::to_string(entry)
            .map_err(|err| OwnerError::new(OWNER_STORE_INVALID, err.to_string()))?;
        let mut bytes = line.into_bytes();
        bytes.push(b'\n');
        file.write_all(&bytes)
            .map_err(|err| OwnerError::io(OWNER_STORE_INVALID, "audit.jsonl", err))
    }

    /// The outcome of the last Full Auto cycle, for the status view. A missing file is no outcome.
    pub fn last_outcome(&self) -> Option<String> {
        let text = std::fs::read_to_string(self.outcome_path()).ok()?;
        text.lines()
            .next()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
    }

    pub fn set_last_outcome(&self, outcome: Option<&str>) -> Result<()> {
        match outcome {
            Some(value) => {
                write_private_atomic(&self.outcome_path(), format!("{value}\n").as_bytes(), 0o600)
            }
            None => match std::fs::remove_file(self.outcome_path()) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(OwnerError::io(
                    OWNER_STORE_INVALID,
                    "last-outcome.json",
                    err,
                )),
            },
        }
    }

    /// The sanitized read-only status shared by the CLI, the HTTP API and the WebUI.
    pub fn status(&self) -> Status {
        let policy = match self.read_policy() {
            Ok(policy) => policy,
            Err(err) => return Status::unavailable(err.code, err.message),
        };
        if self.read_password_hash().is_err() {
            return Status::unavailable(
                OWNER_AUTH_NOT_CONFIGURED,
                "owner password hash отсутствует: `harness mode init` нужен один раз",
            );
        }
        let mut status = Status::from_policy(&policy);
        status.configured = true;
        status.reason = OWNER_AUTH_CONFIGURED.to_string();
        status.state = if policy.paused {
            "paused".to_string()
        } else if self.last_outcome().as_deref() == Some("rollback") {
            "rollback".to_string()
        } else if policy.mode == Mode::FullAuto {
            "active".to_string()
        } else {
            "configured".to_string()
        };
        status.detail = match policy.mode {
            Mode::FullAuto => {
                "Full Auto включён владельцем; каждое продвижение проходит frozen-bundle contract \
                 внутри процесса harness и пишется в audit-журнал"
                    .to_string()
            }
            Mode::Manual => {
                "Manual по умолчанию: Full Auto включается только паролем владельца на stdin — \
                 `harness mode set full-auto`"
                    .to_string()
            }
        };
        status
    }
}

impl Store {
    /// A stable reason for the current status, used by the overview and the CLI.
    pub fn reason(&self) -> String {
        self.status().reason
    }
}

/// The status of the default owner store, or an `unavailable` view when none is configured.
pub fn status(project: &Path) -> Status {
    match default_home() {
        Ok(dir) => status_at(&dir, project),
        Err(err) => Status::unavailable(err.code, err.message),
    }
}

/// [`status`] against an explicit owner home. Tests use it so the suite never reads `~/.harness`.
pub fn status_at(dir: &Path, project: &Path) -> Status {
    match Store::open_at(dir, project) {
        Ok(store) => store.status(),
        Err(err) => Status::unavailable(err.code, err.message),
    }
}

/// Refuse early when Full Auto cannot be entered, before a password is read from stdin.
pub fn require_configured(project: &Path) -> Result<()> {
    let store = Store::open(project)?;
    store.read_password_hash().map(|_| ()).map_err(|_| {
        OwnerError::new(
            OWNER_AUTH_NOT_CONFIGURED,
            "owner password hash отсутствует: выполните `harness mode init` и повторите",
        )
    })
}

/// `true` when the default owner store has a usable password hash and policy.
pub fn configured() -> bool {
    match default_home() {
        Ok(dir) => {
            let Ok(meta) = std::fs::symlink_metadata(&dir) else {
                return false;
            };
            if meta.file_type().is_symlink() || validate_private_dir(&dir, meta).is_err() {
                return false;
            }
            Store::open_unchecked(&dir, Path::new(".")).is_ok_and(|store| store.configured())
        }
        Err(_) => false,
    }
}

/// Provision or replace the owner password hash from a password read off stdin by the caller.
pub fn init(project: &Path, password: &str, force: bool) -> Result<()> {
    init_at(&default_home()?, project, password, force)
}

/// [`init`] against an explicit owner home, so tests never touch the real `~/.harness`.
pub fn init_at(dir: &Path, project: &Path, password: &str, force: bool) -> Result<()> {
    if password.is_empty() || password.len() > MAX_PASSWORD_BYTES {
        return Err(OwnerError::new(
            OWNER_AUTH_NOT_CONFIGURED,
            "the owner password must be 1..=1024 bytes",
        ));
    }
    create_owner_dir(dir)?;
    let store = Store::open_at(dir, project)?;
    if store.password_path().exists() && !force {
        return Err(OwnerError::new(
            OWNER_POLICY_INVALID,
            "owner.argon2 already exists; pass --force to replace it",
        ));
    }
    let phc = hash_password(password)?;
    store.write_password_hash(&phc)?;
    if !store.policy_path().exists() {
        store.write_policy(&OwnerPolicy::lab_default())?;
    }
    store.set_last_outcome(None)?;
    store.audit(&AuditEntry {
        at: crate::runs::rfc3339_now(),
        actor: "owner",
        action: "owner.init",
        outcome: "ok",
        code: None,
        run: None,
        review_id: None,
        detail: "owner password hash provisioned (0600) for the in-process Full Auto gate",
    })
}

/// Switch the owner mode. Turning Full Auto ON needs the password; returning to Manual is always
/// allowed, because stopping must never be gated.
pub fn set_mode(project: &Path, mode: Mode, password: Option<&str>) -> Result<Status> {
    set_mode_in(&default_home()?, project, mode, password)
}

/// [`set_mode`] against an explicit owner home.
pub fn set_mode_in(
    dir: &Path,
    project: &Path,
    mode: Mode,
    password: Option<&str>,
) -> Result<Status> {
    if mode == Mode::Manual && !dir.exists() {
        // Nothing to stop and no owner home to write: stopping must never fail, so this is a no-op
        // that reports the (unconfigured) status.
        return Ok(status_at(dir, project));
    }
    let store = Store::open_at(dir, project)?;
    if mode == Mode::Manual && !store.configured() {
        // Nothing to stop: with no owner hash there is no Full Auto either. Returning the current
        // status keeps `mode set manual` ungated without writing owner state without authority.
        return Ok(store.status());
    }
    let mut policy = store.read_policy()?;
    if mode == Mode::FullAuto {
        store.read_password_hash().map_err(|_| {
            OwnerError::new(
                OWNER_AUTH_NOT_CONFIGURED,
                "owner password hash отсутствует: выполните `harness mode init` и повторите",
            )
        })?;
        let password = password.unwrap_or_default();
        store.verify(password)?;
        if policy.paused {
            return Err(OwnerError::new(
                "POLICY_PAUSED",
                "Full Auto приостановлен в owner-policy; сначала снимите paused",
            ));
        }
    }
    policy.mode = mode;
    policy.policy_version = policy.policy_version.saturating_add(1);
    policy.decided_at = crate::runs::rfc3339_now();
    policy.decided_by = "owner".to_string();
    if policy.schema_version != POLICY_SCHEMA_VERSION {
        policy.schema_version = POLICY_SCHEMA_VERSION;
    }
    store.write_policy(&policy)?;
    store.set_last_outcome(None)?;
    store.audit(&AuditEntry {
        at: crate::runs::rfc3339_now(),
        actor: "owner",
        action: "mode.set",
        outcome: "ok",
        code: None,
        run: None,
        review_id: None,
        detail: match mode {
            Mode::FullAuto => "Full Auto opted in by the owner password",
            Mode::Manual => "Manual restored; Full Auto is off",
        },
    })?;
    Ok(store.status())
}

/// Create the owner home with `0700`. An existing directory is validated, never silently fixed.
pub fn create_owner_dir(dir: &Path) -> Result<()> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(OwnerError::new(
                    OWNER_STORE_INVALID,
                    "the owner home exists and is not a plain directory",
                ));
            }
            validate_private_dir(dir, meta)?;
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            create_private_dir(dir)
                .map_err(|err| OwnerError::io(OWNER_HOME_UNAVAILABLE, "create owner home", err))?;
            set_private_dir(dir);
            Ok(())
        }
        Err(err) => Err(OwnerError::io(OWNER_STORE_INVALID, "owner home", err)),
    }
}

fn validate_dir(dir: &Path, project: &Path) -> Result<()> {
    let meta = match std::fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(OwnerError::new(
                OWNER_AUTH_NOT_CONFIGURED,
                "owner password hash отсутствует: `harness mode init` создаст его один раз",
            ));
        }
        Err(err) => return Err(OwnerError::io(OWNER_STORE_INVALID, "owner home", err)),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(OwnerError::new(
            OWNER_STORE_INVALID,
            "the owner home is a symlink or not a directory",
        ));
    }
    validate_private_dir(dir, meta)?;
    let canonical = std::fs::canonicalize(dir)
        .map_err(|err| OwnerError::io(OWNER_STORE_INVALID, "owner home", err))?;
    if let Ok(canonical_project) = std::fs::canonicalize(project)
        && canonical.starts_with(&canonical_project)
    {
        return Err(OwnerError::new(
            OWNER_STORE_INVALID,
            "the owner home is inside the project tree",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn validate_private_dir(dir: &Path, meta: std::fs::Metadata) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let mode = meta.permissions().mode() & 0o777;
    if mode != 0o700 {
        return Err(OwnerError::new(
            OWNER_STORE_INVALID,
            format!("owner home mode is {mode:o}, expected 700"),
        ));
    }
    if meta.uid() != effective_uid()? {
        return Err(OwnerError::new(
            OWNER_STORE_INVALID,
            "the owner home belongs to another uid",
        ));
    }
    let _ = dir;
    Ok(())
}

#[cfg(not(unix))]
fn validate_private_dir(dir: &Path, _meta: std::fs::Metadata) -> Result<()> {
    // Windows has no POSIX mode bits; the directory still has to be a plain directory (checked by
    // the caller) and an ACL review stays with the operating system.
    let _ = dir;
    Ok(())
}

#[cfg(unix)]
fn set_private_dir(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn set_private_dir(_dir: &Path) {}

/// Create the owner home with an explicit `0700` instead of the `0777 & ~umask` default.
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;

        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

#[cfg(unix)]
fn restrict_file(file: &File, mode: u32) {
    use std::os::unix::fs::PermissionsExt;

    let _ = file.set_permissions(std::fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
fn restrict_file(_file: &File, _mode: u32) {}

fn read_owned_file(path: &Path, max: u64, label: &str) -> Result<Vec<u8>> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(OwnerError::new(
                OWNER_AUTH_NOT_CONFIGURED,
                format!("{label} is missing"),
            ));
        }
        Err(err) => return Err(OwnerError::io(OWNER_STORE_INVALID, label, err)),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(OwnerError::new(
            OWNER_STORE_INVALID,
            format!("{label} is not a regular file"),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        if meta.uid() != effective_uid()? {
            return Err(OwnerError::new(
                OWNER_STORE_INVALID,
                format!("{label} belongs to another uid"),
            ));
        }
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(OwnerError::new(
                OWNER_STORE_INVALID,
                format!("{label} is readable or writable by group/other"),
            ));
        }
    }
    if meta.len() > max {
        return Err(OwnerError::new(
            OWNER_STORE_INVALID,
            format!("{label} is larger than {max} bytes"),
        ));
    }
    let file = File::open(path).map_err(|err| OwnerError::io(OWNER_STORE_INVALID, label, err))?;
    let mut bytes = Vec::new();
    file.take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| OwnerError::io(OWNER_STORE_INVALID, label, err))?;
    if bytes.len() as u64 > max {
        return Err(OwnerError::new(
            OWNER_STORE_INVALID,
            format!("{label} grew past {max} bytes while being read"),
        ));
    }
    Ok(bytes)
}

fn write_private_atomic(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    // Windows has no POSIX mode bits to apply; the store's ACL stays the operating system's job.
    // The file is still created with `create_new` and replaced atomically on every platform.
    #[cfg(not(unix))]
    let _ = mode;
    let parent = path
        .parent()
        .ok_or_else(|| OwnerError::new(OWNER_STORE_INVALID, "path has no parent directory"))?;
    create_private_dir(parent)
        .map_err(|err| OwnerError::io(OWNER_STORE_INVALID, "owner home", err))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_nanos())
        .unwrap_or(0);
    let temporary = parent.join(format!(".tmp-{}-{stamp}", std::process::id()));
    {
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;

            // `owner.argon2` never inherits the process umask: the mode is part of the creation
            // call, and the `set_permissions` below re-applies it after the bytes are written.
            options.mode(mode);
        }
        let mut file = options
            .open(&temporary)
            .map_err(|err| OwnerError::io(OWNER_STORE_INVALID, "temporary file", err))?;
        file.write_all(bytes)
            .map_err(|err| OwnerError::io(OWNER_STORE_INVALID, "temporary file", err))?;
        file.sync_all()
            .map_err(|err| OwnerError::io(OWNER_STORE_INVALID, "temporary file", err))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(mode))
            .map_err(|err| OwnerError::io(OWNER_STORE_INVALID, "temporary file", err))?;
    }
    std::fs::rename(&temporary, path).map_err(|err| {
        let _ = std::fs::remove_file(&temporary);
        OwnerError::io(OWNER_STORE_INVALID, "atomic replace", err)
    })
}

#[cfg(unix)]
fn effective_uid() -> Result<u32> {
    use std::os::unix::fs::MetadataExt;

    if let Ok(text) = std::fs::read_to_string("/proc/self/status") {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("Uid:")
                && let Some(uid) = rest.split_whitespace().nth(1)
            {
                return uid
                    .parse()
                    .map_err(|_| OwnerError::new(OWNER_STORE_INVALID, "effective uid is invalid"));
            }
        }
    }
    let probe = std::env::temp_dir().join(format!(
        "harness2-owner-uid-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::write(&probe, b"x")
        .map_err(|err| OwnerError::io(OWNER_STORE_INVALID, "uid probe", err))?;
    let uid = std::fs::metadata(&probe)
        .map(|meta| meta.uid())
        .map_err(|err| OwnerError::io(OWNER_STORE_INVALID, "uid probe", err));
    let _ = std::fs::remove_file(&probe);
    uid
}

// ---------------------------------------------------------------------------------------------
// Argon2id
// ---------------------------------------------------------------------------------------------

/// Hash the owner password as an Argon2id PHC string: salt 16 bytes, m=64 MiB, t=3, p=1.
pub fn hash_password(password: &str) -> Result<String> {
    if password.is_empty() || password.len() > MAX_PASSWORD_BYTES {
        return Err(OwnerError::new(
            OWNER_AUTH_NOT_CONFIGURED,
            "password must be 1..=1024 bytes",
        ));
    }
    let mut salt = [0u8; 16];
    fill_random(&mut salt)?;
    let params = Params::new(64 * 1024, 3, 1, Some(32))
        .map_err(|err| OwnerError::new(OWNER_AUTH_NOT_CONFIGURED, err.to_string()))?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut out = [0u8; 32];
    argon
        .hash_password_into(password.as_bytes(), &salt, &mut out)
        .map_err(|err| OwnerError::new(OWNER_AUTH_NOT_CONFIGURED, err.to_string()))?;
    Ok(format!(
        "$argon2id$v=19$m=65536,t=3,p=1${}${}",
        b64_encode(&salt),
        b64_encode(&out)
    ))
}

/// Verify a PHC string produced by [`hash_password`]. Unknown parameters are refused rather than
/// guessed at, so a downgraded hash cannot silently become a cheaper one.
pub fn verify_password(phc: &str, password: &str) -> Result<bool> {
    let parts: Vec<&str> = phc.trim().split('$').collect();
    if parts.len() != 6 || !parts[0].is_empty() || parts[1] != "argon2id" {
        return Err(OwnerError::new(
            OWNER_POLICY_INVALID,
            "owner.argon2 is not an Argon2id PHC string",
        ));
    }
    if parts[2] != "v=19" {
        return Err(OwnerError::new(
            OWNER_POLICY_INVALID,
            "owner.argon2 uses an unsupported Argon2 version",
        ));
    }
    let m = phc_param(parts[3], "m=")?;
    let t = phc_param(parts[3], "t=")?;
    let p = phc_param(parts[3], "p=")?;
    let salt = b64_decode(parts[4])
        .ok_or_else(|| OwnerError::new(OWNER_POLICY_INVALID, "owner.argon2 salt is not base64"))?;
    let expected = b64_decode(parts[5])
        .ok_or_else(|| OwnerError::new(OWNER_POLICY_INVALID, "owner.argon2 hash is not base64"))?;
    if salt.len() < 8 || expected.len() < 16 {
        return Err(OwnerError::new(
            OWNER_POLICY_INVALID,
            "owner.argon2 salt or hash is too short",
        ));
    }
    let params = Params::new(m, t, p, Some(expected.len())).map_err(|err| {
        OwnerError::new(OWNER_POLICY_INVALID, format!("owner.argon2 params: {err}"))
    })?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut actual = vec![0u8; expected.len()];
    argon
        .hash_password_into(password.as_bytes(), &salt, &mut actual)
        .map_err(|err| OwnerError::new(OWNER_POLICY_INVALID, format!("argon2: {err}")))?;
    Ok(ct_eq(&actual, &expected))
}

fn phc_param(field: &str, prefix: &str) -> Result<u32> {
    let found = field
        .split(',')
        .find_map(|pair| pair.strip_prefix(prefix))
        .ok_or_else(|| {
            OwnerError::new(
                OWNER_POLICY_INVALID,
                format!("owner.argon2 is missing {prefix}"),
            )
        })?;
    found.parse().map_err(|_| {
        OwnerError::new(
            OWNER_POLICY_INVALID,
            format!("owner.argon2 {prefix} is not a number"),
        )
    })
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let a = chunk[0] as u32;
        let b = chunk.get(1).copied().unwrap_or(0) as u32;
        let c = chunk.get(2).copied().unwrap_or(0) as u32;
        let value = (a << 16) | (b << 8) | c;
        out.push(B64[(value >> 18) as usize & 63] as char);
        out.push(B64[(value >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(B64[(value >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(B64[value as usize & 63] as char);
        }
    }
    out
}

fn b64_decode(text: &str) -> Option<Vec<u8>> {
    let clean: Vec<u8> = text.bytes().filter(|byte| *byte != b'=').collect();
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    let mut buffer: u32 = 0;
    let mut bits = 0u32;
    for byte in clean {
        let value = B64.iter().position(|c| *c == byte)? as u32;
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Fill bytes from the OS RNG. Used for a password salt and for a WebUI CSRF value.
pub fn fill_random(bytes: &mut [u8]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::io::Read;

        std::fs::File::open("/dev/urandom")
            .and_then(|mut file| file.read_exact(bytes))
            .map_err(|err| OwnerError::io(OWNER_STORE_INVALID, "/dev/urandom", err))
    }
    #[cfg(not(unix))]
    {
        getrandom::getrandom(bytes)
            .map_err(|err| OwnerError::io(OWNER_STORE_INVALID, "OS RNG", err))
    }
}

/// Constant-time equality. Length is public, contents are not.
fn ct_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right) {
        diff |= a ^ b;
    }
    diff == 0
}

/// The default policy document the owner policy is validated against.
pub fn default_policy() -> OwnerPolicy {
    OwnerPolicy::lab_default()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const PASSWORD: &str = "correct horse battery staple (test only)";

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn scratch(label: &str) -> Scratch {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "harness2-owner-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => {
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
                        .expect("mode");
                    return Scratch(path);
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => panic!("scratch {}: {err}", path.display()),
            }
        }
    }

    /// A fast PHC for tests: the production cost is deliberately not paid on every assertion.
    fn fast_hash(password: &str) -> String {
        let salt = [7u8; 16];
        let params = Params::new(8, 1, 1, Some(32)).expect("params");
        let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
        let mut out = [0u8; 32];
        argon
            .hash_password_into(password.as_bytes(), &salt, &mut out)
            .expect("hash");
        format!(
            "$argon2id$v=19$m=8,t=1,p=1${}${}",
            b64_encode(&salt),
            b64_encode(&out)
        )
    }

    fn store(project: &Path) -> (Scratch, Store) {
        let home = scratch("home");
        let store = Store::open_at(&home.0, project).expect("store");
        (home, store)
    }

    /// Write a fixture with an explicit mode. A plain `fs::write` would inherit the test runner's
    /// umask, so the same test would pass at `0077` and fail at `0022`.
    fn write_fixture(path: &Path, bytes: impl AsRef<[u8]>, mode: u32) {
        use std::os::unix::fs::OpenOptionsExt;

        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(mode)
            .open(path)
            .expect("fixture");
        file.write_all(bytes.as_ref()).expect("fixture write");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
            .expect("fixture mode");
    }

    #[test]
    fn the_owner_password_is_an_argon2id_phc_hash() {
        let phc = hash_password(PASSWORD).expect("hash");
        assert!(phc.starts_with("$argon2id$v=19$m=65536,t=3,p=1$"), "{phc}");
        assert!(verify_password(&phc, PASSWORD).expect("verify"));
        assert!(!verify_password(&phc, "wrong").expect("verify"));
        assert!(hash_password("").is_err());
    }

    #[test]
    fn a_missing_hash_is_not_configured_and_cannot_verify() {
        let project = scratch("project");
        let (_home, store) = store(&project.0);
        let refused = store.verify(PASSWORD).expect_err("no hash");
        assert_eq!(refused.code, OWNER_AUTH_NOT_CONFIGURED);
        assert!(!store.configured());
        let status = store.status();
        assert!(!status.configured);
        assert_eq!(status.reason, OWNER_AUTH_NOT_CONFIGURED);
    }

    #[test]
    fn a_wrong_password_is_refused_and_writes_nothing() {
        let project = scratch("project");
        let (_home, store) = store(&project.0);
        store
            .write_password_hash(&fast_hash(PASSWORD))
            .expect("hash");
        store
            .write_policy(&OwnerPolicy::lab_default())
            .expect("policy");
        assert!(store.configured());
        let refused = store.verify("wrong").expect_err("wrong password");
        assert_eq!(refused.code, OWNER_AUTH_FAILED);
        store.verify(PASSWORD).expect("right password");
    }

    #[test]
    fn mode_set_requires_the_password_only_to_enter_full_auto() {
        let project = scratch("project");
        let (home, _) = store(&project.0);
        write_fixture(&home.0.join(PASSWORD_FILE), fast_hash(PASSWORD), 0o600);
        let store = Store::open_at(&home.0, &project.0).expect("store");
        store
            .write_policy(&OwnerPolicy::lab_default())
            .expect("policy");

        // Manual is always reachable: stopping never needs a credential.
        let status = set_mode_in(&home.0, &project.0, Mode::Manual, None).expect("manual");
        assert_eq!(status.mode, Mode::Manual);

        let refused =
            set_mode_in(&home.0, &project.0, Mode::FullAuto, Some("wrong")).expect_err("wrong");
        assert_eq!(refused.code, OWNER_AUTH_FAILED);
        let status =
            set_mode_in(&home.0, &project.0, Mode::FullAuto, Some(PASSWORD)).expect("full auto");
        assert_eq!(status.mode, Mode::FullAuto);
        assert_eq!(status.state, "active");
        assert!(status.configured);
    }

    #[test]
    fn a_group_writable_or_symlinked_or_in_project_home_is_refused() {
        let project = scratch("project");
        let home = scratch("home");
        std::fs::set_permissions(&home.0, std::fs::Permissions::from_mode(0o755)).expect("mode");
        assert_eq!(
            Store::open_at(&home.0, &project.0).expect_err("mode").code,
            OWNER_STORE_INVALID
        );
        std::fs::set_permissions(&home.0, std::fs::Permissions::from_mode(0o700)).expect("mode");
        Store::open_at(&home.0, &project.0).expect("valid home");

        let inside = project.0.join(".inside-owner");
        std::fs::create_dir(&inside).expect("inside");
        std::fs::set_permissions(&inside, std::fs::Permissions::from_mode(0o700)).expect("mode");
        assert_eq!(
            Store::open_at(&inside, &project.0)
                .expect_err("inside")
                .code,
            OWNER_STORE_INVALID
        );
    }

    #[test]
    fn a_writable_or_symlinked_hash_file_is_refused() {
        let project = scratch("project");
        let (home, store) = store(&project.0);
        write_fixture(&home.0.join(PASSWORD_FILE), fast_hash(PASSWORD), 0o644);
        let refused = Store::open_at(&home.0, &project.0)
            .expect("store")
            .read_password_hash()
            .expect_err("group-readable hash");
        assert_eq!(refused.code, OWNER_STORE_INVALID);

        let _ = store;
        std::fs::remove_file(home.0.join(PASSWORD_FILE)).expect("remove");
        std::os::unix::fs::symlink("/etc/passwd", home.0.join(PASSWORD_FILE)).expect("symlink");
        let refused = Store::open_at(&home.0, &project.0)
            .expect("store")
            .read_password_hash()
            .expect_err("symlinked hash");
        assert_eq!(refused.code, OWNER_STORE_INVALID);
    }

    #[test]
    fn a_malformed_hash_is_not_configured() {
        let project = scratch("project");
        let (home, _) = store(&project.0);
        write_fixture(&home.0.join(PASSWORD_FILE), "not-a-phc", 0o600);
        let store = Store::open_at(&home.0, &project.0).expect("store");
        let refused = store.read_password_hash().expect_err("bad phc");
        assert_eq!(refused.code, OWNER_POLICY_INVALID);
        assert!(!store.configured());
    }

    #[test]
    fn a_rollback_outcome_is_reported_by_status() {
        let project = scratch("project");
        let (home, _) = store(&project.0);
        write_fixture(&home.0.join(PASSWORD_FILE), fast_hash(PASSWORD), 0o600);
        let store = Store::open_at(&home.0, &project.0).expect("store");
        let mut policy = OwnerPolicy::lab_default();
        policy.mode = Mode::FullAuto;
        store.write_policy(&policy).expect("policy");
        store.set_last_outcome(Some("rollback")).expect("outcome");
        assert_eq!(store.status().state, "rollback");
    }

    #[test]
    fn base64_roundtrips_phc_fields() {
        let bytes = [0u8, 1, 2, 250, 251, 252, 253, 254, 255];
        assert_eq!(b64_decode(&b64_encode(&bytes)).expect("decode"), bytes);
    }
}
