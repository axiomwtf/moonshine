//! Declared build systems (§4): cargo, make, cmake, configure.
//! No script hooks — the build is the standard invocation of the
//! declared system and nothing else.

use crate::formula::BuildSystem;
use crate::ruby::{self, Step};
use anyhow::{Context, Result, bail, ensure};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

fn njobs() -> String {
    std::thread::available_parallelism()
        .map(|n| n.get().to_string())
        .unwrap_or_else(|_| "4".into())
}

/// ccache, if the machine has it: the compiler-cache layer of the
/// global cache. Checked once per process.
fn have_ccache() -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| {
        std::process::Command::new("ccache")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    })
}

fn run(
    cmd: &str,
    args: &[String],
    cwd: &Path,
    ccache_dir: Option<&Path>,
    prefix: Option<&Path>,
) -> Result<()> {
    let mut command = std::process::Command::new(cmd);
    command.args(args).current_dir(cwd);
    if let Some(dir) = ccache_dir
        && have_ccache()
    {
        let _ = std::fs::create_dir_all(dir);
        command
            .env("CC", "ccache cc")
            .env("CXX", "ccache c++")
            .env("CCACHE_DIR", dir);
    }
    // Dependencies installed into the prefix are reachable: headers,
    // libraries, pkg-config metadata, and their tools on PATH.
    if let Some(prefix) = prefix {
        let inc = prefix.join("include");
        let lib = prefix.join("lib");
        if inc.exists() {
            command.env("CPATH", &inc);
        }
        if lib.exists() {
            command.env("LIBRARY_PATH", &lib);
            let pc = lib.join("pkgconfig");
            if pc.exists() {
                command.env("PKG_CONFIG_PATH", &pc);
            }
        }
        let pbin = prefix.join("bin");
        if pbin.exists()
            && let Ok(path) = std::env::var("PATH")
        {
            command.env("PATH", format!("{}:{path}", pbin.display()));
        }
    }
    // Quiet by default; -v/--verbose streams the compiler output live.
    if crate::verbose() {
        let status = command.status().with_context(|| format!("running {cmd}"))?;
        ensure!(status.success(), "{cmd} failed");
        return Ok(());
    }
    let out = command.output().with_context(|| format!("running {cmd}"))?;
    if out.status.success() {
        return Ok(());
    }
    // Fail loud, fail short: last chunk of the log, not 100k lines.
    eprintln!("--- {cmd} failed, last output:");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let tail = if stderr.trim().is_empty() {
        String::from_utf8_lossy(&out.stdout).to_string()
    } else {
        stderr.to_string()
    };
    let lines: Vec<&str> = tail.lines().collect();
    let skip = lines.len().saturating_sub(30);
    for line in &lines[skip..] {
        eprintln!("{line}");
    }
    bail!("{cmd} failed");
}

/// `configure` installs into `stage` (its own prefix), so `make install`
/// never writes outside the build tree. `ccache_dir` enables the
/// compiler-cache layer when the machine has ccache.
pub fn build(
    system: BuildSystem,
    dir: &Path,
    stage: &Path,
    ccache_dir: Option<&Path>,
    prefix: Option<&Path>,
) -> Result<()> {
    let j = njobs();
    match system {
        BuildSystem::Cargo => run(
            "cargo",
            &["build".into(), "--release".into()],
            dir,
            None,
            prefix,
        ),
        BuildSystem::Make => run("make", &[format!("-j{j}")], dir, ccache_dir, prefix),
        BuildSystem::Cmake => {
            run(
                "cmake",
                &[
                    "-S".into(),
                    ".".into(),
                    "-B".into(),
                    "build".into(),
                    "-DCMAKE_BUILD_TYPE=Release".into(),
                ],
                dir,
                ccache_dir,
                prefix,
            )?;
            run(
                "cmake",
                &["--build".into(), "build".into(), "--parallel".into()],
                dir,
                ccache_dir,
                prefix,
            )
        }
        BuildSystem::Configure => {
            std::fs::create_dir_all(stage)?;
            run(
                "./configure",
                &[format!("--prefix={}", stage.display())],
                dir,
                ccache_dir,
                prefix,
            )?;
            run("make", &[format!("-j{j}")], dir, ccache_dir, prefix)?;
            run("make", &["install".into()], dir, ccache_dir, prefix)
        }
    }
}

