# Moonshine Specification
**Version:** 0.2.1
**Ownership:** Moonshine is owned by AXIOM
---

## 1. Overview

Moonshine is Homebrew for Intel Macs: a package manager for x86_64 macOS, targeting Tahoe (26) and above on Intel hardware. It installs, updates, and removes command-line software from Homebrew's registry, always from source: fetch, verify, compile, link. There are no bottles and no prebuilt binaries of any kind.

**The output is always exactly one file: `shine`.** No helper scripts, no Ruby runtime, no system dependencies beyond the base OS. Every command compiles down to a single static binary. If `shine` cannot produce one binary, it fails with an error. It does not produce partial output.

No Homebrew code. No Ruby. Rust, clean room. Moonshine exists because Homebrew's Intel support is dying as the platform does; its entire reason to exist is first-class x86_64 forever.

---

## 2. Naming

| Name | Role |
|------|------|
| `Moonshine` | The package manager: formulae, source builds, store, prefix |
| `shine` | CLI binary (`shine install`, `shine doctor`, ...) |

---

## 3. Architecture

One static binary. No runtime files beyond its own prefix.

```
shine (CLI) → Moonshine core (resolver, installer, store)
```

### Layout

```
~/.moonshine/                    # default prefix, no sudo, ever
├── registry/                # Homebrew/homebrew-core, shallow clone
│   └── x86_64.yaml          # optional native formula file — wins when present
├── Cellar/<name>/<version>/ # real files, one dir per installed version
├── Store/                   # sources: downloads + build trees — deletable
└── shine.lock               # pinned state: name, version, source sha256, cache key per line

.moonshine/                  # global cache: machine-wide, outside any prefix
├── artifacts/               # built deps, keyed by source+system+bins+arch+os
└── cache/                   # compiler cache (used when ccache is installed)
```

- The prefix holds sources and installed files; the global cache holds only deps — never sources. Deleting `~/.moonshine` entirely is safe: everything reinstalls from the global cache at cache speed.

