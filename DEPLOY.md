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

## What the old daemon dies of

Six weeks of the box's journal, exported before it was vacuumed, holds every
abnormal exit the running daemon has had. There are two, and they are different
diseases — which matters, because the rewrite has to be immune to both.

```
2026-12-01T03:43:05 avahi: Withdrawing address record for 240e:ec:666b:3090::… on wlan0
2026-12-01T03:43:06 avahi: Registering new address record for 240e:ec:6665:f320:… on wlan0
2026-12-01T03:43:04 airsaned[15604]: [bjnp] create_broadcast_socket: ERROR - bind socket to local address failed
2026-12-01T03:43:14 airsaned[15604]: *** buffer overflow detected ***: terminated
2026-12-01T03:43:14 systemd[1]: airsaned.service: Main process exited, code=killed, status=6/ABRT
```

Nine seconds after the IPv6 prefix on `wlan0` changed, glibc's `_FORTIFY` caught a
write past the end of a fixed buffer and aborted the process. Not a segfault, so
there is no core to read (`LimitCORE` is 0 and `systemd-coredump` is not
installed), and no signal to blame: the address churn is what the code was busy
with. The buffer was sized for a text IPv4 address, `INET_ADDRSTRLEN` is 16, and
`240e:ec:6665:f320:aa5:c8ff:fe36:d62` is 39 characters.

So the reported symptom — *掉线后 crash* — is a network event, not a USB one. The
scanner is fine when it happens; the daemon is what dies, and it dies in the path
that reacts to an interface address changing.

```
2026-11-11T11:31:27 systemd[1]: airsaned.service: State 'stop-sigterm' timed out. Killing.
2026-11-11T11:31:27 systemd[1]: airsaned.service: Killing process 3929 (airsaned) with signal SIGKILL.
2026-11-11T11:31:27 systemd[1]: Main process exited, code=killed, status=9/KILL
2026-11-11T11:31:27 systemd[1]: airsaned.service: Failed with result 'timeout'.
```

The other death is the one a scanner looks like from the sofa: a process that is
not answering, and that ignores even `SIGTERM` until the service manager takes it
by force. Whatever it was inside, no exit path worked, which is the argument for
putting the backend in a child and keeping the parent free of any call that can
block forever.

Neither failure restarts anything. The unit has no `Restart=` and `Type=simple`,
so the 1 December crash left the house without a scanner until the daemon was
started by hand on the 14th. A crash that no supervisor recovers from is not a
crash, it is an outage — which is why the Rust unit, when it is written, is
specified with `Restart=on-failure` rather than inheriting this one.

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

`list`, `dump` and `scan` are the hardware loop, and they answer for the device
being real: the L3210's `epsonscan2` entry is what `--list` prints, `dump` reads
its option model through a child, and `scan` writes a 25 mm corner of the glass as
`P5` — 98x98 grey in two `sane_read` calls, under a millisecond, with the worker
thread still alive afterwards. `source` on this device offers `Flatbed` alone:
there is no feeder to test, which is why the multi-page work is driven by the
stub rather than by the hardware.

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
7. **Address churn.** Re-acquire the box's IPv6 prefix while the daemon is serving,
   which is the real shape of the 掉线 above. Rust cannot reproduce the overflow —
   no fixed buffer holds an address — so what this test is looking for is the
   failure left behind instead: a listener or an announcement pinned to the address
   that has gone. The daemon must keep answering on the new prefix, or rebind, and
   `airsaned`'s own `[bjnp] bind socket to local address failed` lines are what a
   socket bound to a dead address looks like from the outside.
