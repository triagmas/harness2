//! M9-B quarantine memory: verified experiment evidence kept as read-only, non-executable data.
//!
//! The module is deliberately separate from the trusted tree. It never assembles into `AGENTS.md`,
//! never enters `recall` / `relevant`, and never changes `.harness/`, `LongTermMEMORY.md` or
//! `library/`. Its only trust transition is `verified` evidence → `provisional` data, and nothing
//! in it can be promoted.

pub mod manifest;
pub mod store;

pub use manifest::{QuarantineManifest, Rejection, SCHEMA_VERSION};
pub use store::{
    AddReport, GcReport, ListItem, ListReport, Snippet, VerifyItem, VerifyReport, add, gc, list,
    preview, reject, retrieve, retrieve_enabled, show, verify,
};

/// Why a quarantine command returned non-zero. Data problems and refusals are both `1`; a wrong
/// invocation is `2`, matching the rest of the CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Usage(String),
    Refused(String),
    Corrupt(Vec<String>),
}

impl Error {
    pub fn exit_code(&self) -> u8 {
        if matches!(self, Error::Usage(_)) {
            2
        } else {
            1
        }
    }

    pub fn message(&self) -> String {
        match self {
            Error::Usage(message) | Error::Refused(message) => message.clone(),
            Error::Corrupt(problems) => {
                let mut text = format!("quarantine entry is corrupt ({} problems)", problems.len());
                for problem in problems {
                    text.push_str("\n  - ");
                    text.push_str(problem);
                }
                text
            }
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for Error {}