/// Execute a translated ruby `def install` plan (§4): the subset of
/// Homebrew's install steps that translates cleanly, run staged.
/// `#{prefix}` in the formula became `{SHINE_PREFIX}` at parse time;
/// here it resolves to the staging prefix, so installs never write
/// outside the build tree.
pub fn run_plan(
    plan: &ruby::InstallPlan,
    dir: &Path,
    stage: &Path,
    ccache_dir: Option<&Path>,
    prefix: Option<&Path>,
) -> Result<()> {
    let subst = |s: &String| s.replace("{SHINE_PREFIX}", &stage.to_string_lossy());
    let _ = std::fs::create_dir_all(stage);
    for step in &plan.steps {
        match step {
            Step::Configure { args } => {
                let mut a: Vec<String> = args.iter().map(&subst).collect();
                if !a.iter().any(|x| x.starts_with("--prefix")) {
                    // Homebrew's superenv injects the prefix; the
                    // executor does the same, explicitly.
                    a.push(format!("--prefix={}", stage.display()));
                }
                run("./configure", &a, dir, ccache_dir, prefix)?;
            }
            Step::Make { cmd, args } => {
                let mut a: Vec<String> = args.iter().map(&subst).collect();
                if a.is_empty() {
                    a.push(format!("-j{}", njobs()));
                }
                run(cmd, &a, dir, ccache_dir, prefix)?;
            }
            Step::Cmake { args } => {
                let mut cfg: Vec<String> = vec![
                    "-S".into(),
                    ".".into(),
                    "-B".into(),
                    "build".into(),
                    "-DCMAKE_BUILD_TYPE=Release".into(),
                    format!("-DCMAKE_INSTALL_PREFIX={}", stage.display()),
                ];
                cfg.extend(args.iter().map(&subst).filter(|x| {
                    !x.starts_with("-DCMAKE_INSTALL_PREFIX") && !x.starts_with("-B") && x != "."
                }));
                run("cmake", &cfg, dir, ccache_dir, prefix)?;
                run(
                    "cmake",
                    &["--build".into(), "build".into(), "--parallel".into()],
                    dir,
                    ccache_dir,
                    prefix,
                )?;
            }
            Step::CargoInstall => {
                // Homebrew's std_cargo_args installs with --root
                // #{prefix}; this is the same invocation, staged.
                run(
                    "cargo",
                    &[
                        "install".into(),
                        "--path".into(),
                        ".".into(),
                        "--root".into(),
                        format!("{}", stage.display()),
                    ],
                    dir,
                    None,
                    prefix,
                )?;
            }
            Step::Shell { program, args } => {
                let a: Vec<String> = args.iter().map(&subst).collect();
                run(program, &a, dir, ccache_dir, prefix)?;
            }
            Step::Inreplace { file, from, to } => {
                let p = [dir.join(file), stage.join(file)]
                    .into_iter()
                    .find(|p| p.exists())
                    .with_context(|| format!("inreplace: {file} not found"))?;
                let text = std::fs::read_to_string(&p)?;
                if !text.contains(from.as_str()) {
                    bail!("inreplace: {file} does not contain {from:?}");
                }
                // Homebrew's inreplace replaces every occurrence.
                std::fs::write(&p, text.replace(from.as_str(), to))?;
            }
            Step::Rm { path } => {
                // Best-effort: a staged file that was never created
                // is not a failure.
                let _ = std::fs::remove_file(dir.join(path));
                let _ = std::fs::remove_file(stage.join(path));
            }
            Step::WriteFile { path, content } => {
                // `{SHINE_PREFIX}` substitutes to the absolute staging
                // prefix; a bare relative path lands in the build tree.
                let s = subst(path);
                let p = if std::path::Path::new(&s).is_absolute() {
                    PathBuf::from(&s)
                } else {
                    dir.join(&s)
                };
                if let Some(parent) = p.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&p, content)?;
            }
            Step::InstallBin => {} // resolved at artifact collection
        }
    }
    Ok(())
}

/// Locate the plan's artifacts: explicit `bin.install` declarations
/// first; a plan with none (plain `make install`) falls back to every
/// executable the staging prefix produced. Returns (path, cell name)
/// pairs.
pub fn find_ruby_artifacts(
    plan: &ruby::InstallPlan,
    dir: &Path,
    stage: &Path,
) -> Result<Vec<(PathBuf, String)>> {
    let mut out: Vec<(PathBuf, String)> = Vec::new();
    if !plan.bins.is_empty() {
        for b in &plan.bins {
            let hit = [
                stage.join("bin").join(&b.src),
                stage.join("sbin").join(&b.src),
                stage.join(&b.src),
                dir.join(&b.src),
            ]
            .into_iter()
            .find(|p| p.exists())
            .with_context(|| format!("declared bin {:?} not found after build", b.src))?;
            out.push((hit, b.dest.clone()));
        }
        return Ok(out);
    }
    for sub in ["bin", "sbin"] {
        let d = stage.join(sub);
        if let Ok(entries) = std::fs::read_dir(&d) {
            for e in entries.flatten() {
                let p = e.path();
                if !p.is_file() {
                    continue;
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = std::fs::metadata(&p)
                        .map(|m| m.permissions().mode())
                        .unwrap_or(0);
                    if mode & 0o111 == 0 {
                        continue;
                    }
                }
                let name = e.file_name().to_string_lossy().to_string();
                if !out.iter().any(|(_, n)| *n == name) {
                    out.push((p, name));
                }
            }
        }
    }
    if out.is_empty() {
        bail!("build produced no executables in the staging prefix");
    }
    Ok(out)
}

/// Locate the declared bins: staging prefix first (configure puts them
/// there), then the build root. Relative paths, per the spec.
pub fn find_artifacts(dir: &Path, stage: &Path, bins: &[String]) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for bin in bins {
        let hit = [stage.join(bin), dir.join(bin)]
            .into_iter()
            .find(|p| p.exists())
            .with_context(|| format!("declared bin {bin:?} not found after build"))?;
        found.push(hit);
    }
    Ok(found)
}
