//! `harness doctor`: a deterministic local check of the checkout before the first request.
//!
//! It reads the root, the tree and the environment and writes nothing: no session, no model, no
//! network, no files. The checks and the contract behind them are described in `architecture.md`;
//! this file only carries them out.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::assemble::assemble;
use crate::manifest::{HARNESS_DIR, MANIFEST_FILE, Manifest};
use crate::permissions::{PERMISSIONS_FILE, Permissions};
use crate::provider;
use crate::tree::Tree;
use crate::validate::validate;

/// How one check ended. Ordered from best to worst, so a report can take the maximum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    Pass,
    Warn,
    Fail,
}

impl Status {
    /// The word that goes into the human report and into JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Pass => "PASS",
            Status::Warn => "WARN",
            Status::Fail => "FAIL",
        }
    }
}

/// One named result: a stable machine-readable `code` and a human sentence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub code: &'static str,
    pub status: Status,
    pub message: String,
}

impl Check {
    fn new(code: &'static str, status: Status, message: impl Into<String>) -> Check {
        Check {
            code,
            status,
            message: message.into(),
        }
    }
}

/// Everything one `harness doctor` run found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub root: PathBuf,
    pub checks: Vec<Check>,
}

impl Report {
    /// The worst status of any check; a report with no checks is a pass.
    pub fn overall(&self) -> Status {
        self.checks
            .iter()
            .map(|check| check.status)
            .max()
            .unwrap_or(Status::Pass)
    }

    /// The CLI contract: only a FAIL makes the command fail.
    pub fn exit_code(&self) -> u8 {
        if self.overall() == Status::Fail { 1 } else { 0 }
    }

    /// How many checks ended with each status.
    pub fn counts(&self) -> (usize, usize, usize) {
        let mut pass = 0;
        let mut warn = 0;
        let mut fail = 0;
        for check in &self.checks {
            match check.status {
                Status::Pass => pass += 1,
                Status::Warn => warn += 1,
                Status::Fail => fail += 1,
            }
        }
        (pass, warn, fail)
    }

    /// The short human-readable report: every check, then the overall verdict.
    pub fn text(&self) -> String {
        let mut out = format!("harness doctor — {}\n\n", self.root.display());
        for check in &self.checks {
            out.push_str(&format!(
                "  {}  [{}] {}\n",
                check.status.as_str(),
                check.code,
                check.message
            ));
        }
        let (pass, warn, fail) = self.counts();
        out.push_str(&format!(
            "\nИтог: {} — {pass} PASS, {warn} WARN, {fail} FAIL\n",
            self.overall().as_str()
        ));
        out
    }

    /// The machine-readable report: `overall` plus every check with `code`, `status` and `message`.
    pub fn json(&self) -> serde_json::Value {
        let checks: Vec<serde_json::Value> = self
            .checks
            .iter()
            .map(|check| {
                serde_json::json!({
                    "code": check.code,
                    "status": check.status.as_str(),
                    "message": check.message,
                })
            })
            .collect();
        let (pass, warn, fail) = self.counts();
        serde_json::json!({
            "root": self.root.display().to_string(),
            "overall": self.overall().as_str(),
            "checks": checks,
            "summary": { "pass": pass, "warn": warn, "fail": fail },
        })
    }
}

