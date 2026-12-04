//! Registry resolution (§4): Homebrew's registry, read in place.
//! `$ROOT/x86_64.yaml` wins when present; otherwise the Ruby formulae
//! are the fallback.

use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};

use crate::cask::{self, CaskFormula};
use crate::formula::{Formula, FormulaFile};
use crate::ruby::{self, RubyFormula};

pub enum FormulaInfo {
    Native(Formula),
    Ruby(RubyFormula),
    Cask(CaskFormula),
}

pub enum FormulaSource {
    Native(FormulaFile),
    Ruby { formula_dir: PathBuf },
}

pub struct Registry {
    pub source: FormulaSource,
    /// homebrew/cask clone; absent until `shine update` fetches it.
    pub cask_dir: Option<PathBuf>,
}

impl Registry {
    pub fn open(root: &Path) -> Result<Self> {
        Self::open_with_casks(root, None)
    }

    pub fn open_with_casks(root: &Path, cask_dir: Option<&Path>) -> Result<Self> {
        let yaml = root.join("x86_64.yaml");
        if yaml.exists() {
            let text = std::fs::read_to_string(&yaml)
                .with_context(|| format!("reading {}", yaml.display()))?;
            let file: FormulaFile = serde_yaml::from_str(&text)
                .with_context(|| format!("parsing {}", yaml.display()))?;
            return Ok(Registry {
                source: FormulaSource::Native(file),
                cask_dir: cask_dir.map(|p| p.to_path_buf()),
            });
        }
        let formula_dir = root.join("Formula");
        ensure!(
            formula_dir.exists(),
            "no x86_64.yaml and no Formula/ under {}",
            root.display()
        );
        Ok(Registry {
            source: FormulaSource::Ruby { formula_dir },
            cask_dir: cask_dir.map(|p| p.to_path_buf()),
        })
    }