- `bin/` shims are symlinks into the Cellar; uninstall prunes them.
- Hard-link store shared across installs (same inode reuse model as honeybun's `.cinm`): identical files across packages and versions cost near-zero disk.
- Everything lives in the prefix. Nothing transient is ever written outside it and the system temp dir.

---

## 4. Formulae and the registry

Moonshine carries no formula repository of its own. It reads Homebrew's registry — `Homebrew/homebrew-core` — directly:

- `shine update` shallow-clones (first run) or pulls homebrew-core into `~/.moonshine/registry`. No mirrors, no re-hosting, no vendored formula set.
- At the registry root, resolution is:

```
$ROOT/x86_64.yaml exists?  →  it is the formula set; nothing else is read
otherwise                  →  Homebrew's Ruby formulae, parsed in place
```

### x86_64.yaml

The native format. One YAML file at the registry root; when present it replaces Ruby parsing entirely:

```yaml
formulae:
  fd:
    version: "10.2.0"
    source: https://github.com/sharkdp/fd/archive/refs/tags/v10.2.0.tar.gz
    sha256: "…"
    build: cargo
    install:
      bin: [target/release/fd]
```

- `build`: one of `cargo`, `make`, `cmake`, `configure`. Moonshine never runs arbitrary script hooks.
- The fields are the whole story: version, source, sha256, optional description/homepage, build, install paths.
- `install.bin` paths are relative to the build root; for `configure`, `make install` stages into a build-tree prefix and paths resolve against that staging prefix first.

### Ruby fallback (parsed, translated, executed staged)

Without `x86_64.yaml`, the Ruby formulae are read in place from the same checkout. A minimal reader extracts `desc`, `homepage`, `url`, `sha256`, and `version` from the stable block — formulae are data, never `eval`ed. The `def install` block is likewise parsed as data, then translated into a small typed plan of the standard build steps: `./configure` (prefix forced into the staging dir), `make`/`gmake`, `cmake`, `cargo install --root <prefix>`, `bin.install` (including `=>` renames), `inreplace` (global replace, like Homebrew's), heredoc writes, `rm`, and allowlisted tools (`meson`, `ninja`, `python3`, `go`, `autoreconf`, …). Homebrew's pathname helpers (`#{prefix}`, `#{bin}`, `#{share}`, `#{doc}`, …) resolve to staging-prefix paths at parse time, and `%w[]` bindings with `<<` appends and `*args` splats are evaluated. `if`/`unless` conditions this platform can answer (`OS.mac?`, `OS.linux?`, `build.head?`) are evaluated; unknown ones refuse the formula. Man pages, docs, and other non-binary installs are skipped — shine ships executables only. Head-only and linux-only lines are dropped.

Anything outside that subset — unrecognized commands, unknown `std_*` splats, unresolvable conditionals — is reported unsupported, by line, and the formula is refused rather than silently mis-built. A translated plan runs staged exactly like a native build and shares the same cache, keyed under its own tag with an executor revision, so a translated build never collides with a native one of the same source and a translator fix invalidates stale cached artifacts.

**Dependencies.** `depends_on` entries (required and `:build`; `:test`, `:optional`, platform tags, and `head do` blocks dropped) resolve recursively against the registry before the parent builds. An installed dep satisfies the requirement when versions are close enough: same major, or — zerover (semver 0.x) — same major and minor. Anything else installs the registry version alongside. Every dep build lands in the global cache permanently: the first formula needing a dep pays the build, every later one — same machine, any prefix — pays a cache hit.

### Casks (GUI apps and upstream binaries)

Casks are Homebrew's second registry — `homebrew/cask`, cloned to `~/.moonshine/casks` by `shine update` and read in place like formulae. **Policy, set by AXIOM: formulae are built from source, always; casks install upstream-built software as upstream built it.** There is no source-build pretense for an `.app` bundle, and no pretend-compiling of one. Formulae and casks never share a cache.

The cask reader parses the cask as data: `version` (including `:latest`), `sha256` (per-arch tables resolved to this machine's; `:no_check` honored), the `url` template with its interpolations resolved at install time (`#{version}` with `.major`/`.minor`/`.patch`/`.csv.N`/`.no_dots`/`.dots_to_underscores`/`.major_minor` chains, `#{arch}`/`#{os}` from `arch`/`os` stanzas and `on_system_conditional`, `#{token}`, `#{language}`, `#{year}`, `#{month}`), `app` stanzas (with `target:` renames), `binary` stanzas, `pkg` stanzas, `nested_container`, `depends_on macos:`/`arch:` requirements, and `auto_updates`.

- **`.app` casks:** the artifact (dmg via `hdiutil`, zip, tar) is extracted into the Caskroom (`~/.moonshine/Caskroom/<cask>/<version>`), declared `.app` bundles move into the cell, and links land in `/Applications` (override: `SHINE_APPS_DIR`). An existing non-link at the destination is never clobbered.
- **Binary casks:** `binary` stanzas copy into the cell and link into the shine `bin/`.
- **`.pkg` casks:** run `sudo installer -pkg … -target /` — the user's password, in their terminal, exactly like brew. The `pkgutil` receipt is recorded.
- **Uninstall** removes the links, the cell, and (with `--zap`) the cask's `zap trash:` paths; running apps are quit best-effort and `pkgutil` receipts are forgotten.
- **Upgrades** respect `auto_updates` — a self-updating app is skipped, not double-updated.
- A cask whose URL or artifacts use interpolations shine cannot resolve is refused, by expression, never guessed.

---

## 5. Source builds

There are no bottles. Formulae are never fetched as prebuilt binaries — every formula install is: resolve, compile (or reuse), link. The one exception is casks (§4b), which install upstream-built GUI software exactly as upstream ships it, by explicit AXIOM decision.

- **The global cache closes the gap.** One machine-wide cache at `~/.moonshine/` (override: `SHINE_CACHE`), shared by every prefix, holds deps only — never sources. Artifact entries are keyed by source sha256 + build system + declared bins + arch + OS; the compiler-cache layer (ccache, used when installed) makes *seemingly cold* builds — new versions, patched formulae, fresh prefixes — hit cache for every unchanged source file. The first build of a given source pays full price once; that is the irreducible cost of shipping no prebuilt binaries, and Moonshine does not hide it. Every install after it is a hard-linked, offline cache hit. You never pay the same compile twice.
- **Measured, not vibes:** on the reference machine (Intel Mac, Tahoe-era), a full jq 1.7.1 configure build is ~81s; the cache-hit reinstall of the same source is ~0.024s — three orders of magnitude below any bottle download. First-build full price is the one honest exception, and it is paid exactly once per source per machine.
- Builds are aggressively parallel and aggressively cached; downloads live in the prefix (`Store/`), and sha256 is verified on every cold install regardless of cache.
- The registry is Homebrew's; the compiled output is the user's own machine's.

---

## 6. Commands

```
shine install <pkg>          # resolve, fetch source, compile, link
shine uninstall <pkg>        # unlink + remove, prune empty deps
shine search <query>         # formula name + description
shine info <pkg>            # version, source, build system
shine list                   # installed, in cell order
shine update                 # refresh the registry (Homebrew/homebrew-core)
shine upgrade [pkg]          # update + reinstall, one package or all
shine doctor                 # health check: prefix perms, broken links, version conflicts, OS in range
```

- `shine doctor` is Moonshine's own health check (the `brew doctor` analog). It knows nothing about any other AXIOM project.
- All commands are one-shot. No daemon, no resident state, no launchd entries, no auto-update, no phone-home.

---

## 7. Independence rule

**Moonshine does not know Sunset exists.** It is a general-purpose package manager for Intel Macs and treats everything — including any AXIOM software — as ordinary packages. Sunset's setup always installs Moonshine for the user (never optional, per the Sunset spec); that is Sunset's behavior, not a Moonshine feature, and it does not make Sunset a Moonshine package or Moonshine a Sunset component. Moonshine has no Sunset-specific code, formulae, or reporting.

---

## 8. Licensing

Apache 2.0. NOTICE files carry upstream attributions for vendored code, if any ever is.

---

## 9. Benchmarks (measured)

Measured on the real reference machine — an Intel Mac (x86_64) on macOS 26 (Tahoe), the exact target class — under normal desktop load, using the standard `cargo build --release` binary. No tuning, no benchmark rig.

| Operation | Time | Notes |
|-----------|------|-------|
| jq 1.7.1 cold build (configure, full C build incl. bundled oniguruma) | 81.1s wall (98s user, 214% CPU) | full price, paid once per source per machine |
| jq 1.7.1 cache-hit reinstall | **0.024s** | offline, hard link from global cache — three orders of magnitude below any bottle download |
| hello 2.12.2 cold build (configure) | 49.3s | same shape as jq |
| hello cache-hit install in a **fresh prefix** | 0.025s | the global cache at work: a "seemingly cold" machine hits |
| version-bump upgrade (2.12.2 → 2.12.3, same source) | 0.016s | registry refresh + prune included; faster than any bottle download |
| `shine doctor` | <0.1s | 9 read-only checks |

The claim, stated honestly: **cold builds pay full price exactly once per source per machine** — that is the irreducible cost of shipping no prebuilt binaries. Everything after that first build — reinstall, version bump, fresh prefix, shared source across packages — runs at cache speed, which beats precompiled. The ccache layer (used when installed) additionally discounts *seemingly cold* builds: new versions and patched formulae hit cache for every unchanged source file.

---

## 10. E2E quality gate

- `e2e/run.sh`: the full lifecycle against a throwaway prefix — fixture registry, install, run the binary, list, lock, doctor, version bump + upgrade, uninstall, doctor clean.
- **Gate:** every step passes **and** the upgrade (cache hit) completes in under 1 second. Below that, the "source ≈ precompiled" claim is broken and the gate fails — speed is a test, not a slogan.

---

## 11. Notes

- No Homebrew code. No Ruby. Clean room.
- Rust, edition 2024, static binary, same build discipline as honeybun.
- x86_64-first is the identity, not a phase: arm64 support would be a new spec version, not a silent default.
- Axiom philosophy ("no sidecars: companion files and helper processes count as bugs") applies at full strength — a package manager is where daemons and update agents breed, so Moonshine's runtime footprint is exactly one short-lived process per command.
