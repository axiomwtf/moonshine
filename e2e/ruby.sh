#!/bin/bash
# e2e: the ruby-formula path (§4) — a real homebrew-core formula, no
# x86_64.yaml, parsed into an install plan, built, cached.
#
# Gate: install succeeds, the binary runs, and a reinstall is a cache
# hit under 1 second.
#
# Run: e2e/ruby.sh   (needs network: a shallow homebrew-core clone and
# one source tarball on the first run)

set -eu

cd "$(dirname "$0")/.."
SHINE="$(pwd)/target/release/shine"
if [ ! -x "$SHINE" ]; then
    echo "e2e: build first (cargo build --release)" >&2
    exit 1
fi

ROOT="$(mktemp -d /tmp/shine-ruby-e2e.XXXXXX)"
trap 'rm -rf "$ROOT"' EXIT
export SHINE_ROOT="$ROOT"
export SHINE_SKIP_UPDATE=1

# Real registry: shallow clone homebrew-core once per machine, reuse
# after — the formula corpus is the fixture.
CACHE_REGISTRY="$HOME/.cache/shine-e2e/homebrew-core"
if [ ! -d "$CACHE_REGISTRY/.git" ]; then
    mkdir -p "$(dirname "$CACHE_REGISTRY")"
    git clone --depth 1 https://github.com/Homebrew/homebrew-core "$CACHE_REGISTRY"
fi
ln -s "$CACHE_REGISTRY" "$ROOT/registry"

fail() { echo "e2e: FAIL: $*" >&2; exit 1; }
now_ms() { perl -MTime::HiRes=time -e 'printf "%d", time * 1000'; }

echo "== info: hello translates to a plan"
"$SHINE" info hello | grep -q "ruby plan" || fail "hello does not translate to an install plan"

echo "== install: hello from source"
"$SHINE" install hello > "$ROOT/install.log" 2>&1 || {
    cat "$ROOT/install.log"; fail "install hello failed"; }
# A warm machine-wide cache makes the first install a hit — both paths
# prove the ruby registry was used to resolve.
grep -q "ruby plan\|Using cached build" "$ROOT/install.log" || {
    cat "$ROOT/install.log"; fail "install did not use the ruby plan path"; }

echo "== run: the built binary works"
OUT="$("$ROOT/bin/hello")"
[ "$OUT" = "Hello, world!" ] || fail "expected 'Hello, world!', got '$OUT'"

echo "== reinstall: cache hit under 1000ms"
"$SHINE" uninstall hello > /dev/null
T0="$(now_ms)"
"$SHINE" install hello > "$ROOT/reinstall.log" 2>&1 || {
    cat "$ROOT/reinstall.log"; fail "reinstall failed"; }
T1="$(now_ms)"
DT=$((T1 - T0))
grep -q "Using cached build" "$ROOT/reinstall.log" || fail "reinstall was not a cache hit"
[ "$DT" -lt 1000 ] || fail "cache-hit reinstall took ${DT}ms (gate: <1000ms)"

echo "e2e: ruby path OK (${DT}ms cache hit)"
