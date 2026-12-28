#!/usr/bin/env bash
# Turn what cross.sh already built into a Debian package. Publishes nothing, installs nothing.
#
#   ./scripts/package.sh                 # -> dist/airsand_<version>_<arch>.deb
#   ./scripts/package.sh --build         # ./scripts/cross.sh first, then package it
#   ./scripts/package.sh --ui            # ./scripts/ui.sh first (the bundle only)
#   ./scripts/package.sh --all           # both, so one command makes the installer
#   VERSION=0.2.0 DEB_ARCH=arm64 ./scripts/package.sh
#
# Overridable: VERSION (default: [workspace.package] version in Cargo.toml), AIRSANE_TARGET
# (default armv7-unknown-linux-gnueabihf), DEB_ARCH (default: derived from the target),
# DEB_HOST (default DEPLOY_HOST), MAINTAINER (default: git user.name/user.email).
#
# Why the archive is made on the box: `dpkg-deb` is not on this Windows machine, and a .deb
# is an `ar` file of three members whose padding and ownership rules are easy to get subtly
# wrong. Shipping a finished tree over and running one command there compiles nothing —
# AGENTS.md's "do not compile there" is about rustc and the 931 MB it needs, and this is a
# tar plus `dpkg-deb --build`. The output comes straight back to dist/; nothing on the box
# is installed, stopped, or restarted by this script, and the staging tree under /tmp is all
# it leaves behind.
#
# The binary must come from a build *without* `--tests`: cross.sh adds
# `airsane-sane/stub,airsand/stub` to the whole cargo command for those, and a packaged stub
# backend would answer the LAN with two fake scanners. The last check below is the one that
# catches that, because it runs on the bytes that ship.
set -euo pipefail

cd "$(dirname "$0")/.."
[ -f .deploy.env ] && . ./.deploy.env

TARGET="${AIRSANE_TARGET:-armv7-unknown-linux-gnueabihf}"
BIN="target/$TARGET/release/airsand"
UI="ui/dist"
VERSION="${VERSION:-$(sed -n 's/^version = "\([^"]*\)".*/\1/p' Cargo.toml | head -1)}"
HOST="${DEB_HOST:-${DEPLOY_HOST:?set DEPLOY_HOST in .deploy.env, or DEB_HOST, to pack}}"
RTMP="${REMOTE_TMP:-/tmp/airsand-deb}"

case "$TARGET" in
  armv7-unknown-linux-gnueabihf) ARCH="${DEB_ARCH:-armhf}" ;;
  aarch64-unknown-linux-gnu)     ARCH="${DEB_ARCH:-arm64}" ;;
  x86_64-unknown-linux-gnu)      ARCH="${DEB_ARCH:-amd64}" ;;
  i686-unknown-linux-gnu)        ARCH="${DEB_ARCH:-i386}" ;;
  *) ARCH="${DEB_ARCH:?target $TARGET has no dpkg name I know; set DEB_ARCH}" ;;
esac

NAME="airsand_${VERSION}_${ARCH}"
STAGE="pkg/stage"
OUT="dist"

case "${1:-}" in
  # The front end is built here rather than on the box for the reason in ui.sh's own header:
  # vite needs more of a 931 MB armv7 than it can spare.
  --build) ./scripts/cross.sh ;;
  --ui) ./scripts/ui.sh ;;
  --all) ./scripts/ui.sh && ./scripts/cross.sh ;;
esac
[ -f "$BIN" ] || { echo "package.sh: no $BIN — run ./scripts/cross.sh (without --tests)" >&2; exit 2; }
[ -d "$UI" ] || { echo "package.sh: no $UI — run ./scripts/ui.sh, or ./scripts/package.sh --all" >&2; exit 2; }
[ -f packaging/airsand.service ] && [ -f packaging/postinst ] || {
  echo "package.sh: packaging/ is missing its unit or scripts" >&2; exit 2; }

# Two checks on the bytes before they are packaged, both cheap and both about a failure this
# project has actually had: a `--tests` build shipped as the release binary (it answers the
# LAN with stub scanners), and an artifact older than the source it claims to be built from.
STUBS=$(grep -ac 'stub:flat' "$BIN" || true)
[ "$STUBS" = 0 ] || { echo "package.sh: $BIN carries the stub backend — rebuild with ./scripts/cross.sh (no --tests)" >&2; exit 2; }
NEWER=$(find crates -name '*.rs' -newer "$BIN" 2>/dev/null | head -1)
[ -z "$NEWER" ] || { echo "package.sh: $NEWER is newer than $BIN — run ./scripts/package.sh --build" >&2; exit 2; }

MAIL=$(git config user.email || true)
NAME_OF=$(git config user.name || true)
MAINTAINER="${MAINTAINER:-${NAME_OF:+$NAME_OF <$MAIL>}}"
[ -n "$MAINTAINER" ] || { echo "package.sh: no git user.name/user.email and no MAINTAINER" >&2; exit 2; }

# A file with CRLF in it is not a shell script and not a unit file. Everything that is read
# by something other than this daemon is copied through `tr -d '\r'` rather than `cp`.
plain() { tr -d '\r' < "$1" > "$2"; }

echo "package.sh: staging $NAME"
rm -rf pkg
mkdir -p "$STAGE/usr/bin" "$STAGE/usr/share/airsand/ui" "$STAGE/usr/share/doc/airsand" \
         "$STAGE/lib/systemd/system" "$STAGE/DEBIAN" "$OUT"

