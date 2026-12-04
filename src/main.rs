use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use std::path::{Path, PathBuf};

mod build;
mod cache;
mod cask;
mod fetch;
mod formula;
mod lock;
mod registry;
mod ruby;

use cask::CaskFormula;
use formula::Formula;
use registry::{FormulaInfo, Registry};
use ruby::RubyFormula;

const REGISTRY_URL: &str = "https://github.com/Homebrew/homebrew-core";
const CASK_REGISTRY_URL: &str = "https://github.com/Homebrew/homebrew-cask";

#[derive(Parser)]
#[command(name = "shine", version, about = "Homebrew for Intel Macs")]
struct Cli {
    /// Show the detailed log: URLs, sizes, hashes, git and compiler output
    #[arg(short = 'v', long, global = true)]
    verbose: bool,

    #[command(subcommand)]
    command: Command,
}

/// -v/--verbose: restore the detailed log the quiet default hides.
static VERBOSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn verbose() -> bool {
    VERBOSE.load(std::sync::atomic::Ordering::Relaxed)
}

#[derive(Subcommand)]
enum Command {
    /// Resolve, fetch source, compile, link — or install a cask's app
    Install { pkg: String },
    /// Unlink + remove (--zap also deletes the cask's leftover files)
    Uninstall {
        pkg: String,
        /// Casks only: also remove the app's caches and preferences
        #[arg(long)]
        zap: bool,
    },
    /// Search the registry: formula name (+ description, native source)
    Search { query: String },
    /// Version, source, build system
    Info { pkg: String },
    /// Installed packages, in cell order
    List,
    /// Refresh the registry (Homebrew/homebrew-core)
    Update,
    /// Update + reinstall, one package or all
    Upgrade { pkg: Option<String> },
    /// Health check: prefix perms, broken links, version conflicts, OS in range
    Doctor,
}

fn shine_root() -> PathBuf {
    match std::env::var("SHINE_ROOT") {
        Ok(p) => PathBuf::from(p),
        Err(_) => {
            PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into())).join(".moonshine")
        }
    }
}

fn registry_root() -> PathBuf {
    shine_root().join("registry")
}

fn cask_registry_root() -> PathBuf {
    shine_root().join("casks")
}

fn open_registry() -> Result<Registry> {
    let root = registry_root();
    ensure!(
        root.exists(),
        "no registry at {} — run `shine update`",
        root.display()
    );
    let casks = cask_registry_root();
    Registry::open_with_casks(&root, casks.exists().then_some(casks.as_path()))
}

/// Current year and month, civil-from-days — no chrono dependency; the
/// only consumer is cask URL interpolation (#{year}, #{month}).
fn now_ym() -> (i32, u32) {
    let days = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() / 86_400)
        .unwrap_or(0) as i64;
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let _d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    ((if m <= 2 { y + 1 } else { y }) as i32, m as u32)
}

/// macOS major version from sw_vers, if determinable.
fn os_major() -> Option<u32> {
    std::process::Command::new("sw_vers")
        .arg("-productVersion")
        .output()
        .ok()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim()
                .split('.')
                .next()
                .and_then(|m| m.parse().ok())
                .unwrap_or(0)
        })
}

fn caskroom() -> PathBuf {
    shine_root().join("Caskroom")
}

/// Where .app links land: /Applications, or SHINE_APPS_DIR (tests,
/// sandboxes).
fn apps_dir() -> PathBuf {
    match std::env::var("SHINE_APPS_DIR") {
        Ok(p) => PathBuf::from(p),
        Err(_) => PathBuf::from("/Applications"),
    }
}

fn git(args: &[&str]) -> Result<()> {
    // Registry clones are infrastructure: always plain https, no user
    // config (insteadOf rewrites, proxies, credential helpers) and no
    // interactive prompts — a rewrite to ssh or a passphrase prompt is
    // what makes `shine update` appear to hang. Output is captured:
    // friendly by default, loud only on failure.
    let mut command = std::process::Command::new("git");
    command
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CLONE_PROGRESS", "");
    if verbose() {
        let status = command.status().context("running git (is it installed?)")?;
        ensure!(status.success(), "git {args:?} failed");
        return Ok(());
    }
    let out = command
        .stderr(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .output()
        .context("running git (is it installed?)")?;
    if out.status.success() {
        return Ok(());
    }
    let tail = if out.stderr.trim_ascii().is_empty() {
        String::from_utf8_lossy(&out.stdout).to_string()
    } else {
        String::from_utf8_lossy(&out.stderr).to_string()
    };
    let lines: Vec<&str> = tail.lines().collect();
    let skip = lines.len().saturating_sub(10);
    for line in &lines[skip..] {
        eprintln!("{line}");
    }
    bail!("git {args:?} failed");
}

fn archive_ext(url: &str) -> Result<&'static str> {
    for ext in [
        ".tar.gz", ".tgz", ".tar.xz", ".tar.bz2", ".zip", ".dmg", ".pkg", ".mpkg",
    ] {
        if url.contains(ext) {
            return Ok(ext);
        }
    }
    bail!("cannot determine archive format from {url}")
}

// --- Casks (§4b): upstream-built GUI software. ----------------------------

fn check_cask_requirements(name: &str, c: &CaskFormula) -> Result<()> {
    if let Some(manual) = &c.manual {
        bail!("{name}: manual installer — download and run {manual:?} yourself; shine will not");
    }
    if c.arm_only && std::env::consts::ARCH != "aarch64" {
        bail!("{name}: cask requires Apple silicon");
    }
    if c.intel_only && std::env::consts::ARCH != "x86_64" {
        bail!("{name}: cask requires Intel");
    }
    if let Some(min) = c.min_os {
        let got = os_major().unwrap_or(0);
        ensure!(
            got >= min,
            "{name}: cask requires macOS {min}+, this machine runs {got}"
        );
    }
    Ok(())
}

