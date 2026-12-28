//! The POSIX shell that product command strings run in, and the trusted Windows toolchain.
//!
//! The `bash` tool and the pilot command checks accept POSIX shell command strings. Unix has
//! `/bin/sh`; Windows has no POSIX shell of its own, so the supported prerequisite is Git for
//! Windows' `sh.exe` from a standard install root, the installer's trusted `InstallPath` metadata,
//! or the owner-configured `HARNESS_GIT_ROOT`.
//! The shell and the toolchain it resolves are part of the trusted environment: WSL, Cygwin, an
//! arbitrary `sh` from `PATH`, relative roots and a binary inside the workspace are deliberately
//! not accepted.
//!
//! A pilot command-check runs with `env_clear`. On Windows a Git-only `PATH` is not enough for a
//! plan that grades behaviour with `python3 -c` or `cargo`: the installed Python 3 and Cargo live
//! under standard absolute install roots, not on the inherited `PATH`. [`PosixShell::configure_cleared`]
//! gives the cleared child exactly those directories, plus `RUSTUP_HOME` and an isolated
//! `CARGO_HOME` inside the check root when Cargo was resolved, and nothing else. Missing runtimes are reported with the exact prerequisite
//! instead of turning into a silent RED.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The exact Windows prerequisite, shared by the resolver, doctor and the pilot failure record.
pub const WINDOWS_PREREQUISITE: &str = "Git for Windows is required for POSIX command strings: \
     set HARNESS_GIT_ROOT to the absolute Git for Windows root (the directory containing \
     bin\\sh.exe or usr\\bin\\sh.exe and cmd\\git.exe), or install Git for Windows under the \
     standard ProgramFiles/LOCALAPPDATA roots; WSL, Cygwin, relative paths and workspace \
     binaries are not accepted";

/// Owner configuration: an absolute Git for Windows root outside the working tree.
pub const GIT_ROOT_ENV: &str = "HARNESS_GIT_ROOT";

/// The exact Windows Python prerequisite for command checks that name `python`/`python3`.
pub const PYTHON_PREREQUISITE: &str = "Python 3 is required for pilot command checks that use \
     python/python3: install Python 3 from python.org or the Python launcher (checked under \
     %LOCALAPPDATA%\\Programs\\Python, %ProgramFiles%\\Python*, %SystemRoot%\\py.exe); \
     PATH and the workspace are not searched";

/// The exact Windows Cargo prerequisite for command checks that name `cargo`.
pub const CARGO_PREREQUISITE: &str = "Cargo is required for pilot command checks that use cargo: \
     install Rust with rustup (expected %USERPROFILE%\\.cargo\\bin\\cargo.exe); PATH and the \
     workspace are not searched";

/// A trusted executable found at a standard absolute path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedExecutable {
    program: PathBuf,
    command: String,
    /// The directory a cleared `PATH` should receive so the bare executable name works.
    search_directory: Option<PathBuf>,
}

impl TrustedExecutable {
    /// The absolute executable path.
    pub fn program(&self) -> &Path {
        &self.program
    }

    /// A POSIX-shell-safe command word, including any launcher arguments.
    pub fn command(&self) -> &str {
        &self.command
    }

    /// Whether a cleared `PATH` receives the executable's directory.
    pub fn is_on_path(&self) -> bool {
        self.search_directory.is_some()
    }

    #[cfg(any(windows, test))]
    fn absolute(program: PathBuf) -> TrustedExecutable {
        let name = executable_name(&program);
        let search_directory = program.parent().map(Path::to_path_buf);
        TrustedExecutable {
            program,
            command: name,
            search_directory,
        }
    }

    #[cfg(any(windows, test))]
    fn with_prefix(program: PathBuf, prefix: &str) -> TrustedExecutable {
        let name = executable_name(&program);
        let search_directory = program.parent().map(Path::to_path_buf);
        TrustedExecutable {
            program,
            command: format!("{name} {prefix}"),
            search_directory,
        }
    }
}

/// The bare command word for an executable found at a trusted absolute path. It is resolved
/// through the cleared `PATH` (or the bash tool's trusted prefix), never through the workspace or
/// the parent `PATH`; this keeps a confined bash call free of absolute-path tokens.
#[cfg(any(windows, test))]
fn executable_name(program: &Path) -> String {
    let text = program.to_string_lossy();
    let name = text.rsplit(['/', '\\']).next().unwrap_or_default();
    for suffix in [".exe", ".EXE"] {
        if let Some(stem) = name.strip_suffix(suffix) {
            return stem.to_string();
        }
    }
    name.to_string()
}

