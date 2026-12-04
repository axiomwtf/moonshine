//! shine.lock — the pinned state of the prefix (§3).
//!
//! One line per installed package: name, version, source sha256,
//! cache key. Written on install, uninstall, and upgrade; read by
//! doctor to flag drift between what the lock pins and what the
//! Cellar actually holds. Missing file means an empty lock.

use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockEntry {
    pub version: String,
    pub sha256: String,
    pub key: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lock {
    pub entries: BTreeMap<String, LockEntry>,
}

impl Lock {
    pub fn load(path: &Path) -> Result<Lock> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Lock::default()),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let mut entries = BTreeMap::new();
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() != 4 {
                anyhow::bail!("corrupt line in {}: {line:?}", path.display());
            }
            entries.insert(
                f[0].to_string(),
                LockEntry {
                    version: f[1].to_string(),
                    sha256: f[2].to_string(),
                    key: f[3].to_string(),
                },
            );
        }
        Ok(Lock { entries })
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut text = String::new();
        for (name, e) in &self.entries {
            text.push_str(&format!("{name}\t{}\t{}\t{}\n", e.version, e.sha256, e.key));
        }
        std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))
    }

    pub fn upsert(&mut self, name: &str, entry: LockEntry) {
        self.entries.insert(name.to_string(), entry);
    }

    pub fn remove(&mut self, name: &str) {
        self.entries.remove(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("shine-lock-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join("shine.lock")
    }
    use std::path::PathBuf;

    #[test]
    fn missing_file_is_empty_lock() {
        let p = temp("missing");
        assert_eq!(Lock::load(&p).unwrap(), Lock::default());
    }

    #[test]
    fn save_load_roundtrip() {
        let p = temp("roundtrip");
        let mut lock = Lock::default();
        lock.upsert(
            "hello",
            LockEntry {
                version: "2.12.2".into(),
                sha256: "abc".into(),
                key: "86179a48".into(),
            },
        );
        lock.save(&p).unwrap();
        let loaded = Lock::load(&p).unwrap();
        assert_eq!(loaded, lock);
    }

    #[test]
    fn remove_drops_entry() {
        let p = temp("remove");
        let mut lock = Lock::default();
        lock.upsert(
            "jq",
            LockEntry {
                version: "1.7.1".into(),
                sha256: "x".into(),
                key: "k".into(),
            },
        );
        lock.remove("jq");
        assert!(lock.entries.is_empty());
        lock.save(&p).unwrap();
        assert_eq!(Lock::load(&p).unwrap(), Lock::default());
    }

    #[test]
    fn corrupt_line_is_an_error_not_silence() {
        let p = temp("corrupt");
        std::fs::write(&p, "garbage-line\n").unwrap();
        assert!(Lock::load(&p).is_err());
    }
}