/// Interpolate an app/binary source path: same vars as the URL, with
/// `#{appdir}` pointing at the applications dir — apps live there for
/// real, not behind a symlink.
fn interp_artifact(src: &str, c: &CaskFormula) -> Result<String> {
    let (y, m) = now_ym();
    let s = cask::interp(src, c, y, m).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(s.replace("{APPDIR}", &apps_dir().display().to_string()))
}

/// What a cask cell installed, so uninstall can remove real files
/// instead of chasing symlinks.
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct CaskReceipt {
    version: String,
    /// App bundle names placed in the applications dir.
    apps: Vec<String>,
    /// Binary names placed in the shine bin dir.
    bins: Vec<String>,
}

fn receipt_path(cell: &Path) -> PathBuf {
    cell.join("receipt.json")
}

fn write_receipt(cell: &Path, r: &CaskReceipt) -> Result<()> {
    let f = std::fs::File::create(receipt_path(cell))?;
    serde_json::to_writer_pretty(std::io::BufWriter::new(f), r)?;
    Ok(())
}

fn read_receipt(cell: &Path) -> Option<CaskReceipt> {
    let f = std::fs::File::open(receipt_path(cell)).ok()?;
    serde_json::from_reader(std::io::BufReader::new(f)).ok()
}

fn cask_installed_version(name: &str) -> Option<String> {
    let cell = caskroom().join(name);
    let mut versions: Vec<String> = std::fs::read_dir(&cell)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    versions.sort();
    versions.pop()
}

/// Move a directory (an .app bundle) to its final home — the
/// applications dir — as a real directory, never a symlink. Rename
/// when the volume allows, recursive copy otherwise.
fn move_into_apps(src: &Path, dest_name: &str) -> Result<PathBuf> {
    let dest = apps_dir().join(dest_name);
    if src == dest {
        return Ok(dest);
    }
    if dest.exists() {
        bail!(
            "{} already exists — remove it first, then retry",
            dest.display()
        );
    }
    std::fs::create_dir_all(apps_dir())?;
    if src.is_dir() {
        if std::fs::rename(src, &dest).is_err() {
            copy_dir(src, &dest)?;
            let _ = std::fs::remove_dir_all(src);
        }
    } else {
        std::fs::copy(src, &dest).with_context(|| format!("copying {}", src.display()))?;
    }
    Ok(dest)
}

fn copy_dir(src: &Path, dest: &Path) -> Result<()> {
    std::fs::create_dir_all(dest)?;
    for e in std::fs::read_dir(src)?.flatten() {
        let p = e.path();
        let d = dest.join(e.file_name());
        if p.is_dir() {
            copy_dir(&p, &d)?;
        } else {
            std::fs::copy(&p, &d).with_context(|| format!("copying {}", p.display()))?;
        }
    }
    Ok(())
}

fn find_app_dirs(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) == Some("app") && p.is_dir() {
                out.push(p);
            } else if p.is_dir() {
                stack.push(p);
            }
        }
    }
    out
}