/// The trusted Windows toolchain a cleared pilot command-check may use.
#[cfg(windows)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct TrustedToolchain {
    dirs: Vec<PathBuf>,
    python: Option<TrustedExecutable>,
    cargo: Option<TrustedExecutable>,
    env: Vec<(String, PathBuf)>,
}

/// A resolved shell plus the environment a cleared child needs to run it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PosixShell {
    program: PathBuf,
    /// The trusted Git executable next to the shell, when the root provides one.
    git: Option<PathBuf>,
    path: String,
    /// On Windows `TEMP`/`TMP` are pointed inside the project root; Unix keeps its defaults.
    isolate_temp: bool,
    python: Option<TrustedExecutable>,
    cargo: Option<TrustedExecutable>,
    tool_env: Vec<(String, PathBuf)>,
}

impl PosixShell {
    /// The absolute shell binary. On Windows this is always a Git for Windows `sh.exe`.
    pub fn program(&self) -> &Path {
        &self.program
    }

    /// The trusted Git executable from the same Git for Windows root, if present.
    pub fn git(&self) -> Option<&Path> {
        self.git.as_deref()
    }

    /// The bounded `PATH` a child with `env_clear()` receives.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The trusted Python 3 resolved for a cleared Windows child, if installed.
    pub fn python(&self) -> Option<&TrustedExecutable> {
        self.python.as_ref()
    }

    /// The trusted Cargo resolved for a cleared Windows child, if installed.
    pub fn cargo(&self) -> Option<&TrustedExecutable> {
        self.cargo.as_ref()
    }

    /// Configure a child that must not inherit the parent environment.
    ///
    /// `HOME` and the working directory point at `root`; `PATH` is the bounded value above; no
    /// provider key or other parent variable survives. Windows additionally gets its temp
    /// directory inside the same root, and the resolved Rust homes needed by the Cargo shim. A
    /// missing runtime is not fabricated here: it is diagnosed by [`PYTHON_PREREQUISITE`] /
    /// [`CARGO_PREREQUISITE`] and the command's own failure.
    pub fn configure_cleared(&self, command: &mut Command, root: &Path) {
        command
            .env_clear()
            .env("PATH", &self.path)
            .env("HOME", root)
            .env("LC_ALL", "C");
        if self.isolate_temp {
            command
                .env("TMP", root)
                .env("TEMP", root)
                .env("TMPDIR", root);
            if let Some(system_root) = std::env::var_os("SystemRoot") {
                command.env("SystemRoot", system_root);
            }
            for (name, value) in &self.tool_env {
                command.env(name, value);
            }
            if self.cargo.is_some() {
                // Cargo's registry cache must not be the user's real CARGO_HOME: it can hold
                // registry credentials. With HOME inside the root, an isolated CARGO_HOME keeps
                // `cargo --version` working while the child sees no owner secrets.
                command.env("CARGO_HOME", root.join(".cargo"));
            }
        }
    }

    /// The trusted toolchain directories a normal shell tool should prepend to its inherited
    /// `PATH`. Unix returns `None`: its inherited `PATH` already is the environment.
    pub fn inherited_path_prefix(&self) -> Option<&str> {
        self.isolate_temp.then_some(self.path.as_str())
    }

    #[cfg(windows)]
    fn with_toolchain(mut self, toolchain: TrustedToolchain) -> PosixShell {
        for dir in toolchain.dirs {
            if dir.is_dir() && !self.path.split(';').any(|item| Path::new(item) == dir) {
                self.path.push(';');
                self.path.push_str(&dir.display().to_string());
            }
        }
        self.python = toolchain.python;
        self.cargo = toolchain.cargo;
        self.tool_env = toolchain.env;
        self
    }
}

#[cfg(any(windows, test))]
fn join_windows_path(dirs: &[PathBuf]) -> String {
    dirs.iter()
        .map(|dir| dir.display().to_string())
        .collect::<Vec<_>>()
        .join(";")
}

/// The trusted Python 3 that a cleared Windows child would receive, if installed.
#[cfg(windows)]
pub fn trusted_python() -> Option<TrustedExecutable> {
    toolchain().python.clone()
}

/// Unix keeps its inherited environment; there is no separate trusted toolchain to resolve.
#[cfg(not(windows))]
pub fn trusted_python() -> Option<TrustedExecutable> {
    None
}

