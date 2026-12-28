#!/usr/bin/env bash
# Build the box's binary here rather than there.
#
#   ./scripts/cross.sh                 # cargo build --release, for the box
#   ./scripts/cross.sh --tests         # …and the test binaries, to run on the box
#   ./scripts/cross.sh push            # build, then put the binary in the box's staging dir
#                                      # (runs it there, installs nothing, restarts nothing)
#
# Overridable: AIRSANE_TARGET (default armv7-unknown-linux-gnueabihf), AIRSANE_GLIBC
# (default 2.31), AIRSANE_CARGO (extra cargo flags), ZIG (path to zig).
#
# Nothing in this workspace needs a C compiler: libsane and avahi are `dlopen`ed at run
# time, there is no build script and no `libc` crate, so a cross build needs one thing
# only — a linker that writes ARM ELF and knows the box's glibc. zig is both, and the
# glibc is pinned to 2.31 because the box is Ubuntu 20.04: a binary linked against a newer
# one does not start there, which is the one failure mode this script has to get wrong
# loudly rather than quietly.
#
# The standard library comes from a mirror, as the network here will not serve it from
# the default host:
#   RUSTUP_DIST_SERVER=https://rsproxy.cn rustup target add armv7-unknown-linux-gnueabihf
# zig comes from a mirror for the same reason: ziglang.org serves this network ~19 KB/s,
# which is 90 minutes for the archive (the box's route is slower still), while the PyPI
# `ziglang` wheel of the same release comes off https://mirrors.aliyun.com/pypi/simple/ziglang/
# at 3 MB/s — the win_amd64 line for the version wanted. A wheel is a zip, and its `ziglang/`
# directory is the same compiler the archive unpacks to.
#
# Where zig is not on PATH, point ZIG at it:
#   ZIG=~/tools/zig-0.17.1-windows/zig.exe ./scripts/cross.sh
set -euo pipefail

cd "$(dirname "$0")/.."
[ -f .deploy.env ] && . ./.deploy.env

TARGET="${AIRSANE_TARGET:-armv7-unknown-linux-gnueabihf}"
GLIBC="${AIRSANE_GLIBC:-2.31}"

find_zig() {
  if [ -n "${ZIG:-}" ]; then
    command -v "$ZIG" >/dev/null 2>&1 || [ -f "$ZIG" ] || {
      echo "cross.sh: ZIG=$ZIG is not a zig I can run" >&2
      exit 2
    }
    printf '%s\n' "$ZIG"
    return
  fi
  command -v zig 2>/dev/null && return
  # The unpacked-into-a-directory install, which is how zig ships on Windows.
  local guess
  for guess in "$HOME"/tools/zig*/zig.exe "$HOME"/tools/zig*/zig "$HOME"/zig*/zig.exe; do
    [ -f "$guess" ] && { printf '%s\n' "$guess"; return; }
  done
  echo "cross.sh: no zig on PATH and none under ~/tools; set ZIG=/path/to/zig" >&2
  echo "cross.sh: (the box build is still there: ./scripts/deploy.sh build)" >&2
  exit 2
}

ZIG_BIN=$(find_zig)

