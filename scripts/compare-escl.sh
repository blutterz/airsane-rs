#!/usr/bin/env bash
# Run on the build box (through scripts/deploy.sh cmp). Starts the Rust daemon on
# a spare port beside the live C++ airsaned and diffs what the two answer.
#
# Nothing here stops, restarts or reconfigures the running service: it only reads.
set -uo pipefail

RUST_PORT="${RUST_PORT:-8091}"
CPP_PORT="${CPP_PORT:-8090}"
BIN="${BIN:-./target/release/airsand}"
# Upstream advertises IconURI whenever a device has an icon configured; the box
# keeps its PNG next to options.conf.
ICON="${ICON:-/etc/airsane/Gnome-scanner.png}"
OUT="${OUT:-/tmp/escl-cmp}"
# Start from an empty directory: a stale capture reads as a passing comparison.
rm -rf "$OUT"
mkdir -p "$OUT"

# A daemon left behind by an earlier run answers the port before this one has
# bound it, and every check below then compares the wrong binary. Signalling a
# recorded pid rather than a pattern is deliberate: the ssh wrapper that runs
# this script carries the daemon's command line in its own, so pkill -f kills
# the comparison along with the stale daemon.
PIDFILE="${PIDFILE:-/tmp/airsand-cmp-$RUST_PORT.pid}"
if [ -f "$PIDFILE" ] && kill -0 "$(cat "$PIDFILE")" 2>/dev/null; then
  stalepid="$(cat "$PIDFILE")"
  echo "killing the daemon an earlier run left on :$RUST_PORT (pid $stalepid)"
  kill -TERM "$stalepid" 2>/dev/null
  sleep 2
  kill -KILL "$stalepid" 2>/dev/null
fi
if ss -Hltn "sport = :$RUST_PORT" 2>/dev/null | grep -q .; then
  echo "port $RUST_PORT is bound by something this script did not start:"
  ss -ltnp "sport = :$RUST_PORT" | sed 's/^/   /'
  exit 1
fi
cleanup() {
  [ -f "$PIDFILE" ] || return 0
  victim="$(cat "$PIDFILE")"
  rm -f "$PIDFILE"
  # sudo does not forward a SIGTERM it receives here, so what gets signalled is
  # always the process recorded as holding the port — the daemon itself.
  kill -TERM "$victim" 2>/dev/null
  for _ in $(seq 1 10); do
    kill -0 "$victim" 2>/dev/null || return 0
    sleep 0.5
  done
  kill -KILL "$victim" 2>/dev/null
}
trap cleanup EXIT

fetch() { # fetch <port> <path> <file>
  curl -sS --max-time 25 -o "$3" -w "%{http_code} %{content_type}\n" "http://127.0.0.1:$1$2" \
    | tr -d '\r' > "$3.head"
}

rust_args=(--listen-port="$RUST_PORT")
[ -f "$ICON" ] && rust_args+=(--icon="$ICON")
echo "== starting $BIN on :$RUST_PORT ${rust_args[*]}"
# </dev/null matters: with stdin inherited from the ssh channel, a daemon that
# outlives this script keeps the remote session open and the caller waits forever.
sudo -u saned "$BIN" "${rust_args[@]}" </dev/null >"$OUT/daemon.log" 2>&1 &
pid=$!
echo "$pid" >"$PIDFILE"
for _ in $(seq 1 60); do
  curl -s --max-time 2 "http://127.0.0.1:$RUST_PORT/eSCL/ScannerStatus" >/dev/null && break
  sleep 1
done
if ! kill -0 "$pid" 2>/dev/null; then
  echo "daemon exited:"; cat "$OUT/daemon.log"; exit 1
fi
# The wrapper pid is recorded before the daemon starts, but sudo does not always
# forward a signal to its child, and a daemon that outlives this run answers the
# next one on the wrong binary. Remember whoever actually holds the port.
owner=$(ss -Hltnp "sport = :$RUST_PORT" 2>/dev/null | grep -o 'pid=[0-9]\+' | head -1 | cut -d= -f2)
[ -n "$owner" ] && echo "$owner" >"$PIDFILE"

status=0
for path in /eSCL/ScannerCapabilities /eSCL/ScannerStatus /eSCL /; do
  name="${path#/}"; name="${name//\//_}"; name="${name:-root}"
  fetch "$CPP_PORT" "$path" "$OUT/cpp-$name"
  fetch "$RUST_PORT" "$path" "$OUT/rust-$name"
  echo
  echo "== $path"
  echo "   cpp:  $(cat "$OUT/cpp-$name.head")"
  echo "   rust: $(cat "$OUT/rust-$name.head")"
  if diff -q "$OUT/cpp-$name" "$OUT/rust-$name" >/dev/null; then
    echo "   identical"
  else
    echo "   diff:"
    # Show the differences, but not the whole document.
    diff -u "$OUT/cpp-$name" "$OUT/rust-$name" | head -40 | sed 's/^/     /'
    status=1
  fi
done

echo
echo "== uuid"
grep -h "scan:UUID" "$OUT/cpp-eSCL_ScannerCapabilities" "$OUT/rust-eSCL_ScannerCapabilities" | sed 's/^/   /'
echo "== icon (cpp serves it from its working directory, hence the possible 404)"
fetch "$CPP_PORT" /eSCL/ScannerIcon "$OUT/cpp-icon"
fetch "$RUST_PORT" /eSCL/ScannerIcon "$OUT/rust-icon"
echo "   cpp:  $(cat "$OUT/cpp-icon.head")"
echo "   rust: $(cat "$OUT/rust-icon.head")"
echo "== advertised by avahi (what a client first sees)"
timeout 10 avahi-browse -r -t _uscan._tcp -p 2>/dev/null | head -4 | sed 's/^/   /'

# The box reaches the LAN over a dynamic IPv6 global address, so an eSCL client
# on an IPv6 network has to be servable too: upstream binds one socket per
# address, we bind a single dual-stack wildcard.
echo
echo "== ipv6"
for who in cpp rust; do
  port=$CPP_PORT; [ "$who" = rust ] && port=$RUST_PORT
  code=$(curl -sS --max-time 10 -o "$OUT/$who-v6" \
         -w '%{http_code} %{content_type}' "http://[::1]:$port/eSCL/ScannerStatus" 2>/dev/null)
  echo "   $who [::1]:$port -> ${code:-no answer}"
done

echo
echo "== daemon log"
tail -12 "$OUT/daemon.log" | sed 's/^/   /'
# The trap does the killing; waiting on sudo would hang until the daemon it
# failed to signal decides to exit on its own.
exit "$status"
