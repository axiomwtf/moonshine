//! Cask reader (§4b): homebrew/cask formulae are parsed as data, like
//! formulae. A cask installs upstream-built GUI software — the one
//! deliberate exception to source-only, chosen by AXIOM: `.app`
//! bundles land in the Caskroom and link into /Applications, CLI
//! binaries land in `bin/`, `.pkg` packages run the system installer.
//! A cask outside the recognized subset is refused by line.

#[derive(Debug, Clone, PartialEq)]
pub struct Artifact {
    /// Path as written in the cask, relative to the archive root once
    /// `#{appdir}` is stripped.
    pub src: String,
    /// Name it installs under (app rename / binary target).
    pub target: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CaskFormula {
    pub token: String,
    pub name: Option<String>,
    pub desc: Option<String>,
    pub homepage: Option<String>,
    /// None + `latest` → the cask declares `version :latest`.
    pub version: Option<String>,
    pub latest: bool,
    /// None + `no_check` → the cask declares `sha256 :no_check`.
    pub sha256: Option<String>,
    pub no_check: bool,
    /// URL template with `#{...}` interpolations, resolved at install.
    pub url: Option<String>,
    /// `app "X.app"` stanzas: (src, target).
    pub apps: Vec<Artifact>,
    /// `binary "..."` stanzas: CLI entry points to link into `bin/`.
    pub binaries: Vec<Artifact>,
    /// `pkg "X.pkg"` stanzas: system-installer packages.
    pub pkgs: Vec<String>,
    /// Archive inside the outer artifact to extract as well.
    pub nested_container: Option<String>,
    /// Minimum macOS major from `depends_on macos:`.
    pub min_os: Option<u32>,
    /// `depends_on arch:` restrictions.
    pub intel_only: bool,
    pub arm_only: bool,
    pub auto_updates: bool,
    /// `#{arch}`/`#{os}` overrides from the `arch`/`os` stanzas.
    pub arch_arm: Option<String>,
    pub arch_intel: Option<String>,
    pub os: Option<String>,
    /// `uninstall quit:` / app identifiers to quit before removal.
    pub quit: Vec<String>,
    /// `zap trash:`/`delete:` paths, expanded to HOME on uninstall.
    pub zap: Vec<String>,
    /// `pkgutil "id"` receipt, forgotten on uninstall.
    pub pkgutil: Option<String>,
    /// `installer manual:` — shine refuses; brew also only prints.
    pub manual: Option<String>,
}

fn quoted(line: &str) -> Vec<String> {
    line.split('"')
        .skip(1)
        .step_by(2)
        .map(|s| s.to_string())
        .collect()
}

/// macOS symbol → major version, for `depends_on macos:`.
fn macos_symbol(sym: &str) -> Option<u32> {
    Some(match sym.trim_matches(|c: char| !c.is_alphanumeric()) {
        "catalina" => 10,
        "big_sur" | "bigsur" => 11,
        "monterey" => 12,
        "ventura" => 13,
        "sonoma" => 14,
        "sequoia" => 15,
        "tahoe" => 26,
        _ => return None,
    })
}

/// Value after a `key:` in a stanza line. Handles both plain quoted
/// values and `on_system_conditional(macos: "x", linux: "y")` calls —
/// for those, the macos branch is this machine's answer.
fn value_after(t: &str, key: &str) -> Option<String> {
    let after = t.split(key).nth(1)?;
    let rest = after.trim_start_matches([' ', '"']).trim();
    if rest.starts_with("on_system_conditional") {
        quoted(rest).into_iter().next()
    } else {
        quoted(after).into_iter().next()
    }
}

pub fn parse(token: &str, text: &str) -> CaskFormula {
    let mut c = CaskFormula {
        token: token.to_string(),
        ..Default::default()
    };
    let mut in_zap = false;
    // Ruby continues statements with a trailing comma — per-arch
    // sha256 tables span lines; join first.
    let mut joined: Vec<String> = Vec::new();
    let mut acc: Option<String> = None;
    for line in text.lines() {
        let l = line.trim().to_string();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let cur = match acc.take() {
            Some(mut a) => {
                a.push(' ');
                a.push_str(&l);
                a
            }
            None => l,
        };
        if cur.ends_with(',') {
            acc = Some(cur);
        } else {
            joined.push(cur);
        }
    }
    if let Some(a) = acc {
        joined.push(a);
    }
    for line in &joined {
        let t = line.as_str();
        if t == "]" {
            in_zap = false;
            continue;
        }
        // Ruby assignments inside do-blocks (livecheck strategies etc.)
        // share stanza prefixes (`version = release.dig(...)`) — never
        // treat them as DSL stanzas.
        if t.split_whitespace().nth(1) == Some("=") {
            continue;
        }
        if in_zap {
            for s in quoted(t) {
                c.zap.push(s);
            }
            continue;
        }
        if t.starts_with("version ") {
            if t.contains(":latest") {
                c.latest = true;
            } else if let Some(v) = quoted(t).into_iter().next() {
                // Old-style "ver:sha1:sha2" — the version is segment one.
                c.version = Some(v.split(':').next().unwrap_or(&v).to_string());
            }
        } else if t.starts_with("sha256 ") {
            if t.contains(":no_check") {
                c.no_check = true;
            } else if t.contains("intel:") {
                // Per-arch table: take this machine's hash.
                let after = t.split("intel:").nth(1).unwrap_or("");
                c.sha256 = quoted(after).into_iter().next();
            } else if let Some(h) = quoted(t).into_iter().next() {
                c.sha256 = Some(h);
            }
        } else if t.starts_with("url ") && c.url.is_none() {
            c.url = quoted(t).into_iter().next();
        } else if t.starts_with("name ") && c.name.is_none() {
            c.name = quoted(t).into_iter().next();
        } else if t.starts_with("desc ") {
            c.desc = quoted(t).into_iter().next();
        } else if t.starts_with("homepage ") {
            c.homepage = quoted(t).into_iter().next();
        } else if t.starts_with("app ") {
            let strs = quoted(t);
            if let Some(src) = strs.first().cloned() {
                let target = t
                    .contains("target:")
                    .then(|| strs.get(1).cloned())
                    .flatten();
                c.apps.push(Artifact { src, target });
            }
        } else if t.starts_with("binary ") {
            let strs = quoted(t);
            if let Some(src) = strs.first().cloned() {
                let target = t
                    .contains("target:")
                    .then(|| strs.get(1).cloned())
                    .flatten();
                c.binaries.push(Artifact { src, target });
            }
        } else if t.starts_with("pkg ") {
            if let Some(p) = quoted(t).into_iter().next() {
                c.pkgs.push(p);
            }
        } else if t.starts_with("nested_container") {
            c.nested_container = quoted(t).into_iter().next();
        } else if t.starts_with("depends_on") {
            if t.contains("macos:") {
                let after = t.split("macos:").nth(1).unwrap_or("");
                let sym = after
                    .trim_start_matches(|c: char| !c.is_alphanumeric())
                    .trim_end_matches(|c: char| !c.is_alphanumeric() && c != '_');
                if let Some(major) = macos_symbol(sym) {
                    c.min_os = Some(c.min_os.unwrap_or(major).max(major));
                }
            }
            if t.contains("arch:") {
                c.intel_only |= t.contains(":intel");
                c.arm_only |= t.contains(":arm") || t.contains(":arm64");
            }
        } else if t.starts_with("auto_updates") {
            c.auto_updates = t.contains("true");
        } else if t.starts_with("arch ") {
            // arch arm: "a", intel: "b" (or on_system_conditional).
            if t.contains("arm:") {
                c.arch_arm = value_after(t, "arm:");
            }
            if t.contains("intel:") {
                c.arch_intel = value_after(t, "intel:");
            }
        } else if t.starts_with("os ") {
            if t.contains("macos:") {
                c.os = value_after(t, "macos:");
            } else {
                c.os = quoted(t).into_iter().next();
            }
        } else if t.starts_with("uninstall") && t.contains("quit:") {
            let after = t.split("quit:").nth(1).unwrap_or("");
            c.quit.extend(quoted(after));
        } else if t.starts_with("zap") && t.contains('[') {
            in_zap = true;
        } else if t.starts_with("pkgutil") {
            c.pkgutil = quoted(t).into_iter().next();
        } else if t.starts_with("installer") && t.contains("manual:") {
            c.manual = quoted(t).into_iter().next();
        }
    }
    c
}

/// One version-method hop from the cask DSL. Returns None for unknown
/// methods — the caller refuses the cask rather than guessing a URL.
fn version_op(v: &str, op: &str) -> Option<String> {
    match op {
        "major" => Some(v.split('.').next().unwrap_or(v).to_string()),
        "minor" => v.split('.').nth(1).map(|s| s.to_string()),
        "patch" => v.split('.').nth(2).map(|s| s.to_string()),
        "major_minor" => Some(v.split('.').take(2).collect::<Vec<_>>().join(".")),
        "major_minor_patch" => Some(v.to_string()),
        "no_dots" => Some(v.replace('.', "")),
        "dots_to_underscores" => Some(v.replace('.', "_")),
        "strip" => Some(v.replace('.', "")),
        _ => None,
    }
}

/// Resolve `#{...}` interpolations in a cask URL (or app path) at
/// install time. Unknown interpolations are an error, never a guess.
pub fn interp(
    template: &str,
    c: &CaskFormula,
    now_year: i32,
    now_month: u32,
) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = template;
    while let Some(i) = rest.find("#{") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        let Some(j) = after.find('}') else {
            return Err(format!("unterminated interpolation in {template:?}"));
        };
        let expr = &after[..j];
        rest = &after[j + 1..];
        let chain: Vec<&str> = expr.split('.').collect();
        match chain[0] {
            "version" => {
                let Some(v) = c.version.as_deref() else {
                    return Err("#{version} used in a version :latest cask".to_string());
                };
                let mut cur = v.to_string();
                let mut applied = false;
                for op in &chain[1..] {
                    match *op {
                        // csv = the version with dots as commas.
                        "csv" => cur = cur.replace('.', ","),
                        "first" | "second" | "third" => {
                            let idx = match *op {
                                "first" => 0,
                                "second" => 1,
                                _ => 2,
                            };
                            cur = cur
                                .split(',')
                                .nth(idx)
                                .ok_or_else(|| format!("version {v:?} has no csv segment {idx}"))?
                                .to_string();
                            applied = true;
                        }
                        _ => {
                            cur = version_op(&cur, op)
                                .ok_or_else(|| format!("unsupported version method .{op}"))?;
                            applied = true;
                        }
                    }
                }
                if !applied {
                    cur = v.to_string();
                }
                out.push_str(&cur);
            }
            "arch" => {
                let a = if cfg!(target_arch = "aarch64") {
                    c.arch_arm.clone().unwrap_or_else(|| "arm".to_string())
                } else {
                    c.arch_intel.clone().unwrap_or_else(|| "intel".to_string())
                };
                out.push_str(&a);
            }
            "os" => out.push_str(c.os.as_deref().unwrap_or("mac")),
            "language" => out.push_str("en-US"),
            "token" => out.push_str(&c.token),
            "appdir" => out.push_str("{APPDIR}"),
            "year" => out.push_str(&now_year.to_string()),
            "month" => out.push_str(&format!("{now_month:02}")),
            other => {
                return Err(format!("unsupported interpolation #{{{other}}}"));
            }
        }
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GHOSTTY: &str = r##"cask "ghostty" do
  version "1.4.0"
  sha256 "3a02075dbd24318d778426af41dee5507d53ecc4578ede96912ec9ce6d18d3e8"

