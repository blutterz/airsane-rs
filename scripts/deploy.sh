#!/usr/bin/env bash
# Sync this workspace to the Linux build/test machine and run a command there.
#
#   ./scripts/deploy.sh                 # sync + cargo build --release
#   ./scripts/deploy.sh test            # cargo test --workspace, stub backend
#   ./scripts/deploy.sh list            # build, then: airsand --list
#   ./scripts/deploy.sh dump DEVICE     # build, then: airsand --dump-options DEVICE
#   ./scripts/deploy.sh cmp             # build, then diff both daemons' eSCL documents
#   ./scripts/deploy.sh mdns            # build, then diff what each daemon announces over mDNS
#   ./scripts/deploy.sh cli             # build, then diff --help and check access.conf on a socket
#   ./scripts/deploy.sh install         # refused: the C++ airsaned owns the unit
#
# Configure with environment variables (or a repo-level .deploy.env, sourced below):
#   DEPLOY_HOST   ssh target, e.g. user@build-host              (required)
#   DEPLOY_PATH   source directory on that host              (default /opt/airsane-src)
#   DEPLOY_CARGO  extra flags for the build                  (default --release)
set -euo pipefail

cd "$(dirname "$0")/.."
[ -f .deploy.env ] && . ./.deploy.env

HOST="${DEPLOY_HOST:?set DEPLOY_HOST, e.g. DEPLOY_HOST=user@host ./scripts/deploy.sh}"
REMOTE="${DEPLOY_PATH:-/opt/airsane-src}"
FLAGS="${DEPLOY_CARGO:---release}"
# The build box is a 4-core armv7 with 931 MB RAM; four parallel rustc processes
# are enough to hit the OOM killer on the bigger crates.
JOBS="${DEPLOY_JOBS:-2}"
# And its root filesystem is 6.6 GB, most of which the serving release cache needs
# to stay resident. A debug test build is 1.4 GB of incremental artefacts on top of
# that, which filled the disk and killed a test run with ENOSPC halfway through — so
# the test artefacts get their own directory, with incremental off, and are removed
# when the run ends.
TEST_SETUP="export CARGO_TARGET_DIR=$REMOTE/target-test CARGO_INCREMENTAL=0"
TEST_CLEAN="rm -rf $REMOTE/target-test"
CMD="${1:-build}"
ARG="${2:-}"

EXCLUDES=(--exclude=./.git --exclude=./target --exclude=./target-test --exclude=./.reference --exclude=./.deploy.env)
if command -v rsync >/dev/null 2>&1; then
  echo "== rsync -> $HOST:$REMOTE" 1>&2
  rsync -a --delete "${EXCLUDES[@]}" ./ "$HOST:$REMOTE/"
else
  # No rsync on Windows. Dropping crates/ and scripts/ before extracting keeps
  # stale sources out while leaving the remote target/ cache (the slow part)
  # alone.
  echo "== tar | ssh -> $HOST:$REMOTE" 1>&2
  tar -czf - "${EXCLUDES[@]}" . \
    | ssh "$HOST" "set -e; mkdir -p '$REMOTE'; rm -rf '$REMOTE/crates' '$REMOTE/scripts'; tar xzf - -C '$REMOTE'"
fi

ssh -t "$HOST" "set -e; cd $REMOTE; export PATH=\$HOME/.cargo/bin:\$PATH
# Both ends speak lock format 4, so nothing here rewrites Cargo.lock.
# The release profile thins LTO across the whole dependency graph, and on this box
# that relink is most of every edit-verify cycle. DEPLOY_LTO=false trades a slightly
# larger, slightly slower binary for a build that finishes while a person is watching:
# use it to iterate, and build once with the default before any acceptance run.
export CARGO_PROFILE_RELEASE_LTO=${DEPLOY_LTO:-thin}
case '$CMD' in
  build)   cargo build -j $JOBS $FLAGS ;;
  check)   cargo check -j $JOBS --workspace --all-features ;;
  test)    $TEST_SETUP
             # errexit comes back off before the run so that a red suite still
             # reaches the cleanup; the directory is the reason it exists, and
             # leaving it behind is the failure this arm is meant to prevent.
             set +e; cargo test -j $JOBS --workspace --no-fail-fast --features airsane-sane/stub,airsand/stub
             status=\$?; $TEST_CLEAN; exit \$status ;;
  test-hw) $TEST_SETUP
             set +e; cargo test -j $JOBS; status=\$?; $TEST_CLEAN; exit \$status ;;
  list)    cargo build -j $JOBS $FLAGS --bin airsand && sudo -u saned ./target/release/airsand --list ;;
  dump)    [ -n '$ARG' ] || { echo 'usage: deploy.sh dump DEVICE'; exit 2; }
             cargo build -j $JOBS $FLAGS --bin airsand
             sudo -u saned ./target/release/airsand --dump-options='$ARG' ;;
  scan)    [ -n '$ARG' ] || { echo 'usage: deploy.sh scan DEVICE'; exit 2; }
             cargo build -j $JOBS $FLAGS --bin airsand
             sudo -u saned ./target/release/airsand --test-scan='$ARG' ;;
  cmp)     cargo build -j $JOBS $FLAGS --bin airsand
             bash ./scripts/compare-escl.sh ;;
  # The one request Windows sends when it adds a scanner, replayed to both daemons.
  # Needs a second terminal running ./scripts/deploy.sh serve, which is why it does not start
  # one: the probe is about an answer already on the port.
  probe)   python3 ./scripts/windows-add-probe.py "${CPP_PORT:-8090}" "${RUST_PORT:-8091}" ;;
  mdns)    cargo build -j $JOBS $FLAGS --bin airsand
             bash ./scripts/compare-mdns.sh ;;
  serve)   cargo build -j $JOBS $FLAGS --bin airsand
             sudo -u saned ./target/release/airsand --listen-port=${RUST_PORT:-8091} ;;
  cli)     cargo build -j $JOBS $FLAGS --bin airsand
             bash ./scripts/compare-cli.sh ;;
  install) echo 'refusing to touch the running airsaned.service; see DEPLOY.md' >&2; exit 3 ;;
  logs)    sudo journalctl -u airsaned -n 100 --no-pager ;;
  *)       echo 'usage: deploy.sh [build|check|test|test-hw|list|dump|scan|cmp|mdns|probe|cli|serve|logs]' >&2; exit 2 ;;
esac"