fn extract_cask_archive(archive: &Path, work: &Path) -> Result<()> {
    let name = archive.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if name.ends_with(".zip") {
        let status = std::process::Command::new("unzip")
            .args(["-q", "-o"])
            .arg(archive)
            .arg("-d")
            .arg(work)
            .stderr(std::process::Stdio::piped())
            .status()
            .context("running unzip")?;
        ensure!(status.success(), "unzip failed for {name}");
    } else if name.ends_with(".dmg") {
        let mp = work.join(".dmg-mount");
        std::fs::create_dir_all(&mp)?;
        let status = std::process::Command::new("hdiutil")
            .args(["attach", "-nobrowse", "-readonly", "-noautoopen", "-quiet"])
            .arg("-mountpoint")
            .arg(&mp)
            .arg(archive)
            .stderr(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .status()
            .context("running hdiutil")?;
        ensure!(status.success(), "hdiutil attach failed for {name}");
        let result = (|| -> Result<()> {
            for app in find_app_dirs(&mp) {
                let dest = work.join(app.file_name().unwrap());
                if std::fs::rename(&app, &dest).is_err() {
                    copy_dir(&app, &dest)?;
                }
            }
            Ok(())
        })();
        // Detach even on failure — a stuck mount is worse than a
        // failed install.
        let _ = std::process::Command::new("hdiutil")
            .args(["detach", "-force", "-quiet"])
            .arg(&mp)
            .stderr(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .status();
        result?;
    } else if name.ends_with(".tar.gz")
        || name.ends_with(".tgz")
        || name.ends_with(".tar.xz")
        || name.ends_with(".tar.bz2")
    {
        fetch::extract_tarball(archive, work)?;
    } else {
        bail!("unsupported cask artifact format: {name}");
    }
    Ok(())
}

fn install_cask(name: &str, c: &CaskFormula) -> Result<()> {
    check_cask_requirements(name, c)?;
    let version = if c.latest {
        "latest".to_string()
    } else {
        c.version
            .clone()
            .context("cask without a version and not :latest")?
    };
    let cell = caskroom().join(name).join(&version);
    ensure!(!cell.exists(), "{name} {version} is already installed");
    let url = c.url.as_deref().context("cask without a url")?;
    let (year, month) = now_ym();
    let url = cask::interp(url, c, year, month).map_err(|e| anyhow::anyhow!("{e}"))?;
    let ext = archive_ext(&url)?;
    let root = shine_root();

    let archive = root
        .join("Store/downloads")
        .join(format!("{name}-{version}.cask{ext}"));
    if archive.exists() {
        if verbose() {
            println!("cached:    {}", archive.display());
        }
    } else {
        println!("==> Downloading {name} {version}");
        if verbose() {
            println!("           {url}");
        }
        let n = fetch::download(&url, &archive)?;
        if verbose() {
            println!("           {n} bytes");
        }
    }
    if c.no_check {
        if verbose() {
            println!("verified:  skipped (sha256 :no_check — upstream moves the artifact)");
        }
    } else {
        let sha = c
            .sha256
            .as_deref()
            .context("cask without sha256 or :no_check")?;
        let got = fetch::sha256_file(&archive)?;
        ensure!(
            got == sha,
            "sha256 mismatch for {name}: expected {sha}, got {got}"
        );
        if verbose() {
            println!("verified:  sha256 ok");
        }
    }

    std::fs::create_dir_all(&cell)?;
    let work = caskroom().join(".build").join(format!("{name}-{version}"));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work)?;

    if ext == ".pkg" || ext == ".mpkg" {
        // System installer: needs the user's sudo password, in their
        // terminal, exactly like brew.
        println!("installer: sudo installer — enter your password when prompted");
        let status = std::process::Command::new("sudo")
            .args(["installer", "-pkg"])
            .arg(&archive)
            .args(["-target", "/"])
            .status()
            .context("running sudo installer")?;
        ensure!(status.success(), "installer failed for {name}");
        let _ = std::fs::remove_dir_all(&work);
        println!("installed: {name} {version} -> system (pkg)");
        lock_upsert(name, &version, c.sha256.as_deref().unwrap_or("pkg"), "cask")?;
        return Ok(());
    }

    extract_cask_archive(&archive, &work)?;
    if let Some(nested) = &c.nested_container {
        let nested = cask::interp(nested, c, year, month).map_err(|e| anyhow::anyhow!("{e}"))?;
        let inner = work.join(&nested);
        if inner.exists() {
            let nested_work = work.join(".nested");
            extract_cask_archive(&inner, &nested_work)?;
        }
    }

    // Apps: declared sources first (relative to the archive root),
    // then anything the archive contained if the cask declares none.
    // Apps land in the applications dir as real directories.
    let mut receipt = CaskReceipt {
        version: version.clone(),
        apps: Vec::new(),
        bins: Vec::new(),
    };
    if !c.apps.is_empty() {
        for app in &c.apps {
            let src = interp_artifact(&app.src, c)?;
            // #{appdir} paths point into the applications dir (already
            // installed); plain paths point into the extracted archive.
            let (from, in_apps) = if app.src.contains("{APPDIR}") {
                (PathBuf::from(&src), true)
            } else {
                (work.join(&src), false)
            };
            let app_path = if from.exists() {
                from
            } else {
                // Fall back to a name match in the archive.
                let want = Path::new(&src)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                find_app_dirs(&work)
                    .into_iter()
                    .find(|p| {
                        p.file_name()
                            .map(|f| f.to_string_lossy() == want)
                            .unwrap_or(false)
                    })
                    .with_context(|| format!("app {:?} not found in the artifact", app.src))?
            };
            let dest_name = app
                .target
                .as_deref()
                .map(|t| interp_artifact(t, c))
                .transpose()?
                .unwrap_or_else(|| {
                    app_path
                        .file_name()
                        .map(|f| f.to_string_lossy().to_string())
                        .unwrap_or_default()
                });
            if in_apps {
                // Already living in the applications dir under an old
                // name — rename it to the declared target.
                let target = apps_dir().join(&dest_name);
                if app_path != target {
                    std::fs::rename(&app_path, &target)
                        .with_context(|| format!("renaming {}", app_path.display()))?;
                }
            } else {
                move_into_apps(&app_path, &dest_name)?;
            }
            receipt.apps.push(dest_name);
        }
    } else if c.binaries.is_empty() && c.pkgs.is_empty() {
        // No declarations at all: install every .app the archive has.
        for app in find_app_dirs(&work) {
            let dest_name = app.file_name().unwrap().to_string_lossy().to_string();
            move_into_apps(&app, &dest_name)?;
            receipt.apps.push(dest_name);
        }
    }

    // Binaries: CLI entry points, as real files in the shine bin dir.
    let prefix_bin = root.join("bin");
    std::fs::create_dir_all(&prefix_bin)?;
    for b in &c.binaries {
        let src = interp_artifact(&b.src, c)?;
        let fname = Path::new(&src)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let (from, in_apps) = if b.src.contains("{APPDIR}") {
            (PathBuf::from(&src), true)
        } else {
            (work.join(&src), false)
        };
        let bin_path = if from.exists() {
            from
        } else {
            let want = fname.clone();
            let mut found = None;
            let mut stack = vec![if in_apps { apps_dir() } else { work.clone() }];
            while let Some(dir) = stack.pop() {
                if let Ok(entries) = std::fs::read_dir(&dir) {
                    for e in entries.flatten() {
                        let p = e.path();
                        if p.is_file()
                            && p.file_name()
                                .map(|f| f.to_string_lossy() == want)
                                .unwrap_or(false)
                        {
                            found = Some(p);
                            break;
                        }
                        if p.is_dir() && p.extension().and_then(|s| s.to_str()) != Some("app") {
                            stack.push(p);
                        }
                    }
                }
                if found.is_some() {
                    break;
                }
            }
            found.with_context(|| format!("binary {:?} not found", b.src))?
        };
        let dest_name = b
            .target
            .as_deref()
            .map(|t| interp_artifact(t, c))
            .transpose()?
            .unwrap_or_else(|| fname.to_string());
        let dest = prefix_bin.join(&dest_name);
        let _ = std::fs::remove_file(&dest);
        if bin_path == dest {
            // Already in place under the right name.
        } else {
            std::fs::copy(&bin_path, &dest)
                .with_context(|| format!("installing {}", bin_path.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755))?;
            }
        }
        receipt.bins.push(dest_name);
    }
    write_receipt(&cell, &receipt)?;

    let _ = std::fs::remove_dir_all(&work);
    if !receipt.apps.is_empty() {
        let apps: Vec<String> = receipt
            .apps
            .iter()
            .map(|a| apps_dir().join(a).display().to_string())
            .collect();
        println!("installed: {name} {version} -> {}", apps.join(", "));
    } else if !receipt.bins.is_empty() {
        println!(
            "installed: {name} {version} -> {} ({})",
            prefix_bin.display(),
            receipt.bins.join(", ")
        );
    } else if ext != ".pkg" && ext != ".mpkg" {
        println!("installed: {name} {version}");
    }
    lock_upsert(
        name,
        &version,
        c.sha256.as_deref().unwrap_or("cask"),
        "cask",
    )?;
    Ok(())
}