  url "https://release.files.ghostty.org/#{version}/Ghostty.dmg"
  name "Ghostty"
  desc "Terminal emulator that uses platform-native UI and GPU acceleration"
  homepage "https://ghostty.org/"

  auto_updates true
  depends_on macos: :ventura

  app "Ghostty.app"
end
"##;

    #[test]
    fn ghostty_cask_parses() {
        let c = parse("ghostty", GHOSTTY);
        assert_eq!(c.version.as_deref(), Some("1.4.0"));
        assert_eq!(
            c.sha256.as_deref(),
            Some("3a02075dbd24318d778426af41dee5507d53ecc4578ede96912ec9ce6d18d3e8")
        );
        assert_eq!(c.apps.len(), 1);
        assert_eq!(c.apps[0].src, "Ghostty.app");
        assert_eq!(c.min_os, Some(13));
        assert!(c.auto_updates);
        assert!(c.url.as_deref().unwrap().contains("#{version}"));
    }

    #[test]
    fn version_methods_resolve() {
        let mut c = CaskFormula {
            version: Some("1.22.3".to_string()),
            ..Default::default()
        };
        assert_eq!(
            interp("https://x/#{version.csv.second}.zip", &c, 2026, 12).unwrap(),
            "https://x/22.zip"
        );
        assert_eq!(
            interp("https://x/#{version.csv.first.no_dots}.zip", &c, 2026, 12).unwrap(),
            "https://x/1.zip"
        );
        assert_eq!(
            interp("https://x/#{version.no_dots}.zip", &c, 2026, 12).unwrap(),
            "https://x/1223.zip"
        );
        assert_eq!(
            interp("https://x/#{version.dots_to_underscores}.zip", &c, 2026, 12).unwrap(),
            "https://x/1_22_3.zip"
        );
        assert_eq!(
            interp("https://x/#{version.major_minor}.zip", &c, 2026, 12).unwrap(),
            "https://x/1.22.zip"
        );
        c.version = None;
        assert!(interp("#{version}", &c, 2026, 12).is_err());
    }

