#!/usr/bin/env bash
# Build the vendored UI here, and optionally put it on the box.
#
#   ./scripts/ui.sh              # npm ci (first run) + vite build  ->  ui/dist
#   ./scripts/ui.sh push         # …then send ui/dist to the box, installing nothing
#                                #   and restarting nothing. `ui/preview/default.jpg`, the
#                                #   picture the crop box shows before anything is scanned,
#                                #   travels in the same step into the spool's preview dir.
#
# To look at the page against a live daemon without node on the box:
# `UI_API=http://<box>:8090 npm --prefix ui run dev`, with `ui/seed.html` as the scratch
# harness that writes localStorage and jumps to a route. The measured command line, and
# what it found, are in DEPLOY.md ("The About page says what this is").
#
# Overridable: UI_REMOTE_DIR (default /usr/local/share/airsane-ui), NPM (extra npm flags),
# SPOOL_DIR (default /var/lib/airsand/scans).
#
# It builds here because the box is armv7 with 931 MB: `vite` peaks well past what that can
# spare, and the whole point of `ui/` is that the output is reproducible from source — which
# needs the same toolchain every time, not whatever node happens to be installed there.
#
# `ui/` is GPL-2.0 and stays a separate work: the install step puts files where
# `airsand --client-dir` can read them from disk, never into the binary — see ui/UPSTREAM.md.
set -euo pipefail

cd "$(dirname "$0")/.."
[ -f .deploy.env ] && . ./.deploy.env

UI=ui
REMOTE_DIR="${UI_REMOTE_DIR:-/usr/local/share/airsane-ui}"
SPOOL="${SPOOL_DIR:-/var/lib/airsand/scans}"

if [ ! -d "$UI/node_modules" ] || [ "$UI/package-lock.json" -nt "$UI/node_modules/.package-lock.json" ]; then
  echo "ui.sh: installing $UI/node_modules"
  npm ci --prefix "$UI" --no-audit --no-fund --loglevel=error ${NPM:-}
fi

npm run --prefix "$UI" build

echo "ui.sh: built $(find "$UI/dist" -type f | wc -l) files, $(du -sb "$UI/dist" | cut -f1) bytes"
( cd "$UI/dist" && find . -type f -exec sha256sum {} + ) | sort -k2

if [ "${1:-}" = "push" ]; then
  HOST="${DEPLOY_HOST:?set DEPLOY_HOST in .deploy.env to push}"
  STAMP="airsane-ui-$(date +%H%M%S)"
  VERSIONED="/usr/local/share/airsane-ui.d/$STAMP"
  # A directory cannot be renamed onto the one it replaces, so the path `--client-dir`
  # names is a symlink and only the link moves (`mv -T` = rename, not "move into").
  # The versioned directories stay for a rollback: pointing the link at the previous
  # stamp is the whole undo, and nothing has to be rebuilt.
  # The tar is built here with the ownership forced to root: a file that keeps the Windows
  # uid of the machine that built it lands on the box as `197609:197121`, which reads as
  # nobody's and is only servable because the mode happens to be world-readable.
  tar --owner=0 --group=0 --numeric-owner -C "$UI/dist" -cf - . | ssh -o BatchMode=yes "$HOST" \
    "mkdir -p /opt/airsane-src/staging/$STAMP $VERSIONED && \
     tar -C /opt/airsane-src/staging/$STAMP -xf - && \
     cp -a /opt/airsane-src/staging/$STAMP/. $VERSIONED/ && \
     ln -sfn $VERSIONED $REMOTE_DIR.link && mv -Tf $REMOTE_DIR.link $REMOTE_DIR && \
     ls -l $REMOTE_DIR && echo \"ui.sh: installed $REMOTE_DIR -> $VERSIONED\""
  # The placeholder belongs to the spool, not to the front end: `GET /api/v1/preview`
  # reads `<spool>/preview/default.jpg` when no scan has been previewed yet. Written to a
  # `.new` and renamed so a transfer that dies leaves the picture the daemon is serving.
  cat "$UI/preview/default.jpg" | ssh -o BatchMode=yes "$HOST" \
    "mkdir -p $SPOOL/preview && \
     cat > $SPOOL/preview/default.jpg.new && chmod 644 $SPOOL/preview/default.jpg.new && \
     mv -f $SPOOL/preview/default.jpg.new $SPOOL/preview/default.jpg && \
     sha256sum $SPOOL/preview/default.jpg && \
     echo \"ui.sh: installed $SPOOL/preview/default.jpg\""
  echo "ui.sh: staged at /opt/airsane-src/staging/$STAMP, nothing restarted"
fi
