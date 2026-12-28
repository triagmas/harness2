//! The harness as a value: relative path -> file contents.

use std::collections::BTreeMap;
use std::path::Path;

use crate::manifest::MANIFEST_FILE;

/// The editable surface of one harness.
///
/// A `BTreeMap`, so iteration order — and therefore assembly — is deterministic. The edit
/// contract is omitted-is-inherited: a path that is absent means "unchanged", never "deleted".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tree {
    files: BTreeMap<String, String>,
}

impl Tree {
    /// Read every file under `root` into the tree, skipping the manifest itself.
    pub fn load(root: &Path) -> Result<Tree, String> {
        if !root.is_dir() {
            return Err(format!("{}: not a directory", root.display()));
        }
        let mut tree = Tree::default();
        tree.walk(root, "")?;
        tree.files.remove(MANIFEST_FILE);
        Ok(tree)
    }

    fn walk(&mut self, root: &Path, prefix: &str) -> Result<(), String> {
        let dir = if prefix.is_empty() {
            root.to_path_buf()
        } else {
            root.join(prefix)
        };
        let entries = std::fs::read_dir(&dir).map_err(|err| format!("{}: {err}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|err| format!("{}: {err}", dir.display()))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            let file_type = entry
                .file_type()
                .map_err(|err| format!("{}: {err}", entry.path().display()))?;
            if file_type.is_dir() {
                self.walk(root, &rel)?;
            } else if file_type.is_file() {
                let path = entry.path();
                let body = std::fs::read_to_string(&path)
                    .map_err(|err| format!("{}: {err}", path.display()))?;
                let rel = normalize_rel(&rel)?;
                self.files.insert(rel, body);
            }
        }
        Ok(())
    }

    pub fn get(&self, rel: &str) -> Option<&str> {
        self.files.get(rel).map(String::as_str)
    }

    pub fn insert(&mut self, rel: &str, body: impl Into<String>) -> Result<(), String> {
        self.files.insert(normalize_rel(rel)?, body.into());
        Ok(())
    }

    pub fn contains(&self, rel: &str) -> bool {
        self.files.contains_key(rel)
    }

    pub fn paths(&self) -> impl Iterator<Item = &String> {
        self.files.keys()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &String)> {
        self.files.iter()
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

/// Normalise a relative path and refuse anything that escapes the harness.
///
/// Rejecting before the path is joined to a directory is the point: a normalised path is the only
/// thing the rest of the code ever sees.
pub fn normalize_rel(rel: &str) -> Result<String, String> {
    let slashed = rel.trim().replace('\\', "/");
    if slashed.starts_with('/') {
        return Err(format!("path is absolute: {rel:?}"));
    }
    // `C:/x` is not absolute by the slash test, and on Windows it is a different drive — a path
    // that never reaches the project at all. `C:\\x` arrives here as `C:/x` for the same reason.
    let bytes = slashed.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return Err(format!("path is absolute: {rel:?}"));
    }
    if slashed.split('/').any(|part| part == "..") {
        return Err(format!("path escapes the harness: {rel:?}"));
    }
    let mut out = slashed.as_str();
    while let Some(rest) = out.strip_prefix("./") {
        out = rest;
    }
    let out = out.trim_matches('/');
    if out.is_empty() {
        return Err(format!("path is empty: {rel:?}"));
    }
    Ok(out.to_string())
}

#[cfg(test)]
mod tests {
    use super::normalize_rel;

    #[test]
    fn a_windows_path_is_absolute_too() {
        // The slash test alone lets these through: `C:` is a drive, not a directory name.
        for path in [
            r"C:/x",
            r"C:\x",
            r"d:/harness/systemprompt.md",
            r"Z:file.md",
        ] {
            assert!(
                normalize_rel(path).is_err(),
                "{path} не должен считаться путём внутри проекта"
            );
        }
        // And the paths that are ordinary stay ordinary.
        assert_eq!(
            normalize_rel("skills/a/SKILL.md").unwrap(),
            "skills/a/SKILL.md"
        );
        assert_eq!(normalize_rel("./AGENTS.md").unwrap(), "AGENTS.md");
        assert!(normalize_rel(r"..\outside.md").is_err());
        assert!(normalize_rel(r"\\server\share").is_err());
    }
}