    #[test]
    fn arch_os_and_unknown_interps() {
        let c = CaskFormula::default();
        assert_eq!(
            interp("https://x/#{arch}/#{os}.dmg", &c, 2026, 12).unwrap(),
            "https://x/intel/mac.dmg"
        );
        assert_eq!(
            interp("https://x/#{token}-#{year}-#{month}.zip", &c, 2026, 3).unwrap(),
            "https://x/-2026-03.zip"
        );
        assert_eq!(
            interp("https://x/#{appdir}/tool", &c, 2026, 12).unwrap(),
            "https://x/{APPDIR}/tool"
        );
        assert!(interp("https://x/#{wow}.zip", &c, 2026, 12).is_err());
    }

    #[test]
    fn binary_cask_with_target_and_latest() {
        let text = r##"cask "tool" do
  version :latest
  sha256 :no_check

  url "https://example.com/tool.zip"
  app "Inner.app", target: "Renamed.app"
  binary "tool/bin/tt", target: "tt2"
end
"##;
        let c = parse("tool", text);
        assert!(c.latest);
        assert!(c.no_check);
        assert_eq!(c.apps[0].target.as_deref(), Some("Renamed.app"));
        assert_eq!(c.binaries[0].src, "tool/bin/tt");
        assert_eq!(c.binaries[0].target.as_deref(), Some("tt2"));
    }