/// The trusted Cargo that a cleared Windows child would receive, if installed.
#[cfg(windows)]
pub fn trusted_cargo() -> Option<TrustedExecutable> {
    toolchain().cargo.clone()
}

#[cfg(not(windows))]
pub fn trusted_cargo() -> Option<TrustedExecutable> {
    None
}

/// Resolve the platform shell.
///
/// Unix: `/bin/sh`. Windows: Git for Windows `sh.exe` under a standard install root plus the
/// trusted Python/Cargo toolchain. The error is the exact prerequisite a person can act on.
#[cfg(not(windows))]
pub fn find() -> Result<PosixShell, String> {
    let program = PathBuf::from("/bin/sh");
    if !program.is_file() {
        return Err("POSIX shell /bin/sh is missing from this system".to_string());
    }
    Ok(PosixShell {
        program,
        git: None,
        path: "/usr/local/bin:/usr/bin:/bin".to_string(),
        isolate_temp: false,
        python: None,
        cargo: None,
        tool_env: Vec::new(),
    })
}

#[cfg(windows)]
pub fn find() -> Result<PosixShell, String> {
    find_in_workspace(None)
}

/// Resolve for a known project root. A configured Git root must not be inside that working tree
/// (or contain it); `find()` additionally checks the current directory.
#[cfg(windows)]
pub fn find_for(workspace: &Path) -> Result<PosixShell, String> {
    find_in_workspace(Some(workspace))
}

#[cfg(windows)]
fn find_in_workspace(workspace: Option<&Path>) -> Result<PosixShell, String> {
    let roots = match configured_git_root(workspace)? {
        Some(root) => vec![root],
        None => {
            let trees = working_trees(workspace);
            trusted_git_roots()
                .into_iter()
                .filter(|root| !root_overlaps(root, &trees))
                .collect()
        }
    };
    let program = find_git_shell(&roots)?;
    Ok(from_git_shell(program)?.with_toolchain(toolchain().clone()))
}

/// Canonical working trees a resolver call must stay outside of: the process cwd and the caller's
/// project root, when available.
#[cfg(windows)]
fn working_trees(workspace: Option<&Path>) -> Vec<PathBuf> {
    let mut trees = Vec::new();
    if let Ok(cwd) = std::env::current_dir()
        && let Ok(cwd) = std::fs::canonicalize(cwd)
    {
        trees.push(cwd);
    }
    if let Some(workspace) = workspace
        && let Ok(workspace) = std::fs::canonicalize(workspace)
    {
        trees.push(workspace);
    }
    trees
}

#[cfg(windows)]
fn root_overlaps(root: &Path, trees: &[PathBuf]) -> bool {
    let Ok(canonical) = std::fs::canonicalize(root) else {
        return false;
    };
    trees.iter().any(|tree| workspace_overlap(&canonical, tree))
}

#[cfg(not(windows))]
pub fn find_for(_workspace: &Path) -> Result<PosixShell, String> {
    find()
}

/// Whether a canonical root overlaps a working tree: it is the tree, nested in it, or contains
/// it. A drive root is not treated as a working tree just because every path starts with it.
#[cfg(any(windows, test))]
fn workspace_overlap(root: &Path, workspace: &Path) -> bool {
    root == workspace
        || (workspace.parent().is_some()
            && (root.starts_with(workspace) || workspace.starts_with(root)))
}

/// Validate the layout of an existing Git for Windows root.
///
/// Platform-neutral so it can be tested on any host. A root must be absolute and carry both the
/// POSIX shell (`bin\sh.exe` or `usr\bin\sh.exe`) and a Git for Windows marker (`cmd\git.exe`,
/// `mingw64\bin\git.exe` or `git-bash.exe`). A folder with only a fake `sh.exe` is not a Git
/// installation.
pub fn validate_git_root(root: &Path) -> Result<PathBuf, String> {
    if !root.is_absolute() {
        return Err(format!(
            "{WINDOWS_PREREQUISITE}: Git root {} is not absolute",
            root.display()
        ));
    }
    let shell = ["bin/sh.exe", "usr/bin/sh.exe"]
        .iter()
        .map(|relative| root.join(relative))
        .find(|candidate| candidate.is_file());
    if shell.is_none() {
        return Err(format!(
            "{WINDOWS_PREREQUISITE}: {} has no bin\\sh.exe or usr\\bin\\sh.exe",
            root.display()
        ));
    }
    let marker = ["cmd/git.exe", "mingw64/bin/git.exe", "git-bash.exe"]
        .iter()
        .map(|relative| root.join(relative))
        .find(|candidate| candidate.is_file());
    if marker.is_none() {
        return Err(format!(
            "{WINDOWS_PREREQUISITE}: {} has sh.exe but no cmd\\git.exe, mingw64\\bin\\git.exe \
             or git-bash.exe; it is not a Git for Windows root",
            root.display()
        ));
    }
    Ok(root.to_path_buf())
}

