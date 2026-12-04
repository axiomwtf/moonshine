# moonshine

**Homebrew for Intel Macs. One binary. First-class x86_64 forever.**

moonshine is a package manager for x86_64 macOS, targeting Tahoe (26) and above on Intel hardware, owned by AXIOM. It installs, updates, and removes command-line software from Homebrew's registry, always from source: fetch, verify, compile, link. There are no bottles and no prebuilt binaries of any kind. It exists because Homebrew's Intel support is dying as the platform does; its entire reason to exist is first-class x86_64 forever.

> **Status:** `0.2.1` (in development)

## Why

- **One binary.** `shine` is a single static binary. No Ruby, no helper scripts, no system dependencies beyond the base OS.
- **x86_64-first is the identity, not a phase.** Built for Intel Macs, compiled on Intel Macs. Never arm64, never Rosetta.
- **No bottles. Every install compiles from source** — and never the same compile twice: a build cache keyed by source hash makes every install after the first a hard-linked, offline, ~0.02s cache hit. Measured: jq cold build 81s, warm install 0.024s.
- **No sudo, ever.** Everything lives in `~/.moonshine` — prefix, Cellar, store, cache.
- **Hard-linked store.** Identical files across packages and versions share inodes, so disk usage stays near-zero.
- **No daemons.** No background updaters, no launchd entries, no auto-update, no phone-home. `shine` runs when you run it.
- **Clean room.** No Homebrew code. No Ruby.

## Naming

| Name | Role |
|------|------|
| `Moonshine` | The package manager: formulae, source builds, store, prefix |
| `shine` | CLI binary |

## Usage

```bash
shine install <pkg>          # resolve, fetch source, compile, link
shine uninstall <pkg>        # unlink + remove, prune empty deps
shine search <query>         # formula name + description
shine info <pkg>             # version, source, build system
shine list                   # installed, in cell order
shine update                 # refresh the registry (Homebrew/homebrew-core)
shine upgrade [pkg]          # update + reinstall, one package or all
shine doctor                 # health check: prefix perms, broken links, version conflicts, OS in range
```

## Formulae and the registry

Moonshine carries no formula repository of its own — it reads Homebrew's registry (`Homebrew/homebrew-core`) directly. `shine update` shallow-clones or pulls it into `~/.moonshine/registry`. Resolution at the registry root:

```
$ROOT/x86_64.yaml exists?  →  it is the formula set; nothing else is read
otherwise                  →  Homebrew's Ruby formulae, parsed in place
```

`x86_64.yaml` is the native format — one YAML file that replaces Ruby parsing entirely when present:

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

The Ruby fallback parses formulae as data — never `eval`s them. The stable block yields `desc`, `homepage`, `url`, `sha256`, `version`; the `def install` block is translated into a typed plan of standard build steps (configure with a staged prefix, make, cmake, cargo, `bin.install`, `inreplace`), which the executor runs staged like any native build. `depends_on` resolves recursively, with an installed dep accepted when versions are close enough (same major; for 0.x, same minor). Man pages and docs are skipped — shine ships executables only. Anything outside that subset is reported unsupported, by line, and the formula is refused rather than silently mis-built. Every dep build lands in the global cache permanently — the second formula needing it pays a cache hit.

**Casks** (`homebrew/cask`, cloned by `shine update`) install GUI apps and upstream binaries: `.app` bundles into the Caskroom with links in `/Applications`, `binary` stanzas into `bin/`, `.pkg` via the system installer. Formulae build from source, always; casks install upstream builds as upstream ships them.

There are no bottles. Every install is: resolve, compile (or reuse), link. The global cache at `~/.moonshine/` — shared by every prefix, holding deps only, never sources — means the first build of a source pays full price once, and every install after it is a hard-linked, offline cache hit; with ccache installed, even seemingly cold builds (new versions, fresh prefixes) hit cache for unchanged files. Measured on the reference machine: jq 1.7.1 cold build ~81s, cache-hit reinstall ~0.024s. Sources live in the prefix and are deletable at will — delete `~/.moonshine` entirely and everything reinstalls at cache speed.

## Layout

```
~/.moonshine/
├── registry/                # Homebrew/homebrew-core, shallow clone
│   └── x86_64.yaml          # optional native formula file — wins when present
├── Cellar/<name>/<version>/ # real files, one dir per installed version
├── Store/                   # sources: downloads + build trees — deletable
└── shine.lock               # pinned state

.moonshine/                  # global cache: machine-wide, outside any prefix
├── artifacts/               # built deps, keyed by source+system+bins+arch+os
└── cache/                   # compiler cache (used when ccache is installed)
```

## Independence

Moonshine does not know Sunset exists. It is a general-purpose package manager and treats everything, including any AXIOM software, as ordinary packages. Sunset's setup installs Moonshine — that is Sunset's behavior, not a Moonshine feature. There is no Sunset-specific code, formulae, or reporting here.

## Building from source

```bash
cargo build --release
cargo run -- doctor
```

Rust, edition 2024, static binary — same build discipline as honeybun.

## Spec

The full specification is in [`SPEC.md`](./SPEC.md).