cp "$BIN" "$STAGE/usr/bin/airsand"
tar -C "$UI" -cf - . | tar -C "$STAGE/usr/share/airsand/ui" -xf -
plain packaging/airsand.service "$STAGE/lib/systemd/system/airsand.service"
plain packaging/README.Debian "$STAGE/usr/share/doc/airsand/README.Debian"
[ -f ui/LICENSE ] && plain ui/LICENSE "$STAGE/usr/share/doc/airsand/ui-license.txt"
{
  echo 'Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/'
  echo 'Upstream-Name: airsand'
  echo 'Source: https://github.com/blutterz/airsane-rs'
  echo
  echo 'Files: *'
  echo 'Copyright: 2026 the airsand authors'
  echo 'License: MIT'
  echo
  echo 'Files: usr/share/airsand/ui/*'
  echo 'Copyright: 2020-2024 Sam Strachan and the scanservjs authors'
  echo 'License: GPL-2.0'
  echo ' Full text: /usr/share/doc/airsand/ui-license.txt'
  echo
  echo ' This front end is a separate work, vendored under ui/ and installed as files.'
  echo ' It is never linked into /usr/bin/airsand — see ui/UPSTREAM.md.'
  echo
  tr -d '\r' < LICENSE
} > "$STAGE/usr/share/doc/airsand/copyright"
for s in postinst prerm postrm; do
  plain "packaging/$s" "$STAGE/DEBIAN/$s"
  chmod 755 "$STAGE/DEBIAN/$s"
done

# dpkg wants KiB of installed payload, not of the control directory that describes it.
SIZE=$(du -sk "$STAGE/usr" "$STAGE/lib" | awk '{t+=$1} END {print t}')
DEPENDS='libc6 (>= 2.31), libsane1 | libsane, sane-utils'
cat > "$STAGE/DEBIAN/control" <<EOF
Package: airsand
Version: $VERSION
Architecture: $ARCH
Maintainer: $MAINTAINER
Installed-Size: $SIZE
Depends: $DEPENDS
Recommends: avahi-daemon
Suggests: epsonscan2
Section: net
Priority: optional
Homepage: https://github.com/blutterz/airsane-rs
Description: serve a SANE scanner over eSCL, without the daemon dying with the scanner
 A bridge from a USB scanner to the network, speaking eSCL so an iPhone, an Android
 phone or Windows can add a USB-only scanner as a network scanner.
 .
 The backend lives in a child process per scan: enumeration, the option model and
 every page go across a pipe to a process that dlopens libsane, so a device that
 vanishes mid-page costs that page and one process. The process answering the LAN
 never maps libsane at all, which is what the C++ daemon this replaces could not do.
 .
 Also serves a web page for the scanner (scan, preview, kept files) and publishes
 the _uscan._tcp records that make it discoverable.
EOF

# Debian wants "<md5>  <path>" — two spaces, no mode marker. `md5sum` on this Windows build
# machine writes "<md5> *<path>" for binary mode instead, and `dpkg -V` on the installed package
# then refuses its own control file ("missing value separator"). The sed is a no-op on a coreutils
# that already writes the policy form, and the check below is the one that says so out loud.
( cd "$STAGE" && find usr lib -type f -exec md5sum {} + ) \
  | sed -E 's/^([0-9a-f]{32}) [ *]?/\1  /' | sort -k2 > "$STAGE/DEBIAN/md5sums"

echo "package.sh: building on $HOST (nothing installed, nothing restarted)"
# The archive goes to a directory beside the tree, never inside it: `dpkg-deb --build $tree
# $tree/x.deb` writes the file into the very directory it is archiving, and the package ends
# up carrying a partial copy of itself.
tar -C "$STAGE" -cf - . | ssh -o BatchMode=yes "$HOST" \
  "rm -rf $RTMP && mkdir -p $RTMP/tree $RTMP/out && tar -C $RTMP/tree -xf - && \
   chmod 755 $RTMP/tree/DEBIAN/postinst $RTMP/tree/DEBIAN/prerm $RTMP/tree/DEBIAN/postrm $RTMP/tree/usr/bin/airsand && \
   find $RTMP/tree/usr/share $RTMP/tree/lib $RTMP/tree/DEBIAN -type f -exec chmod 644 {} + && \
   chmod 755 $RTMP/tree/DEBIAN/postinst $RTMP/tree/DEBIAN/prerm $RTMP/tree/DEBIAN/postrm && \
   dpkg-deb --root-owner-group --build -Zgzip -z9 $RTMP/tree $RTMP/out/$NAME.deb >/dev/null && \
   dpkg-deb -I $RTMP/out/$NAME.deb && \
   dpkg-deb -c $RTMP/out/$NAME.deb > $RTMP/out/list 2>&1 && head -12 $RTMP/out/list && \
   dpkg-deb -e $RTMP/out/$NAME.deb $RTMP/out/ctl >/dev/null && \
   bad=\$(awk 'NF!=2 || length(\$1)!=32 || substr(\$0,33,2)!=\"  \" {n++} END{print n+0}' $RTMP/out/ctl/md5sums) && \
   [ \"\$bad\" = 0 ] || { echo \"package.sh: md5sums has \$bad line(s) dpkg will not read\" >&2; exit 4; } && \
   echo \"package.sh: md5sums parses for dpkg -V (\$(wc -l < $RTMP/out/ctl/md5sums) entries)\" && \
   ls -l $RTMP/out/$NAME.deb"
scp -o BatchMode=yes -q "$HOST:$RTMP/out/$NAME.deb" "$OUT/"
ssh -o BatchMode=yes "$HOST" "rm -rf $RTMP"

DEB="$OUT/$NAME.deb"
echo "package.sh: the bytes that ship"
ls -l "$DEB"
sha256sum "$DEB"
echo "package.sh: $(du -sk "$STAGE" | cut -f1) KiB staged, $(find "$STAGE" -type f | wc -l) files"
