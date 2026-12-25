#!/usr/bin/env bash
# Run on the build box (through scripts/deploy.sh mdns).
#
# Compares the announcement airsand would make with the one the live C++ airsaned
# already holds, and publishes nothing: `--mdns-dump` prints the record instead of
# committing an entry group, so no second `_uscan._tcp` reaches a phone. Putting
# one there anyway is a decision for a human, not for a script.
#
# The ports differ by design (8091 beside the daemon on 8090), so a URL's port is
# stripped from both sides before the comparison. The identity differs by design too:
# upstream hashes the USB address into `ty` and `uuid`, which is why a saved scanner
# entry stops matching after the printer is power-cycled, and this daemon drops it
# (scanner::product_name). Everything else has to match.
set -uo pipefail

# Lines carrying that identity: the service instance, the product string, and the
# UUID built from the product string. Reported beside each other, never as a failure.
BY_DESIGN='^instance |^txt ty=|^txt uuid='

BIN="${BIN:-./target/release/airsand}"
RUST_PORT="${RUST_PORT:-8091}"
TYPE="${TYPE:-_uscan._tcp}"
OUT="${OUT:-/tmp/mdns-cmp}"
# Upstream only writes `representation` when a scanner has an icon, so the dump has
# to be asked for one or the comparison is missing a key it pretends to check.
ICON="${ICON:-/etc/airsane/Gnome-scanner.png}"
# -r waits for the resolved record instead of the answer alone; a second is plenty
# on a LAN, and avahi-browse prints what it has when the timer runs out.
WAIT="${WAIT:-8}"

rm -rf "$OUT"
mkdir -p "$OUT"

# The dump reads each device's option model, so it needs the same access to the USB
# device the C++ daemon has — which means the same user it runs as.
WHO=""
[ "$(id -u)" = 0 ] || WHO="sudo -u saned"

echo "== airsand would announce"
DUMP=(--mdns-dump --listen-port="$RUST_PORT")
[ -f "$ICON" ] && DUMP+=(--icon="$ICON")
$WHO "$BIN" "${DUMP[@]}" >"$OUT/rust.raw" 2>"$OUT/rust.log"
rc=$?
if [ "$rc" != 0 ]; then
  echo "   --mdns-dump exited $rc:"
  sed 's/^/   /' "$OUT/rust.log"
  exit 1
fi
sed 's/^/   /' "$OUT/rust.raw"

echo
echo "== airsaned is announcing ($TYPE)"
timeout "$WAIT" avahi-browse -r -p -t "$TYPE" >"$OUT/cpp.raw" 2>&1
if ! grep -q '^=' "$OUT/cpp.raw"; then
  echo "   nothing resolved; is airsaned up and announcing?"
  sed 's/^/   /' "$OUT/cpp.raw"
  exit 1
fi
grep '^=' "$OUT/cpp.raw" | head -4 | sed 's/^/   /'

# One line per fact from each side, so the comparison is about the records and not
# about which interface answered first or in what order avahi walked its list.
#
#   avahi-browse -p:  =;iface;proto;name;type;domain;hostname;address;port;"k=v" …
#   --mdns-dump:      <instance> ; <type> / port = [n] / txt = ["k=v" …]
facts() { # facts <cpp|rust> <file>
  awk -v src="$1" '
    # avahi escapes a ; or a \ inside the name as \0NN, with NN the decimal code.
    function unesc(s,   out, i) {
      out = ""
      for (i = 1; i <= length(s); i++)
        if (substr(s, i, 1) == "\\" && substr(s, i + 1, 3) ~ /^0[0-9][0-9]$/) {
          out = out sprintf("%c", substr(s, i + 1, 3) + 0)
          i += 3
        } else out = out substr(s, i, 1)
      return out
    }
    # The pairs of a TXT string, one per line, minus the port a URL carries.
    function txt(s,   n, i, p) {
      n = split(s, part, /" "/)
      for (i = 1; i <= n; i++) {
        p = part[i]
        gsub(/"/, "", p)
        sub(/:[0-9]+\//, "/", p)
        print "txt " p
      }
    }
    BEGIN { FS = ";" }
    src == "cpp" {
      if ($0 !~ /^=/) next
      key = $4 SUBSEP $5
      if (key in seen) next          # one record per instance, not per address
      seen[key] = 1
      print "instance " unesc($4)
      print "type " $5
      s = ""
      for (i = 10; i <= NF; i++) s = s (i > 10 ? ";" : "") $i
      txt(s)
      next
    }
    # The dump separates the instance from the type with " ; ", which FS has split;
    # the fields of one record are on the indented lines below it.
    $0 !~ /^ / {
      at = index($0, " ; ")
      print "instance " substr($0, 1, at - 1)
      print "type " substr($0, at + 3)
      next
    }
    /^ *txt = \[/ {
      s = $0
      sub(/^ *txt = \[/, "", s)
      sub(/\]$/, "", s)
      txt(s)
    }
  ' "$2" | sort -u
}

facts cpp "$OUT/cpp.raw" >"$OUT/cpp.facts"
facts rust "$OUT/rust.raw" >"$OUT/rust.facts"

echo
echo "== name and type"
cat "$OUT/cpp.facts" "$OUT/rust.facts" | grep -v '^txt ' | sort -u | sed 's/^/   /'

echo
echo "== identity, expected to differ (ours survives a replug, upstream's does not)"
echo "   cpp:"
grep -E "$BY_DESIGN" "$OUT/cpp.facts" | sed 's/^/     /'
echo "   airsand:"
grep -E "$BY_DESIGN" "$OUT/rust.facts" | sed 's/^/     /'

# comm, not diff: a pair missing from one side has to be attributed to that side,
# which a merged listing cannot say.
missing=$(comm -23 "$OUT/cpp.facts" "$OUT/rust.facts" | grep -vE "$BY_DESIGN")
added=$(comm -13 "$OUT/cpp.facts" "$OUT/rust.facts" | grep -vE "$BY_DESIGN")

echo
echo "== txt"
agreed=$(comm -12 "$OUT/cpp.facts" "$OUT/rust.facts" | grep -c '^txt ')
echo "   $agreed pairs agree"
if [ -n "$missing" ]; then
  echo "   airsand is missing:"
  printf '%s\n' "$missing" | sed 's/^/     /'
fi
if [ -n "$added" ]; then
  echo "   airsand adds:"
  printf '%s\n' "$added" | sed 's/^/     /'
fi

# A device that could not be opened is a scanner absent from the dump rather than
# a pair that differs, and it would otherwise read as a passing comparison.
if [ -s "$OUT/rust.log" ]; then
  echo
  echo "== airsand on stderr"
  sed 's/^/   /' "$OUT/rust.log" | head -10
fi

[ -n "$missing$added" ] && exit 1
echo
echo "identical apart from the port"