/// Run every check against `root`, in a fixed order and without an early return: seeing all the
/// problems at once is the point of the command.
pub fn run(root: &Path) -> Report {
    let mut checks = Vec::new();

    let root_ok = root.is_dir();
    checks.push(Check::new(
        "root",
        if root_ok { Status::Pass } else { Status::Fail },
        if root_ok {
            format!("корень проекта: {}", root.display())
        } else {
            format!(
                "корень проекта не найден или не каталог: {}",
                root.display()
            )
        },
    ));

    let harness_root = root.join(HARNESS_DIR);
    let harness_ok = harness_root.is_dir();
    checks.push(Check::new(
        "harness_dir",
        if harness_ok {
            Status::Pass
        } else {
            Status::Fail
        },
        if harness_ok {
            format!("{HARNESS_DIR}/ найден")
        } else {
            format!("{HARNESS_DIR}/ не найден в {}", root.display())
        },
    ));

    let manifest = if harness_ok {
        match Manifest::load(&harness_root) {
            Ok(loaded) => {
                checks.push(Check::new(
                    "manifest",
                    Status::Pass,
                    format!("{HARNESS_DIR}/{MANIFEST_FILE} разобран"),
                ));
                Some(loaded)
            }
            Err(err) => {
                checks.push(Check::new(
                    "manifest",
                    Status::Fail,
                    format!("{HARNESS_DIR}/{MANIFEST_FILE} не разобран: {err}"),
                ));
                None
            }
        }
    } else {
        None
    };

    let tree = if harness_ok {
        match Tree::load(&harness_root) {
            Ok(loaded) => {
                checks.push(Check::new(
                    "tree",
                    Status::Pass,
                    format!("дерево прочитано: {} файл(ов)", loaded.len()),
                ));
                Some(loaded)
            }
            Err(err) => {
                checks.push(Check::new(
                    "tree",
                    Status::Fail,
                    format!("дерево не прочитано: {err}"),
                ));
                None
            }
        }
    } else {
        None
    };

    if let (Some(manifest), Some(tree)) = (&manifest, &tree) {
        let instructions = root.join(&manifest.project_instructions);
        let present = instructions.is_file();
        checks.push(Check::new(
            "project_instructions",
            if present { Status::Pass } else { Status::Warn },
            if present {
                format!("{} найден", manifest.project_instructions)
            } else {
                format!(
                    "{} не найден — проект останется без своих правил",
                    manifest.project_instructions
                )
            },
        ));

        let project_instructions = std::fs::read_to_string(&instructions).unwrap_or_default();
        let assembled = assemble(tree, manifest, &project_instructions);
        checks.push(Check::new(
            "always_on",
            Status::Pass,
            format!(
                "always-on собран: {} байт (бюджет {})",
                assembled.len(),
                manifest.always_on_max
            ),
        ));

        let issues = validate(tree, manifest, &assembled);
        if issues.is_empty() {
            checks.push(Check::new(
                "validate",
                Status::Pass,
                "проверка дерева: проблем нет",
            ));
        } else {
            for issue in issues {
                checks.push(Check::new("validate", Status::Fail, format!("{issue}")));
            }
        }
    }

    if harness_ok {
        let present = harness_root.join(PERMISSIONS_FILE).is_file();
        match Permissions::load(&harness_root) {
            Ok(_) if present => checks.push(Check::new(
                "permissions",
                Status::Pass,
                format!("{HARNESS_DIR}/{PERMISSIONS_FILE} прочитан"),
            )),
            Ok(_) => checks.push(Check::new(
                "permissions",
                Status::Pass,
                "правила прав не заданы — всё, что не разрешено явно, спрашивается",
            )),
            Err(err) => checks.push(Check::new(
                "permissions",
                Status::Fail,
                format!("{HARNESS_DIR}/{PERMISSIONS_FILE} не разобран: {err}"),
            )),
        }
    }

    checks.push(git_check(root));
    checks.push(shell_check(root));
    #[cfg(windows)]
    checks.extend(toolchain_checks());
    checks.extend(provider_checks(manifest.as_ref()));

    Report {
        root: root.to_path_buf(),
        checks,
    }
}