fn uninstall_cask(name: &str, zap: bool) -> Result<()> {
    let Some(version) = cask_installed_version(name) else {
        bail!("{name}: cask not installed");
    };
    let cell = caskroom().join(name).join(&version);
    let receipt = read_receipt(&cell);
    // Real app bundles and binaries recorded in the receipt.
    if let Some(r) = &receipt {
        for app in &r.apps {
            let p = apps_dir().join(app);
            if p.is_symlink() || p.is_dir() || p.exists() {
                if p.is_dir() && !p.is_symlink() {
                    let _ = std::fs::remove_dir_all(&p);
                } else {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
        let prefix_bin = shine_root().join("bin");
        for bin in &r.bins {
            let _ = std::fs::remove_file(prefix_bin.join(bin));
        }
    }
    // Legacy installs (pre-receipt) used symlinks into the cell.
    for dir in [apps_dir(), shine_root().join("bin")] {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for e in entries.flatten() {
                let p = e.path();
                if let Ok(t) = std::fs::read_link(&p)
                    && t.starts_with(&cell)
                {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
    }
    std::fs::remove_dir_all(&cell)?;
    // Remove now-empty cask name dir.
    if let Ok(mut it) = std::fs::read_dir(caskroom().join(name))
        && it.next().is_none()
    {
        let _ = std::fs::remove_dir(caskroom().join(name));
    }
    if zap {
        let c = load_cask_for_zap(name)?;
        for path in &c.zap {
            let expanded = path.replace('~', &std::env::var("HOME").unwrap_or_default());
            let p = PathBuf::from(&expanded);
            if p.is_dir() {
                let _ = std::fs::remove_dir_all(&p);
            } else if p.exists() {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
    println!("uninstalled: {name} (cask)");
    Ok(())
}

/// Re-read the cask for its zap list; a vanished registry entry just
/// means nothing to zap.
fn load_cask_for_zap(name: &str) -> Result<CaskFormula> {
    let reg = open_registry()?;
    match reg.lookup(name)? {
        Some(FormulaInfo::Cask(c)) => Ok(c),
        _ => Ok(CaskFormula {
            token: name.to_string(),
            ..Default::default()
        }),
    }
}

/// What the executor runs: a native formula's declared build system,
/// or a translated ruby `def install` plan.
enum BuildPlan {
    Native {
        system: formula::BuildSystem,
        bins: Vec<String>,
    },
    Ruby(ruby::InstallPlan),
}

fn install(name: &str, f: &Formula) -> Result<()> {
    let Some(system) = f.build else {
        bail!("{name}: no build system declared — cannot compile");
    };
    install_plan(
        name,
        &f.version,
        &f.sha256,
        &f.source,
        BuildPlan::Native {
            system,
            bins: f.install.bin.clone(),
        },
    )
}

fn install_ruby(name: &str, r: &RubyFormula) -> Result<()> {
    let reg = open_registry()?;
    install_ruby_in(&reg, name, r, &mut Vec::new())
}

/// Ruby install with dependency resolution (§4): required and build
/// deps resolve recursively against the registry. An installed dep
/// satisfies the requirement when its major version matches the
/// registry's ("close enough") — anything else installs the registry
/// version alongside. Every dep build lands in the global cache, so
/// the second formula needing the same dep pays cache-hit price.
fn install_ruby_in(
    reg: &Registry,
    name: &str,
    r: &RubyFormula,
    stack: &mut Vec<String>,
) -> Result<()> {
    if stack.iter().any(|s| s == name) {
        bail!("dependency cycle: {} -> {name}", stack.join(" -> "));
    }
    let version = r
        .version
        .clone()
        .context("formula without a resolvable version")?;
    let url = r.url.clone().context("formula without a source url")?;
    let sha256 = r
        .sha256
        .clone()
        .context("formula without a source sha256")?;
    let plan = r.plan.clone().context(format!(
        "{name}: ruby formula uses install steps outside the supported subset:\n    - {}",
        r.unsupported.join("\n    - ")
    ))?;

    stack.push(name.to_string());
    let result = (|| {
        for dep in &r.deps {
            if let Some(v) = installed_version(&dep.name) {
                // Resolve the registry's idea of the dep to compare
                // majors; a missing registry entry with the dep
                // already installed still counts as satisfied.
                let required: Option<String> = match reg.lookup(&dep.name)? {
                    Some(FormulaInfo::Native(f)) => Some(f.version.clone()),
                    Some(FormulaInfo::Ruby(dr)) => dr.version.clone(),
                    Some(FormulaInfo::Cask(_)) | None => None,
                };
                let satisfied = match &required {
                    None => true,
                    Some(req) => same_major(&v, req),
                };
                if satisfied {
                    println!("==> Dependency {} {v}: already installed", dep.name);
                    continue;
                }
                println!(
                    "==> Dependency {}: {v} installed, need {} — installing alongside",
                    dep.name,
                    required.as_deref().unwrap_or("?")
                );
            }
            match reg.lookup(&dep.name)? {
                Some(FormulaInfo::Native(f)) => {
                    install(&dep.name, &f)?;
                }
                Some(FormulaInfo::Ruby(dr)) => {
                    install_ruby_in(reg, &dep.name, &dr, stack)?;
                }
                Some(FormulaInfo::Cask(_)) | None => {
                    bail!("{name}: dependency {} is not in the registry", dep.name)
                }
            }
        }
        install_plan(name, &version, &sha256, &url, BuildPlan::Ruby(plan))
    })();
    stack.pop();
    result
}

/// "Close enough": same major version segment — except zerover
/// (semver 0.x), where the minor is the compatibility boundary, so
/// `0.4.x` only satisfies `0.4.y`. `2.12.3` satisfies any `2.x`; a
/// different major, or a different 0.minor, does not.
fn same_major(installed: &str, required: &str) -> bool {
    fn seg(v: &str, n: usize) -> &str {
        v.split('.').nth(n).unwrap_or("")
    }
    if seg(installed, 0) != seg(required, 0) {
        return false;
    }
    if seg(installed, 0) == "0" {
        return seg(installed, 1) == seg(required, 1);
    }
    true
}

fn install_plan(
    name: &str,
    version: &str,
    sha256: &str,
    source: &str,
    plan: BuildPlan,
) -> Result<()> {
    let root = shine_root();
    let cell = root.join("Cellar").join(name).join(version);
    ensure!(!cell.exists(), "{name} {version} is already installed");
    let started = std::time::Instant::now();
    let cache = cache::Cache::open();

    // Cache key: source sha256 + build-system tag + artifact names.
    // Ruby builds use the `ruby` tag — a translated plan is a
    // different build from a native declaration of the same source.
    // The executor revision rides along: a translator fix changes the
    // build it produces, so stale artifacts must not hit.
    const EXECUTOR_REV: &str = "r2";
    let (system_tag, declared_bins) = match &plan {
        BuildPlan::Native { system, bins } => (system.to_string(), bins.clone()),
        BuildPlan::Ruby(p) => (
            format!("ruby-{EXECUTOR_REV}"),
            p.bins.iter().map(|b| b.dest.clone()).collect::<Vec<_>>(),
        ),
    };
    let auto_bins = ["*auto*".to_string()];
    let key = cache::Cache::key(
        sha256,
        &system_tag,
        if declared_bins.is_empty() {
            // ruby plans without bin.install discover their artifacts
            // after the build; the key pins the build, not the names.
            &auto_bins
        } else {
            &declared_bins
        },
    );

    // Cache hit: no download, no compile. The key is rooted in the
    // formula's sha256, which was verified on the build that filled
    // the cache.
    let (artifacts_src, dest_names) = match cache.get(&key) {
        Some(entry) => {
            let names = if declared_bins.is_empty() {
                let mut names: Vec<String> = std::fs::read_dir(entry.dir.join("bin"))
                    .context("cache entry has no artifacts")?
                    .flatten()
                    .filter(|e| e.path().is_file())
                    .filter_map(|e| e.file_name().into_string().ok())
                    .collect();
                names.sort();
                ensure!(!names.is_empty(), "cache entry {key} is empty");
                names
            } else {
                for bin in &declared_bins {
                    ensure!(
                        cache.artifact(&entry, bin).exists(),
                        "cache entry {key} is missing {bin}"
                    );
                }
                declared_bins
                    .iter()
                    .map(|b| {
                        std::path::Path::new(b)
                            .file_name()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_else(|| b.clone())
                    })
                    .collect()
            };
            println!("==> Using cached build of {name} {version}");
            if verbose() {
                println!("           {key}");
            }
            (entry.dir.join("bin"), names)
        }
        None => {
            let ext = archive_ext(source)?;
            let archive = root
                .join("Store/downloads")
                .join(format!("{name}-{version}.src{ext}"));
            if archive.exists() {
                if verbose() {
                    println!("cached:    {}", archive.display());
                }
            } else {
                println!("==> Downloading {name} {version}");
                if verbose() {
                    println!("           {source}");
                }
                let n = fetch::download(source, &archive)?;
                if verbose() {
                    println!("           {n} bytes");
                }
            }
            let got = fetch::sha256_file(&archive)?;
            ensure!(
                got == sha256,
                "sha256 mismatch for {name}: expected {sha256}, got {got}",
            );
            if verbose() {
                println!("verified:  sha256 ok");
            }

            let build_dir = root.join("Store/build").join(format!("{name}-{version}"));
            let _ = std::fs::remove_dir_all(&build_dir);
            fetch::extract_tarball(&archive, &build_dir)?;
            let src = fetch::build_root(&build_dir);
            let stage = build_dir.join(".moonshine-stage");

            match &plan {
                BuildPlan::Native { system, bins } => {
                    println!("==> Building {name} {version} ({system})");
                    build::build(*system, &src, &stage, Some(cache.ccache_dir()), Some(&root))?;
                    let found = build::find_artifacts(&src, &stage, bins)?;
                    let names = found
                        .iter()
                        .map(|p| {
                            p.file_name()
                                .map(|s| s.to_string_lossy().to_string())
                                .unwrap_or_default()
                        })
                        .collect::<Vec<_>>();
                    let dir = cache.put(&key, name, version, &names, &found)?.dir;
                    (dir.join("bin"), names)
                }
                BuildPlan::Ruby(p) => {
                    println!("==> Building {name} {version}");
                    build::run_plan(p, &src, &stage, Some(cache.ccache_dir()), Some(&root))?;
                    let found = build::find_ruby_artifacts(p, &src, &stage)?;
                    let names = found.iter().map(|(_, n)| n.clone()).collect::<Vec<_>>();
                    let paths: Vec<PathBuf> = found.iter().map(|(p, _)| p.clone()).collect();
                    let dir = cache.put(&key, name, version, &names, &paths)?.dir;
                    (dir.join("bin"), names)
                }
            }
        }
    };

    let cell_bin = cell.join("bin");
    std::fs::create_dir_all(&cell_bin)?;
    let prefix_bin = root.join("bin");
    std::fs::create_dir_all(&prefix_bin)?;
    for fname in &dest_names {
        let src = artifacts_src.join(fname);
        let dest = cell_bin.join(fname);
        // Hard link from the cache; the cache keeps the inode alive.
        #[cfg(unix)]
        if std::fs::hard_link(&src, &dest).is_err() {
            std::fs::copy(&src, &dest).with_context(|| format!("staging {}", src.display()))?;
        }
        #[cfg(not(unix))]
        std::fs::copy(&src, &dest).with_context(|| format!("staging {}", src.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755))?;
        }
        let link = prefix_bin.join(fname);
        let _ = std::fs::remove_file(&link);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&dest, &link)?;
        #[cfg(not(unix))]
        std::fs::copy(&dest, &link)?;
    }

    println!(
        "{name} {version} installed ({:.1}s) — {} binaries in {}",
        started.elapsed().as_secs_f64(),
        dest_names.len(),
        prefix_bin.display()
    );
    lock_upsert(name, version, sha256, &key)?;
    Ok(())
}

fn lock_path() -> PathBuf {
    shine_root().join("shine.lock")
}

fn lock_upsert(name: &str, version: &str, sha256: &str, key: &str) -> Result<()> {
    let path = lock_path();
    let mut l = lock::Lock::load(&path)?;
    l.upsert(
        name,
        lock::LockEntry {
            version: version.to_string(),
            sha256: sha256.to_string(),
            key: key.to_string(),
        },
    );
    l.save(&path)
}

fn lock_remove(name: &str) -> Result<()> {
    let path = lock_path();
    let mut l = lock::Lock::load(&path)?;
    l.remove(name);
    l.save(&path)
}

fn uninstall(name: &str) -> Result<()> {
    let root = shine_root();
    let cell = root.join("Cellar").join(name);
    if !cell.exists() {
        // Cell already gone (wrecked prefix, partial uninstall) — the
        // lock entry, if any, is the remaining truth to clean up.
        let path = lock_path();
        let l = lock::Lock::load(&path)?;
        if l.entries.contains_key(name) {
            lock_remove(name)?;
            println!("uninstalled: {name} (cell was already gone; lock entry removed)");
            return Ok(());
        }
        bail!("{name}: not installed");
    }
    if let Ok(entries) = std::fs::read_dir(root.join("bin")) {
        for e in entries.flatten() {
            let p = e.path();
            match std::fs::read_link(&p) {
                Ok(t) if t.starts_with(&cell) => {
                    let _ = std::fs::remove_file(&p);
                }
                _ => {}
            }
        }
    }
    std::fs::remove_dir_all(&cell)?;
    lock_remove(name)?;
    println!("uninstalled: {name}");
    Ok(())
}

fn list() -> Result<()> {
    let cellar = shine_root().join("Cellar");
    let mut rows = Vec::new();
    if let Ok(names) = std::fs::read_dir(&cellar) {
        let mut names: Vec<_> = names
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        names.sort();
        for name in names {
            let mut versions: Vec<_> = std::fs::read_dir(&name)?
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            versions.sort();
            for v in versions {
                rows.push(format!(
                    "{} {}",
                    name.file_name().and_then(|s| s.to_str()).unwrap_or("?"),
                    v.file_name().and_then(|s| s.to_str()).unwrap_or("?")
                ));
            }
        }
    }
    // Casks: Caskroom cells, marked as such.
    if let Ok(names) = std::fs::read_dir(caskroom()) {
        let mut names: Vec<_> = names
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_dir()
                    && p.file_name()
                        .map(|f| f.to_string_lossy() != ".build")
                        .unwrap_or(false)
            })
            .collect();
        names.sort();
        for name in names {
            let mut versions: Vec<_> = std::fs::read_dir(&name)?
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            versions.sort();
            for v in versions {
                rows.push(format!(
                    "{} {} (cask)",
                    name.file_name().and_then(|s| s.to_str()).unwrap_or("?"),
                    v.file_name().and_then(|s| s.to_str()).unwrap_or("?")
                ));
            }
        }
    }
    if rows.is_empty() {
        println!("nothing installed");
    } else {
        for r in rows {
            println!("{r}");
        }
    }
    Ok(())
}

fn update_registry() -> Result<()> {
    let root = registry_root();
    if root.join(".git").exists() {
        // Older clones may carry a rewritten (ssh) remote from user git
        // config — pin it back to the canonical https URL.
        let _ = git(&[
            "-C",
            &root.to_string_lossy(),
            "remote",
            "set-url",
            "origin",
            REGISTRY_URL,
        ]);
        git(&["-C", &root.to_string_lossy(), "pull", "--ff-only"])?;
    } else if root.exists() && std::fs::read_dir(&root)?.next().is_some() {
        // A non-git registry (e.g. a native x86_64.yaml checkout) is
        // left exactly as it is — update only manages git clones.
        println!("homebrew-core: not a git checkout, left as-is");
    } else {
        if let Some(parent) = root.parent() {
            std::fs::create_dir_all(parent)?;
        }
        git(&[
            "clone",
            "--depth",
            "1",
            "--single-branch",
            REGISTRY_URL,
            &root.to_string_lossy(),
        ])?;
    }
    match Registry::open(&root) {
        Ok(_) => println!("homebrew-core: updated"),
        Err(e) => println!("homebrew-core: unusable: {e:#}"),
    }

    // Casks: second registry (homebrew/cask). Failure here is not
    // fatal — formulae still work.
    let croot = cask_registry_root();
    let cask_result = if croot.join(".git").exists() {
        let _ = git(&[
            "-C",
            &croot.to_string_lossy(),
            "remote",
            "set-url",
            "origin",
            CASK_REGISTRY_URL,
        ]);
        git(&["-C", &croot.to_string_lossy(), "pull", "--ff-only"])
    } else {
        std::fs::create_dir_all(&croot)?;
        git(&[
            "clone",
            "--depth",
            "1",
            "--single-branch",
            CASK_REGISTRY_URL,
            &croot.to_string_lossy(),
        ])
    };
    match cask_result {
        Ok(()) => println!("homebrew-cask: updated"),
        Err(e) => println!("homebrew-cask: unavailable ({e:#})"),
    }
    Ok(())
}

/// Installed package names (Cellar cell dirs), sorted.
fn installed() -> Vec<String> {
    let cellar = shine_root().join("Cellar");
    let mut names: Vec<String> = std::fs::read_dir(&cellar)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

/// Newest installed version string for a package, if any.
fn installed_version(name: &str) -> Option<String> {
    let cell = shine_root().join("Cellar").join(name);
    let mut versions: Vec<String> = std::fs::read_dir(&cell)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    versions.sort();
    versions.pop().or_else(|| cask_installed_version(name))
}

fn upgrade_one(reg: &Registry, name: &str) -> Result<()> {
    let Some(current) = installed_version(name) else {
        bail!("{name}: not installed");
    };
    match reg.lookup(name)? {
        Some(FormulaInfo::Native(f)) => {
            if f.version == current {
                println!("{name} {current}: up to date");
                return Ok(());
            }
            println!("{name}: {current} -> {}", f.version);
            install(name, &f)?;
            // Prune every other version; `install` relinked the bins.
            let cell = shine_root().join("Cellar").join(name);
            for e in std::fs::read_dir(&cell)?.flatten() {
                let v = e.file_name().to_string_lossy().to_string();
                if v != f.version {
                    std::fs::remove_dir_all(e.path())?;
                }
            }
        }
        Some(FormulaInfo::Ruby(r)) => {
            let Some(rv) = &r.version else {
                bail!("{name}: ruby formula without a resolvable version");
            };
            if rv == &current {
                println!("{name} {current}: up to date");
                return Ok(());
            }
            println!("{name}: {current} -> {rv}");
            install_ruby_in(reg, name, &r, &mut Vec::new())?;
            // Prune every other version; the install relinked the bins.
            let cell = shine_root().join("Cellar").join(name);
            for e in std::fs::read_dir(&cell)?.flatten() {
                let v = e.file_name().to_string_lossy().to_string();
                if v != *rv {
                    std::fs::remove_dir_all(e.path())?;
                }
            }
        }
        Some(FormulaInfo::Cask(c)) => {
            if c.auto_updates {
                println!("{name} {current}: auto-updates itself");
                return Ok(());
            }
            let rv = if c.latest {
                "latest".to_string()
            } else {
                c.version
                    .clone()
                    .context("cask without a version and not :latest")?
            };
            if rv == current {
                println!("{name} {current}: up to date");
                return Ok(());
            }
            println!("{name}: {current} -> {rv}");
            uninstall_cask(name, false)?;
            install_cask(name, &c)?;
        }
        None => bail!("{name}: no such formula in the registry"),
    }
    Ok(())
}

fn doctor() -> Result<()> {
    let mut problems = 0;
    let mut check = |ok: bool, msg: String| {
        if !ok {
            problems += 1;
        }
        println!("{} {msg}", if ok { "ok:  " } else { "FAIL:" });
    };

    check(
        std::env::consts::ARCH == "x86_64",
        format!("arch is x86_64 (found {})", std::env::consts::ARCH),
    );
    // Spec floor: macOS 26. SHINE_MIN_OS_MAJOR overrides it — the test
    // hook CI runners below Tahoe use to run the same suite.
    let min_os: u32 = std::env::var("SHINE_MIN_OS_MAJOR")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(26);
    let os_ok = std::process::Command::new("sw_vers")
        .arg("-productVersion")
        .output()
        .ok()
        .map(|o| {
            let v = String::from_utf8_lossy(&o.stdout);
            let major: u32 = v
                .trim()
                .split('.')
                .next()
                .and_then(|m| m.parse().ok())
                .unwrap_or(0);
            major >= min_os
        })
        .unwrap_or(false);
    check(os_ok, format!("macOS {min_os} or above"));

    let root = shine_root();
    check(root.exists(), format!("prefix exists ({})", root.display()));
    if root.exists() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&root)
                .map(|m| m.permissions().mode())
                .unwrap_or(0);
            check(mode & 0o002 == 0, "prefix not world-writable".to_string());
        }
    }

    let reg = registry_root();
    match Registry::open(&reg) {
        Ok(r) => check(true, format!("registry usable ({})", r.source_kind())),
        Err(e) => check(false, format!("registry unusable: {e:#}")),
    }

    check(
        cache::Cache::open().ccache_dir().parent().is_some(),
        "global cache reachable (SHINE_CACHE or ~/.moonshine)".into(),
    );

    let bin_dir = root.join("bin");
    let mut broken = 0;
    if let Ok(entries) = std::fs::read_dir(&bin_dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_symlink() && !p.exists() {
                broken += 1;
                println!("      broken link: {}", p.display());
            }
        }
    }
    check(
        broken == 0,
        format!("no broken links in {}", bin_dir.display()),
    );

    let mut conflicts = 0;
    for name in installed() {
        let cell = shine_root().join("Cellar").join(&name);
        let n = std::fs::read_dir(&cell)
            .map(|d| d.flatten().filter(|e| e.path().is_dir()).count())
            .unwrap_or(0);
        if n > 1 {
            conflicts += 1;
            println!("      {name}: {n} versions in cellar");
        }
    }
    check(conflicts == 0, "no version conflicts".to_string());

    // Lock ↔ Cellar drift: pinned entries whose cell is gone.
    let lock_path = root.join("shine.lock");
    if lock_path.exists() {
        let l = lock::Lock::load(&lock_path)?;
        let mut drift = 0;
        for (name, e) in &l.entries {
            let cell = shine_root().join("Cellar").join(name).join(&e.version);
            if !cell.exists() {
                drift += 1;
                println!("      lock pins {name} {} but the cell is gone", e.version);
            }
        }
        check(drift == 0, "lock matches cellar".to_string());
    } else {
        check(true, "no lock file (nothing pinned yet)".to_string());
    }

    if problems == 0 {
        println!("doctor: all clear");
    } else {
        bail!("doctor: {problems} problem(s) found");
    }
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("shine: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    if cli.verbose {
        VERBOSE.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    match cli.command {
        Command::Install { pkg } => {
            let reg = open_registry()?;
            match reg.lookup(&pkg)? {
                Some(FormulaInfo::Native(f)) => install(&pkg, &f)?,
                Some(FormulaInfo::Ruby(r)) => install_ruby(&pkg, &r)?,
                Some(FormulaInfo::Cask(c)) => install_cask(&pkg, &c)?,
                None => bail!("{pkg}: no such formula"),
            }
        }
        Command::Uninstall { pkg, zap } => {
            // A cask uninstalls differently; try cask first.
            let is_cask = cask_installed_version(&pkg).is_some()
                && !shine_root().join("Cellar").join(&pkg).exists();
            if is_cask {
                uninstall_cask(&pkg, zap)?
            } else {
                if zap {
                    bail!("{pkg}: --zap applies to casks only");
                }
                uninstall(&pkg)?
            }
        }
        Command::List => list()?,
        Command::Upgrade { pkg } => {
            // SHINE_SKIP_UPDATE=1: test hook — the e2e cache-hit gates
            // time the install, not a registry clone.
            if std::env::var("SHINE_SKIP_UPDATE").ok().as_deref() != Some("1") {
                update_registry()?;
            }
            let reg = open_registry()?;
            match pkg {
                Some(p) => upgrade_one(&reg, &p)?,
                None => {
                    let names = installed();
                    if names.is_empty() {
                        println!("nothing installed");
                    }
                    for name in names {
                        upgrade_one(&reg, &name)?;
                    }
                }
            }
        }
        Command::Doctor => doctor()?,

        Command::Update => update_registry()?,

        Command::Info { pkg } => {
            let reg = open_registry()?;
            match reg.lookup(&pkg)? {
                Some(FormulaInfo::Native(f)) => {
                    println!("{} {}", pkg, f.version);
                    if let Some(d) = &f.description {
                        println!("  description: {d}");
                    }
                    if let Some(h) = &f.homepage {
                        println!("  homepage:    {h}");
                    }
                    println!("  source:      {} ({})", f.source, reg.source_kind());
                    println!("  sha256:      {}", f.sha256);
                    if let Some(b) = f.build {
                        println!("  build:       {b}");
                    }
                    if !f.install.bin.is_empty() {
                        println!("  bins:        {}", f.install.bin.join(", "));
                    }
                }
                Some(FormulaInfo::Ruby(r)) => {
                    println!("{} {}", pkg, r.version.as_deref().unwrap_or("?"));
                    if let Some(d) = &r.description {
                        println!("  description: {d}");
                    }
                    if let Some(h) = &r.homepage {
                        println!("  homepage:    {h}");
                    }
                    if let Some(u) = &r.url {
                        println!("  source:      {u} ({})", reg.source_kind());
                    }
                    if let Some(s) = &r.sha256 {
                        println!("  sha256:      {s}");
                    }
                    match &r.plan {
                        Some(p) => println!(
                            "  build:       ruby plan ({} steps, {} bins)",
                            p.steps.len(),
                            if p.bins.is_empty() {
                                "auto-discovered"
                            } else {
                                "declared"
                            }
                        ),
                        None => {
                            println!("  build:       unsupported ruby subset");
                            for u in &r.unsupported {
                                println!("    - {u}");
                            }
                        }
                    }
                    if !r.complete {
                        println!(
                            "  note:        outside the supported ruby subset — details may be missing"
                        );
                    }
                }
                Some(FormulaInfo::Cask(c)) => {
                    let version = if c.latest {
                        "latest".to_string()
                    } else {
                        c.version.clone().unwrap_or_else(|| "?".to_string())
                    };
                    println!("{pkg} {version} (cask)");
                    if let Some(d) = &c.desc {
                        println!("  description: {d}");
                    }
                    if let Some(h) = &c.homepage {
                        println!("  homepage:    {h}");
                    }
                    if let Some(u) = &c.url {
                        println!("  url:         {u}");
                    }
                    if c.no_check {
                        println!("  sha256:      :no_check");
                    } else if let Some(s) = &c.sha256 {
                        println!("  sha256:      {s}");
                    }
                    if !c.apps.is_empty() {
                        let names: Vec<_> = c.apps.iter().map(|a| a.src.as_str()).collect();
                        println!("  apps:        {}", names.join(", "));
                    }
                    if !c.binaries.is_empty() {
                        println!("  binaries:    {}", c.binaries.len());
                    }
                    if !c.pkgs.is_empty() {
                        println!("  pkgs:        {} (system installer)", c.pkgs.len());
                    }
                    if c.auto_updates {
                        println!("  note:        auto-updates itself; `shine upgrade` skips it");
                    }
                    if let Some(min) = c.min_os {
                        println!("  requires:    macOS {min}+");
                    }
                }
                None => bail!("{pkg}: no such formula"),
            }
        }

        Command::Search { query } => {
            let reg = open_registry()?;
            let hits = reg.search(&query)?;
            if hits.is_empty() {
                println!("no matches for {query:?}");
            }
            for h in hits {
                println!("{h}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::same_major;

    #[test]
    fn close_enough_version_rules() {
        assert!(same_major("2.12.3", "2.14.1"));
        assert!(!same_major("2.12.3", "3.0.0"));
        assert!(same_major("0.4.7", "0.4.9"));
        assert!(!same_major("0.4.7", "0.5.0"));
        assert!(same_major("1.0", "1.9.9"));
        assert!(!same_major("1.0", "0.9"));
    }
}
