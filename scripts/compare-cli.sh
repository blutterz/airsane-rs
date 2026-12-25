#!/usr/bin/env bash
# Run on the build box (through scripts/deploy.sh cli).
#
# `airsaned --help` is the whole of the C++ daemon's configuration — there is no
# daemon config file — so being compatible means the same words as well as the same
# flags. crates/airsane-config/tests/help-cpp.txt catches the Rust side drifting;
# this catches the live binary changing under an upgrade, and checks the two places
# where refusing what it accepts is deliberate.
#
# Nothing here publishes, scans, or disturbs the daemon in service: it is our own
# binary, our own port, and files in /tmp. The C++ one is only ever run with an
# argument it cannot start with, because anything else would bind :8090 and open a
# scanner out from under it.
set -uo pipefail

BIN="${BIN:-./target/release/airsand}"
CPP="${CPP:-/usr/local/bin/airsaned}"
RUST_PORT="${RUST_PORT:-8091}"
WHO="${WHO:-}"
[ "$(id -u)" = 0 ] || WHO="sudo -u saned"
OUT="${OUT:-/tmp/cli-cmp}"
FAIL=0

rm -rf "$OUT"; mkdir -p "$OUT"

say() { printf '   %s\n' "$@"; }
check() { # check <label> <expected> <actual>
  if [ "$2" = "$3" ]; then echo "ok   $1"; else echo "FAIL $1: expected [$2] got [$3]"; FAIL=1; fi
}

if [ ! -x "$CPP" ]; then
  echo "no $CPP to compare against"; exit 1
fi

echo "== --help, table for table"
"$CPP" --help >"$OUT/cpp.txt" 2>"$OUT/cpp.err"
cpp_help=$?
$WHO "$BIN" --help >"$OUT/rust.txt" 2>"$OUT/rust.err"
rust_help=$?
# Ours ends with the options the C++ daemon has never heard of; they are ours to
# explain, and everything above that line has to be upstream's.
sed -n '1,/^this build.s own options/p' "$OUT/rust.txt" | grep -v '^this build' >"$OUT/rust-table.txt"
if diff -u "$OUT/cpp.txt" "$OUT/rust-table.txt" >"$OUT/help.diff"; then
  echo "ok   $(wc -l <"$OUT/cpp.txt" | tr -d ' ') help lines, identical"
else
  echo "FAIL the tables differ:"; sed 's/^/   /' "$OUT/help.diff"; FAIL=1
fi
say "--help exits: airsaned $cpp_help, airsand $rust_help"

echo
echo "== an option neither daemon has"
"$CPP" --bogus=1 >"$OUT/cpp-unknown.txt" 2>&1
cpp_rc=$?
$WHO "$BIN" --bogus=1 >"$OUT/rust-unknown.txt" 2>&1
rust_rc=$?
check "upstream complains"  "yes" "$(grep -qi 'unknown option: --bogus' "$OUT/cpp-unknown.txt" && echo yes || echo no)"
check "we complain"         "yes" "$(grep -qi 'unknown option: --bogus' "$OUT/rust-unknown.txt" && echo yes || echo no)"
check "both fail to start"  "yes" "$( [ "$cpp_rc" != 0 ] && [ "$rust_rc" != 0 ] && echo yes || echo no)"
say "airsaned exits $cpp_rc, airsand exits $rust_rc"

echo
echo "== the two differences that are ours on purpose"
# A boolean is true or false here. Upstream compares the text with "true", so
# --hotplug=1 means "no hotplug" and says nothing. Running it to show that would
# start the daemon, so the claim is only checked on our side.
$WHO "$BIN" --hotplug=1 >"$OUT/hotplug.txt" 2>&1
check "--hotplug=1 is refused, not believed" "yes" \
  "$(grep -qi "invalid hotplug: 1 (want true or false)" "$OUT/hotplug.txt" && echo yes || echo no)"
# A number is the whole string here. Upstream reads it with istringstream, which
# stops at the first non-digit, so --listen-port=8090x would listen on 8090 — that
# is the running daemon's port, so again: ours only.
$WHO "$BIN" --listen-port=8090x >"$OUT/port.txt" 2>&1
check "--listen-port=8090x is refused, not truncated" "yes" \
  "$(grep -qi "invalid port number: 8090x" "$OUT/port.txt" && echo yes || echo no)"

echo
echo "== access.conf, over a socket"
# The live file allows `local on *`, which is everybody on this box's networks, so it
# proves nothing about a refusal. A file that denies both families does: the client
# has to get an empty reply rather than a 403, which is what upstream's close(fd)
# looks like to a scanner.
cat >"$OUT/deny.conf" <<'CONF'
deny 0.0.0.0/0
deny ::/0
CONF
chmod 644 "$OUT/deny.conf"
$WHO "$BIN" --listen-port="$RUST_PORT" --access-file="$OUT/deny.conf" \
  </dev/null >"$OUT/daemon.log" 2>&1 &
daemon=$!
for _ in $(seq 20); do
  grep -q "scanner(s) on" "$OUT/daemon.log" && break
  kill -0 "$daemon" 2>/dev/null || break
  sleep 0.5
done
if ! kill -0 "$daemon" 2>/dev/null; then
  echo "SKIP no daemon to gate (it needs a scanner to serve):"
  sed 's/^/   /' "$OUT/daemon.log"
else
  curl -s -o "$OUT/body" -w '%{http_code}' "http://127.0.0.1:$RUST_PORT/eSCL/ScannerStatus" \
    >"$OUT/code" 2>"$OUT/curl.err"
  curl_rc=$?
  check "a refused client gets no HTTP status" "yes" \
    "$( [ "$curl_rc" != 0 ] && [ ! -s "$OUT/code" ] && echo yes || echo no)"
  check "the refusal is in the log, with the rule" "yes" \
    "$(grep -q 'refused by access.conf: deny' "$OUT/daemon.log" && echo yes || echo no)"
  say "curl says: $(cat "$OUT/curl.err" 2>/dev/null | head -1)"
  # And with the box's own file, the same client is served.
  kill "$daemon" 2>/dev/null; wait "$daemon" 2>/dev/null
  $WHO "$BIN" --listen-port="$RUST_PORT" </dev/null >"$OUT/allow.log" 2>&1 &
  daemon=$!
  for _ in $(seq 20); do
    grep -q "scanner(s) on" "$OUT/allow.log" 2>/dev/null && break
    sleep 0.5
  done
  code=$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$RUST_PORT/eSCL/ScannerStatus" 2>/dev/null)
  check "the live access.conf still serves the LAN" "200" "$code"
  kill "$daemon" 2>/dev/null
fi
grep -q "is on the ignore list" "$OUT/daemon.log" 2>/dev/null \
  && say "ignore.conf hid $(grep -c 'is on the ignore list' "$OUT/daemon.log") device(s)"

echo
if [ "$FAIL" = 0 ]; then echo "the command line agrees with the daemon in service"; else echo "differences above"; fi
exit "$FAIL"