/// Git is how a turn gets undone with history; without it undo falls back to copying the tree, so
/// a missing binary is a warning, not a broken checkout.
fn git_check(root: &Path) -> Check {
    let trusted = crate::shell::find_for(root)
        .ok()
        .and_then(|shell| shell.git().map(Path::to_path_buf));
    let (mut command, source) = match trusted {
        Some(git) => {
            let source = git.display().to_string();
            (Command::new(git), Some(source))
        }
        None => (Command::new("git"), None),
    };
    match command.arg("--version").output() {
        Ok(output) if output.status.success() => {
            let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let version = version.strip_prefix("git version ").unwrap_or(&version);
            let suffix = source
                .map(|source| format!(" ({source})"))
                .unwrap_or_default();
            Check::new(
                "env.git",
                Status::Pass,
                format!("git доступен: {version}{suffix}"),
            )
        }
        Ok(output) => Check::new(
            "env.git",
            Status::Warn,
            format!(
                "git ответил ошибкой ({}) — откат хода будет работать без истории",
                output.status
            ),
        ),
        Err(err) => Check::new(
            "env.git",
            Status::Warn,
            format!("git не найден ({err}) — откат хода будет работать без истории"),
        ),
    }
}

/// `sh` is what the `bash` tool and the pilot command checks run; without it the other tools
/// still work. Windows resolves Git for Windows' `sh.exe` explicitly, so a shell that is merely
/// absent from `PATH` is still reported as available.
fn shell_check(root: &Path) -> Check {
    let shell = match crate::shell::find_for(root) {
        Ok(shell) => shell,
        Err(err) => {
            return Check::new(
                "env.sh",
                Status::Warn,
                format!(
                    "sh не найден: {err} — инструмент bash и pilot command-check не смогут \
                     запускать команды"
                ),
            );
        }
    };
    match Command::new(shell.program())
        .arg("-c")
        .arg("exit 0")
        .status()
    {
        Ok(status) if status.success() => Check::new(
            "env.sh",
            Status::Pass,
            format!("sh доступен: {}", shell.program().display()),
        ),
        Ok(status) => Check::new(
            "env.sh",
            Status::Warn,
            format!(
                "sh {} ответил ошибкой ({status}) — инструмент bash и pilot command-check не \
                 смогут запускать команды",
                shell.program().display()
            ),
        ),
        Err(err) => Check::new(
            "env.sh",
            Status::Warn,
            format!(
                "sh {} не запускается ({err}) — инструмент bash и pilot command-check не смогут \
                 запускать команды",
                shell.program().display()
            ),
        ),
    }
}

/// Windows command checks run POSIX scripts that may name Python or Cargo. The cleared child gets
/// only the trusted toolchain resolved by `shell`; a missing runtime is a warning with the exact
/// prerequisite, never a silent red.
#[cfg(windows)]
fn toolchain_checks() -> Vec<Check> {
    let python = match crate::shell::trusted_python() {
        Some(python) => Check::new(
            "env.python",
            Status::Pass,
            format!("Python 3 доступен: {}", python.program().display()),
        ),
        None => Check::new(
            "env.python",
            Status::Warn,
            format!(
                "Python 3 не найден — pilot command-check с python/python3 упадёт: {}",
                crate::shell::PYTHON_PREREQUISITE
            ),
        ),
    };
    let cargo = match crate::shell::trusted_cargo() {
        Some(cargo) => Check::new(
            "env.cargo",
            Status::Pass,
            format!("Cargo доступен: {}", cargo.program().display()),
        ),
        None => Check::new(
            "env.cargo",
            Status::Warn,
            format!(
                "Cargo не найден — pilot command-check с cargo упадёт: {}",
                crate::shell::CARGO_PREREQUISITE
            ),
        ),
    };
    vec![python, cargo]
}