/// Locate Git for Windows `sh.exe` under explicit, trusted install roots.
///
/// This function is platform-neutral so it can be tested on any host. It never consults `PATH`,
/// the workspace or WSL: only the roots the caller names are searched, and each must pass
/// [`validate_git_root`].
pub fn find_git_shell(roots: &[PathBuf]) -> Result<PathBuf, String> {
    let mut checked = Vec::new();
    let mut reasons = Vec::new();
    for root in roots.iter().filter(|root| root.is_absolute()) {
        checked.push(root.display().to_string());
        if let Err(err) = validate_git_root(root) {
            reasons.push(err);
            continue;
        }
        for relative in ["bin/sh.exe", "usr/bin/sh.exe"] {
            let candidate = root.join(relative);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    let detail = if reasons.is_empty() {
        String::new()
    } else {
        format!("; {}", reasons.join("; "))
    };
    Err(format!(
        "{WINDOWS_PREREQUISITE}. Checked: {}{detail}",
        checked.join(", ")
    ))
}

/// Build the shell from an already located Git `sh.exe` and derive its minimal Git `PATH`.
#[cfg(any(windows, test))]
fn from_git_shell(program: PathBuf) -> Result<PosixShell, String> {
    let root = git_root(&program).ok_or_else(|| {
        format!(
            "{WINDOWS_PREREQUISITE}: unexpected shell layout {}",
            program.display()
        )
    })?;
    validate_git_root(&root)?;
    let canonical_root = std::fs::canonicalize(&root).map_err(|err| {
        format!(
            "{WINDOWS_PREREQUISITE}: cannot resolve Git root {}: {err}",
            root.display()
        )
    })?;
    let canonical_program = std::fs::canonicalize(&program).map_err(|err| {
        format!(
            "{WINDOWS_PREREQUISITE}: cannot resolve shell {}: {err}",
            program.display()
        )
    })?;
    if !canonical_program.starts_with(&canonical_root) {
        return Err(format!(
            "{WINDOWS_PREREQUISITE}: shell {} resolves outside the Git root {}",
            canonical_program.display(),
            canonical_root.display()
        ));
    }
    let mut dirs = vec![
        root.join("usr/bin"),
        root.join("bin"),
        root.join("mingw64/bin"),
    ];
    dirs.retain(|dir| dir.is_dir());
    if dirs.is_empty() {
        return Err(format!(
            "{WINDOWS_PREREQUISITE}: no toolchain directory next to {}",
            program.display()
        ));
    }
    let path = join_windows_path(&dirs);
    let git = find_git_program(&root);
    Ok(PosixShell {
        program,
        git,
        path,
        isolate_temp: true,
        python: None,
        cargo: None,
        tool_env: Vec::new(),
    })
}

/// `<root>\bin\sh.exe` -> `<root>` and `<root>\usr\bin\sh.exe` -> `<root>`.
#[cfg(any(windows, test))]
fn git_root(program: &Path) -> Option<PathBuf> {
    let bin = program.parent()?;
    if bin.file_name()? != "bin" {
        return None;
    }
    let parent = bin.parent()?;
    if parent.file_name()? == "usr" {
        return parent.parent().map(Path::to_path_buf);
    }
    Some(parent.to_path_buf())
}

/// The Git executable in a validated Git for Windows root.
#[cfg(any(windows, test))]
fn find_git_program(root: &Path) -> Option<PathBuf> {
    ["cmd/git.exe", "mingw64/bin/git.exe", "bin/git.exe"]
        .iter()
        .map(|relative| root.join(relative))
        .find(|candidate| candidate.is_file())
}

/// Standard Git for Windows install locations. Only OS-provided roots are considered; the current
/// directory and `PATH` are not.
#[cfg(windows)]
fn trusted_git_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for variable in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
        if let Some(base) = std::env::var_os(variable) {
            roots.push(PathBuf::from(base).join("Git"));
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        roots.push(PathBuf::from(local).join("Programs").join("Git"));
    }
    if let Some(drive) = std::env::var_os("SystemDrive") {
        roots.push(PathBuf::from(drive).join("Program Files").join("Git"));
    }
    let registry = registry_git_root();
    if let Some(installed) = &registry {
        roots.push(installed.clone());
    }
    roots.sort();
    roots.dedup();
    // Keep candidates even when the directory is absent: the error then lists the paths that
    // were actually checked instead of an empty "Checked:" line.
    roots
}

/// Trusted installation metadata written by the Git for Windows installer. The registry value is
/// read through the system `reg.exe` with a minimal environment; no PATH lookup is involved.
#[cfg(windows)]
fn registry_git_root() -> Option<PathBuf> {
    let system = std::env::var_os("SystemRoot")?;
    let reg = PathBuf::from(system).join("System32").join("reg.exe");
    for key in [
        "HKLM\\SOFTWARE\\GitForWindows",
        "HKCU\\SOFTWARE\\GitForWindows",
        "HKLM\\SOFTWARE\\WOW6432Node\\GitForWindows",
    ] {
        let mut command = Command::new(&reg);
        probe_environment(&mut command);
        let output = command.args(["query", key, "/v", "InstallPath"]).output();
        let Ok(output) = output else { continue };
        if !output.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        for line in text.lines() {
            let Some((_, value)) = line.split_once("REG_SZ") else {
                continue;
            };
            let value = value.trim().trim_matches('"');
            if value.is_empty() {
                continue;
            }
            let path = PathBuf::from(value);
            if drive_absolute(&path) {
                return Some(path);
            }
        }
    }
    None
}

/// The owner-configured Git root, if any. It must be an absolute local drive path, carry a real
/// Git for Windows layout, stay outside the working tree and keep its shell inside the root.
#[cfg(windows)]
fn configured_git_root(workspace: Option<&Path>) -> Result<Option<PathBuf>, String> {
    let Some(value) = std::env::var_os(GIT_ROOT_ENV) else {
        return Ok(None);
    };
    if value.is_empty() {
        return Err(format!("{GIT_ROOT_ENV} is set but empty"));
    }
    let text = value.to_string_lossy();
    let trimmed = text.trim().trim_matches('"');
    if trimmed.is_empty() {
        return Err(format!("{GIT_ROOT_ENV} is set but empty"));
    }
    let root = PathBuf::from(trimmed);
    if !drive_absolute(&root) {
        return Err(format!(
            "{GIT_ROOT_ENV} must be an absolute local drive path (not UNC/WSL/relative): {}",
            root.display()
        ));
    }
    let validated = validate_git_root(&root)
        .map_err(|err| format!("{GIT_ROOT_ENV}={}: {err}", root.display()))?;
    let canonical = std::fs::canonicalize(&validated)
        .map_err(|err| format!("{GIT_ROOT_ENV}={}: {err}", validated.display()))?;
    for tree in working_trees(workspace) {
        if workspace_overlap(&canonical, &tree) {
            return Err(format!(
                "{GIT_ROOT_ENV}={} overlaps the working tree ({}): a workspace copy is not a \
                 trusted Git root",
                validated.display(),
                tree.display()
            ));
        }
    }
    let shell = find_git_shell(std::slice::from_ref(&validated))?;
    let canonical_shell = std::fs::canonicalize(&shell).map_err(|err| {
        format!(
            "{GIT_ROOT_ENV}={}: cannot resolve shell {}: {err}",
            root.display(),
            shell.display()
        )
    })?;
    if !canonical_shell.starts_with(&canonical) {
        return Err(format!(
            "{GIT_ROOT_ENV}={}: shell {} resolves outside the Git root",
            root.display(),
            canonical_shell.display()
        ));
    }
    // Return the owner's normal drive path, not the `\\?\` canonical spelling: its directories go
    // into PATH and must remain usable by the child's command search.
    Ok(Some(validated))
}

#[cfg(windows)]
fn drive_absolute(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    path.is_absolute()
        && matches!(
            path.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        )
}

#[cfg(windows)]
fn toolchain() -> &'static TrustedToolchain {
    static TOOLCHAIN: std::sync::OnceLock<TrustedToolchain> = std::sync::OnceLock::new();
    TOOLCHAIN.get_or_init(find_toolchain)
}

