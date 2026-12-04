//! Ruby formula reader (§4): Homebrew's formulae are parsed, never
//! `eval`ed. The stable block is read as data; `def install` is
//! translated into a small, typed step plan that the executor runs
//! staged. Anything outside the recognized subset is reported by line
//! — a formula is never partially guessed into a wrong build.

#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// ./configure (prefix forced into the staging dir)
    Configure { args: Vec<String> },
    /// make / gmake; empty args means parallel default target
    Make { cmd: String, args: Vec<String> },
    /// cmake configure + build (install runs via make install step)
    Cmake { args: Vec<String> },
    /// cargo install --root <stage>
    CargoInstall,
    /// allowlisted build tool invoked with quoted args
    Shell { program: String, args: Vec<String> },
    /// inreplace "file", "from", "to" — a textual patch, applied to
    /// the first occurrence
    Inreplace {
        file: String,
        from: String,
        to: String,
    },
    /// rm of a staged file — best-effort, missing is fine
    Rm { path: String },
    /// heredoc write: `(share/"x").write <<~EOS` — a staged file
    /// created with literal content
    WriteFile { path: String, content: String },
    /// bin.install declaration — resolved at artifact collection
    InstallBin,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BinOut {
    /// Path as written in the formula, relative to the build root or stage.
    pub src: String,
    /// File name it lands under in the Cellar bin/.
    pub dest: String,
}

