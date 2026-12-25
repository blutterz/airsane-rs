# Deploying and validating

The Rust daemon is developed *beside* the C++ one that is in service, not on top
of it. Everything here reads; nothing stops, restarts or rewrites a running
unit.

## The two daemons

| | port | notes |
| --- | --- | --- |
| `airsaned` (C++, upstream) | 8090 | in service, owns the `airsaned.service` unit |
| `airsand` (this rewrite) | 8091 | started by hand or by a script, never installed as a unit |

Two ports are deliberate: the same client — Windows' scanner applet, the iPhone
Scan app — has to reach both so their eSCL documents can be compared while the
old daemon keeps working. `/etc/airsane/options.conf` is shared read-only.

`install` is refused on purpose (`scripts/deploy.sh install` exits 3) because the
running unit, the device permissions and the mDNS advertisements belong to the
C++ daemon until this one has survived a real unplug test.

## Remote build and test

The build machine is a small ARM Linux box with the scanner attached, so the
sources are synced and compiled there rather than locally.

```sh
# .deploy.env, or plain environment variables:
#   DEPLOY_HOST=user@build-host  DEPLOY_PATH=/opt/airsane-src  DEPLOY_JOBS=2
./scripts/deploy.sh              # sync + cargo build --release
./scripts/deploy.sh check        # cargo check
./scripts/deploy.sh test         # workspace tests against the stub backend
./scripts/deploy.sh list         # airsand --list, what SANE reports
./scripts/deploy.sh dump DEVICE  # airsand --dump-options DEVICE, the option model
./scripts/deploy.sh scan DEVICE  # airsand --test-scan DEVICE, a 25 mm corner as PNM
./scripts/deploy.sh cmp          # diff both daemons' eSCL documents
./scripts/deploy.sh logs         # journalctl -u airsaned
```

`DEPLOY_JOBS` defaults to 2: on a 1 GB board, four parallel `rustc` processes are
enough to reach the OOM killer, which looks exactly like a broken build.

## Comparison against the live daemon

`scripts/compare-escl.sh` — run through `deploy.sh cmp` — starts the Rust daemon
on `$RUST_PORT`, fetches the same documents from both, and diffs them under
`/tmp/escl-cmp`: `ScannerCapabilities`, `ScannerStatus`, the icon, and the index
page. Where the two differ, the difference is either a bug here or a fact about
the device that has to be recorded in a test. The capture directory is emptied
first, because a stale capture reads as a passing comparison.

`scripts/probe-target.sh` is the survey that came before all of this: who answers
on the port, which backend owns the device, what the unit runs, and whether the
printer serves eSCL itself (`PROBE_HOSTS='192.168.1.4' ./scripts/probe-target.sh`).

## Acceptance, per milestone

The tests that have to be run by hand, on hardware, because no synthetic device
would notice:

1. **Unplug while idle.** Pull the cable; the daemon must drop the scanner and
   keep serving. Plug it back; it returns without a restart.
2. **Unplug mid-scan.** Pull the cable during `sane_read`; the job fails with an
   eSCL-visible reason, the daemon stays up, and the next job works. The child
   process is the point — a backend segfault must not be able to reach the parent.
3. **Kill the daemon mid-scan.** `kill -9` the parent; no child may survive
   holding the scanner, since a process that keeps the device open makes the next
   `sane_open` fail forever.
4. **Windows.** Add the scanner by hand (`http://host:8091/eSCL`), scan a page,
   and confirm the size and resolution are the ones asked for — this is where an
   off-by-25.4 unit bug shows up.
5. **No growth.** A day of polls (the clients retry every few seconds) must not
   leak a socket, a thread or a child process: check `ls /proc/<pid>/fd | wc -l`.
6. **No backend in the daemon.** Enumeration and every option model are answered
   by children, so the process answering the LAN must never map the library:
   `grep -c libsane /proc/$(pgrep -f "airs[a]nd --listen")/maps` is `0`. A nonzero
   count means some path reached into the backend from the parent, and a backend
   that dies on the way takes the daemon with it — which is the whole reason for
   the children. When the scanner is wedged, this check still passes: the daemon
   times out and exits instead of hanging with the library loaded.
