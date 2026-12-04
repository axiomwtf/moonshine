//! The native x86_64.yaml formula format (§4 of the spec).

use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Deserialize)]
pub struct FormulaFile {
    pub formulae: BTreeMap<String, Formula>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Formula {
    pub version: String,
    pub source: String,
    pub sha256: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    /// Declared build system. Moonshine never runs arbitrary script hooks.
    #[serde(default)]
    pub build: Option<BuildSystem>,
    #[serde(default)]
    pub install: Install,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BuildSystem {
    Cargo,
    Make,
    Cmake,
    Configure,
}

impl std::fmt::Display for BuildSystem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            BuildSystem::Cargo => "cargo",
            BuildSystem::Make => "make",
            BuildSystem::Cmake => "cmake",
            BuildSystem::Configure => "configure",
        })
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Install {
    #[serde(default)]
    pub bin: Vec<String>,
}