    pub fn source_kind(&self) -> &'static str {
        match &self.source {
            FormulaSource::Native(_) => "x86_64.yaml (native)",
            FormulaSource::Ruby { .. } => "ruby formulae (homebrew-core)",
        }
    }

    fn ruby_path(formula_dir: &Path, name: &str) -> Option<PathBuf> {
        let letter = name.chars().next()?;
        // homebrew-core groups some prefixes into their own dirs:
        // Formula/l/libtool.rb, Formula/lib/libtool.rb, Formula/py/….
        let prefix_dirs: &[&str] = if name.len() > 3 {
            &["lib", "py", "qt"]
        } else {
            &[]
        };
        let mut candidates = vec![
            formula_dir
                .join(letter.to_string())
                .join(format!("{name}.rb")),
            formula_dir.join(name).join(format!("{name}.rb")),
        ];
        for d in prefix_dirs {
            candidates.push(formula_dir.join(d).join(format!("{name}.rb")));
        }
        candidates.into_iter().find(|p| p.exists())
    }

    /// Cask file: homebrew/cask layout is flat two-level —
    /// Casks/<letter>/<token>.rb.
    fn cask_path(cask_dir: &Path, name: &str) -> Option<PathBuf> {
        let letter = name.chars().next()?;
        let p = cask_dir
            .join("Casks")
            .join(letter.to_string())
            .join(format!("{name}.rb"));
        p.exists().then_some(p)
    }

    pub fn lookup(&self, name: &str) -> Result<Option<FormulaInfo>> {
        let cask = |cask_dir: &Option<PathBuf>| -> Result<Option<FormulaInfo>> {
            match cask_dir {
                Some(dir) if Self::cask_path(dir, name).is_some() => {
                    let p = Self::cask_path(dir, name).unwrap();
                    let text = std::fs::read_to_string(&p)
                        .with_context(|| format!("reading {}", p.display()))?;
                    Ok(Some(FormulaInfo::Cask(cask::parse(name, &text))))
                }
                _ => Ok(None),
            }
        };
        match &self.source {
            FormulaSource::Native(f) => match f.formulae.get(name).cloned() {
                Some(f) => Ok(Some(FormulaInfo::Native(f))),
                None => cask(&self.cask_dir),
            },
            FormulaSource::Ruby { formula_dir } => match Self::ruby_path(formula_dir, name) {
                Some(p) => {
                    let text = std::fs::read_to_string(&p)
                        .with_context(|| format!("reading {}", p.display()))?;
                    Ok(Some(FormulaInfo::Ruby(ruby::parse(name, &text))))
                }
                None => cask(&self.cask_dir),
            },
        }
    }

    /// Native: name + description match. Ruby: file names only —
    /// reading thousands of formulae to search descriptions would be
    /// neither fast nor necessary for v0.1.
    pub fn search(&self, query: &str) -> Result<Vec<String>> {
        let q = query.to_ascii_lowercase();
        let mut hits = Vec::new();
        match &self.source {
            FormulaSource::Native(f) => {
                for (name, formula) in &f.formulae {
                    let desc = formula
                        .description
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if name.to_ascii_lowercase().contains(&q) || desc.contains(&q) {
                        hits.push(format!(
                            "{name}: {}",
                            formula.description.as_deref().unwrap_or("")
                        ));
                    }
                }
            }
            FormulaSource::Ruby { formula_dir } => {
                for letter in std::fs::read_dir(formula_dir)? {
                    let letter = letter?.path();
                    if !letter.is_dir() {
                        continue;
                    }
                    for entry in std::fs::read_dir(&letter)? {
                        let p = entry?.path();
                        if p.extension().and_then(|e| e.to_str()) != Some("rb") {
                            continue;
                        }
                        let stem = p
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("")
                            .to_string();
                        if stem.to_ascii_lowercase().contains(&q) {
                            hits.push(stem);
                        }
                    }
                }
            }
        }
        if let Some(dir) = &self.cask_dir
            && let Ok(letters) = std::fs::read_dir(dir.join("Casks"))
        {
            for letter in letters.flatten() {
                let letter = letter.path();
                if !letter.is_dir() {
                    continue;
                }
                for entry in std::fs::read_dir(&letter)? {
                    let p = entry?.path();
                    if p.extension().and_then(|e| e.to_str()) != Some("rb") {
                        continue;
                    }
                    let stem = p
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_string();
                    if stem.to_ascii_lowercase().contains(&q) {
                        hits.push(format!("{stem} (cask)"));
                    }
                }
            }
        }
        hits.sort();
        hits.truncate(50);
        Ok(hits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("shine-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn native_yaml_wins_and_resolves() {
        let root = temp_root("native");
        std::fs::write(
            root.join("x86_64.yaml"),
            "formulae:\n  fd:\n    version: \"10.2.0\"\n    source: https://example.com/fd.tar.gz\n    sha256: \"aaaa\"\n",
        )
        .unwrap();
        let reg = Registry::open(&root).unwrap();
        assert_eq!(reg.source_kind(), "x86_64.yaml (native)");
        match reg.lookup("fd").unwrap().unwrap() {
            FormulaInfo::Native(f) => assert_eq!(f.version, "10.2.0"),
            _ => panic!("expected native formula"),
        }
    }

    #[test]
    fn falls_back_to_ruby_formulae() {
        let root = temp_root("ruby");
        std::fs::create_dir_all(root.join("Formula/f")).unwrap();
        std::fs::write(
            root.join("Formula/f/fd.rb"),
            "class Fd < Formula\n  desc \"fd\"\n  url \"https://example.com/fd-1.0.tar.gz\"\n  sha256 \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"\nend\n",
        )
        .unwrap();
        let reg = Registry::open(&root).unwrap();
        assert_eq!(reg.source_kind(), "ruby formulae (homebrew-core)");
        match reg.lookup("fd").unwrap().unwrap() {
            FormulaInfo::Ruby(r) => {
                assert_eq!(r.version.as_deref(), Some("1.0"));
                assert!(r.complete);
            }
            _ => panic!("expected ruby formula"),
        }
    }

    #[test]
    fn missing_formula_is_none_not_error() {
        let root = temp_root("missing");
        std::fs::create_dir_all(root.join("Formula/f")).unwrap();
        let reg = Registry::open(&root).unwrap();
        assert!(reg.lookup("nope").unwrap().is_none());
    }
}
