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

Eight seconds after the IPv6 prefix on `wlan0` changed, glibc's `_FORTIFY` caught a
write past the end of a fixed buffer and aborted the process. Not a segfault, so
there is no core to read (`LimitCORE` is unset, `systemd-coredump` is not
installed) and no signal to blame — which means the overflowing line cannot be
named from this log. What the log and the sources do settle is where the write
happened and what the daemon was doing at the time.

It was not formatting an address. AirSane's own address printing is
`web/httpserver.cpp:188`, a `char buf[128]` holding at most 46 characters of IPv6
text, and the tree contains no `INET_ADDRSTRLEN` at all. What the same PID had
loaded, read off `/proc/$(pgrep airsaned)/maps`, is the whole scanner stack:
`libsane.so.1.0.29` plus the `epsonscan2` bundle with its own `libjpeg.so.9`,
`libpng12.so.0`, `libtiff.so.5` and `libxml2`, then `libavahi-client`, `libdbus`,
`libudev`, `libusb`. An overflow in any of those aborts the daemon, and the
`[bjnp]` lines ten seconds earlier are a Canon backend doing interface discovery
*inside the same process* — `dll.conf` on this box enables some seventy backends.
Vendor code we do not have and cannot fix.

What we can see is why an address change reaches that code at all. With
`HOTPLUG=true` and `RELOAD_DELAY=1` (`/etc/default/airsane`), every event the
netlink thread reports runs:

```cpp
// server/server.cpp:86 — NetworkNotifier::onHotplugEvent
std::clog << "network hotplug event, reloading configuration" << std::endl;
::sleep(reloadDelay);
server.terminate(SIGHUP);
```

`terminate` ends `HttpServer::run()`, and the enclosing
`do { initialize(); run(); } while (!done)` loop then rebuilds the daemon *in
place*: `mScanners.clear()` withdraws every Avahi entry group, the listeners are
closed and rebound to the interface addresses, and `sane_init` plus a full
re-enumeration run again through all the backends above. The journal shows fifteen
address records withdrawn and registered between 03:42:53 and 03:43:06 — a dozen
odd teardowns, each with a one-second delay that is only a debounce because the
notifier thread is blocked sleeping in it.

So the reported symptom — *掉线后 crash* — is a network event, not a USB one. The
scanner is fine when it happens; the daemon is what dies, and it dies during the
rebuild that an interface address change triggers, inside a process that has the
backends mapped into it.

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
./scripts/deploy.sh mdns         # diff the discovery announcement, without sending one
./scripts/deploy.sh logs         # journalctl -u airsaned
```

`DEPLOY_JOBS` defaults to 2: on a 1 GB board, four parallel `rustc` processes are
enough to reach the OOM killer, which looks exactly like a broken build.

The other limit on that box is its 6.6 GB root filesystem, which holds the daemon,
the journals and the release cache the serving binary is rebuilt from. A debug test
build is another 1.4 GB on top of that, and one filled the disk mid-run — the failure
is `No space left on device (os error 28)`, not a broken test. So `test` and `test-hw`
compile into `target-test/` with incremental off and delete it whatever the suite
reports; `target/` itself belongs to the release build and is what stays warm.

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

`scripts/compare-mdns.sh` — run through `deploy.sh mdns` — does the same for the
record a client sees first: `airsand --mdns-dump` prints what would be announced,
`avahi-browse -r -p _uscan._tcp` prints what the live daemon holds, and the two are
compared as one fact per line with the TXT pairs sorted, because avahi reports the
list in the reverse of the order it was built. A URL's port is stripped from both
sides — 8091 beside 8090 is the whole point of running the second daemon. Two fields
are then expected to differ, and everything else is a bug here: `ty`, and the `uuid`
built from it. Upstream puts the USB address in both, because epsonscan2 reports the
model as `L3210 Series:003:002` and the identifier is hashed from that string, so
power-cycling the printer gives the scanner a new name and a new UUID and every saved
client entry stops matching. `scanner::product_name` drops the address, which makes the
identifier the one a client can keep. Nothing is published: a second `_uscan._tcp` is a
scanner appearing on every phone in the house, and that is a human decision, made with
`--mdns-announce=true`.

The dump reads each device's option model, so it needs a scanner that answers.
`epsonscan2` sits in `sane_open` for over a minute when the printer's ESCI2 channel
has wedged — `scanimage` fails the same way, at the same length, with the device to
itself — so a failing `deploy.sh mdns` says more about the printer than about this
code. The same delay applies to a real announcement: a record appears only once its
model has been read, so one wedged device pushes it out by up to `open_timeout`.

`scripts/windows-add-probe.py` asks the one question Windows asks when it adds a
scanner, byte for byte as it was seen on the wire — a single
`GET /eSCL/ScannerCapabilities` with `User-Agent: Escl Scan Client` and
`Connection: Close`, on a fresh connection, and nothing else — and prints the status,
the product string and the UUID each daemon answers with. That one document decides
whether the device can be added, which is why it is replayed rather than inferred from
a curl of the whole API.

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
   which is the real shape of the 掉线 above. Two things have to hold, and they are
   different from upstream's, where one address event rebuilds the daemon in place.
   The listener must survive it: bound to the wildcard, never to a prefix, so there
   is nothing to rebind and no `[bjnp] bind socket to local address failed` — the
   line a socket pinned to a dead address looks like from the outside. And the
   re-enumeration must stay in the child: an address event may restart a probe
   process, never the process answering the LAN, so that the teardown window the C++
   daemon dies in does not exist here. A burst of a dozen events in thirteen seconds
   must produce one reload, not twelve: watch that the announcement is withdrawn at
   most once and that no job in flight is cancelled by the churn.
8. **Found by itself.** `./scripts/deploy.sh mdns` has to report the two records
   identical apart from the port before anything is announced, with a scanner that
   answers. Then `--mdns-announce=true` while the C++ daemon still runs has to
   leave its record alone and take an alternative name — that is avahi's collision
   callback working, not our scanner stealing an entry a phone already saved. Then
   stopping ours must take ours with it: a scanner a phone can see and not reach is
   worse than one it never saw. Run this one with the C++ daemon stopped unless two
   entries on every phone in the house is acceptable for the afternoon.