#[cfg(windows)]
fn find_toolchain() -> TrustedToolchain {
    let python = find_python3();
    let cargo = find_cargo();
    let mut dirs = Vec::new();
    if let Some(python) = &python
        && let Some(parent) = &python.search_directory
    {
        dirs.push(parent.clone());
    }
    if let Some(cargo) = &cargo
        && let Some(parent) = &cargo.search_directory
    {
        dirs.push(parent.clone());
    }
    let mut env = Vec::new();
    if cargo.is_some()
        && let Some(rustup) = env_home("RUSTUP_HOME", ".rustup")
        && rustup.is_dir()
    {
        // The toolchain lives here; registry credentials in the user's CARGO_HOME do not.
        env.push(("RUSTUP_HOME".to_string(), rustup));
    }
    TrustedToolchain {
        dirs,
        python,
        cargo,
        env,
    }
}

#[cfg(windows)]
fn env_home(variable: &str, default: &str) -> Option<PathBuf> {
    std::env::var_os(variable).map(PathBuf::from).or_else(|| {
        std::env::var_os("USERPROFILE").map(|profile| PathBuf::from(profile).join(default))
    })
}

/// Resolve Python 3 and verify it actually runs. Only standard install roots are enumerated; a
/// `python.exe`/`python3.exe` inside the workspace or on `PATH` cannot qualify.
#[cfg(windows)]
fn find_python3() -> Option<TrustedExecutable> {
    for candidate in python_candidates_in(&python_install_roots()) {
        if python3_works(&candidate, &[]) {
            return Some(TrustedExecutable::absolute(candidate));
        }
    }
    for launcher in py_launchers() {
        if python3_works(&launcher, &["-3"]) {
            if let Some(actual) = python_from_launcher(&launcher) {
                return Some(TrustedExecutable::absolute(actual));
            }
            return Some(TrustedExecutable::with_prefix(launcher, "-3"));
        }
    }
    None
}

