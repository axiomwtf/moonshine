#!/bin/bash
# e2e: full lifecycle of the shine CLI against a throwaway prefix (§10).
#
# Gate: every step passes AND the cache-hit upgrade completes in under
# 1 second — the "source ≈ precompiled" claim, enforced as a test.
#
# Run: e2e/run.sh   (needs network for the two source tarballs on the
# first run; the global cache makes every later run hit)

set -eu

cd "$(dirname "$0")/.."
SHINE="$(pwd)/target/release/shine"
if [ ! -x "$SHINE" ]; then
    echo "e2e: build first (cargo build --release)" >&2
    exit 1
fi

ROOT="$(mktemp -d /tmp/shine-e2e.XXXXXX)"
trap 'rm -rf "$ROOT"' EXIT
export SHINE_ROOT="$ROOT"
export SHINE_SKIP_UPDATE=1
mkdir -p "$ROOT/registry"

now_ms() { perl -MTime::HiRes=time -e 'printf "%d", time * 1000'; }

fail() { echo "e2e: FAIL: $*" >&2; exit 1; }
expect() { # expect <needle> <command...>
    local needle="$1"; shift
    "$@" > "$ROOT/last.out" 2>&1 || true
    grep -q "$needle" "$ROOT/last.out" || fail "expected '$needle' in: $* — got:
$(cat "$ROOT/last.out")"
}

echo "== fixture: hello formula"
HELLO_URL="https://ftp.gnu.org/gnu/hello/hello-2.12.2.tar.gz"
mkdir -p "$ROOT/Store/downloads"
curl -sL -o "$ROOT/Store/downloads/hello-2.12.2.src.tar.gz" "$HELLO_URL"
SHA="$(shasum -a 256 "$ROOT/Store/downloads/hello-2.12.2.src.tar.gz" | cut -d' ' -f1)"
cat > "$ROOT/registry/x86_64.yaml" <<EOF
formulae:
  hello:
    version: "2.12.2"
    description: GNU hello, the classic greeting
    source: $HELLO_URL
    sha256: "$SHA"
    build: configure
    install:
      bin: [bin/hello]
EOF

echo "== install (cold build)"
"$SHINE" install hello
expect "hello 2.12.2" "$SHINE" list

echo "== binary runs"
OUT="$("$ROOT/bin/hello")"
[ "$OUT" = "Hello, world!" ] || fail "hello printed: $OUT"

echo "== lock pins it"
grep -q "hello	2.12.2	$SHA" "$ROOT/shine.lock" || fail "lock does not pin hello 2.12.2"

echo "== doctor all clear"
"$SHINE" doctor | grep -q "doctor: all clear" || fail "doctor not all clear after install"

echo "== upgrade: version bump, cache-hit gate < 1000ms"
sed -i '' 's/version: "2.12.2"/version: "2.12.3"/' "$ROOT/registry/x86_64.yaml"
START="$(now_ms)"
"$SHINE" upgrade hello > "$ROOT/upgrade.out" 2>&1 || fail "upgrade failed:
$(cat "$ROOT/upgrade.out")"
ELAPSED="$(( $(now_ms) - START ))"
[ "$ELAPSED" -lt 1000 ] || fail "cache-hit upgrade took ${ELAPSED}ms — the gate is <1000ms"
grep -q "Using cached build" "$ROOT/upgrade.out" || fail "upgrade was not a cache hit:
$(cat "$ROOT/upgrade.out")"
grep -q "hello	2.12.3" "$ROOT/shine.lock" || fail "lock not updated to 2.12.3"
"$ROOT/bin/hello" | grep -q "Hello, world!" || fail "upgraded binary broken"
echo "   upgrade: ${ELAPSED}ms (gate <1000ms)"

echo "== uninstall"
"$SHINE" uninstall hello > /dev/null
expect "nothing installed" "$SHINE" list
"$SHINE" doctor | grep -q "doctor: all clear" || fail "doctor not clean after uninstall"

echo "e2e: PASS (upgrade gate: ${ELAPSED}ms)"
