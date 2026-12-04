//! The global build cache (§5): the mechanism behind "source ≈
//! precompiled".
//!
//! One machine-global directory — `~/.moonshine/` by default,
//! `SHINE_CACHE` to override — shared by every prefix. It holds only
//! deps, never sources:
//!
//! - `artifacts/`: built outputs, keyed by source sha256 + build
//!   system + declared bins + arch + OS. First build of a source pays
//!   full price; every install after it — same machine, any prefix —
//!   is a hard-linked cache hit.
//! - `cache/`: the compiler cache, wired into C builds when ccache is
//!   available, so *seemingly cold* builds — new versions, patched
//!   formulae, fresh prefixes — hit cache for every unchanged source
//!   file.
//!
//! Sources live in the prefix (`Store/downloads`, `Store/build`) and
//! are deletable at will; the cache outlives the prefix — delete
//! `~/.moonshine/` entirely and everything reinstalls at cache speed.

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub struct Cache {
    artifacts: PathBuf,
    ccache: PathBuf,
}

pub struct Entry {
    /// Directory holding `bin/` with the built artifacts.
    pub dir: PathBuf,
}

fn hex64(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p.as_bytes());
        h.update([0]);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

impl Cache {
    /// The global cache: one per machine, outside any prefix.
    pub fn open() -> Self {
        let dir = match std::env::var("SHINE_CACHE") {
            Ok(p) => PathBuf::from(p),
            Err(_) => PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
                .join(".moonshine"),
        };
        Cache::at_dir(&dir)
    }

    fn at_dir(dir: &Path) -> Self {
        Cache {
            artifacts: dir.join("artifacts"),
            ccache: dir.join("cache"),
        }
    }

    /// Hand to `build::build`; only used when ccache is present.
    pub fn ccache_dir(&self) -> &Path {
        &self.ccache
    }

    /// Build-system tag: the native system's name, or `ruby` for a
    /// translated ruby plan (different translators produce different
    /// builds from the same source — they never share a key).
    pub fn key(sha256: &str, system: &str, bins: &[String]) -> String {
        let mut bins = bins.to_vec();
        bins.sort();
        hex64(&[
            sha256,
            system,
            &bins.join("\u{1}"),
            std::env::consts::ARCH,
            std::env::consts::OS,
        ])
    }

    pub fn get(&self, key: &str) -> Option<Entry> {
        let dir = self.artifacts.join(key);
        (dir.join("marker").exists() && dir.join("bin").exists()).then_some(Entry { dir })
    }

    /// `bins` and `artifacts` are index-paired (as `find_artifacts`
    /// returns them); cached files are named after the declared bin so
    /// `artifact()` lookups are stable across build systems.
    pub fn put(
        &self,
        key: &str,
        name: &str,
        version: &str,
        bins: &[String],
        artifacts: &[PathBuf],
    ) -> Result<Entry> {
        let dir = self.artifacts.join(key);
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin)?;
        for (declared, a) in bins.iter().zip(artifacts) {
            let fname = Path::new(declared)
                .file_name()
                .context("declared bin without a file name")?
                .to_owned();
            let dest = bin.join(&fname);
            if !dest.exists() {
                std::fs::copy(a, &dest).with_context(|| format!("caching {}", a.display()))?;
            }
        }
        std::fs::write(
            dir.join("marker"),
            format!("name={name}\nversion={version}\nkey={key}\n"),
        )?;
        Ok(Entry { dir })
    }

    /// Path to a cached artifact by its declared bin path.
    pub fn artifact(&self, entry: &Entry, bin: &str) -> PathBuf {
        use std::ffi::OsStr;
        entry.dir.join("bin").join(
            Path::new(bin)
                .file_name()
                .unwrap_or_else(|| OsStr::new(bin)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("shine-cache-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn key_is_stable_and_discriminating() {
        let a = Cache::key("deadbeef", "configure", &["bin/x".into()]);
        let b = Cache::key("deadbeef", "configure", &["bin/x".into()]);
        assert_eq!(a, b);
        assert_ne!(a, Cache::key("deadbeef", "cargo", &["bin/x".into()]));
        assert_ne!(a, Cache::key("deadbeef", "configure", &["bin/y".into()]));
        assert_ne!(a, Cache::key("cafebabe", "configure", &["bin/x".into()]));
    }

    #[test]
    fn put_then_get_roundtrip() {
        let root = temp("roundtrip");
        let cache = Cache::at_dir(&root);
        let src = root.join("fake-artifact");
        std::fs::write(&src, "#!/bin/sh\necho hi\n").unwrap();
        let key = Cache::key("deadbeef", "make", &["bin/tool".into()]);
        assert!(cache.get(&key).is_none());
        let entry = cache
            .put(
                &key,
                "tool",
                "1.0",
                &["bin/tool".into()],
                std::slice::from_ref(&src),
            )
            .unwrap();
        let got = cache.get(&key).expect("cache hit expected");
        assert_eq!(got.dir, entry.dir);
        assert!(cache.artifact(&got, "bin/tool").exists());
        assert_eq!(
            std::fs::read_to_string(cache.artifact(&got, "bin/tool")).unwrap(),
            std::fs::read_to_string(&src).unwrap()
        );
    }

    #[test]
    fn miss_without_marker() {
        let root = temp("marker");
        let cache = Cache::at_dir(&root);
        let key = Cache::key("deadbeef", "make", &[]);
        std::fs::create_dir_all(cache.artifacts.join(&key).join("bin")).unwrap();
        assert!(cache.get(&key).is_none(), "bin without marker is a miss");
    }
}