/// Ask the trusted Python launcher which interpreter it selects. The result is used only when it
/// is an absolute existing file outside the working tree; the directory then joins the trusted
/// `PATH` and the command is the bare executable name (no absolute token in a confined bash call).
#[cfg(windows)]
fn python_from_launcher(launcher: &Path) -> Option<PathBuf> {
    let mut command = Command::new(launcher);
    probe_environment(&mut command);
    command.args(["-3", "-c", "import sys; print(sys.executable)"]);
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text.lines().next()?.trim();
    if line.is_empty() {
        return None;
    }
    let path = PathBuf::from(line);
    if !path.is_absolute() || !path.is_file() {
        return None;
    }
    if let Ok(cwd) = std::env::current_dir()
        && let Ok(cwd) = std::fs::canonicalize(cwd)
        && let Ok(real) = std::fs::canonicalize(&path)
        && real.starts_with(&cwd)
    {
        return None;
    }
    Some(path)
}

#[cfg(windows)]
fn python_install_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        roots.push(PathBuf::from(local).join("Programs").join("Python"));
    }
    for variable in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
        if let Some(base) = std::env::var_os(variable) {
            roots.push(PathBuf::from(base));
        }
    }
    roots.retain(|root| root.is_absolute() && root.is_dir());
    roots.sort();
    roots.dedup();
    roots
}

/// Enumerate `Python*` install directories under the given parents. Platform-neutral so a host
/// without a Windows Python can still test the layout.
#[cfg(any(windows, test))]
fn python_candidates_in(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for root in roots.iter().filter(|root| root.is_absolute()) {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        let mut installs: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.is_dir())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.to_ascii_lowercase().starts_with("python"))
            })
            .collect();
        installs.sort();
        for install in installs {
            for executable in ["python3.exe", "python.exe"] {
                let candidate = install.join(executable);
                if candidate.is_file() && !out.contains(&candidate) {
                    out.push(candidate);
                }
            }
        }
    }
    out
}

