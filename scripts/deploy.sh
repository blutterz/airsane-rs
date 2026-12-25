#!/usr/bin/env bash
# Sync this workspace to the Linux build/test machine and run a command there.
#
#   ./scripts/deploy.sh                 # rsync + cargo build --release
#   ./scripts/deploy.sh test            # cargo test --workspace, stub backend
#   ./scripts/deploy.sh list            # build, then: airsand --list
#   ./scripts/deploy.sh dump DEVICE     # build, then: airsand --dump-options DEVICE
#   ./scripts/deploy.sh install         # build + install binary, restart service
#
# Configure with environment variables (or a repo-level .deploy.env, sourced below):
#   DEPLOY_HOST   ssh target, e.g. blutt@192.168.1.20          (required)
#   DEPLOY_PATH   source directory on that host                (default ~/airsane-src)
#   DEPLOY_CARGO  extra flags for the build                    (default --release)
set -euo pipefail

cd "$(dirname "$0")/.."
[ -f .deploy.env ] && . ./.deploy.env

HOST="${DEPLOY_HOST:?set DEPLOY_HOST, e.g. DEPLOY_HOST=user@host ./scripts/deploy.sh}"
REMOTE="${DEPLOY_PATH:-~/airsane-src}"
FLAGS="${DEPLOY_CARGO:---release}"
CMD="${1:-build}"
ARG="${2:-}"

echo "== rsync -> $HOST:$REMOTE"
rsync -a --delete \
  --exclude '.git' --exclude 'target' --exclude '.deploy.env' \
  ./ "$HOST:$REMOTE/"

ssh -t "$HOST" "set -e; cd $REMOTE; export PATH=\$HOME/.cargo/bin:\$PATH
case '$CMD' in
  build)   cargo build $FLAGS ;;
  check)   cargo check --workspace --all-features ;;
  test)    cargo test --workspace --features airsane-sane/stub,airsand/stub ;;
  test-hw) cargo test ;;
  list)    cargo build $FLAGS --bin airsand && sudo -u saned ./target/release/airsand --list ;;
  dump)    [ -n '$ARG' ] || { echo 'usage: deploy.sh dump DEVICE'; exit 2; }
             cargo build $FLAGS --bin airsand
             sudo -u saned ./target/release/airsand --dump-options '$ARG' ;;
  install) cargo build $FLAGS --bin airsand \
             && sudo cp ./target/release/airsand /usr/local/bin/airsand \
             && sudo systemctl restart airsaned && sudo systemctl status airsaned --no-pager -l ;;
  logs)    sudo journalctl -u airsaned -n 100 --no-pager ;;
  *)       echo 'usage: deploy.sh [build|check|test|test-hw|list|dump|install|logs]' >&2; exit 2 ;;
esac"