/// A `depends_on` entry. `build` marks `=> :build` — needed to
/// compile the parent, not at runtime. `:test`, `:optional`,
/// `:recommended` and platform-tag deps are not dependencies of the
/// install and are dropped at parse time.
#[derive(Debug, Clone, PartialEq)]
pub struct Dep {
    pub name: String,
    pub build: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct InstallPlan {
    pub steps: Vec<Step>,
    pub bins: Vec<BinOut>,
    /// Formula lines outside the supported subset.
    pub unsupported: Vec<String>,
}

impl InstallPlan {
    pub fn installable(&self) -> bool {
        !self.steps.is_empty() || !self.bins.is_empty()
    }
}

#[derive(Debug, Clone, Default)]
pub struct RubyFormula {
    pub description: Option<String>,
    pub homepage: Option<String>,
    pub url: Option<String>,
    pub sha256: Option<String>,
    pub version: Option<String>,
    /// `depends_on` formulae, in declaration order.
    pub deps: Vec<Dep>,
    /// Some → the def install block translated cleanly enough to run.
    pub plan: Option<InstallPlan>,
    /// Formula lines outside the supported subset (empty when a plan
    /// exists).
    pub unsupported: Vec<String>,
    /// False when the expected source fields were not all found.
    pub complete: bool,
}

fn quoted_strings(line: &str) -> Vec<String> {
    line.split('"')
        .skip(1)
        .step_by(2)
        .map(|s| s.to_string())
        .collect()
}

fn basename(p: &str) -> String {
    p.rsplit('/').next().unwrap_or(p).to_string()
}

/// Body of `def install`, up to its same-indented `end`.
fn def_install_slice(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines
        .iter()
        .position(|l| l.trim_end() == "  def install" || l.trim_start() == "def install")?;
    let indent = lines[start].len() - lines[start].trim_start().len();
    let endtok = format!("{}end", " ".repeat(indent));
    let mut i = start + 1;
    while i < lines.len() {
        if lines[i].trim_end() == endtok {
            return Some(lines[start + 1..i].join("\n"));
        }
        i += 1;
    }
    None
}

/// The stable block: from `stable do` to its two-space-indented `end`
/// (Homebrew's block style). Formulae without one use the whole file —
/// the source `url`/`sha256` precede the bottle block there, so the
/// first match is the source's.
fn stable_slice(text: &str) -> &str {
    let Some(i) = text.find("stable do") else {
        return text;
    };
    let rest = &text[i..];
    let end = rest
        .lines()
        .skip(1)
        .position(|l| l.trim_end() == "  end")
        .map(|n| rest.lines().take(n + 1).map(|l| l.len() + 1).sum::<usize>())
        .unwrap_or(rest.len());
    &rest[..end.min(rest.len())]
}

fn version_from_url(url: &str) -> Option<String> {
    let file = url.rsplit('/').next()?;
    let stem = file
        .split_once(".tar.")
        .map(|(s, _)| s)
        .or_else(|| file.split_once(".tgz").map(|(s, _)| s))
        .or_else(|| file.split_once(".zip").map(|(s, _)| s))
        .unwrap_or(file);
    // The version is the last dash/underscore segment that looks like
    // one: `fd-10.2.0` -> `10.2.0`, `v1.2.3` -> `1.2.3`, `x-1.2.3` -> `1.2.3`.
    let candidate = stem.rsplit(['-', '_']).next().unwrap_or(stem);
    let candidate = candidate
        .strip_prefix('v')
        .filter(|s| s.starts_with(|c: char| c.is_ascii_digit()))
        .unwrap_or(candidate);
    (!candidate.is_empty() && candidate.starts_with(|c: char| c.is_ascii_digit()))
        .then(|| candidate.to_string())
}

/// Homebrew pathname helpers resolve to staging-prefix paths at
/// parse time: `#{prefix}` → the prefix, `#{bin}` → prefix/bin,
/// `#{share}` → prefix/share, `#{doc}` → prefix/share/doc/<name>, …
fn subst_vars(s: &str, name: &str) -> String {
    let p = "{SHINE_PREFIX}";
    s.replace("#{prefix}", p)
        .replace("#{HOMEBREW_PREFIX}", p)
        .replace("#{bin}", &format!("{p}/bin"))
        .replace("#{sbin}", &format!("{p}/sbin"))
        .replace("#{lib}", &format!("{p}/lib"))
        .replace("#{include}", &format!("{p}/include"))
        .replace("#{share}", &format!("{p}/share"))
        .replace("#{libexec}", &format!("{p}/libexec"))
        .replace("#{etc}", &format!("{p}/etc"))
        .replace("#{var}", &format!("{p}/var"))
        .replace("#{man}", &format!("{p}/share/man"))
        .replace("#{info}", &format!("{p}/share/info"))
        .replace("#{doc}", &format!("{p}/share/doc/{name}"))
        .replace("#{pkgshare}", &format!("{p}/share/{name}"))
        .replace("#{name}", name)
}

/// Split a call's argument tail on top-level commas (quote-aware).
fn split_top(rest: &str) -> Vec<String> {
    let mut toks = Vec::new();
    let mut cur = String::new();
    let mut in_str = false;
    for c in rest.chars() {
        match c {
            '"' => {
                in_str = !in_str;
                cur.push(c);
            }
            ',' if !in_str => {
                toks.push(cur.trim().to_string());
                cur = String::new();
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        toks.push(cur.trim().to_string());
    }
    toks
}

fn unquote(tok: &str) -> Option<String> {
    let t = tok.trim();
    t.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .map(|s| s.to_string())
}

fn parse_system(
    rest: &str,
    plan: &mut InstallPlan,
    name: &str,
    vars: &std::collections::HashMap<String, Vec<String>>,
) {
    // Trailing `if <cond>` guards: release-only builds keep lines for
    // OS.mac? / stable; head-only and linux-only lines are skipped.
    let (rest, keep) = match rest.find(" if ") {
        Some(i) => {
            let cond = rest[i + 4..].trim();
            let skip = cond.contains("build.head?")
                || cond.contains("OS.linux?")
                || cond.contains("build.bottle?");
            (rest[..i].trim_end(), !skip)
        }
        None => (rest, true),
    };
    if !keep {
        return;
    }
    let toks = split_top(rest);
    let Some(program) = toks.first().and_then(|t| unquote(t)) else {
        plan.unsupported.push(rest.trim().to_string());
        return;
    };
    let prog = program.as_str();
    let mut args: Vec<String> = Vec::new();

    // *std_*_args splats: the ones we can translate exactly.
    // std_configure_args is [--disable-debug, --disable-dependency-
    // tracking, --prefix=#{prefix}] — the executor injects the prefix
    // anyway, so dropping the splat reproduces it.
    for tok in &toks[1..] {
        if let Some(sp) = tok.strip_prefix("*") {
            match sp {
                "std_cargo_args" if prog == "cargo" => {
                    plan.steps.push(Step::CargoInstall);
                    return;
                }
                "std_cmake_args" if prog == "cmake" => {
                    plan.steps.push(Step::Cmake { args });
                    return;
                }
                "std_configure_args" => {} // dropped; prefix re-added
                other => {
                    if let Some(v) = vars.get(other) {
                        args.extend(v.iter().map(|s| subst_vars(s, name)));
                    } else {
                        plan.unsupported.push(rest.trim().to_string());
                        return;
                    }
                }
            }
        } else if let Some(s) = unquote(tok) {
            args.push(subst_vars(&s, name));
        } else {
            plan.unsupported.push(rest.trim().to_string());
            return;
        }
    }

    if prog.ends_with("configure") {
        let args: Vec<String> = args
            .into_iter()
            .filter(|a| !a.starts_with("--prefix"))
            .collect();
        plan.steps.push(Step::Configure { args });
    } else if prog == "make" || prog == "gmake" {
        plan.steps.push(Step::Make {
            cmd: prog.to_string(),
            args,
        });
    } else if prog == "cmake" {
        plan.steps.push(Step::Cmake { args });
    } else if prog == "cargo" {
        plan.steps.push(Step::CargoInstall);
    } else if matches!(
        prog,
        "meson"
            | "ninja"
            | "python3"
            | "go"
            | "autoreconf"
            | "autoconf"
            | "automake"
            | "libtoolize"
    ) {
        plan.steps.push(Step::Shell {
            program: prog.to_string(),
            args,
        });
    } else {
        plan.unsupported.push(rest.trim().to_string());
    }
}

/// Conditions shine can evaluate on the target platform: macOS, stable,
/// release. Anything else refuses the formula rather than guessing.
fn eval_cond(cond: &str) -> Option<bool> {
    let c = cond.trim().trim_end_matches('?').trim();
    let (neg, c) = match c.strip_prefix('!') {
        Some(rest) => (true, rest.trim()),
        None => (false, c),
    };
    let v = if c.contains("OS.mac") {
        true
    } else if c.contains("OS.linux") || c.contains("build.head") || c.contains("build.bottle") {
        false
    } else {
        return None;
    };
    Some(v != neg)
}

fn parse_inreplace(l: &str, plan: &mut InstallPlan, name: &str) {
    let strs = quoted_strings(l);
    if strs.len() >= 3 {
        plan.steps.push(Step::Inreplace {
            file: subst_vars(&strs[0], name),
            from: strs[1].clone(),
            to: strs[2].clone(),
        });
    } else {
        plan.unsupported.push(l.to_string());
    }
}

fn parse_rm(l: &str, plan: &mut InstallPlan, name: &str) {
    let Some(path) = quoted_strings(l).into_iter().next() else {
        plan.unsupported.push(l.to_string());
        return;
    };
    plan.steps.push(Step::Rm {
        path: subst_vars(&path, name),
    });
}

fn parse_install_call(l: &str, plan: &mut InstallPlan) {
    let dest_ok = l.starts_with("bin.")
        || l.starts_with("sbin.")
        || l.contains("(prefix/\"bin\")")
        || l.contains("(prefix/\"sbin\")");
    if !dest_ok {
        // man pages, docs, config data — shine ships executables
        // only; these are skipped, not fatal.
        return;
    }
    plan.steps.push(Step::InstallBin);
    let strs = quoted_strings(l);
    if l.contains("\" => \"") && strs.len() >= 2 && strs.len().is_multiple_of(2) {
        for pair in strs.chunks(2) {
            plan.bins.push(BinOut {
                src: pair[0].clone(),
                dest: pair[1].clone(),
            });
        }
    } else {
        for s in strs {
            plan.bins.push(BinOut {
                dest: basename(&s),
                src: s,
            });
        }
    }
}

pub fn parse(name: &str, text: &str) -> RubyFormula {
    let stable = stable_slice(text);
    let mut f = RubyFormula::default();
    for line in stable.lines() {
        let t = line.trim_start();
        if f.url.is_none() && t.starts_with("url ") {
            f.url = quoted_strings(t).into_iter().next();
        }
        if f.sha256.is_none() && t.starts_with("sha256") {
            f.sha256 = first_hex64(t);
        }
        if f.version.is_none() && t.starts_with("version ") {
            f.version = quoted_strings(t).into_iter().next();
        }
    }
    // Dep scan: top level and stable block only — a `head do` block's
    // depends_on lines apply to git builds, never to the release.
    let mut in_head = false;
    for line in text.lines() {
        let t = line.trim_start();
        if t == "head do" || t.starts_with("head do ") {
            in_head = true;
            continue;
        }
        if in_head {
            if t == "end" {
                in_head = false;
            }
            continue;
        }
        if f.description.is_none() && t.starts_with("desc ") {
            f.description = quoted_strings(t).into_iter().next();
        }
        if f.homepage.is_none() && t.starts_with("homepage ") {
            f.homepage = quoted_strings(t).into_iter().next();
        }
        if let Some(rest) = t.strip_prefix("depends_on") {
            let rest = rest.trim();
            // `depends_on "foo"`, `depends_on foo: "1.2"` (symbol form
            // with a version constraint — the close-enough rule covers
            // it), `depends_on "foo" => :build`.
            let nm = if rest.starts_with('"') {
                quoted_strings(rest).into_iter().next()
            } else {
                let sym: String = rest
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                (!sym.is_empty()).then_some(sym)
            };
            let Some(nm) = nm else {
                continue; // platform/arch tags name no formula
            };
            let skip = t.contains("=> :test")
                || t.contains("=> :optional")
                || t.contains("=> :recommended")
                || t.contains("arch:")
                || t.contains("macos:")
                || t.contains("xcode:")
                || t.contains("uses_from_macos");
            if !skip && !f.deps.iter().any(|d| d.name == nm) {
                f.deps.push(Dep {
                    name: nm,
                    // `=> :build` or `=> [:build, ...]`
                    build: t.contains(":build"),
                });
            }
        }
    }
    f.version = f
        .version
        .clone()
        .or_else(|| f.url.as_deref().and_then(version_from_url));
    f.complete = f.url.is_some() && f.sha256.is_some() && f.version.is_some();

    let mut plan = InstallPlan::default();
    if let Some(block) = def_install_slice(text) {
        // Ruby continues a statement across lines with a trailing
        // comma; join those first so multi-line system calls parse.
        let mut body: Vec<String> = Vec::new();
        let mut acc: Option<String> = None;
        for raw in block.lines() {
            let l = raw.trim();
            if l.is_empty() || l.starts_with('#') {
                continue;
            }
            let cur = match acc.take() {
                Some(mut a) => {
                    a.push(' ');
                    a.push_str(l);
                    a
                }
                None => l.to_string(),
            };
            if cur.ends_with(',') {
                acc = Some(cur);
            } else {
                body.push(cur);
            }
        }
        if let Some(a) = acc {
            body.push(a);
        }
        // Control-flow frames: `if`/`unless` conditions evaluated for
        // this platform (unknown ones refuse the formula), and `.each
        // do` loops, whose bodies here are symlink bookkeeping —
        // skipped. Skipped bodies still track nesting.
        let mut conds: Vec<bool> = Vec::new();
        let mut loops: usize = 0;
        let mut vars: std::collections::HashMap<String, Vec<String>> = Default::default();
        let mut i = 0;
        while i < body.len() {
            let l = &body[i];
            let t = l.as_str();
            i += 1;
            if let Some(c) = t.strip_prefix("if ") {
                match eval_cond(c) {
                    Some(b) => conds.push(b),
                    None => plan.unsupported.push(l.clone()),
                }
                continue;
            }
            if let Some(c) = t.strip_prefix("unless ") {
                match eval_cond(c) {
                    Some(b) => conds.push(!b),
                    None => plan.unsupported.push(l.clone()),
                }
                continue;
            }
            if t.contains(".each do") || t.contains(".each {") {
                loops += 1;
                continue;
            }
            if t == "end" {
                if loops > 0 {
                    loops -= 1;
                } else if conds.pop().is_none() {
                    plan.unsupported.push(l.clone());
                }
                continue;
            }
            if t == "else" {
                match conds.last_mut() {
                    Some(f) => *f = !*f,
                    None => plan.unsupported.push(l.clone()),
                }
                continue;
            }
            if !conds.iter().all(|&b| b) {
                continue;
            }
            // `args = %w[ ... ]` — word-array binding, possibly across
            // lines until the closing bracket.
            if let Some(var) = t.strip_suffix("= %w[") {
                let mut words: Vec<String> = Vec::new();
                while i < body.len() {
                    let wl = &body[i];
                    i += 1;
                    match wl.split_once(']') {
                        Some((inside, tail)) => {
                            if !tail.trim().is_empty() {
                                plan.unsupported.push(wl.clone());
                            }
                            words.extend(inside.split_whitespace().map(|s| s.to_string()));
                            break;
                        }
                        None => words.extend(wl.split_whitespace().map(|s| s.to_string())),
                    }
                }
                vars.insert(var.trim().to_string(), words);
                continue;
            }
            // `args << "x"` / `args << "x" if OS.mac?`
            if let Some((var, rest)) = t.split_once(" << ") {
                let (val, keep) = match rest.find(" if ") {
                    Some(p) => {
                        let c = rest[p + 4..].trim();
                        let skip = c.contains("build.head?")
                            || c.contains("OS.linux?")
                            || c.contains("build.bottle?");
                        (&rest[..p], !skip)
                    }
                    None => (rest, true),
                };
                if keep && let Some(list) = vars.get_mut(var.trim()) {
                    match unquote(val.trim()) {
                        Some(s) => list.push(s),
                        None => plan.unsupported.push(l.clone()),
                    }
                }
                continue;
            }
            // Symlinks are packaging cosmetics, not build steps — the
            // binaries themselves come from make/cargo installs.
            if t.contains("install_symlink") {
                continue;
            }
            if t.starts_with("ENV.") || t.starts_with("ENV[") {
                continue; // environment fiddling: ignored, not fatal
            }
            if let Some(rest) = t.strip_prefix("system ") {
                parse_system(rest, &mut plan, name, &vars);
            } else if t.starts_with("inreplace ") {
                parse_inreplace(t, &mut plan, name);
            } else if t.starts_with("rm ") || t.starts_with("rm(") || t.starts_with("rm_rf(") {
                parse_rm(t, &mut plan, name);
            } else if t.contains(".write <<") {
                // Heredoc write: consume the body lines up to the tag.
                let tag: String = t
                    .split("<<~")
                    .nth(1)
                    .or_else(|| t.split("<<-").nth(1))
                    .or_else(|| t.split("<<").nth(1))
                    .unwrap_or("")
                    .trim()
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                let mut content: Vec<String> = Vec::new();
                while i < body.len() && body[i].trim() != tag {
                    content.push(body[i].clone());
                    i += 1;
                }
                i += 1; // the tag line
                // `<<~` strips the common indentation.
                let min = content
                    .iter()
                    .filter(|l| !l.trim().is_empty())
                    .map(|l| l.len() - l.trim_start().len())
                    .min()
                    .unwrap_or(0);
                let text = content
                    .iter()
                    .map(|l| &l[min.min(l.len())..])
                    .collect::<Vec<_>>()
                    .join("\n");
                // `(share/"x")` is prefix-relative; a bare "file" is
                // build-tree-relative.
                let stage_relative = t.trim_start().starts_with('(');
                let path = if stage_relative {
                    format!(
                        "{{SHINE_PREFIX}}/{}",
                        quoted_strings(t).first().cloned().unwrap_or_default()
                    )
                } else {
                    quoted_strings(t).first().cloned().unwrap_or_default()
                };
                plan.steps.push(Step::WriteFile {
                    path,
                    content: text,
                });
            } else if t.contains(".install ") || t.contains(".install(") {
                parse_install_call(t, &mut plan);
            } else {
                plan.unsupported.push(l.clone());
            }
        }
    } else {
        plan.unsupported.push("no def install block".to_string());
    }
    if plan.installable() && plan.unsupported.is_empty() {
        f.plan = Some(plan);
    } else {
        f.unsupported = plan.unsupported;
    }
    f
}

fn first_hex64(line: &str) -> Option<String> {
    let b = line.as_bytes();
    for i in 0..b.len().saturating_sub(63) {
        if b[i..i + 64].iter().all(|c| c.is_ascii_hexdigit()) {
            return Some(line[i..i + 64].to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const FD: &str = r##"class Fd < Formula
  desc "Simple, fast and user-friendly alternative to find"
  homepage "https://github.com/sharkdp/fd"
  url "https://github.com/sharkdp/fd/archive/refs/tags/v10.2.0.tar.gz"
  sha256 "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
  license "Apache-2.0"

  def install
    system "cargo", "install", *std_cargo_args
  end

  test do
    system "#{bin}/fd", "--version"
  end
end
"##;

    const AUTOCONF: &str = r#"class Hello < Formula
  desc "GNU hello, the classic greeting"
  homepage "https://www.gnu.org/software/hello/"
  url "https://ftp.gnu.org/gnu/hello/hello-2.12.2.tar.gz"
  sha256 "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"

  def install
    system "./configure", "--disable-debug", "--disable-dependency-tracking",
                          "--prefix=#{prefix}"
    system "make", "install"
  end
end
"#;

    const BIN_INSTALL: &str = r#"class Tool < Formula
  desc "two binaries with a rename"
  homepage "https://example.com"
  url "https://example.com/tool-1.0.tar.gz"
  sha256 "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"

  def install
    system "make"
    bin.install "tool"
    bin.install "extras/tool2" => "tool2"
    man1.install "tool.1"
  end
end
"#;

    #[test]
    fn cargo_formula_translates() {
        let f = parse("fd", FD);
        assert!(f.complete);
        let plan = f.plan.expect("fd should be installable");
        assert_eq!(plan.steps, vec![Step::CargoInstall]);
        assert!(plan.unsupported.is_empty());
    }

    #[test]
    fn autoconf_formula_translates() {
        let f = parse("hello", AUTOCONF);
        let plan = f.plan.expect("hello should be installable");
        assert_eq!(
            plan.steps,
            vec![
                Step::Configure {
                    args: vec![
                        "--disable-debug".into(),
                        "--disable-dependency-tracking".into(),
                    ]
                },
                Step::Make {
                    cmd: "make".into(),
                    args: vec!["install".into()],
                },
            ]
        );
    }

    #[test]
    fn bin_install_collects_artifacts_and_reports_man() {
        let f = parse("tool", BIN_INSTALL);
        let plan = f.plan.expect("tool should be installable");
        assert_eq!(
            plan.steps,
            vec![
                Step::Make {
                    cmd: "make".into(),
                    args: vec![]
                },
                Step::InstallBin,
                Step::InstallBin
            ]
        );
        assert_eq!(plan.bins.len(), 2);
        assert_eq!(
            plan.bins[0],
            BinOut {
                src: "tool".into(),
                dest: "tool".into()
            }
        );
        assert_eq!(
            plan.bins[1],
            BinOut {
                src: "extras/tool2".into(),
                dest: "tool2".into()
            }
        );
    }

    #[test]
    fn version_inferred_from_url() {
        let f = parse("hello", AUTOCONF);
        assert_eq!(f.version.as_deref(), Some("2.12.2"));
    }

    #[test]
    fn std_configure_args_and_head_only_lines() {
        let text = r##"class Hello < Formula
  desc "GNU hello, the classic greeting"
  homepage "https://www.gnu.org/software/hello/"
  url "https://ftp.gnu.org/gnu/hello/hello-2.12.2.tar.gz"
  sha256 "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"

  def install
    ENV.append "LDFLAGS", "-liconv" if OS.mac?
    system "autoreconf", "--force", "--install" if build.head?
    system "./configure", "--disable-dependency-tracking", *std_configure_args
    system "make", "install"
  end
end
"##;
        let f = parse("hello", text);
        let plan = f.plan.expect("real hello shape should be installable");
        assert_eq!(
            plan.steps,
            vec![
                Step::Configure {
                    args: vec!["--disable-dependency-tracking".into()]
                },
                Step::Make {
                    cmd: "make".into(),
                    args: vec!["install".into()]
                },
            ]
        );
    }

    #[test]
    fn deps_parse_and_tags_drop() {
        let text = r##"class Jq < Formula
  desc "Lightweight and flexible command-line JSON processor"
  homepage "https://jqlang.github.io/jq/"
  url "https://github.com/jqlang/jq/releases/download/jq-1.7.1/jq-1.7.1.tar.gz"
  sha256 "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"

  depends_on "oniguruma"
  depends_on "pkg-config" => [:build, :test]
  depends_on "whatever" => :test
  depends_on arch: :x86_64

  def install
    system "./configure", *std_configure_args,
                          "--disable-silent-rules",
                          "--disable-maintainer-mode"
    system "make", "install"
  end
end
"##;
        let f = parse("jq", text);
        assert_eq!(
            f.deps,
            vec![
                Dep {
                    name: "oniguruma".into(),
                    build: false
                },
                Dep {
                    name: "pkg-config".into(),
                    build: true
                },
            ]
        );
        assert!(f.plan.is_some());
    }

    #[test]
    fn conditionals_inreplace_and_rm_translate() {
        let text = r##"class Autoconf < Formula
  desc "Architecture for building other packages"
  homepage "https://www.gnu.org/software/autoconf"
  url "https://ftp.gnu.org/gnu/autoconf/autoconf-2.72.tar.gz"
  sha256 "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"

  def install
    system "./configure", *std_configure_args
    system "make", "install"
    if OS.mac?
      inreplace "bin/autoreconf.in", "libtoolize", "glibtoolize"
      inreplace "man/autoreconf.1", "libtoolize", "glibtoolize"
    end
    if OS.linux?
      inreplace "bin/autoreconf.in", "libtoolize", "linux-only"
    end
    rm(info/"standards.info")
  end
end
"##;
        let f = parse("autoconf", text);
        let plan = f.plan.expect("autoconf shape should be installable");
        assert_eq!(
            plan.steps,
            vec![
                Step::Configure { args: vec![] },
                Step::Make {
                    cmd: "make".into(),
                    args: vec!["install".into()]
                },
                Step::Inreplace {
                    file: "bin/autoreconf.in".into(),
                    from: "libtoolize".into(),
                    to: "glibtoolize".into(),
                },
                Step::Inreplace {
                    file: "man/autoreconf.1".into(),
                    from: "libtoolize".into(),
                    to: "glibtoolize".into(),
                },
                Step::Rm {
                    path: "standards.info".into(),
                },
            ]
        );
    }

    #[test]
    fn incomplete_formula_is_flagged() {
        let f = parse("y", "class Y < Formula\n  desc \"weird\"\nend\n");
        assert!(!f.complete);
        assert!(f.plan.is_none());
    }
}