/// What the provider needs: an address, a model name and the *presence* of the key variable.
/// Only the presence is checked; the value is never used or printed.
fn provider_checks(manifest: Option<&Manifest>) -> Vec<Check> {
    let config = manifest
        .and_then(|manifest| manifest.provider.clone())
        .unwrap_or_default();
    let key_env = config
        .api_key_env
        .clone()
        .unwrap_or_else(|| provider::API_KEY_ENV.to_string());
    let key_hint = if key_env.trim().is_empty() {
        provider::API_KEY_ENV
    } else {
        key_env.as_str()
    };
    let mut checks = Vec::new();

    let base_url = non_empty(config.base_url).or_else(|| env_non_empty(provider::BASE_URL_ENV));
    checks.push(match base_url {
        Some(url) if has_embedded_credentials(&url) => Check::new(
            "provider.base_url",
            Status::Warn,
            format!(
                "адрес провайдера содержит встроенные учётные данные — они не печатаются; ключ должен приходить из {key_hint}"
            ),
        ),
        Some(_) => Check::new(
            "provider.base_url",
            Status::Pass,
            "адрес провайдера задан (значение не печатается)",
        ),
        None => Check::new(
            "provider.base_url",
            Status::Warn,
            format!(
                "адрес провайдера не задан — нужен {} или provider.base_url в манифесте",
                provider::BASE_URL_ENV
            ),
        ),
    });

    let model = non_empty(config.model).or_else(|| env_non_empty(provider::MODEL_ENV));
    checks.push(match model {
        Some(name) => Check::new("provider.model", Status::Pass, format!("модель: {name}")),
        None => Check::new(
            "provider.model",
            Status::Warn,
            format!(
                "имя модели не задано — нужен {} или provider.model в манифесте",
                provider::MODEL_ENV
            ),
        ),
    });

    if key_env.trim().is_empty() {
        checks.push(Check::new(
            "provider.api_key",
            Status::Warn,
            "provider.api_key_env пуст — переменная с ключом не определена",
        ));
    } else {
        let present = std::env::var_os(&key_env).is_some_and(|value| !value.is_empty());
        checks.push(if present {
            Check::new(
                "provider.api_key",
                Status::Pass,
                format!("переменная {key_env} задана (значение не печатается)"),
            )
        } else {
            Check::new(
                "provider.api_key",
                Status::Warn,
                format!(
                    "переменная {key_env} не задана — в чистом checkout это нормально; ключ нужен только для запросов к модели"
                ),
            )
        });
    }

    checks
}

fn env_non_empty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty())
}

/// Whether the address carries `user:password@` in its authority. It is never printed either way;
/// the check exists so the report can say that a secret is sitting in a config field.
fn has_embedded_credentials(url: &str) -> bool {
    let Some((_, rest)) = url.split_once("://") else {
        return url.contains('@');
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    authority.contains('@')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(checks: Vec<Check>) -> Report {
        Report {
            root: PathBuf::from("."),
            checks,
        }
    }

    fn check(code: &'static str, status: Status) -> Check {
        Check::new(code, status, "message")
    }

    #[test]
    fn the_overall_status_is_the_worst_one() {
        let warn = report(vec![check("a", Status::Pass), check("b", Status::Warn)]);
        assert_eq!(warn.overall(), Status::Warn);
        assert_eq!(warn.exit_code(), 0);

        let fail = report(vec![check("a", Status::Warn), check("b", Status::Fail)]);
        assert_eq!(fail.overall(), Status::Fail);
        assert_eq!(fail.exit_code(), 1);
    }

    #[test]
    fn a_report_without_checks_passes() {
        let empty = report(Vec::new());
        assert_eq!(empty.overall(), Status::Pass);
        assert_eq!(empty.exit_code(), 0);
    }

    #[test]
    fn text_and_json_agree_on_the_verdict() {
        let failed = report(vec![check("manifest", Status::Fail)]);
        assert!(failed.text().contains("Итог: FAIL"), "{}", failed.text());
        assert_eq!(failed.json()["overall"], "FAIL");
        assert_eq!(failed.json()["checks"].as_array().unwrap().len(), 1);
        assert_eq!(failed.json()["checks"][0]["code"], "manifest");
        assert_eq!(failed.json()["checks"][0]["status"], "FAIL");
        assert_eq!(failed.json()["summary"]["fail"], 1);
    }

    #[test]
    fn a_url_with_embedded_credentials_is_recognised() {
        assert!(has_embedded_credentials("https://user:pass@example.com/v1"));
        assert!(has_embedded_credentials("user:pass@example.com"));
        assert!(!has_embedded_credentials("https://example.com/v1"));
        assert!(!has_embedded_credentials("https://example.com/v1?q=a@b"));
    }
}