# cargo hands the linker the gcc-style arguments rustc emits, so the driver has to be the
# thing that already knows the target and the glibc. A wrapper file rather than a
# `linker = "zig cc"` — which is not one program, and cargo has no way to say so.
#
# The zig target is not the cargo target: zig 0.17 has no `armv7` architecture token (the
# arch is `arm`, and the version lives in the cpu), while the ABI suffix and the glibc
# version are the two things the link actually needs. Measured here, rustc's armv7 objects
# and zig's armhf crt objects agree on the EABI flags without a `-mcpu` to force the point.
CASE=$(printf '%s' "$TARGET" | tr 'a-z' 'A-Z' | tr '-' '_')
ZTARGET="arm-linux-gnueabihf.$GLIBC"
CACHE="${AIRSANE_CACHE:-${LOCALAPPDATA:-$HOME/.cache}/airsane}"
mkdir -p "$CACHE"
case "$(uname -s)" in
  MINGW* | MSYS* | CYGWIN*)
    WRAPPER="$CACHE/$CASE-cc.bat"
    printf '@echo off\r\n"%s" cc -target %s -mfloat-abi=hard %%*\r\n' \
      "$(cygpath -w "$ZIG_BIN" 2>/dev/null || printf '%s' "$ZIG_BIN")" "$ZTARGET" >"$WRAPPER"
    ;;
  *)
    WRAPPER="$CACHE/$CASE-cc.sh"
    {
      echo '#!/bin/sh'
      echo "exec \"$ZIG_BIN\" cc -target $ZTARGET -mfloat-abi=hard \"\$@\""
    } >"$WRAPPER"
    chmod +x "$WRAPPER"
    ;;
esac

export "CARGO_TARGET_${CASE}_LINKER=$WRAPPER"
echo "== $ZIG_BIN -> $WRAPPER (zig target $ZTARGET), cargo target $TARGET" >&2

# `--release` as the box build has it. `--tests` asks for the test binaries too, with the
# stub backend the suite is written against — the real one needs a scanner to talk to.
#
# The two flags go to two cargo invocations rather than one argument list, because a daemon
# built with those features answers `/api/v1/context` with `stub:flat` and `stub:adf` and
# announces both over mDNS in place of the scanner on the cable. `--tests push` did exactly
# that on 2026-12-27; the binary it staged was on `:8090` for ~53 s.
ACTION=build
TESTS=false
CARGO=(--release --target "$TARGET")
for arg in "$@"; do
  case "$arg" in
    push) ACTION=push ;;
    --tests) TESTS=true ;;
    *) CARGO+=("$arg") ;;
  esac
done

if $TESTS; then
  cargo build ${AIRSANE_CARGO:-} "${CARGO[@]}" --tests \
    --features airsane-sane/stub,airsand/stub
fi

if [ "$ACTION" = build ]; then
  if ! $TESTS; then
    exec cargo build ${AIRSANE_CARGO:-} "${CARGO[@]}"
  fi
  exit 0
fi

# `push` builds the daemon alone, and puts the result somewhere the box's own release cache
# is not touched: `deploy.sh serve` is what decides whether the running daemon is replaced,
# and that stays a separate, deliberate action.
# The deploy host is only wanted by this branch — a build-only run, which is what CI does,
# has no box to talk to and must not fail for want of `DEPLOY_HOST`.
HOST="${DEPLOY_HOST:?set DEPLOY_HOST, e.g. DEPLOY_HOST=user@host ./scripts/cross.sh push}"
REMOTE="${DEPLOY_PATH:-/opt/airsane-src}"
cargo build ${AIRSANE_CARGO:-} "${CARGO[@]}" --bin airsand
STAGED="$REMOTE/staging/airsand-$(date +%H%M%S)"
ssh -o BatchMode=yes "$HOST" "mkdir -p '$REMOTE/staging'"
scp -q "target/$TARGET/release/airsand" "$HOST:$STAGED"
# The proof is that it starts there, and the reason it might not is the glibc ceiling: newest
# symbol version the binary asks for has to be at or below what the box's own libc offers.
# Checked on the box rather than here because that is the machine that knows its libc.
ssh -o BatchMode=yes "$HOST" "
  chmod +x '$STAGED'
  '$STAGED' --help | head -1
  ls -l '$STAGED'
  readelf -A '$STAGED' | sed -n 's/^ *Tag_CPU_arch: *//p' | sed -n '1s/^/== arm /p'
  objdump -T '$STAGED' | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -1 |
    sed 's/^/== wants /'
  ldd --version | head -1 | sed 's/^/== box has /'
"
echo "== pushed to $HOST:$STAGED (nothing restarted, nothing installed)"
