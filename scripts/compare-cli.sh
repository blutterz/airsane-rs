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
CPP_PORT="${CPP_PORT:-8090}"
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

# A listener already on our port makes every answer below belong to somebody else
# — a 200 that is not ours, a refusal that is not our rule. One it survived a
# killed parent is the commonest cause, since the daemon runs under `sudo -u'.
if command -v ss >/dev/null 2>&1 && ss -ltn 2>/dev/null | grep -q "[:.]$RUST_PORT "; then
  echo "port $RUST_PORT is already listening; stop it before trusting this script"
  exit 1
fi

daemon=""
# `kill` on the sudo wrapper is not enough: the daemon is its child, and a child
# that outlives the wrapper holds the port and the scanner for the next run.
stop_daemon() {
  [ -n "$daemon" ] || return 0
  for pid in $(ls /proc 2>/dev/null | grep -E '^[0-9]+$'); do
    [ "$(awk '/^PPid:/{print $2}' "/proc/$pid/status" 2>/dev/null)" = "$daemon" ] \
      && kill "$pid" 2>/dev/null
  done
  kill "$daemon" 2>/dev/null
  wait "$daemon" 2>/dev/null
  daemon=""
}
trap stop_daemon EXIT INT TERM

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
# The device model is answered by a child that has to load the backend, and the
# epsonscan2 one takes the better part of ten seconds to say hello.
for _ in $(seq 90); do
  grep -q "scanner(s) on" "$OUT/daemon.log" && break
  kill -0 "$daemon" 2>/dev/null || break
  sleep 0.5
done
if ! kill -0 "$daemon" 2>/dev/null; then
  echo "SKIP no daemon to gate (it needs a scanner to serve):"
  sed 's/^/   /' "$OUT/daemon.log"
else
  # A refused socket is closed before HTTP begins, so curl has no status to
  # report and writes 000 for it. A 403 would be a different daemon.
  curl -s -o "$OUT/body" -w '%{http_code}' "http://127.0.0.1:$RUST_PORT/eSCL/ScannerStatus" \
    >"$OUT/code" 2>"$OUT/curl.err"
  curl_rc=$?
  check "a refused client gets no HTTP status" "yes" \
    "$( [ "$curl_rc" != 0 ] && [ "$(cat "$OUT/code")" = "000" ] && [ ! -s "$OUT/body" ] \
       && echo yes || echo no)"
  check "the refusal is in the log, with the rule" "yes" \
    "$(grep -q 'refused by access.conf: deny' "$OUT/daemon.log" && echo yes || echo no)"
  say "curl says: rc $curl_rc, code $(cat "$OUT/code"), $(head -1 "$OUT/curl.err" 2>/dev/null)"
  # The same on the other family, since both are denied here.
  curl -s -o "$OUT/body6" -w '%{http_code}' "http://[::1]:$RUST_PORT/eSCL/ScannerStatus" \
    >"$OUT/code6" 2>/dev/null
  check "and the same for an IPv6 client" "yes" \
    "$( [ "$(cat "$OUT/code6")" = "000" ] && echo yes || echo no)"
  # And with the box's own file, the same client is served. This is the case the
  # route tables can get wrong: `/proc/net/route` is the main table only and Linux
  # keeps `127.0.0.0/8` in the local one, while upstream's `getifaddrs` sees it, so an
  # `allow local on *` that refuses the box is a Rust-side bug, not a config choice.
  stop_daemon
  $WHO "$BIN" --listen-port="$RUST_PORT" </dev/null >"$OUT/allow.log" 2>&1 &
  daemon=$!
  for _ in $(seq 90); do
    grep -q "scanner(s) on" "$OUT/allow.log" 2>/dev/null && break
    kill -0 "$daemon" 2>/dev/null || break
    sleep 0.5
  done
  code=$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$RUST_PORT/eSCL/ScannerStatus" 2>/dev/null)
  check "the live access.conf serves the box itself" "200" "$code"
  [ "$code" = 200 ] || sed 's/^/   /' "$OUT/allow.log"
  stop_daemon
  # What the daemon in service answers for the same address, since agreeing with it is
  # the whole claim. A status query is what a waiting client polls anyway: it starts no
  # scan and asks nothing of the glass.
  if command -v ss >/dev/null 2>&1 && ss -ltn 2>/dev/null | grep -q "[:.]$CPP_PORT "; then
    cppcode=$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$CPP_PORT/eSCL/ScannerStatus" 2>/dev/null)
    check "the C++ daemon is served the same answer" "$cppcode" "$code"
    say "airsaned says $cppcode on :$CPP_PORT, airsand said $code on :$RUST_PORT"
  else
    say "nothing listening on :$CPP_PORT, so no second opinion on that answer"
  fi
fi
grep -q "is on the ignore list" "$OUT/daemon.log" 2>/dev/null \
  && say "ignore.conf hid $(grep -c 'is on the ignore list' "$OUT/daemon.log") device(s)"

echo
if [ "$FAIL" = 0 ]; then echo "the command line agrees with the daemon in service"; else echo "differences above"; fi
exit "$FAIL"