#[cfg(windows)]
fn py_launchers() -> Vec<PathBuf> {
    let mut launchers = Vec::new();
    if let Some(system) = std::env::var_os("SystemRoot") {
        launchers.push(PathBuf::from(system).join("py.exe"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        launchers.push(
            PathBuf::from(local)
                .join("Programs")
                .join("Python")
                .join("Launcher")
                .join("py.exe"),
        );
    }
    for variable in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
        if let Some(base) = std::env::var_os(variable) {
            launchers.push(PathBuf::from(base).join("Python Launcher").join("py.exe"));
        }
    }
    launchers.retain(|path| path.is_absolute() && path.is_file());
    launchers.sort();
    launchers.dedup();
    launchers
}

#[cfg(windows)]
fn python3_works(program: &Path, prefix: &[&str]) -> bool {
    let mut command = Command::new(program);
    probe_environment(&mut command);
    command.args(prefix).args([
        "-c",
        "import sys; raise SystemExit(0 if sys.version_info[0] == 3 else 1)",
    ]);
    command.output().is_ok_and(|output| output.status.success())
}

/// A probe must not hand the parent's provider key to the toolchain it is checking.
#[cfg(windows)]
fn probe_environment(command: &mut Command) {
    command.env_clear();
    if let Some(system_root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", system_root);
    }
}

#[cfg(windows)]
fn find_cargo() -> Option<TrustedExecutable> {
    let home = env_home("CARGO_HOME", ".cargo")?;
    if !home.is_absolute() {
        return None;
    }
    let cargo = home.join("bin").join("cargo.exe");
    if !cargo.is_file() {
        return None;
    }
    let mut command = Command::new(&cargo);
    probe_environment(&mut command);
    if let Some(rustup) = env_home("RUSTUP_HOME", ".rustup")
        && rustup.is_absolute()
        && rustup.is_dir()
    {
        command.env("RUSTUP_HOME", rustup);
    }
    command.env("CARGO_HOME", &home);
    let works = command
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success());
    works.then(|| TrustedExecutable::absolute(cargo))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch(name: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|since| since.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "harness2-shell-{name}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("scratch");
        root
    }

    #[cfg(not(windows))]
    #[test]
    fn unix_uses_bin_sh_and_the_fixed_path() {
        let shell = find().expect("/bin/sh exists on this host");
        assert_eq!(shell.program(), Path::new("/bin/sh"));
        assert_eq!(shell.path(), "/usr/local/bin:/usr/bin:/bin");
        assert!(shell.inherited_path_prefix().is_none());
        assert!(shell.python().is_none());
    }

    fn git_marker(root: &Path) {
        std::fs::create_dir_all(root.join("cmd")).expect("cmd");
        std::fs::write(root.join("cmd/git.exe"), b"").expect("git marker");
    }

    #[test]
    fn git_shell_prefers_bin_then_usr_bin() {
        let root = scratch("layout");
        git_marker(&root);
        std::fs::create_dir_all(root.join("usr/bin")).expect("usr/bin");
        std::fs::write(root.join("usr/bin/sh.exe"), b"").expect("usr sh");
        assert_eq!(
            find_git_shell(std::slice::from_ref(&root)).expect("usr layout"),
            root.join("usr/bin/sh.exe")
        );
        std::fs::create_dir_all(root.join("bin")).expect("bin");
        std::fs::write(root.join("bin/sh.exe"), b"").expect("bin sh");
        assert_eq!(
            find_git_shell(std::slice::from_ref(&root)).expect("bin layout"),
            root.join("bin/sh.exe")
        );
    }

    #[test]
    fn a_missing_git_shell_names_the_prerequisite() {
        let root = scratch("missing");
        let error = find_git_shell(&[root]).expect_err("no shell installed");
        assert!(error.contains(WINDOWS_PREREQUISITE), "{error}");
        assert!(error.contains("Checked:"), "{error}");
    }

    #[test]
    fn path_and_the_workspace_are_never_searched() {
        let workspace = scratch("workspace");
        std::fs::write(workspace.join("sh.exe"), b"").expect("workspace sh");
        let roots = scratch("roots");
        assert!(find_git_shell(&[roots]).is_err());
    }

    #[test]
    fn the_cleared_path_is_the_git_toolchain_only() {
        let root = scratch("toolchain");
        git_marker(&root);
        std::fs::create_dir_all(root.join("usr/bin")).expect("usr/bin");
        std::fs::create_dir_all(root.join("mingw64/bin")).expect("mingw64/bin");
        std::fs::write(root.join("usr/bin/sh.exe"), b"").expect("sh");
        let shell = from_git_shell(root.join("usr/bin/sh.exe")).expect("git shell");
        assert!(
            shell
                .path()
                .contains(&root.join("usr/bin").display().to_string())
        );
        assert!(
            shell
                .path()
                .contains(&root.join("mingw64/bin").display().to_string())
        );
        assert!(
            !shell
                .path()
                .contains(&root.join("bin").display().to_string())
        );
        assert!(shell.inherited_path_prefix().is_some());
    }

    #[test]
    fn python_layout_is_enumerated_from_explicit_roots_only() {
        let program_files = scratch("python-roots");
        let install = program_files.join("Python312");
        std::fs::create_dir_all(&install).expect("python dir");
        std::fs::write(install.join("python.exe"), b"").expect("python");
        let elsewhere = scratch("python-elsewhere");
        std::fs::create_dir_all(&elsewhere).expect("elsewhere");
        std::fs::write(elsewhere.join("python.exe"), b"").expect("workspace python");
        let candidates = python_candidates_in(&[program_files]);
        assert_eq!(candidates, vec![install.join("python.exe")]);
    }

    #[test]
    fn a_relative_workspace_root_is_not_a_python_install_root() {
        let workspace = scratch("python-workspace");
        let install = workspace.join("Python312");
        std::fs::create_dir_all(&install).expect("workspace python");
        std::fs::write(install.join("python.exe"), b"").expect("python");
        assert!(
            python_candidates_in(&[PathBuf::from(".")]).is_empty(),
            "a relative root could point at the workspace and must not be searched"
        );
    }

    #[test]
    fn python3_wins_when_both_spellings_are_installed() {
        let root = scratch("python-spelling");
        let install = root.join("Python313");
        std::fs::create_dir_all(&install).expect("python dir");
        std::fs::write(install.join("python.exe"), b"").expect("python");
        std::fs::write(install.join("python3.exe"), b"").expect("python3");
        assert_eq!(
            python_candidates_in(&[root]),
            vec![install.join("python3.exe"), install.join("python.exe")]
        );
    }

    #[test]
    fn a_git_root_with_a_fake_sh_only_is_not_trusted() {
        let root = scratch("fake-sh");
        std::fs::create_dir_all(root.join("bin")).expect("bin");
        std::fs::write(root.join("bin/sh.exe"), b"").expect("fake sh");
        assert!(validate_git_root(&root).is_err());
        assert!(find_git_shell(std::slice::from_ref(&root)).is_err());
        assert!(from_git_shell(root.join("bin/sh.exe")).is_err());
    }

    #[test]
    fn a_git_root_with_spaces_supports_the_shell_and_its_path() {
        let base = scratch("git-spaces");
        let root = base.join("Git For Windows");
        git_marker(&root);
        std::fs::create_dir_all(root.join("bin")).expect("bin");
        std::fs::write(root.join("bin/sh.exe"), b"").expect("sh");
        let shell = from_git_shell(root.join("bin/sh.exe")).expect("spaced git root");
        assert_eq!(shell.program(), root.join("bin/sh.exe"));
        assert!(shell.path().contains(&root.display().to_string()));
        assert_eq!(validate_git_root(&root).expect("valid git root"), root);
    }

    #[cfg(unix)]
    #[test]
    fn a_shell_link_that_escapes_the_git_root_is_rejected() {
        let root = scratch("link-root");
        git_marker(&root);
        std::fs::create_dir_all(root.join("bin")).expect("bin");
        let outside = scratch("link-outside").join("sh.exe");
        std::fs::write(&outside, b"").expect("outside shell");
        std::os::unix::fs::symlink(&outside, root.join("bin/sh.exe")).expect("symlink");
        let error = from_git_shell(root.join("bin/sh.exe")).expect_err("escaping link");
        assert!(error.contains("outside the Git root"), "{error}");
    }

    #[test]
    fn a_root_overlapping_the_workspace_is_not_trusted() {
        let workspace = scratch("workspace-git");
        let nested = workspace.join("tools/Git");
        assert!(workspace_overlap(&nested, &workspace));
        assert!(workspace_overlap(&workspace, &workspace));
        let outside = scratch("outside-git");
        assert!(!workspace_overlap(&outside, &workspace));
        let parent = scratch("workspace-parent");
        let child = parent.join("project");
        std::fs::create_dir_all(&child).expect("project");
        assert!(workspace_overlap(&parent, &child));
    }

    #[test]
    fn trusted_executables_use_bare_names_from_the_trusted_path() {
        let executable = TrustedExecutable::with_prefix(PathBuf::from("C:\\Windows\\py.exe"), "-3");
        assert_eq!(executable.command(), "py -3");
        assert!(executable.is_on_path());
        let python = TrustedExecutable::absolute(PathBuf::from(
            "C:\\Program Files\\Python\\Python312\\python3.exe",
        ));
        assert_eq!(python.command(), "python3");
        assert!(python.is_on_path());
    }
}