    #[test]
    fn zap_and_requirements_parse() {
        let text = r##"cask "z" do
  version "1.0"
  sha256 "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
  url "https://example.com/z.zip"

  depends_on arch: :arm64
  depends_on macos: ">= :sequoia"

  app "Z.app"

  uninstall quit: "com.z.app"
  zap trash: [
    "~/.cache/z",
    "~/Library/Preferences/com.z.app.plist",
  ]
end
"##;
        let c = parse("z", text);
        assert!(c.arm_only);
        assert_eq!(c.min_os, Some(15));
        assert_eq!(c.quit, vec!["com.z.app".to_string()]);
        assert_eq!(c.zap.len(), 2);
    }

    #[test]
    fn livecheck_assignment_does_not_hijack_version() {
        // dotnet-sdk regression: `version = release.dig("sdk", "version")`
        // inside a do-block must not overwrite `version "11.0.100"`.
        let text = r##"cask "dotnet-sdk" do
  version "11.0.100"
  sha256 "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"

  url "https://example.com/dotnet-sdk-#{version}-osx-#{arch}.pkg"

  arch arm: "arm64", intel: "x64"

  livecheck do
    url "https://example.com/#{version.major_minor}/releases.json"
    strategy :json do |json|
      version = json.dig("sdk", "version")
      next unless version&.match(/^11\./)
      version
    end
  end

  pkg "dotnet-sdk-#{version.csv.first}-osx-#{arch}.pkg"
end
"##;
        let c = parse("dotnet-sdk", text);
        assert_eq!(c.version.as_deref(), Some("11.0.100"));
        assert!(c.latest == false);
        let (y, m) = (2025, 12);
        let url = interp(c.url.as_deref().unwrap(), &c, y, m).unwrap();
        assert_eq!(url, "https://example.com/dotnet-sdk-11.0.100-osx-x64.pkg");
    }
}
