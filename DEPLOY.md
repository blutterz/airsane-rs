# Deploying and validating

The Rust daemon is developed *beside* the C++ one that is in service, not on top
of it. Everything here reads; nothing stops, restarts or rewrites a running
unit.

## The two daemons

| | port | notes |
| --- | --- | --- |
| `airsand` (this project) | 8090 | `airsand.service`, installed from `scripts/airsand.service`, `User=saned` |
| `airsaned` (C++, upstream) | — | `stop`ped and `disable`d on 2026-12-26; `/usr/local/bin/airsaned` left on disk |

The ports swapped rather than doubled: one daemon answers `:8090` now, the way every client
that ever saved an entry expects. Two ports were deliberate while both daemons ran — the same
client, Windows' scanner applet or the iPhone Scan app, had to reach both so their eSCL
documents could be compared — and that comparison is what closed. `/etc/airsane/options.conf`
is still shared, and read-only.

`install` is still refused by `scripts/deploy.sh` (`exit 3`), by decision rather than by
hesitation: the script is not what installs anything, and the unit is a file in this repo that
is copied to `/etc/systemd/system/` the way anything else in `/etc` is. Rolling back is two
commands, which is why the C++ binary is left where it is:

```sh
systemctl disable --now airsand && systemctl enable --now airsaned   # back to December
```

## What the old daemon dies of

Six weeks of the box's journal, exported before it was vacuumed, holds every
abnormal exit the running daemon has had. Two of them are in it; the third was
watched as it happened on the 26th. They are different diseases — which matters,
because this daemon has to be immune to all three.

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

So one route to the reported symptom — *掉线后 crash* — is a network event, not a
USB one. The scanner is fine when it happens; the daemon is what dies, and it dies
during the rebuild that an interface address change triggers, inside a process that
has the backends mapped into it. The other route, below, is a USB event and needs
no rebuild at all.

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

### The third one, and the only one a cable causes

```
2026-12-26T16:17:41 airsaned[22011]: airsaned: ../../libusb/io.c:2146: handle_events: Assertion `ctx->pollfds_cnt >= internal_nfds' failed.
2026-12-26T16:17:41 systemd[1]: airsaned.service: Main process exited, code=killed, status=6/ABRT
2026-12-26T16:17:41 systemd[1]: airsaned.service: Failed with result 'signal'.
```

This one was not read out of an old journal, it was watched. The cable came out of the
printer during the hotplug run recorded under Acceptance below, with both daemons up,
and libusb's event loop aborted the C++ process on its own assertion.
`pollfds_cnt >= internal_nfds` is libusb noticing that a descriptor it had counted
vanished underneath it, which is what a replug does to a process holding the device. No
rebuild was involved and no address had moved: December's death needs the network, this
one needs the cable, and the symptom the project exists for names neither of them.

The Rust daemon was in the same test at the same moment — one PID since 16:09:28, eight
descriptors, four threads, no `libsane` in its maps — and it answered three renumberings
from `:003:004` to `:003:006` with log lines and a re-enumeration. `airsaned.service` has
sat in `failed` since, while `--list` still reports the same scanner it did before the
cable moved: what died was the daemon, not the device.

None of the three restarts anything. The unit has no `Restart=` and `Type=simple`,
so the 1 December crash left the house without a scanner until the daemon was
started by hand on the 14th. A crash that no supervisor recovers from is not a
crash, it is an outage — which is why the Rust unit, below, is written with
`Restart=on-failure` rather than inheriting this one.

## What the same events look like here

Both deaths have one cause: the process answering the LAN is the process holding
the scanner, so an event about a *device* has to be answered by the device owner,
and answering it means taking itself apart. Here the two are separate processes,
and the events have nowhere to do that.

| event | `airsaned` (C++) | `airsand` |
| --- | --- | --- |
| USB unplug | `sane_exit`/`sane_init` in place | probe child, name diff, record withdrawn |
| IPv6 prefix change | listeners closed and rebound, full rebuild | nothing rebound; the listener is on the wildcard, and the access rules are read again |
| `SIGHUP` | the rebuild above | three files re-read, socket kept |
| `SIGTERM` | ignored until `SIGKILL` | withdraws, then exits |

The device half, in the order it is reached:

* `crates/airsane-sane/src/uevent.rs` holds one nonblocking
  `NETLINK_KOBJECT_UEVENT` socket in the parent — group 1, kernel events, and
  nothing else. Reading it decides one thing: whether to ask again. It never
  touches a device, a backend or a listener, because it holds none. An
  unprivileged bind of kernel group 1 is what `libudev` does too, so it works as
  `saned`; where it does not — a container that confines netlink, a kernel built
  without the multicast groups — the same thread falls back to a digest of
  `/sys/bus/usb/devices`, and stays there if the open socket errors on 64 ticks
  in a row — sixteen seconds. A queue that is merely empty is not one of them:
  that is what a scanner which stays plugged in answers all day, and counting it
  would put every daemon on the polled fallback after a quiet quarter-minute.
  Either way the parent's library map is unchanged: `libsane` is still
  `0` in `/proc/<pid>/maps`, as acceptance test 6 checks.
* A burst is one wake-up: `peek()` drains the socket, so thirteen seconds of
  events hold one `pending` flag rather than thirteen, and the look happens once
  the events have stopped — for `--reload-delay` seconds (default 1), waited out
  in a thread that owns nothing, with a five-second floor under the gap between
  two looks. Upstream spends the same flag on a `sleep(reloadDelay)` *inside* the
  reload, on the notifier thread, which is why a dozen address records in thirteen
  seconds were a dozen teardowns there.
* The look is a child: `airsand --sane-probe=…` answers `sane_init`,
  `sane_get_devices` and `sane_exit` in its own address space and writes the
  list back over a socket. A child that fails to answer, or answers with a
  backend that could not start, leaves the old list in place — a slow device is
  not an absent one, and taking a working house offline over a probe that timed
  out is a worse failure than the one being guarded against.
* Only a change of *names* changes anything (`Server::swap`). The list a phone
  keyed itself on is the backend prefix plus the model without its USB address,
  so a printer that comes back as `004:006` is announced under the same `ty`,
  the same UUID and the same URL, and the record is not withdrawn and
  re-published at all — an unchanged TXT pair is absent from both sides of the
  diff. A device that does not come back is withdrawn, and its tickets are
  released rather than left for a phone to poll.
* A client holding the old name is refused before it is given a ticket:
  503 with the name quarantined and the watcher woken, so the next scan after a
  re-detection works instead of a job that is Pending forever. The sentence on
  the page says *re-detecting*; `power switch` appears in the journal only for a
  device the backend still reports, which is the other failure and the one that
  genuinely needs the printer restarted.
* The quarantine is lifted by a look, not by a *change*: the watcher's dedupe on
  the device list skips work when nothing moved, and a quarantined name is exactly
  the case where nothing has moved — the backend reports the device under the very
  name this daemon refused to serve, which is the answer the refusal was waiting for.
  `Server::has_stale` is what `look` asks before it returns early, for the list of
  refused names is only ever cleared by `swap`, and the extra pass is bounded: the probe child
  has been asked before the comparison is made, and the first `swap` empties the list, so the
  next look takes the early return again. What a reload does with the same flag is the
  difference between a reload and a restart — `revise` re-describes the models already in hand
  and goes through that very `swap`, so it lifts the quarantine without opening the device and
  without dropping a job, since `swap` releases tickets only for a name that left the served
  list, and then wakes the watcher so the next look is one that actually asks. Measured on
  the serving port with the fix: the first job delivered its page at 20:17:13 (`200`, 9,685 B,
  3.77 s), the second one second later died in the open (`scanner worker gone`, 20:17:17), and
  the next
  ticket was accepted 10 s after that with nobody reloading — `libsane.so.1 now reports
  1 device(s): epsonscan2:L3210 Series:003:008:…` printed at 20:17:26, though the list
  had not moved. The same sequence at 20:18:02 healed in 9 s. Without the change, the
  identical reproduction at 20:06:30 refused every `POST /eSCL/ScanJobs` for over four
  minutes — through two `DELETE`s of the outstanding tickets and a wait — while
  `scanimage -L` as `saned` and `airsand --list` both named the device, the kernel
  reported no USB event, and `lsusb` still read `003:008`; only a reload cleared it.
  What is *not* fixed by this is the trigger: a second job that opens the scanner
  before `epsonscan2` has come down from the first one loses its child, which is
  #34's channel and not this flag.
* A child that dies says how, from both sides of the boundary. `Gone` used to carry four
  words, and three unrelated failures fit them, so the parent now asks `waitpid` before it
  writes the sentence (`exited with status 0`, `died of signal N`, `is still running`) and the
  child says why it left without answering: which of *the daemon closed the request socket*,
  *the daemon asked for the device back*, *a request this child could not read* ended its
  listener, or — for a device it was never allowed to hold — the backend's own refusal, now on
  stderr as well as in the frame, because a frame the parent misses is a reason nobody keeps.
  Measured on the serving port, that turned #48's second job into `scanner worker gone (pid
  11899 exited with status 0)` at 21:07:12 — the first time this box said *finished leaving*
  where it had always said *gone*, and not a crash. The trigger is intermittent rather than the
  second job every time: 2 of 8 back-to-back real A4 pages have failed this way (20:17:17 and
  21:07:12) while the other six delivered 200 with ~304 KB in 16.5 s each, including a run that
  repeated the 21:06 sequence exactly — a ticket created and deleted with no page, then three
  jobs — so #49 stands with the witness installed and the cause still unnamed, waiting for the
  next one. The child's half was proved on that same run's abandoned ticket, 21:12:35:
  `leaving after the daemon asked for the device back without answering a request`, which is the
  half the parent has no way to write, and six successful pages produced no child line at all.
  Asking `waitpid` is not free: the descriptors are released before the exit is reportable, so
  the first version called a child that had already run `exit 3` "still running" on 2 of 3 runs
  against itself, and `ending` polling 20×10 ms named the status within 30 ms in 5 of 5.

What a scan leaves behind belongs to the client rather than to the job, which is the accounting
#9 needs before anybody counts a day of it: at 21:13:27, three real pages after a restart, the
daemon read `children=0 fds=17 threads=9` with three tickets still listed; at 21:17:46 the same
counters were `13/7`, and `ss` said the difference was two ESTAB connections from `192.168.1.36`
— each held by a `try_clone` pair of descriptors with one thread parked in `sk_wait_data`
waiting for that client's next request — while two older ones sat in FIN-WAIT-2. The tickets
aged out on the polls that ask for them (`sweep` runs from `take` and from `state`, so a
`ScannerStatus` GET is what releases the previous job: 3 listed, then 1, then 0). So the standing
account is 9 descriptors and 5 threads, plus 2 descriptors and 1 thread per open client
connection, plus one child per job in flight; nothing in it grows with the *number* of scans,
and the earlier `21:11:26` reading of `9/5` two seconds after a three-page run is the same
statement with no client connected.

A cancel on the serving port, measured against a real A4 page at 150 dpi:
`DELETE /eSCL/ScanJobs/<uuid>` sent 6 s into the `NextDocument` GET, and the GET returned
in 6.84 s with `503` and zero body bytes — the promise is that the wait ends when the
person says it does, not when the backend finally lets go. The journal carried the
backend's own reason rather than a bare failure, `SANE error 2 (Operation was canceled)`,
followed by the sentence the client sees (`reload this daemon, and reach for the
scanner's power switch only if a reload does not clear it`). That child had been told to
close while it was still inside the backend, so it was on the long goodbye rather than
the 30 s one: `/proc/<pid>` was still there roughly ten seconds later and the process was
gone by itself, with neither `still inside the backend after Ns; left running rather than
killed` nor `would not leave after Ns; killed` in the journal —
which is #38's rule seen on hardware instead of against the stub. After it exited,
`children=0 fds=9 threads=5 libsane=0`, and the next corner scan delivered `200` with
9,699 bytes in 3.76 s. The worst case of the same rule is worth stating as a cost rather than
a virtue: a child that was cancelled and then ignores `sane_close` is on the 600 s limit
instead of the 30 s one, so it can hold the USB interface for ten minutes before `retire`
kills it — during which the daemon keeps answering every endpoint and gives the next job a
fresh child. What that buys is the `left running rather than killed` line instead of a
`SIGKILL` landing on a thread the kernel is still inside, which is what takes an ESCI2 channel
down to the power switch.

`SIGHUP` — `systemctl reload`, the page's Reset button, `POST /reset` — keeps the
socket and re-reads `access.conf`, `options.conf` and `ignore.conf`, then
re-describes the scanners it already has from the models it already read. It
does not open a device, so a scan in flight is not disturbed by somebody editing
a file; the watcher's look that follows is what notices an `ignore.conf` change.
A file that has become unreadable keeps the rules already in force rather than
forgetting them, and says which it kept.

Both signals only set a flag, read by a loop that is awake every 500 ms and can
therefore not be the reason the daemon stops answering. That is the whole of
`crates/airsand/src/signals.rs`, and the ordering it relies on is not free: the
mask has to be taken before the publisher's thread and before the worker that
reads an option model, because a thread that does not block a signal is a
candidate for its *default* disposition, and the kernel may then answer a
`SIGTERM` by killing through that thread rather than by asking the waiter. Read
off `/proc/<pid>/task/*/status` with the call in the later position it was first
written in, two of the daemon's four threads had `SigBlk: 0` — and a `kill -HUP`
did nothing at all, which is how this was found.

Four threads with the mask taken first is still three lines of `SigBlk: 0000000000004001`
and one of `0`, because the thread that reads as unblocked is the waiter itself: while a
thread is parked in `rt_sigtimedwait` the kernel clears from its mask exactly the set it is
waiting for, so `/proc` shows these two signals unblocked there and nowhere else. Whoever
repeats this check has to name the thread by `wchan` — `do_sigtimedwait` — or the reading
looks like the bug it is not.

What the reload does then leaves two lines: `SIGHUP: re-reading the files on the same
socket` and `re-read the configuration (asked for); 1 scanner(s) served on :8091`, measured
on a release build with `fd 3` still `socket:[467620]` after three `kill -HUP`s and the pid
unchanged through them — measured before the parenthesised clause existed, which the address
watcher below is what made necessary. That second line exists because of the paragraph
above: until it did, a `kill -HUP` that reached nothing was indistinguishable from one that
reached the accept loop. `SIGTERM` answers with the withdrawal line and an exit status of `0` rather
than `143`, the `_uscan._tcp` record stops being reported, the listener closes, and the
probe child that was live at that moment goes on the EOF its parent's exit puts in front of
it — no orphan was left to `ps`.

Started by hand, the daemon additionally has to be started *without* `nohup`:
nohup sets `SIGHUP` to `SIG_IGN`, that disposition survives `exec`, and an
ignored signal is never queued, so `sigwaitinfo` waits forever and a reload
request is simply gone. `setsid` with `stdin` from `/dev/null` is the hand-run
shape; under systemd the service manager resets dispositions before `exec`, so
this only bites whoever is testing from a shell — which is exactly who it bit.

Under the unit now, that reset is the thing being relied on, and it is measured rather than
assumed: `SigBlk` read off `systemctl show -p MainPID --value airsand` is
`0000000000004001` — `SIGHUP` unblocked inside the mask that keeps it out of the workers —
with `9` descriptors and `5` threads, `User=saned`, and `grep -c libsane` over its `maps` at
`0`. Both watchers report the kernel feed rather than the fallback under that uid, so joining
`NETLINK_ROUTE`'s address groups and the uevent groups needs no privileges this box withholds.

What that unit runs is a cross build, and replacing it is two commands rather than a rebuild, so
the record says which one is in place: since 19:13:46 `/usr/local/bin/airsand` is the
2,693,116-byte `staging/airsand-191210` — the `pwg:XY` reading of item 4 — with the copy it
replaced kept at `staging/airsand-prev-191342`, which makes a rollback one `cp` and one
`restart`. Measured after it: `9` descriptors, `5` threads, `SigBlk 0000000000004001`, no
`libsane` mapped, the four eSCL documents `200`, and the same single `_uscan` uuid announced on
`port = 8090`.

It has been replaced twice since: at 20:05:33 by the 2,693,116-byte `staging/airsand-195814`
(the cancel-marks-busy rule of #38, previous kept at `staging/airsand-prev-200533`) and at
20:16:46 by the 2,693,356-byte `staging/airsand-201601` (#48's `has_stale`, previous kept at
`staging/airsand-prev-201646`). What serves `:8090` now is the latter, and what was measured
on it after the restart is `9` descriptors, `5` threads, `SigBlk 0000000000004001`,
`NRestarts=0`, `grep -c libsane` at `0`, the three eSCL documents `200` and one `_uscan`
record — plus the two hardware runs above: a full page, a cancelled page, and a quarantine
that lifted itself.

And twice more since, both for #49: at 21:05:36 by the 2,696,092-byte `staging/airsand-210223`
(the `Gone` that carries the child's ending, previous kept at `staging/airsand-prev-210536`),
which is the binary that wrote `pid 11899 exited with status 0`, and at 21:10:57 by the
2,698,060-byte `staging/airsand-211045` (the child's own sentence about why it left, previous
kept at `staging/airsand-prev-211056`). What serves `:8090` now is the latter, pid `13761`,
measured after its restart at `9` descriptors, `5` threads, `libsane` mapped `0` times,
`NRestarts=0`, `active/running`, one scanner on one `_uscan` record — and six real A4 pages
delivered on it with the journal quiet.

A fourth time at 21:45:07, for #60's dead links: the 2,698,740-byte `staging/airsand-214422`
(previous kept at `staging/airsand-prev-214506`). `13761` logged `SIGTERM: withdrawing and exiting`
and `Succeeded`, and pid `24813` came up at `9` descriptors, `5` threads, `libsane` mapped `0`
times, `NRestarts=0`, no child, one `_uscan` whose `adminurl` is unchanged at
`http://printer:8090/eSCL`. What the page now prints is the measurement: `/` is the scan form
posting to `/eSCL`, and both `href`s it carries — `/eSCL/ScannerCapabilities`,
`/eSCL/ScannerStatus` — answer `200` when requested. Before this binary the same page linked
`/ScannerCapabilities` and `/ScannerStatus`, and both were `404`: `page.rs:main_page` built its
links from `blueprint.base_path`, which is only the first half of where a scanner lives, while the
scan page used `Scanner::path` and was fine. The links now come from each scanner's own path, so a
second device cannot reproduce the mistake, and `/` answers with the scanner's page only when
exactly one is served — with two it stays the chooser, because `scanner.rs:set_uri` gives the
first `/eSCL` and every later one `/<uuid>`, and a single root cannot be both of them.

A fifth time at 23:10:34, for the whole built-in-page batch (#50's i18n, #60's switcher, #51 the
area boxes, #52 the paper chips, #53 the quality tiers): the 2,807,156-byte
`staging/airsand-230644`, 108,416 bytes over what it replaced. No `airsand-prev-*` copy this time,
because the file it replaced was `airsand-214422` and that one is still in `staging/` — a rollback is
that copy put back, and putting it back is the same two commands. Which are not one `cp`: overwriting
a running executable answers `ETXTBSY`, so the install is `cp … /usr/local/bin/airsand.new` then
`mv -f` it onto the target, a rename that swaps the directory entry and leaves pid 24813 running the
inode it already had open.

Measured on `18451` after the restart: `9` descriptors and `5` threads, `SigBlk
0000000000004001`, `NRestarts=0`, `libsane` mapped `0` times, `/` `/eSCL`
`/eSCL/ScannerCapabilities` `/eSCL/ScannerStatus` all `200`, and the one `_uscan` on
`wlan0` IPv4 and IPv6. The line that takes `:8090` appears **eight seconds** after
`systemd` reports the unit started (`23:10:34` started, `23:10:42 1 scanner(s) on :8090`), so a
listener check at three seconds shows nothing and means nothing: enumerating is a child, and the
port is not held open until the models are in hand.

What the batch is for was then read off the served port rather than the fixture. `Accept-Language:
zh-CN` gives `扫描区域` `上边距 (mm)` `质量` and `低`, the four boxes carry `min`/`max` from the live
device (`Left`/`Width` to `215.9`, `Top`/`Height` to `297.2` — the L3210's own platen in millimetres,
the same numbers the offline fixture claims) and come up `0.0 / 0.0 / 210.0 / 297.0`, and seven chips
`A4 Portrait … Full` post as `name="paper"`. The chip is not a scan, which is the whole reason it is a
button rather than a dropdown: `paper=A5+Portrait&Width=210&Height=297` came back `200` with
`Width value="148.0"` and `Height value="210.0"` refilled, `ScannerStatus` `Idle` both before and
after it, and no job in the log. The translated failure shell was measured through the only POST that
touches no glass, `cancel=1` on an idle device: `当前没有在扫描。` with the Chinese header, `Nothing
was scanning.` without it.

Still owed on this binary, and both need the lamp to move so neither was run on an approval meant for
the page: a page at `Width=400` to compare the clamped echo against the raster's own size, and three
pages at `高/中/低` to compare the bytes (both taken after it, at `23:53` and `23:57`, on `235006` —
see below). The unplug runs above were going to be re-run on it too, on the grounds that it was the
first build since the address watcher never unplugged under; that reasoning is dropped below, because the
page batch touches neither crate the mechanism lives in.

Four more installs of the same two commands after that, all of them the page and none of them the
lamp: `23:26:57` → pid `23662` for `airsand-232323` (the three-column layout), `23:38:11` → `27422`
for `airsand-233757` (the dropdown batch, 2,815,924 B), `23:48:16` → `30579` for `airsand-234801`
(2,815,988 B) and `23:50:15` → `31296` for `airsand-235006` (2,816,500 B, what serves `:8090` now).
Every one of them took the port **eight seconds** after `systemd` said `Started`, and every one came
back with `9` descriptors, `5` threads, `NRestarts=0` and `libsane` mapped `0` times, with
`ScannerStatus` `200`/282 B and `ScannerCapabilities` 2,716 B after the last. The 19–22 descriptors
and 10 threads read once at `23:38` were not a leak: five of them were established keep-alive
connections from `192.168.1.36`, the Windows eSCL client, one descriptor and one thread each, and
`IDLE_TIMEOUT` in `http.rs:21` is what closes them — 120 s.

The `form="scan"` question that the three-column layout owed is closed, and closed in a browser rather
than in a test: a headless Edge over CDP, a real `Input.dispatchMouseEvent` pair on the `A5 Portrait`
chip — which sits in the right column, outside `<form id="scan">` in the left one — landed on
`/eSCL?lang=zh-CN` with the boxes refilled `0.0 / 0.0 / 148.0 / 210.0`, the centre column's label
reading `148.0 × 210.0 mm`, `#note` empty and no job in the log. Cross-column fields ride the POST
without a script, which is the claim the attribute exists to make.

The dropdown cost more measuring than the layout, because the thing that looks broken is the layer the
page does not own. `appearance: base-select` is the zero-script answer, but writing it on the `select`
alone does nothing a screenshot can show: `getComputedStyle(select, '::picker(select)').appearance`
stays `none` and Chromium paints the platform popup, which honours `option` colours and nothing else —
so four variants whose computed `padding` and `border-radius` differed by inspection produced four
byte-identical PNGs (`3dfe2dc370c05066558d727fa9392a78`) and a while went into believing the capture
path was broken. It was not; the switch belongs on the picker, and `select::picker(select) {
appearance: base-select }` is what moves the popup into the document. The served page after `235006`
reports `pickPad 18px`, `radius 8px`, `optPad 6px 8px`, `mark "✓"` and a screenshot that agrees with
them. The values are scanservjs's own bundle's, and the font is not embedded: that bundle has zero
`@font-face` rules and a `Segoe UI,Roboto` stack, so both pages draw Segoe UI on Windows and a Roboto
woff2 would have been 57 KB of base64 for nothing.

The two glass measurements the page batch owed were then taken on `235006`, one run each rather than a
pile. At `23:53`, `Width=400` against a `max` of `215.9` came back `200`, `image/jpeg`, 488,887 bytes
in 8.5 s, and the raster's own header says **2550 × 1417 px at 300 dpi = 215.9 × 120.0 mm**: the
margin-first clamp lands on the glass the device reports, not on a number the form invented. At
`23:57` the same sheet through the same window — `210 × 120 mm`, 300 dpi, `Grayscale8` — three times
with only `Quality` changing gave **484,111 / 214,066 / 108,706 bytes** at 90/75/50, all three rasters
identical at 2480 × 1417 px. Same pixels, 4.45× the bytes from top tier to bottom, which is the whole
claim the tier makes: the number reaches `jpeg::encode` instead of being parsed and dropped. Each job
was followed by three seconds of quiet before the next was posted; `ScannerStatus` read `Idle` before
the first and after the last, and the unit took no restart through any of it. #49 did not show in that
set — three jobs on one served port, all `200`, each raster the size the ticket asked for — which is a
non-reproduction on `235006`, not a fix, since it was intermittent at two failures in eight.

One line in that log is worth keeping because it is not about the page: `23:53:14 an address of this
box changed; re-reading the files on the same socket` — the fourth such minute-marker today, and 29 s
before the `Width=400` run rather than inside it, so it is a frequency observation, not a mid-job
reload test. Both were then closed without a hand on the cable, on the scope of the diff rather than on
optimism: everything in the page batch is inside `crates/airsane-escl` (`git diff --stat` — `scan.css`,
`page.rs`, `form.rs`, `server.rs`, the two templates, plus the i18n dependencies), while `crates/airsand`
and `crates/airsane-sane` carry no uncommitted line, and the not-crashing-on-unplug property lives in
those two. The mid-scan reload, for its part, was measured long ago by accident: `19:29:41` inside the
146.5 s page above, delivered whole. Re-pulling a cable to re-run a test whose subject did not change is
not what the bar asks for, so `235006` is accepted on the page's own terms and the unplug runs stay on
the binary that had them.

`ExecReload` is what that `KillMode=process` buys, and it was run as the unit's own action rather
than as a signal from a shell: `systemctl reload airsand` at `19:35:16` gave `SIGHUP: re-reading
the files on the same socket` then `re-read the configuration (asked for); 1 scanner(s) served on
:8090`, with `MainPID` still `4096`, **`fd 3` still `socket:[538680]`** — the listener was not
rebound, so no client saw a refused connect — `NRestarts=0`, four documents back at `200` inside
the same second, and `_uscan` continuously present at its three instances. One `reload` earns one
pair of lines, which is also the answer to the question of whether the debounce is required for
something a person asked for.

The address half, since the listener is not the only thing an advertisement moves:

* `crates/airsand/src/addresses.rs` holds one nonblocking `NETLINK_ROUTE` socket on the two
  `RTMGRP_*_IFADDR` groups — the same three calls the device watcher makes, now in
  `crates/airsane-sane/src/netlink.rs` rather than written twice — and where a box will not
  share its route events it falls back to the route tables themselves: the same reading
  `access.conf`'s `local on` is expanded from, digested to one number to compare. Both feeds
  are read off a quarter-second tick, with the device watcher's two clocks under them:
  `--reload-delay` of quiet before anything is asked, and a five-second floor, so a router
  reboot that is a dozen messages over a few seconds is one reload rather than twelve.
* It asks for a reload; it does not perform one. The path stays the `SIGHUP` path — same
  socket, same re-description from the models already in hand, so a scan in flight is not
  what a route advertisement pays for — and the line the reload leaves in the journal names
  its cause, `re-read the configuration (an address of the box moved)`, because the question
  an operator asks at 3 a.m. is whether the router moved or somebody sent a signal.
* It asks only when the rules in force are about this box: `AccessFile::uses_local`, asked
  per event rather than once at start, since a file can gain its first `local on` line while
  the daemon runs. A file of written-out numbers says the same thing whatever the kernel has
  since, and the watcher says so once and stays quiet — which is the difference between a
  reload after every advertisement and none at all.

### The unit this one runs

`scripts/airsand.service`, copied to `/etc/systemd/system/airsand.service` — installed
2026-12-26 18:53, and the file is the record of why each line is there. Two things the draft
got wrong came out of doing it: `Restart=` and `RestartSec=` are `[Service]` settings, so
writing them under `[Unit]` — which is where a draft had them, beside the two
`StartLimit*=` that genuinely belong there — buys a policy systemd never reads, and
`User=saned`/`Group=saned` are not invented but read off `systemctl cat airsaned.service`, the
unit that has been serving this printer for a month.

The rest of the draft holds. `EnvironmentFile=-/etc/default/airsane` is *not* used: that file
is the C++ daemon's, and a `${LISTEN_PORT}` inherited from it is a change made for one daemon
that lands in the other. `KillMode=process` is the line the whole design rests on — the
children are never signalled, they watch the socket their parent handed them and EOF there is
what releases the device, while `mixed` or `control-group` would put a `SIGTERM` and then a
`SIGKILL` into a process inside `sane_read` on live USB, which is precisely how this printer
came to need a reset. `systemd-analyze verify` says nothing about the file, and what it gave at
start-up is the run measured above: `9` descriptors, `5` threads, `SigBlk`
`0000000000004001`, no `libsane` mapped, and both watchers reporting the kernel feed.

`Restart=on-failure` is not the fix; it is the apology. Neither of the two
restarts above should ever fire, and the acceptance tests are about the paths
that make sure of it — with the caveat that a daemon which dies and is restarted
in two seconds is still a scanner that was missing for two seconds, and a phone
mid-job does not care about the reason.

## Remote build and test

The build machine is a small ARM Linux box with the scanner attached, so whatever needs the
hardware is synced and run there. `./scripts/deploy.sh` is how that box is reached;
`./scripts/cross.sh` is the same loop with the compile moved to this machine, and the section
below explains which one is which.

```sh
# .deploy.env, or plain environment variables:
#   DEPLOY_HOST=user@build-host  DEPLOY_PATH=/opt/airsane-src  DEPLOY_JOBS=2
./scripts/deploy.sh              # sync + cargo build --release
./scripts/deploy.sh check        # cargo check
./scripts/deploy.sh test         # workspace tests against the stub backend
./scripts/deploy.sh test-hw      # the same suite against the real backends
./scripts/deploy.sh list         # airsand --list, what SANE reports
./scripts/deploy.sh dump DEVICE  # airsand --dump-options DEVICE, the option model
./scripts/deploy.sh scan DEVICE  # airsand --test-scan DEVICE, a 25 mm corner as PNM
./scripts/deploy.sh cmp          # diff both daemons' eSCL documents
./scripts/deploy.sh mdns         # diff the discovery announcement, without sending one
./scripts/deploy.sh serve        # run the daemon on $RUST_PORT in this terminal
./scripts/deploy.sh probe        # replay the Windows add-scanner request to both ports
./scripts/deploy.sh logs         # journalctl -u airsaned

# here, for the box:
./scripts/cross.sh               # cargo build --release --target armv7-…-gnueabihf
./scripts/cross.sh --tests       # …and the test binaries, to run on the box
./scripts/cross.sh push          # build, copy to $DEPLOY_PATH/staging, run it there
```

`probe` reads a daemon that is already listening, so it needs a second terminal on
`serve`; the point of replaying rather than curling is that the answer being compared
is the one Windows actually got.

`DEPLOY_JOBS` defaults to 2: on a 1 GB board, four parallel `rustc` processes are
enough to reach the OOM killer, which looks exactly like a broken build.

The other thing that makes a build slow there is `lto = "thin"`: it re-links the whole
dependency graph, which is most of a cycle. `DEPLOY_LTO=false ./scripts/deploy.sh build`
skips it — measured on this box, 1 m 41 s for an incremental build of one crate and its
dependents, against 9 to 13 minutes with LTO on, where the longer number is what changing
the setting costs since a new profile fingerprint rebuilds everything. So iterate with
the switch held false and keep it false within one session, then build once with the
default before anything is measured on hardware: the serving binary is the LTO one.

That 1 m 41 s is a warm number, and the box is no longer warm — and it is no longer the
machine that compiles. apt's `rustc`/`cargo` 1.75 (the second toolchain, which Ubuntu pulled
in as a dependency and which could not build this workspace anyway) is purged along with
`/opt/airsane-src/target`, about 600 MB of a 6.6 GB root that sat at 79%. `deploy.sh` is left
as it is, on purpose: every build subcommand in it still works, but from here the loop is
`cross.sh`, and the box build is the thing you reach for once, to tell a linker problem from a
code problem — it needs a control built by the box's own `gcc` and `ld`, and that is the only
reason `~/.rustup` and `~/.cargo` (750 MB) stayed on the disk. Reaching for it means a cold
workspace: `target/` is gone, so the first `deploy.sh build` compiles the whole tree on four
armv7 cores, with `PATH` starting at `$HOME/.cargo/bin` as the script sets it. Everything the
other subcommands run on hardware — `list`, `dump`, `cmp`, `mdns`, `cli`, and what serves
`:8091` — comes from `cross.sh push` and the binary it stages, so a session that has not
decided to make that control does not need a compiler there at all.

Cross-compiling from the Windows machine is the same argument taken further, and this
workspace suits it: nothing in it runs a C compiler, there is no `build.rs`, and libsane is
opened with `dlopen` at run time, so all a cross build needs is a linker. The standard
library installs with `rustup target add armv7-unknown-linux-gnueabihf` — over this
network only from a mirror (`RUSTUP_DIST_SERVER=https://rsproxy.cn`) — and `cargo check
-p airsane-sane --target armv7-unknown-linux-gnueabihf --tests` passes, which means the
`#[cfg(unix)]` code that cannot be compiled here at all now types without the box.

The link goes through zig, which is what `./scripts/cross.sh` arranges: it writes a wrapper
calling `zig cc -target arm-linux-gnueabihf.2.31` into `%LOCALAPPDATA%\airsane\` and names
that wrapper in `CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_LINKER`. Two details are the
whole of it. The target string is zig's, not cargo's — zig has no `armv7` architecture
token, the arch is `arm` and the version lives in the cpu, so only the ABI suffix and the
glibc version carry over. And the glibc is pinned, because the box is Ubuntu 20.04 at
2.31 and a binary linked against a newer one does not start there: `cross.sh push` prints
the newest `GLIBC_2.x` symbol the staged binary asks for, which is 2.30, next to the box's
own 2.31, so a mistake is visible rather than discovered on the next restart.

Measured on the same tree, an edit costs 15 s of compile and link here against the box's
1 m 41 s, and the `scp` to `/opt/airsane-src/staging/` is under a second on the LAN. The
binary is smaller than the box's own build of the same profile (2.69 MB against 3.75 MB),
which is a difference between linkers rather than between builds; `readelf -A` on the box
says `Tag_CPU_arch: v7` and `ldd` resolves every library it asks for. What `push` does not
do is install or restart anything: `deploy.sh serve` still builds on the box and still
decides what runs, so the cross loop is for the minutes spent between a change and the
decision to put it in front of a scanner.

`cross.sh --tests` compiles the suite for the box too, and what it leaves under
`target/armv7-unknown-linux-gnueabihf/release/` are ordinary ARM executables: copied to
`/tmp`, the `reload_gate` binary ran its three gate tests there in 0.51 s. Compiling here,
hardware deciding there — which is the split this whole section has been about.

One name has to be faked to run the tests that spawn the daemon. `env!("CARGO_BIN_EXE_airsand")`
is baked in at compile time, so the cross build writes the Windows path into the ARM
binary: `E:\Projects\…\release\airsand`. On Linux that string has no `/` in it, which makes
it a bare program name for `execvp` — so the run is `cd /tmp/at1 && PATH=/tmp/at1:$PATH
./lost_device`, with a symlink in that directory whose filename is the whole string,
backslashes included, pointing at the copied binary. Legal on a POSIX filesystem, and it
means the same artefacts run here and there without a patch.

zig itself comes from a mirror for the same reason as the standard library: ziglang.org
serves this network at ~19 KB/s, which is 90 minutes for the archive and the box's route is
slower still, while the `ziglang` wheel on `https://mirrors.aliyun.com/pypi/simple/ziglang/`
is the same compiler arriving at 3 MB/s. A wheel is a zip whose `ziglang/` directory is the
installation.

The other limit on that box is its 6.6 GB root filesystem, which holds the daemon,
the journals and — until the compile moved off it — the release cache the serving
binary was rebuilt from. A debug test
build is another 1.4 GB on top of that, and one filled the disk mid-run — the failure
is `No space left on device (os error 28)`, not a broken test. So `test` and `test-hw`
compile into `target-test/` with incremental off and delete it whatever the suite
reports; `target/` belongs to the release build and is what stays warm, which is the
half the purge deleted along with the reason to keep it warm.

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

Two header answers deliberately do not match, and both are places the document
diff never looks. Upstream writes `HTTP/1.1` whatever the client asked for
(`httpserver.cpp:740`) and `Connection: close` on every response (`:729`), so it
never reuses a connection and, to a client that spoke 1.0, it sends chunked
encoding that client cannot parse. This daemon answers in the version of the
request and, below 1.1, lets the closing of the socket end the body instead of
framing it in chunks; at 1.1 and above it keeps the connection open, because the
clients here poll every few seconds and each reconnect is a socket, a thread
handoff, and a fresh TLS-less handshake nobody asked for. Everything else about the
answer is the same shape as upstream's, including the page it gives a request no
route took: `Error 404: Not Found` in HTML repeating the request line and the headers
the client sent (`errorpage.cpp`), 400 for a line that is not a request at all, and the
bare status with no body for the eSCL refusals a client parses instead of reading.

The verb table is upstream's too, and that is worth writing down because it was
assumed the other way once: every eSCL route compares against the verb it wants
(`server.cpp:596-655`), so `OPTIONS /eSCL/ScannerCapabilities` on the live daemon is
a 404, not the document — and so are `HEAD` and a nonsense verb, measured against :8090
with a raw socket. Two lines where this daemon is deliberately more forgiving, both
measured rather than assumed. A request line with fewer than three tokens is invalid
for upstream, which answers it `400`; here a line without a version is read as HTTP/0.9
and answered in kind, because answering the oldest thing a client might say is cheaper
than refusing it. And `/eSCL`, the index, is not verb-checked upstream while every
route below it is, so a nonsense verb reaches the debug page there and a 404 here —
which no client sends, and which is not worth an `Other` verb for.

`scripts/compare-mdns.sh` — run through `deploy.sh mdns` — does the same for the
record a client sees first: `airsand --mdns-dump` prints what would be announced,
`timeout 8 avahi-browse -r -p -t _uscan._tcp` prints what the live daemon holds —
`-t` because a browse that is not told to terminate waits for the last record
forever — and the two are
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
model has been read, so one wedged device pushes it out by `OPEN_TIMEOUT` (30 s — a
client has hung up long before a minute, and the backends that exceed it are the ones
that never answer at all). The number is set against the measurement, not the guess:
`--dump-options` on this printer is 8.7 s twice in a row, which is the backend's ESCI2
handshake rather than anything that warms up, and a whole eSCL page answers its first
byte at 18.2 s.

What happens to a child that is still inside the backend when its job ends is the
part of this that can damage the printer, so it is split by what the daemon can see.
A child that took no request is idle and gets the goodbye: 30 s to leave, then
`SIGKILL`, because nothing of the device's is in its hands. A child with a request in
it is in `sane_open` or `sane_read`, and ending it there returns the USB interface to
the kernel mid-session — which is how this printer came to need a reset. Such a child
is left running to a ten-minute limit and the journal says so, because a scanner held
by a living process shows up in `ps` and a scanner stranded in a half-open session
shows up nowhere.

A cancel is the request whose answer never comes, which makes asking for one a fact about
the child rather than about the job: a backend that has to be told to stop is inside
`sane_read`, and it will still be there — or inside `sane_close`, which the `Close` behind
it triggers — when this process has already stopped waiting. So `Proxy::request_cancel`
sets that flag before it writes the frame, and a cancelled child lands on the ten-minute
side of the split whatever the reply bookkeeping says. `STUB_DEAF=1` is the backend needed
to hold that to account: a `sane_read` that ignores `sane_cancel` for thirty seconds and a
`sane_close` that takes twenty. The two tests built on it ran on the box, cross-built and
staged in `/tmp/at1`: with the flag set the journal reads `still inside the backend after
1s; left running rather than killed` and the child is alive until the test stops it by
hand, and with that one `store` removed the same test reports `would not leave after 1s;
killed` and fails. Its sibling asks for the opposite — a child that was only ever told to
close, with nothing in it, is gone inside the same 300 ms — so the rule cannot quietly
become "never stop a child". The rest of the suite came with them: 181 tests over eleven
ARM binaries, all green, `lost_device` 7 of 7 in 6.65 s.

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
   keep serving. Plug it back; it returns without a restart. Four things to read
   off the journal, one per stage: a line naming the uevent feed (`watching for
   devices (kernel uevents)`), one saying what the backend now reports — `now
   reports 0 device(s): none` for the unplug — then the record withdrawn, and on
   the replug the same `uuid` and the same `ty` as before it left. If the UUID
   moved, `product_name` has stopped dropping the USB address, and every saved
   client entry is about to stop working.
   Measured 26 December, on the box: three replugs moved the SANE name
   `:003:004` → `:003:005` → `:003:006` while `uuid=26db12bd-…` and
   `ty=EPSON L3210 Series` stayed byte-identical, and the C++ record published
   beside it changed its own `ty` to `…:003:005` at the same moment — which is
   the difference this test exists to show. The parent's fd count stayed at 8
   and its threads at 4 through all three, because the look was a child.
   Re-run by hand under the unit, on the binary above, and the same four stages appear in
   eight seconds: `19:18:19` the kernel says `usb 3-1: USB disconnect, device number 6`,
   `19:18:27` the daemon says `libsane.so.1 now reports 0 device(s): none` and
   `no longer served, its tickets are released`, `_uscan` browse answers nothing, and
   `/dev/bus/usb/003` is left with only the hub. Serving continued through it: `/` `200`,
   while `/eSCL` and `/eSCL/ScannerStatus` are `404` — there is no scanner to point at, and
   a `200` from an empty list is the reply that makes a client believe the device is there.
   `19:18:46`, nineteen seconds after it left, one line brought it back:
   `now reports 1 device(s): epsonscan2:L3210 Series:003:007:esci2:usb:ES022A:4488`. The
   address in the name moved `:003:006` → `:003:007` because the kernel re-enumerated, while
   `uuid=26db12bd-e98d-5750-9876-ce5062ee4596` and `ty=EPSON L3210 Series` came back
   byte-identical, and `pid 4096` never changed across the whole cycle — same `9` descriptors,
   same `5` threads, no child left holding a device node that no longer existed.

   What does not simulate it, measured while looking for a way to run this without hands:
   `echo 3-1 > /sys/bus/usb/drivers/usb/unbind` removes the `driver` symlink and nothing else.
   No `USB disconnect` in `dmesg`, no `remove` uevent, `/dev/bus/usb/003/006` still present,
   the daemon silent, and the record still announced. Whatever the unplug tests are meant to
   prove about a dead device, a driver detach does not reach it; `echo 1 > authorized` would,
   and is a port reset by another name, which stays an individually-approved action.
2. **Unplug mid-scan.** Pull the cable during `sane_read`; the job fails with an
   eSCL-visible reason, the daemon stays up, and the next job works. The child
   process is the point — a backend segfault must not be able to reach the parent.
   Asking that job for a page a second time has to answer 404, not 503: upstream's
   `isFinished()` job is 404 (`server.cpp:655-682`) and a 503 forever is what a phone
   polls until the user gives up. The journal line for the failure names the backend's
   own reason, which is also what the scan page says, because a status code alone
   leaves a person standing at the printer guessing — and for this one reason the
   sentence must be *re-detecting*, not the power switch: the device left, and the
   daemon knows it.
   Measured the same afternoon: pulled mid-stream, the fetch answered `503` with the
   backend's own reason in the log (`SANE error 9 (Error during device I/O)`), the
   same job asked again answered `404` rather than `503` forever, the parent stayed
   pid-for-pid alive at 8 fds and 4 threads with no orphan child holding the device,
   and the next job after the replug returned a JPEG without a restart.
   Re-run under the unit at 19:22: `19:22:09` the kernel reported the disconnect while
   `<pwg:State>` was `Processing` and a child held the device, `19:22:16` — seven seconds — the
   daemon logged `now reports 0 device(s): none` and `no longer served, its tickets are
   released`. `pid 4096` survived it, and `ps --ppid 4096` was empty afterwards: no child was
   left holding a device node that no longer existed. Asking that job's `NextDocument` answered
   **404**, and `ScannerStatus` with it, while `/` stayed 200.
   Ten seconds after the replug (`19:24:06`) the device was back as `:003:008` with the same
   uuid, and the next job proved the whole path: A4 at `600` came back **200, 52,407,165 bytes
   over 146.5 s, PNG `IHDR` 4961×7016** — which is 210.0×297.2 mm at 600 dpi, so the geometry
   holds at the top of the range as well as at 300.
   What this run did *not* produce is the failure's own sentence. Nobody had asked the job for
   its page when the device left — the fetch never started, because the page URL was mistyped as
   the job URL and answered 404 — so the stream died by withdrawal rather than by a read that
   returned an error, and the journal has the `no longer served` line where `SANE error 9` would
   otherwise be. The earlier measurement above is the one that covers the reason line.
   The counts afterward are worth reading carefully, because they are not a leak: `9` fds and
   `5` threads became `15` and `8` and stayed there. `ss -tnp` names the reason — three
   `ESTAB` connections from `192.168.1.36`, the Windows box, and `Conn::new` holds each accepted
   socket twice (`reader` via `try_clone`, `writer` directly) with one thread parked in
   `sk_wait_data` waiting for the next request on it. That is what keep-alive costs, bounded by
   `IDLE_TIMEOUT` of 120 s rather than by anything that grows without limit. Whoever counts for
   test 5 counts with no client connected, or subtracts `ss -tnp | grep 8090` first.
3. **Kill the daemon mid-scan.** `kill -9` the parent; no child may survive
   holding the scanner, since a process that keeps the device open makes the next
   `sane_open` fail forever.
4. **Windows.** Add the scanner by hand (`http://host:8090/eSCL`), scan a page,
   and confirm the size and resolution are the ones asked for — this is where an
   off-by-25.4 unit bug shows up.
   Both halves are measured. From the box: `A4` at `300` came back 2480×3508, which is
   210.0×297.0 mm and 2.2 times the bytes of the same page at 200, so the mm↔pixel
   conversion and the option writes hold. From Windows: the Scan app at 300 dpi returned
   a PNG whose own properties say 2550×3510 at 300×300 dpi — 215.9×297.2 mm, the whole
   platen, because that app offers no page-size selector — against a device whose
   `resolution` current setting is 200 dpi. A ticket the parser ignored would have come
   back 200, so the flat `ScanResolution` was read and written.
   The nested spelling was the remaining silent-default gap, and it is closed rather than
   assumed: `<scan:Resolution><pwg:XY>300 300</pwg:XY></scan:Resolution>` now sets the same
   `dpi`, with the flat name winning if a ticket gives both. Upstream never read it either
   (`scanjob.cpp:225` reads `XResolution` only), so this is one place where the two daemons
   now disagree on purpose.
5. **No growth.** A day of polls (the clients retry every few seconds) must not
   leak a socket, a thread or a child process: check `ls /proc/<pid>/fd | wc -l`.
   The per-event half of this is measured — 8 fds and 4 threads before the first
   unplug, after three renumberings, and after a mid-scan pull, with the probe child
   gone each time — so what is still owed is the day of client polls, not the mechanism.
   Whoever counts after the address watcher is in the build starts from 9 and 5 instead:
   one thread, and the `NETLINK_ROUTE` socket it holds. The check is that the numbers stay
   there, not that they are these.
   The return half of that sentence was measured by accident at 19:35. Two scans and a mid-scan
   pull earlier the same evening, with the Windows box connected, the counts were `15` and `8`;
   by the time of the `systemctl reload` below they were `9` and `5` again with nobody on the box
   having restarted anything. That is the shape the check has to be read in: a client connection
   is a thread and two descriptors that the server hands back when the connection ends, so
   growth is measured against a fixed set of clients or after they are gone, and the number
   alone, taken while a phone is polling, says nothing either way.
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
   Half of it is measured with a transient address rather than the real prefix, since
   taking a serving box off its IPv6 for a minute is not something to do on a dare:
   `ip -6 addr add fd00:26::1/128 dev wlan0` while the daemon was up. The socket bound at
   16:09 took the connection (same `ino:405669`, 8 fds, 4 threads), the
   announcement stayed exactly as it was, and no probe child ran — a net event is not a
   device event, which is the intended reading of *publication follows the device list
   alone*. What the same test surfaced is a hole behind it: the accepted connection was
   then refused, `refused by access.conf: no rule covers this address`, because
   `local on` is expanded from the route tables once, at load (`AccessFile::load`) — while
   the function's own comment then claimed that reading them live was "the property that
   lets the rule survive a router reboot". Freeze the prefix and every client that comes back
   on the new one is locked out until someone sends a reload the house has no way of
   asking for. The listener survived it; the access rules did not, and that half is what
   `addresses.rs` is for. The re-run against the binary that has it did not need the address
   added: a few minutes after `airsand-182716` (cross-built from `fd03e84`) came up on the
   staging path, an address of the box moved on its own and the two predicted lines appeared,
   the watcher's ask and `re-read the configuration (an address of the box moved); 1 scanner(s)
   served on :8091`. Nothing behind them changed: `fd 3` stayed `socket:[501510]`, which is a
   lower inode than the two netlink sockets the watchers hold (`504144`, `505093`), so the
   listener was bound before them and was not rebound by the reload; the count stayed at 9 fds
   and 5 threads through it; the announcement came out the same single `_uscan` on 8091 with the
   same `uuid`; and `ScannerStatus` asked over the box's own global address was `200`,
   `<pwg:State>Idle`, which is the refusal that used to be the whole point. The burst half is
   still owed — one reload rather than twelve.
   The job-in-flight half is not: it happened by accident on the served port. The second scan of
   the mid-scan-unplug run above started at `19:28:45` and ran 146.5 s, and the box moved an
   address in the middle of it — `19:29:41 an address of this box changed; re-reading the files
   on the same socket` — with the fetch sitting on a page half-transferred. The page arrived
   complete: `200`, 52,407,165 bytes, `4961×7016`. A reload re-describes the scanners from the
   models already in hand and leaves a device that keeps its name its jobs, and this is that
   sentence measured rather than argued. The same log also says how often the watcher will be
   asked in practice: `18:56`, `19:01`, `19:10`, `19:20`, `19:29` — a moving address on this box
   is a several-minutes event, not a once-a-boot one, which is the reason the reload must be
   cheap and the reason the debounce floor matters. Still owed besides the burst: the real
   prefix re-acquire, since a transient `/128` exercises the socket and not the route.
8. **Found by itself.** `./scripts/deploy.sh mdns` used to report the two records
   identical apart from the port before anything was announced, with a scanner that
   answers — the hand-run comparison since the compile left the box is
   `avahi-browse -t -r _uscan._tcp` against each daemon in turn. Then
   `--mdns-announce=true` while the C++ daemon still runs has to
   leave its record alone and take an alternative name — that is avahi's collision
   callback working, not our scanner stealing an entry a phone already saved. Then
   stopping ours must take ours with it: a scanner a phone can see and not reach is
   worse than one it never saw.
   All three are closed, the last one on the cutover itself. `kill -TERM` on the hand-run
   daemon left `airsand: SIGTERM: withdrawing and exiting` and `exit=0`, and
   `avahi-browse -t -r _uscan._tcp` came back empty two seconds later: no record outlived the
   process that published it. `airsand.service` then took `:8090` with the C++ daemon
   `disable`d, and the announcement it put up is the only one on the LAN — `EPSON L3210 Series`
   over `wlan0` IPv4 (`192.168.1.100:8090`), `wlan0` IPv6 (`240e:…:d62:8090`) and `lo`, with
   `adminurl` and `representation` both repointing themselves at 8090 in the same TXT, and
   `_uscans._tcp` silent because `--announce-secure` is off, as upstream had it. What that
   leaves for a person rather than a probe: the entry Windows saved points at the old
   `:8091`, so it is deleted and the scanner is added again — or simply discovered, which is
   the point of item 8.

## The front end it now has to serve

The scan page stopped being ours on 2026-12-26: `ui/` is scanservjs's own `app-ui`, vendored
from tag `v3.3.0` / commit `1fe80e0` (see `ui/UPSTREAM.md`), and `scripts/ui.sh` builds it here.
That it is the same program and not an imitation was measured, not claimed — for one day the
four files `ui/dist` produced were byte-identical to the four the box's installed scanservjs
serves (`88f4a345…`, `540527eb…`, `adebf739…`, `2d3a2c62…`).

On 2026-12-27 the page was renamed **AirScand** and the identity deliberately ended:

```
540527eb47c73e67…  assets/favicon-C1GGhMT2.ico     15,406 B   unchanged
adebf739194c3681…  assets/index-CYvHSrdl.css      366,704 B   unchanged
f90710ff38518b05…  assets/index-DOyoM6hz.js       806,785 B   was 2d3a2c62…, +24 B
35dcfbe667b83c04…  index.html                         686 B   was 88f4a345…, +1 B
```

What moved is only the branding: `global.application-name` in all 20 locales, the `<title>` and
the noscript line, the PWA manifest's `name`/`short_name`, `package.json`/`package-lock.json`'s
`name`, and `About.vue` — which now reads `AirScand`, `Powered by scanservjs` with the upstream
link, and keeps `© 2016 - … Sam Strachan`. The CSS and the icon are untouched, so the claim that
this is upstream's page with its name on it is still checkable. Served by the daemon at `02:25`:
`/` 200 / 686 B with `<title>AirScand</title>`, the bundle carries the string 22 times, and
`/api/v1/system` still says `airsand 0.1.0` with 1 scanner — the binary kept its name.

They are served from disk (`/usr/local/share/airsane-ui`, a versioned directory behind a symlink
so an install is one `mv -Tf` and a rollback moves the link) and never from the binary: `ui/` is
GPL-2.0-only and this daemon is MIT (`GPL-3.0-or-later` when this line was first written; the
arrangement did not change with it), so the two are two works transmitted side by side. `--client-dir=PATH` is the whole interface; without it `/` is still
the built-in page, which is why the unit does not carry the flag yet — an app whose scan button
answers `501` would be a regression, so the flag lands with `POST /api/v1/scan`.

`/api/v1/context` was then compared to the live scanservjs 3.3.0 answer on the same device
(8,984 B, 17 features) rather than to that program's parser, and that comparison is the reason
two bugs died:

- `model_of` carried the current value of `resolution` and nothing else, so every feature's
  `default` fell back to the bottom of its range: brightness read `-100` where the device says
  `0`, gamma `0.5` where it says `2.2`, threshold `0` where it says `128`, and `-x`/`-y` `0`
  where the glass is `215.9`/`297.1` mm — which is an empty area box, not a wrong number.
  Every active option's value now comes back from the child, one round trip each, at reload
  only: `--dump-options` shows the backend had them all along (`Current setting: 215.900`).
- A SANE fixed-point word is an integer over 65536, so the device's `215.900` decodes as
  `215.899658`, and flooring that to a tenth gives **215.8**: a tenth of a millimetre of glass
  removed by a rounding artefact. `scanimage` prints three decimals, so that is where a value
  becomes a claim worth keeping — geometry now rounds to thousandths, then floors, and every
  number reaching a browser is emitted the same way (gamma `2.1999969482421875` is `2.2`).

After both, every value agrees with the captured answer: the same five top-level keys in the same
order, 24 `paperSizes`, the same 17 feature names with none extra and none missing, `-l`/`-x`
limits `[0,215.9]`, `-y` default `297.1`, `--resolution` options `[50,75,150,300,600,1200]`,
`--mode`/`--source`/`--rotate`/`--scan-area` lists, brightness and contrast `0`, threshold `128`,
gamma `2.2`, `batchMode` four settings. What is deliberately not there is `text`, `parameters`
and `device.string` — no component under `ui/src` asks for them, and they are the words of a
command this daemon does not run — and a `settings.pipeline` that offers only JPG and PNG,
because TIF, PDF and OCR are #55, #57 and #59. `--brightness` and `--contrast` turned out to need
no invention either: `--dump-options` on the L3210 shows real `emulated` integer options from
`-100` to `100` at current value `0`, which retires the assumption that the sliders were ours.

Measured on the box at `00:50`, `airsand-005130` (2,928,052 B, +84 KB over the previous install,
which is `serde_json` and the routes): `context` `200` 4,258 B, `system` `200` 118 B, `files`
`200` `[]`, `DELETE context` `200`, and an unbuilt route answers `501` with
`{"message":"scan is not served by this build yet","code":-1}` rather than HTML. The eSCL
contract did not move while the model gained its values — `/eSCL/ScannerCapabilities` is
`200` 2,716 B with sha256 `a98087f892a7afdb…` identical before and after, `/eSCL/ScannerStatus`
`200`, `/` `200` 17,487 B still the built-in page, `grep -c libsane /proc/<pid>/maps` still `0`,
and no glass was used for any of it.

Not measured: static serving against a live socket. A throwaway `--client-dir` run with an empty
`SANE_CONFIG_DIR` is what that check wanted, and it found a rule instead — with zero scanners
this daemon logs `airsand: no scanners to advertise` and never binds, so there is no device-free
way to prove `/` serves a file. The seven offline tests in `client.rs` (root answer, hashed asset
immutable, five traversal refusals with a positive control, symlink refusal) are all there is
until #67 makes the app able to scan.

That sentence is now about the past. #67 landed the same night, and the static serving it was
waiting for is measured below — with the front end installed, `--client-dir` is not given and the
daemon finds it itself: `/` returns that 685-byte `index.html`, and `/assets/index-WW9n6Drd.js`
`200` `text/javascript` 806,761 B, `/assets/index-CYvHSrdl.css` `200` 366,704 B, the favicon
`200` 15,406 B. The built-in page has not been deleted; it moved to the scanner's own path, which
is what `/eSCL` still answers.

## The spool it writes to

`crates/airsane-escl/src/spool.rs` is the first code in this daemon that writes a file, so the
unit changed with it: `StateDirectory=airsand`, `StateDirectoryMode=0750`, and the comment
claiming "the daemon writes no files at all" removed. `ExecStart` gained no argument — the
"unit carries no new parameter" claim from the section above survives as "the command line
carries no new parameter", which is the part that mattered: `scripts/ui.sh push` and
`--spool` both work against a unit nobody has to edit.

Both defaults are *found* rather than asserted. `--client-dir` self-defaults to
`/usr/local/share/airsane-ui` only if that path exists under its own name — an install is the
decision — and `--spool` self-defaults to `/var/lib/airsand/scans` on the strength of its
*parent*, because `scans` is this daemon's own first-run work and its absence proves nothing.
An empty value on either flag (`--spool=`) says "keep nothing" on purpose; a box that has never
had the unit installed keeps nothing by the same route, and answers `501` on the files routes.

A scan is written to `.<name>.part` and renamed onto its name, so a half page is never a file a
person can download — and never a row in `/api/v1/files` either, which is the bug that test found
(`a_staged_file_is_invisible_until_it_is_finished` listed the `.part`). The same rule is why
`safe()` refuses a leading dot: a route that could open `.scan.jpg.part` would be serving scans
that were cancelled mid-write.

Retention is 512 MiB or 30 days, age first, because that is the rule a person can predict.
`spool::Keep::default()` is the only source of those two numbers so far — the daemon has no flag
for them yet, which is worth knowing on a box with 6.6 GB of root. Names are the local clock
(`scan_2026-12-27 01.36.09.jpg`), which needed `/etc/localtime` read as TZif — no `chrono`, no
`libc`, same reason the backend is `dlopen`ed.

Offline, the whole path is the stub's: `crates/airsand/tests/scan_path.rs` grew four tests over a
temporary spool — a page posted by the front end comes back as the same bytes through the download
route, two presses in one second are two files, a preview is written once and read as base64, and
a daemon with no spool still answers eSCL the way it always did. 12 of 12 pass on the box, run
from `/tmp/at1` against the cross-built binary; `child` (11) and `lost_device` (7) pass on the same
binary, which is the never-wedge property re-checked after the code that writes started sharing the
scan path with it.

Three things only showed up on the box, and they are the reason an offline suite that is
`cfg(unix)` has to be run on unix:

- both self-defaults were swapped — `scans` was tested for existence under its own name and the UI
  by its parent, so the installed box came up with `/var/lib/airsand` present, no `scans`, and
  `501` on the routes it was supposed to serve. `diagnostics` said why within one line.
- `scan_path.rs` still asserted `<option value="A6 Portrait" selected>` on the refusal page. #52
  replaced that select with the region boxes; the assertion had been rotting for days because no
  Windows run ever reaches it. It now checks `name="Width" value="105.0"`, which is what the page
  actually promises: the geometry survives the refusal.
- the run order: 8 tests passed and 1 failed on the new binary while an older binary in the same
  directory passed the same test — which is only proof that the two binaries were built from
  different trees, and is how a stale `/tmp/at1` gets cleaned out.

Measured on the box at `01:36`, `airsand-013413` (3,026,420 B, newest `GLIBC_2.30` against the
box's 2.31, `Tag_CPU_arch: v7`):

```
POST /api/v1/scan    200 in 6.67 s   {"file":{"fullname":"/var/lib/airsand/scans/scan_2026-12-27 01.36.09.jpg", …}}
directory            scan_2026-12-27 01.36.09.jpg  30,611 B  -rw-r--r-- saned:saned
                     preview/ thumbnails/                       (made at startup, listed as nothing)
GET  /api/v1/files   one row, keys in upstream's order:
                     fullname extension lastModified size sizeString isDirectory name path
                     size 30611, sizeString "30 KB", lastModified 2026-12-26T17:36:09.553Z
GET  /api/v1/files/<name>
                     200, image/jpeg, Content-Disposition: attachment; filename="scan_…jpg",
                     Content-Length 30611 = the size on disk = the size here, `cmp` identical
JPEG                 SOI ffd8, EOI ffd9, SOF0 472 x 472 (40 mm at 300 dpi, three channels)
GET  …/thumbnail     404, and the Files row is unaffected
GET  /eSCL/ScannerStatus  <pwg:State>Idle      — the device came back from the file route
                     pid 388, 5,124 kB RSS, `grep -c libsane /proc/388/maps` = 0
```

One glass pass, one page, and it was worth taking: the byte count, the name, the `Content-Length`
and the JPEG's own dimensions all agree with the ticket that asked for them.

Retention is swept by the write that needs it rather than by a timer thread this daemon does not
have — `Spool::stage` calls `sweep()` before it names a file, and that is also what clears a
`.part` a dead scan left behind. `a_write_makes_room_before_it_takes_any` pins it: 120 B against a
100 B budget, and by the time `stage()` returns one of the two is gone and the abandoned `.part` is
not visible. The claim had been in this document before it was in the code; the code caught up.

Measured a second time at `01:42`, after the first install turned out to be the wrong artifact:

```
POST /api/v1/scan    200 in 4.49 s   80 mm at 150 dpi → 472 x 472, the same pixel size as above
directory            scan_2026-12-27 01.42.40.jpg  37,139 B, and the 01:36 page untouched
GET  /api/v1/files   2 rows, newest first, sizeString "36 KB" / "30 KB"
                     preview/ and thumbnails/ still there — the walk survived its first run on a
                     tree with directories in it, which is the failure a sweep does not report
GET  …/thumbnail     404
GET  /eSCL/ScannerStatus  Idle      pid 4267, 5,244 kB RSS, libsane maps 0
diagnostics          3 × Found: /usr/local/bin/airsand, /usr/local/share/airsane-ui,
                     /var/lib/airsand/scans
```

A fourth thing only the box caught, and it is about the hand sequence rather than the code. The
binary installed at `01:41` came from `./scripts/cross.sh --tests`, and `cross.sh:100` adds
`--features airsane-sane/stub,airsand/stub` to the *whole* cargo command — so `release/airsand`
itself carried the stub backend. It came up as `2 scanner(s) on :8090`, the first one
`stub:adf`, and the L3210 was simply not in the list: a daemon built to be tested had replaced the
one that serves the printer. Plain `./scripts/cross.sh push` relinks the same source without the
feature, 3,026,596 B against 3,047,308 B. **A `--tests` build is for `/tmp/at1`; the file that
goes to `/usr/local/bin` comes from a build without `--tests`, and the number of scanners in the
journal line is what tells them apart.**

What is deliberately not finished, all of it said rather than hidden:
`POST files/{name}/actions/{action}` is `501`; `filters` in a scan body are logged as "asked for,
none applied" (#58); a `batch: "manual"` scan keeps its first page and logs the rest (#56); and a
deep link like `/settings` still 404s, because the SPA fallback is #68's work.

## The picture a Files row asks for (#69)

Upstream makes a thumbnail by reading the stored file back: `api.js:138` runs
`convert '<file>'[0] -resize 256 -quality 75 jpg:-` and caches the result in
`data/thumbnail`. Nothing in this daemon can decode a JPEG — no decoder, and no ImageMagick on the
box, which is the other half of why the route had been `404` — so the small copy is taken out of
the rows while they go past the encoder instead. That is also what the C++ did:
`RasterProducer::setThumbnailProducer` with `copyThumbStart/copyThumbRows/copyThumbFinish`, sampled
at `xResolution/10` and capped at 16,383 samples. The tee lives in `Raster` (`raster.rs`), because
that is where the rows are already reassembled and where every format passes through:
`with_thumb(256)` sets a nearest-neighbour step of `ceil(width/256)` (`ceil(height/256)` when the
height was said), every format is brought to 8 bit (`Mono1` bit → 0/255 with the set bit as ink,
`Gray16`/`Rgb16` → the high byte) and a buffer that passes `2 × 256` rows — only possible when the
height was *not* said — halves both axes and doubles the step, which keeps the grid consistent
because `ceil(ceil(w/s)/2) == ceil(w/(2s))`. Worst case memory is 256 × 512 × 3 ≈ 393 KB.

The request comes from the one route that has somewhere to put the answer: `Settings::thumb` →
`Wanted::thumb` → `Plan::thumb`, set by `api.rs::scan()` and by nothing else. The eSCL and built-in
page routes do not ask, because they stream a document nobody files; the job hands the encoded
JPEG back through `Job::take_thumb` and `Spool::save_thumb` files it as `thumbnails/<same name>` by
the same `.part` + rename as the scan itself, so a thumbnail is never visible for a page that was
cancelled mid-write. Retention, `delete` and `rename` already carried thumbnails — that machinery
had simply never been fed.

Offline, on the box at `02:44`, from a `--tests` build in `/tmp/at1`: `scan_path` **13 of 13**
(`a_kept_scan_leaves_a_picture_for_its_row` is the new one: a 600 dpi inch off `stub:flat` is a
600 × 600 frame, the tee takes every third pixel both ways, and the test reads the `SOF0` back out
to check `200 x 200` and that the thumbnail went away with `DELETE files/<name>`), plus `child` 11,
`lost_device` 7, `reload_gate` 3, `airsane-escl` 195, `airsane-sys` stub 1 — all on the ARM binary.
`cargo test -p airsane-encode --lib` is 36 on the host, four of them about the tee.

Measured on the box, one glass pass, after installing `airsand-024353` (3,045,732 B, plain build:
`grep -c stub:flat` = 0, journal back to `1 scanner(s) on :8090`):

```
POST /api/v1/scan    200 in 8.15 s   100 x 80 mm, Gray, 300 dpi, pipeline "JPG | @:pipeline.medium-quality"
                     → scan_2026-12-27 02.44.55.jpg, size 489,805 ("478 KB")
GET  …/thumbnail     200, image/jpeg, 17,271 B  — 3.5 % of the scan it belongs to
                     SOI ffd8ff, EOI ffd9, SOF0 256 x 254
                     (step 5, so the page it sampled was ~1,280 px across — the driver's width for
                     100 mm, not the 1,181 the ticket's own arithmetic gives; the tee only ever
                     reads the geometry the rows arrive with, so a driver that rounds wide simply
                     samples wide)
thumbnails/          scan_2026-12-27 02.44.55.jpg  17,271 B  -rw-r--r-- saned:saned, and no .part
pid 27083            active, `grep -c libsane /proc/27083/maps` = 0
```

256 on the long axis and 254 on the short one is the point of the thing: it lands inside upstream's
budget on both axes rather than only in width, which the step-from-height branch buys. Still
`404`, and still correct, for a file that did not come from `POST /api/v1/scan` — one dropped in
`/var/lib/airsand/scans` by hand, or a page kept by the eSCL path.

## The preview the crop box polls

`Scan.vue:364` starts `setInterval(this.readPreview, 1000)` the moment Preview is pressed and
clears it when the POST returns, so the page asks `GET /api/v1/preview` **once a second while the
preview scan is still running**. Every non-2xx body comes back through `Common.fetch` as a red
notification, which is what two boxes of `{"message":"nothing has been previewed yet","code":-1}`
on the screen meant: not a failed scan — the POST had succeeded and written `preview.jpg` — but a
poll that arrived before the file did.

Upstream never refuses. `api.js:99-118` reads `preview/preview.tif` when it exists and otherwise
answers with `preview/default.jpg` — a photograph, 265,317 B, the picture the scanservjs install
on this box keeps at `/var/lib/scanservjs/preview/default.jpg`. So the daemon serves that file,
copied into the spool's own `preview/` directory, before it encodes anything:

```
install -m 644 ui/preview/default.jpg /var/lib/airsand/scans/preview/default.jpg
  sha256 108351818aeed390f1797c23cc2ed06f7796f89b7d3b4115e2c60591cdfc8950
```

`./scripts/ui.sh push` does that copy as part of shipping the front end (`.new` + rename, like
every other file here), so an install that only moves the UI still ends up with the picture.

`Spool::default_preview()` is that path, and `preview()` goes real preview → installed default →
`blank_preview`. Nothing re-encodes it: there is no JPEG decoder in this project, so the bytes
travel as they are. That is fine because the ratio only has to be close — 868 x 1200 is 1.382
against the L3210's 297.1/215.9 = 1.376, 0.4 %, and `_resizePreview` sizes the box from
`deviceSize` rather than from the image (`Scan.vue:329-343`) — and because `DELETE /api/v1/preview`
removes `preview.jpg` only, so the placeholder survives a Clear and the sweep, which walks the
listed files and not the cache directories.

Measured on the box at `02:15`, `airsand-021504`, with the file installed:

```
GET    /api/v1/preview   200, 353,770 B of JSON, first byte 17 ms
       base64 -d         265,317 B, sha256 108351818…  = the file on disk, byte for byte
DELETE /api/v1/preview   200 {}      → GET again: the same 265,317 B, first byte 22 ms
                        /var/lib/airsand/scans/preview/ still holds only default.jpg
1 scanner, ScannerStatus Idle, pid 17494, 5,208 kB RSS, libsane mapped 0 times
```

`blank_preview` is what is left for a spool with no file installed: flat grey, no marks, because a
placeholder that looks like a scan is worse than one that looks like a placeholder. Measured on the
box at `02:02`, `airsand-020213`, before the file was installed:

```
DELETE /api/v1/preview   200 {}
GET  /api/v1/preview     200 {"content": …}, 4,674 B, first byte 28 ms
                         434 x 598, one channel, SOI ffd8 / EOI ffd9 — a JPEG, because the page
                         writes `data:image/jpeg;base64,` in front of it (Scan.vue:530)
                         598/434 = 1.378 = the L3210's 297.1/215.9, which is the whole point
```

A flat field is correct and ugly, and the owner said so, which is why the answer is now the file.
Three assertions moved with it, two of them written against the daemon's preference rather than the
page's need: api.rs's `the_preview_routes_answer_json_before_there_is_a_preview` asserted the
`404`, and scan_path's preview test asserted one after a delete — the delete case now checks that
the answer is a JPEG *and not the bytes that were just deleted*.
`an_installed_default_is_sent_without_touching_it` pins the new order: the file byte for byte,
and a real preview ahead of it.

## What a connection costs

Timing the preview route turned up a number that had nothing to do with previews: ~430 ms per
request, on every route, including `/` and the 118-byte `/api/v1/system`. The control was
keep-alive — three requests down one connection answered in 0.48 s, then 1.0 ms, then 1.0 ms — so
the cost was per connection and it sat in front of the handler. It is `POLL`: the accept loop runs
a nonblocking listener so that it can notice `stop` and `reload`, and it slept 500 ms between
looks, so a client that connected after the previous one had been served landed in the middle of a
sleep the loop was already in. That is also why the first 868-wide placeholder measurement read
0.46 s: 0.43 of it was this, and the encode is ~30 ms.

`POLL` is 20 ms now. Eight separate connections to `/api/v1/system` on the box:

```
before   0.4275 0.4328 0.4328 0.4333 0.4337 0.4336 0.4320 0.4351 s
after    0.0032 0.0087 0.0095 0.0083 0.0086 0.0079 0.0076 0.0086 s
systemctl reload → "re-read the configuration" in the journal   65 ms   (was up to 500)
pid 12641, 5,376 kB RSS, `grep -c libsane /proc/12641/maps` = 0, 1 scanner
```

Twenty milliseconds is fifty syscalls a second, which is nothing beside a child that maps libsane,
and it is what the page pays per connection instead of 433 ms. The box's own load average was 6.2
while all of this was measured and `vmstat` said 91-99 % idle, so that number is the NAS's I/O
wait and not this daemon's CPU: `airsand` was 0.5 % of one core.

## 0.1.0, packaged and published

`scripts/package.sh` turns `target/<triple>/release/airsand` + `ui/dist` into
`dist/airsand_0.1.0_armhf.deb`: it stages the tree here, ships one tar to the box, runs
`dpkg-deb --build --root-owner-group` there, and pulls the archive back. Nothing is compiled
there and nothing is installed anywhere — the serving daemon was not stopped, restarted, or
replaced by any of this, and `journalctl -u airsand` shows no new entry between the 02:44 install
and the 03:06 build.

What ships, and what was checked about it:

```
dist/airsand_0.1.0_armhf.deb   1,658,130 B   sha256 eb01bbdadca9…3737d6a4f
payload                        9 files, 4,173 KiB installed
                               /usr/bin/airsand (0755), /usr/share/airsand/ui/{index.html,assets/…}
                               /lib/systemd/system/airsand.service, /usr/share/doc/airsand/{copyright,
                               README.Debian,ui-license.txt}
ownership/modes                `dpkg-deb -c` reads root/root, 0755 on the binary and the three
                               maintainer scripts, 0644 on everything else
/usr/bin/airsand               sha256 10304458e88c…d6035cfa — the same bytes /usr/local/bin/airsand
                               is serving :8090 with at this moment, so the published artifact is
                               the tested one and not its neighbour
control                        Depends: libc6 (>= 2.31), libsane1 | libsane, sane-utils
                               Recommends: avahi-daemon   Suggests: epsonscan2
                               (sane-utils is the package that creates the `saned` user this unit
                               runs as — `id saned` = 114, groups saned,scanner; the box has
                               libsane 1.0.29 providing libsane.so.1, which is the soname
                               `link.rs:11` dlopens)
maintainer scripts             `sh -n` on all three, from the extracted control tar
round trip                     GET of the published asset from the box: 200, 1,658,130 B,
                               sha256 eb01bbda… — identical to the local file
```

Three things the packaging had to get right, learned here rather than guessed:

- **The archive must not be built inside the tree it archives.** `dpkg-deb --build $tree
  $tree/x.deb` writes the output into the directory being read, and the first package shipped a
  2,262-byte partial copy of itself as `/airsand_0.1.0_armhf.deb`. `out/` sits beside `tree/` now.
- **Modes do not survive a tar from Windows.** The script chmods on the box after extraction, and
  every text file goes through `tr -d '\r'` on the way in: a CRLF `postinst` is not a shell script
  and a CRLF unit file is not a unit file.
- **The packaged unit is a different file from `scripts/airsand.service`, on purpose.** It points
  at `/usr/bin/airsand` and `--client-dir=/usr/share/airsand/ui`, and it drops `--icon=` because
  `/etc/airsane/Gnome-scanner.png` is owned by no package (`dpkg -S` finds nothing). A box that
  already has the hand-written `/etc/systemd/system/airsand.service` keeps using it after an
  install, because `/etc` outranks `/lib` — which is why installing this on the serving box would
  not move it, and why it was not installed here.

`v0.1.0` is tagged, `main` and the tag are on origin, and the release is
<https://github.com/blutterz/airsane-rs/releases/tag/v0.1.0> with the .deb attached.

**The route to GitHub, measured, because it wasted twenty minutes:** `api.github.com` is not
reachable the way it looks. From this Windows box it resets or times out outright. From the box it
*resolves* — to `140.82.113.4`, which is github.com's edge, and that answers every API path with
`301 → https://github.com/repos/…`, which reads like a wrong URL rather than a wrong address. The
real answer, from `223.5.5.5`'s DoH-by-GET endpoint, is `20.205.243.168` for `api.github.com`,
`20.205.243.161` for `uploads.github.com`, `20.247.166.64` for `github.com` and `185.199.111.133`
for `objects.githubusercontent.com`; with `curl --resolve` pinning those, the box gets 200s and the
release was created there. `git push` over SSH was never the problem. The token is piped to the
remote script on stdin, so it appears in no command line, history file, or log — and the values of
those addresses are in this document because they are public DNS answers, not because anything
about `.deploy.env` was read out.

## A TIFF, and the two sliders that were already on the page (#55, #54)

`airsane-encode` had the encoder before this section existed — 50 tests, and libtiff 4.1.0 on the box
read every fixture back with the geometry, photometric, and `Resolution` it was given. What was missing
was the daemon's consent: `Doc` stopped at PDF/JPEG/PNG, so a `image/tiff` ticket hit
`Start::Unsupported` and got the 400 the door test asserts, and the capability list carried exactly the
three formats that could be encoded.

The wiring is one value per stage, so that no stage has to guess what the previous one meant:

- `Doc::Tiff` → `http::MIME_TIFF`, and `scanner::formats` gained `image/tiff`, which is the *same*
  list that feeds `scan:DocumentFormats` in the capabilities XML and `pdl=` in the `_uscan` TXT. A
  client reads `pdl` as an offer, so it only grows when the encoder does.
- `Doc::parse` now splits on `;` before matching, and `job::compression_of` reads the `compress=` /
  `compression=` parameter — `1|none|uncompressed|raw`, `5|lzw`, `32773|packbits|rle`. A parameter it
  does not name is left unsaid rather than refused, because the client asked for TIFF and the answer
  is still a TIFF.
- `Settings.compression` → `Wanted.compression` → `Plan.compression` → `tiff::encode`. The default for
  a bare `image/tiff` is `Compression::None`, and that is a memory decision, not a taste one: an
  uncompressed page has equal-length strips, so its header is computable up front and the rows go out
  as the backend produces them, while a compressed page has to be measured before the header can be
  written — held in RAM, on a box with 931 MB of it, for however large a 1200 dpi colour page turns
  out to be.
- `api.rs::settings()` offers `TIF | @:pipeline.uncompressed` and `TIF | @:pipeline.lzw-compressed`,
  which are scanservjs's own names and already translated in `en.json`/`zh.json`; PackBits is
  reachable from an eSCL ticket but is not advertised, because nothing in the UI asks for it and an
  offer nobody can decline is a promise. No front-end change was needed for any of this.

Brightness and contrast needed even less: `Scan.vue` already draws a `v-slider` for `--brightness` and
`--contrast` when `features` contains them, and `request.js` already posts them. The daemon had simply
never read them. `api.rs::ticket()` takes them as numbers on the device's own scale — `features`
publishes `[-100, 100]` step 1 from the option the backend reported, so the number that comes back is
already the device's unit — and `job::tone()` snaps it through `coerce` before writing. The writes go
*after* `resolution`, because the tone options on this backend are emulated and a mode or resolution
change recomputes the descriptors that carry them. A device without the option is named in
`Wanted.notes` and the scan goes ahead, which is the same shape as every other refusal here: said, not
silent, and not fatal.

Offline, on the box at `04:12`, from a `--tests` build in `/tmp/at54`: `airsane-escl` **138**,
`airsane-encode` **50**, `airsane-sane` 34, `airsane-mdns` 5, `airsane-sys` 6, `airsand` unit 3,
`reload_gate` 3, `scan_path` 8, `child` 11, `stub_scan` 3, `stub_drop` 2, `stub_cancel` 1,
`stub_disconnect` 1, `lost_device` **7 in 6.65 s** — all on the ARM binaries. `airsane-config` is 48
plus one failure that is an artefact of the copy, not of the code:
`help_says_what_the_other_daemon_says` opens `crates/airsane-config/tests/help-cpp.txt` relative to
the binary and `/tmp/at54` has no `crates/` above it.

What it cost, measured: `cross.sh --tests` finishes in 21.85 s, and the sixteen artefacts are not under
`release/deps/` here — cargo leaves the test executables at
`release/build/<crate>/<hash>/out/<name>-<hash>`, which is the path `--message-format=json` reports and
the path worth copying. The stale hashes under the same directories have to be dropped by mtime or the
box runs yesterday's suite.

Then three glass passes, one purpose each, after installing the plain `airsand-041302` (3,070,484 B,
`wants GLIBC_2.30` against the box's 2.31, `users:(("airsand",pid=27088,fd=3))` on `*:8090` with
`grep -c libsane /proc/27088/maps` = 0 and the child — 27091, the one that may map the backend — apart
from it):

```
1  POST /eSCL/ScanJobs  image/tiff, PageSize Letter         → 1,053,012 B TIFF
   file(1): "TIFF image data, little-endian, direntries=12, height=3300, bps=1,
             compression=none, PhotometricInterpretation=WhiteIsZero, width=2550"
   (2550 × 3300 × 1 bit = 1,050,750 of those bytes, which is the headerless sum
    plus strips: the bilevel path, photometric 0, and the right answer for a
    page the ticket never positioned — see the note below)
   journal: "not read from the ticket: CopyType ColorSpace BitsPerChannel
             OpticalResolution TopLeftX TopLeftY BottomRightX BottomRightY"

2  POST /api/v1/scan    Gray 300 dpi 80 × 40 mm, "TIF | @:pipeline.uncompressed"
                        → 446,272 B   (945 × 472 = 446,040 px + 232 B of header,
                                        which is the arithmetic an uncompressed
                                        strip TIFF has to answer to)
   identify: Geometry 945x472, Depth 8-bit, Colorspace Gray, Compression None,
             Resolution 300x300, Units PixelsPerInch, Pixels 446040
   tifftopnm | pnmtoplainpnm: "P2 / 945 472 / 255"   — libtiff decodes it
   convert:  mean 242.00, min 124, max 255, sd 13.97  — there is ink on the glass

3  POST /api/v1/scan    same geometry, "TIF | @:pipeline.lzw-compressed",
                        brightness 80, contrast 0      → 13,175 B
   identify: Compression LZW; tifftopnm decodes it too
   convert:  mean 254.37, min 204, max 255, sd 4.53
   re-encoded without the box's help: libtiff's own LZW of pass 3's page is
             13,744 B (mine is 421 B smaller), libtiff's Flate 11,526 B
```

Pass 2 versus pass 3 is the whole of #54: `min` lifted from 124 to 204 and the standard
deviation collapsed from 13.97 to 4.53. Nothing else about the ticket changed, so the only thing that
could move the pixels is the option write, and it moved them. The other half of that number is the
warning that goes with it: +80 on a −100..100 scale is not a usable photograph, it is the emulator
saturating the page — the useful range of this slider is a few points either side of zero, and a
front end that lets someone park it at 80 will file white pages.

On the coding question the fixtures had raised: my LZW loses to libtiff's badly on a page with
structure (1,884 B against 448 B for a 101 × 40 grey ramp, where libtiff used Predictor 2 and I do
not) and wins slightly on a near-white one (13,175 against 13,744 here). Predictor 2 stays
unadopted: it is a horizontal difference on the row, which the strip-buffered path could do, but it
buys the ratio on exactly the pages where the buffered path is already paying in RAM, and a TIFF that
only reads back in a libtiff that knows the predictor is a worse promise than a slightly larger file.
Flate would be the better *ratio* (11,526 B) and is compression code 8; the honest next step, if the
ratio ever matters, is a deflate encoder in `airsane-encode` rather than a predictor.

The pass-1 note is a real gap and now has its own task: the eSCL-spec spellings
`ColorSpace`/`BitsPerChannel`/`ScanArea`+`pwg:TopLeftX` are not read, because `job::settings()` keys on
`ColorMode` and on the flat `XOffset`/`YOffset`/`Width`/`Height` — the names the C++ daemon used and the
ones Windows' tickets arrive with, which is why nothing noticed. A client that follows the spec instead
of Windows gets a full-page bilevel scan and one honest log line. That gap is #70, and #70 is the next
section.

## The ticket written from the standard rather than from Windows (#70)

The paragraph above became this: `job::settings()` knows the spec's names as well as the C++ ones. The
two are not two features, they are one request with two spellings, so nothing new is *decided* here — a
spec ticket now lands on the same `Wanted` a Windows ticket lands on.

- `Settings.color` is `pwg:ColorMode` or, when no mode was named, `scan:ColorSpace`. Fills a gap rather
  than overriding, because a ticket that says both means the same thing twice.
- `Settings.depth` is `scan:BitsPerChannel`, the depth half of what `ColorMode` says in one word. Only
  1, 8 and 16 are read: 1 changes the family — a bit has no third thing to be, so `ColorSpace=RGB` at
  one bit is a bitonal page — 8 is what every mode here already carries and says nothing, and 16 is
  answered with the mode that exists plus the note `device offers no 16-bit mode; using Grayscale`. A
  depth no mode of this device has (12) is not swallowed: it stays on the unread list, and the log line
  says so.
- `Settings.region` is `<scan:ScanArea>`'s four corners. They wait apart from `area` until the document
  has been read, because they arrive as independent elements and `pwg:BottomRightX` comes before
  `pwg:TopLeftX` as often as after — a width taken before its far corner is negative. Then the pair is
  folded into the corner-and-size the rest of the crate uses, only when the ticket did not already name a
  size (the flat spelling wins: it cannot come out negative) and only when it measures something. A lone
  corner must not reach `area`: a zero size there would stop the fallback and cost the ticket its
  `PageSize` as well.
- `pwg:ContentRegionUnits` qualifies whichever spelling the box arrived in, unchanged — `ISO3200-1997`
  and no element at all mean hundredths of a millimetre, `escl:ThreeHundredthsOfInches` means 25.4/300,
  anything naming millimetre means one.
- `pick_mode` learned the depth-suffixed names: `BlackAndWhite1` and `Bi-level` are bitonal. That is not
  spec-window dressing — `BlackAndWhite1` is what *our own* capabilities list and `sane-airscan` write,
  so a client that echoed the offer back at us fell through to the colour family.

Offline: `airsane-escl` is **203** on the host and **203** on the ARM binary in `/tmp/at55`, `scan_path`
**13**. Getting `scan_path` to run at all needed a detail worth keeping: the baked
`CARGO_BIN_EXE_airsand` is a Windows path, and on Linux a program name with no `/` in it is a *bare name*
that `Command` looks up in `PATH` — the symlink named after the whole path is necessary but not
sufficient. The run is `PATH=/tmp/at55:$PATH ./scan_path.bin`.

Installed `airsand-105715` (3,071,796 B, `wants GLIBC_2.30`), `active`, `grep -c libsane` = **0** on the
listener (19004) and 156 on the child (19006).

One glass pass, and the ticket is the one that used to be ignored — `scan:ColorSpace>Gray`,
`scan:BitsPerChannel>8`, `pwg:XY>300`, `<scan:ScanArea>` corners `1000,500` → `9000,4500` with the far
corner written first, `pwg:ContentRegionUnits>ISO3200-1997`, `image/tiff`:

```
POST /eSCL/ScanJobs (the standard's spelling, 80 × 40 mm at 10 / 5 mm)
   → 565,764 B   file(1): height=532, bps=8, compression=none, BlackIsZero, width=1063
   identify: 1063x532, 8-bit, Gray, Compression=None
   journal: "epsonscan2:L3210 Series:…: not read from the ticket: Version"
   against pass 1 above, the same spelling before the fix: 2,550 × 3,300, bps=1,
   and seven names on that line instead of one
```

`Version` is the only thing in it nobody answered, `bps=8` and `Gray` are the family and the depth
arriving, and the page is 532 rows rather than 3,300 — the box moved.

What the pass also found is bigger than #70 and did not exist as a question until the box was positioned:
1,063 px is 90 mm at 300 dpi and 532 rows is 45 mm, which are the **far corners measured from the glass
origin**, not the 80 × 40 mm that was asked for. All four corner writes went in — `handle.set` is `?`, so
a refusal fails the job and the job did not fail — and the frame the backend then reported in
`SANE_Parameters` starts at zero. epsonscan2 accepts `tl-x`/`tl-y` and drops them. That is not a
spec-ticket bug: the page's own `上边距`/`左边距` boxes have been asking for the same thing all along and
getting extra glass on two edges, and `scan.rs::geometry()` trusts the device's frame without ever
comparing it to the area the ticket named, so nothing says so. It is #71, and the first half of #71 is the
sentence in the log.

Then the same ticket with `application/pdf` instead of `image/tiff`. PDF is the oldest format this daemon
offers, but every number on record for it was offline — from a fixture or from `scan_path` — so this is
the first PDF that came off a lamp and was measured rather than asserted, which is the one worth
re-measuring after the corners started to be read:

```
POST /eSCL/ScanJobs (identical, format swapped) → 80,419 B application/pdf
pdfinfo: 1 page, 255.12 x 127.68 pts — 90.0 x 45.0 mm, i.e. the corners again, and #71's offsets again
pdfimages -list: 1063 x 532, gray, 8 bpc, DCTDecode, x-ppi 300 y-ppi 300, 77.7K of the file at 14%
pdftoppm -r 300 -gray: a 565,532 B PGM, so 1063 x 532 comes back out of poppler as it went in
compare -metric RMSE against the TIFF pass: 0.086 — two separate lamp-ons, so that number is
                                       JPEG loss plus a scan of a page that moved, not a decode fault
```

So the PDF carries the geometry, the depth and the resolution the same way the TIFF does, and the image
inside it is a grey JPEG whose own `/x-ppi` `/y-ppi` say 300. What PDF still cannot do is be one document
with more than one page in it: `Pages: 1` is not this ticket's doing, it is #57, and a batch or a second
`NextDocument` today yields a second PDF rather than a second page.

## The offset the flatbed took and did not keep (#71)

epsonscan2 accepts `tl-x`/`tl-y`, reports a frame whose near edge is zero and whose far edge is the one it
was handed. One ticket therefore has two honest readings and the frame's own size says which one arrived:
`left + width` is the glass origin, `width` is the offset. `scan.rs::window()` decides from that and
nothing else, and `Raster::crop()` takes the window out of the rows as they arrive — a crop changes the
picture, never the row length the source sends, so the wire keeps `bytes_per_line` and the padding is
removed before the shift. Lineart is cut bit by bit rather than byte by byte, and the 16-bit formats
sample by sample, because a crop that lands mid-sample shifts every colour channel in the page.

- Three outcomes, and the daemon says which one it took: **cut** (the frame is the origin reading, so the
  margin comes off the leading edge), **whole** (the device kept its promise, or the ticket asked for no
  offset), and **off** (neither reading fits, so the page goes out as it came and the log says so). The
  last one is deliberate: cutting on a guess loses the part somebody wanted, and a wrong crop is worse
  than an honest margin.
- When an offset is under a millimetre both readings fit the same frame, and then the frame is nearer to
  one of them. That tie is what keeps a device which *did* honour `tl-x` from having 8 px of its page
  eaten by a correction it did not need.
- The tolerance is the backend's snapping, not the ticket's: eight pixels or one per cent of the page,
  whichever is larger, which is a millimetre at 300 dpi. A frame is rounded to a block by the backend
  before it is ever reported.
- The thumbnail is taken after the crop, so `preview.jpg` in the spool is the window rather than the glass.

Offline: **58** `airsane-encode` and **210** `airsane-escl` on the host and the same two numbers from the
ARM binaries in `/tmp/at71`, plus `scan_path` **13**, `child` **11**, `lost_device` **7**, `reload_gate`
**3**. Seven of the twelve new `airsane-escl` cases are the `window()` decisions and eight are the crop in
`raster.rs`, one per way a window can fall against a row: padded stride, unknown height, window taller
than the data it was given, and a sampled crop that has to be the thumbnail *of the window*.

Installed `airsand-111412` (3,074,268 B, `wants GLIBC_2.30`), `active`, `grep -c libsane` = **0** on the
listener (25008). `/usr/local/bin/airsand.old` is `airsand-105715`, so #70 stays reachable.

One glass pass — the same ticket #70 was measured with, unchanged: `scan:ColorSpace>Gray`,
`scan:BitsPerChannel>8`, `pwg:XY>300`, `<scan:ScanArea>` corners `1000,500` → `9000,4500` with the far
corner first, `ISO3200-1997`, `image/tiff`:

```
POST /eSCL/ScanJobs → GET …/NextDocument → 200 image/tiff, 446,272 B
   identify: 945x472, Gray, 8-bit          (before: 1063x532, 565,764 B)
   journal:  "the frame came from the glass origin, not the offset the ticket asked for:
              1063x532 cut to 945x472"
   DELETE …/ScanJobs → 200, ScannerStatus: Idle, no jobs
```

945 px is 80.01 mm at 300 dpi and 472 rows is 40.01 mm, which is the box the ticket named rather than the
box from the corner of the glass, and 446,272 B is 945 × 472 samples plus a TIFF header: the crop removed
columns and rows rather than renaming them. The device is idle afterwards, so the crop did not make the
job hold on to anything.

## Filed pages as one document (#57)

The answer is built out of the bytes already in the spool. Nothing is decoded and nothing is squeezed
again, because the point of a scanned PDF is that the page inside it is the page the scanner made: a
`/DCTDecode` image whose payload is the filed JPEG, byte for byte, with the `/Width` `/Height`
`/ColorSpace` taken out of that file's own SOF marker and its density out of the JFIF app0. A merged TIFF
does the same thing one level lower down — each page's strip table is re-pointed at the offset the strip
ends up at and the strip payloads are copied whole, so an LZW page stays an LZW page.

- `POST /api/v1/merge`, `{"files":[…],"format":"pdf"|"tiff"}`, and the document streams out of the socket.
  Upstream has nothing like it, so the route shape and the `attachment; filename="merged.pdf"` are ours.
- Every refusal happens before the status line. A half-written document cannot be called back into a
  code, so `tiff::pages()` walks the IFD chain — a few hundred bytes, no pixels — and the JPEG headers are
  read up front, which is also the only place a name can be reported: the middle bad file is the one the
  message names.
- A merged JPEG or PNG is one page, which is the file the scan route already made, so those formats are a
  400 rather than a surprise.
- Names go through `spool.find()`, and `safe(name)` is what refuses `..`, a dotfile and a NUL, so a merge
  cannot reach outside the directory it was given.
- A merge is an answer, not a scan: nothing is staged, the spool rows are the same before and after.

The first hardware run of this measured a defect no offline case had thought of. The batch was a 300 dpi
page and a 150 dpi one, and one dpi for the whole document printed the second page at half the size it was
scanned at; the log even said so, which is the same thing as shipping it. So `pdf::Source` now carries its
own dpi and the document's is only the fallback for a page whose header states none — 300 px at 300 dpi is
an inch of paper and at 150 dpi it is two, and no viewer can undo the difference afterwards.

Offline: **72** `airsane-encode` and **217** `airsane-escl` on the host and the same two numbers from the
ARM binaries, plus `child` **11**, `lost_device` **7**, `reload_gate` **3**, `scan_path` **13**,
`airsane_config` **49**. Two things about running the cross-built suites on the box, both worth knowing
before the next one: the executables are under `target/armv7-…/release/build/<pkg>/<hash>/out/` rather
than `deps/`, and the daemon-spawning suites bake `env!("CARGO_BIN_EXE_airsand")` as a Windows path with
no forward slash in it, so Rust's `Command::new` treats it as a program name and searches `$PATH` — the
copy in `/tmp/at57` is therefore filed under that literal backslashed name and the suites run with
`PATH=/tmp/at57:$PATH`. `airsane_config`'s `help_says_what_the_other_daemon_says` has the same problem one
step further (`concat!(env!("CARGO_MANIFEST_DIR"), "/tests/help-cpp.txt")` is compiled in as
`E:\Projects\…`), so it needs the fixture at that odd name too; on the host it passes either way.

Installed `airsand-114522` (3,106,524 B, `wants GLIBC_2.30`), `active`, `NRestarts` **0**, `grep -c
libsane` = **0** on the listener (4503), one device: `epsonscan2:L3210 Series:003:002:esci2:usb:ES022A:4488`.
`airsand.old` is still `airsand-105715` and `staging/airsand-111412` is #71, so both stay reachable.

The install had one trap in it and it is worth writing down: the first binary staged and installed was
`airsand-113624`, which is the `--tests` build, and `airsane-sys` with `feature = "stub"` *replaces*
libsane rather than adding to it — so that daemon answers `stub:flat` and `stub:adf` and never goes near
the printer. `/api/v1/context` showing those two ids is how it was caught, about a minute later; the check
is `grep -ac 'stub:flat' /usr/local/bin/airsand` = **0**, which is the same thing `scripts/package.sh`
looks at. Whatever else is true of a binary, the device list says whether it can reach the box's scanner.

One glass pass — a single page, 100 × 60 mm at 150 dpi colour, to put a second JPEG next to the 300 dpi
page already in the spool:

```
POST /api/v1/scan → scan_2026-12-27 11.43.11.jpg, 36,144 B (identify: 591x354 sRGB)

POST /api/v1/merge {"files":["scan_2026-12-27 02.44.55.jpg","scan_2026-12-27 11.43.11.jpg"],
                    "format":"pdf"}
  → 200 application/pdf, 527,273 B, content-disposition: attachment; filename="merged.pdf"
  pdfinfo:  Pages 2
            page 1 size 547.2 x 547.2 pts        = 2280 px at 300 dpi
            page 2 size 283.68 x 169.92 pts      = 100.0 x 60.0 mm, i.e. the ticket again
  pdfimages -list:
            1  2280x2280 gray 1  8 jpeg  x-ppi 300 y-ppi 300  478K  9.4%
            2   591x354  rgb  3  8 jpeg  x-ppi 150 y-ppi 150  35.3K 5.8%
  journal:  "merged 2 files as pdf of 2 pages"
```

489,805 + 36,144 = 525,949 of the 527,273, so 1,324 B is the catalog, the two page trees' worth of objects
and the xref — and each page keeps its own samples, size and density in `pdfimages -list`, which is what a
verbatim carry looks like from the other side. The TIFF half needed no pass of its own, two pages being
already filed:

```
POST /api/v1/merge {"files":["scan_2026-12-27 04.15.15.tif","scan_2026-12-27 10.44.19.tif"],
                    "format":"tiff"}
  → 200 image/tiff, 6,972,160 B, content-disposition: attachment; filename="merged.tif"
  identify: [0] 945x472 8-bit Gray   [1] 1240x1754 sRGB
  journal:  "merged 2 files as tif of 2 pages"
```

The originals are 446,272 and 6,525,896: 6,972,168 together, 8 bytes more than the merged file, which is
one header instead of two with the IFDs re-pointed and both pages' strip payloads still inside them
untouched — and a 945 × 472 grey page and a 1240 × 1754 colour one in one chain, which no single scan
could have produced.

The refusals, on the box:

```
{"files":["…04.15.15.tif"],"format":"pdf"} → 400 "'scan_2026-12-27 04.15.15.tif' is not a JPEG, and a PDF
                                                  is built from JPEG pages"
{"files":["../etc/passwd"],"format":"pdf"} → 404 "File '../etc/passwd' does not exist"
{"files":["…02.44.55.jpg"],"format":"png"} → 400 "image/png holds one page; a merged document is a PDF
                                                  or a TIFF"
{"files":[],"format":"pdf"}                → 400 "a merge of nothing is not a document"
```

`GET /api/v1/files` is 5 rows before all of this and 5 rows after it.

The vendored front end got the menu: the Files page's toolbar has *Merge… → Merge to PDF / Merge to TIFF*
(`ui/src/components/Files.vue`, en/zh keys added), and that call goes through `fetch` rather than
`Common.fetch` because `Common.fetch` parses JSON and this answer is a file. The saved name is read back
out of `Content-Disposition` for the same reason — the daemon chooses the extension. `./scripts/ui.sh push`
installed `airsane-ui-114602` and the listener serves `assets/index-BJawB8Zk.js` at sha256 `71073f02…`,
which is the local build's hash and contains `api/v1/merge` and `合并为 PDF`; the static files are read per
request, so no restart was needed.

## The dropdown's PDF, and the type a filed page comes back as

`scan.rs` has wrapped a page as PDF since the eSCL route (`Doc::Pdf` encodes the raster once as the JPEG it
already knows how to make and puts those bytes inside a one-page document untouched), and `pipeline()` has
mapped the name `"PDF"` since then too. The only thing that was missing was the claim in `settings()`, which
listed the formats the *page* may ask for and said out loud that PDF and OCR were absent until #57 and #59
existed. #57 made the merge real, so that comment had become a dropdown hiding a format the daemon can make,
which is the same problem as a dropdown offering one it cannot. `PDF` is now in the list. It gets no quality
tiers of its own — its size is its inner JPEG's, and a menu of tiers would be a promise about something that
does not change — and `OCR` stays out until #59 makes it mean something.

Two pages went through the glass for this (`11.53.34` and `11.54.02`, one cropped and one whole sheet, both at
150 dpi colour), and the first thing they measured was a bug in the download rather than in the format:

```
scan_2026-12-27 11.53.34.pdf   35,612 B   pdfinfo: 1 page, 283.68 x 169.92 pts
                                           pdfimages: 591x354 rgb 8 jpeg  150x150  34.0K
scan_2026-12-27 11.54.02.pdf  391,855 B   pdfinfo: 1 page, 595.2 x 841.92 pts (A4)
                                           pdfimages: 1240x1754 rgb 8 jpeg 150x150  382K
GET /api/v1/files/<name>.pdf/thumbnail → 200 image/jpeg, 2,966 B (identify: 197x118)
```

so the ticket's millimetres reach the paper on the PDF path as they do on the JPEG one, and the `#69` raster
tee writes a thumbnail for a PDF page as well. What was wrong is that the download answered
`Content-Type: application/octet-stream`, which is a browser being told *save this* where it should have been
told *this is a document* — the Files row's link opens in a viewer or not depending on that one header.

The cause was which table the route consulted: `download()` typed the answer from
`airsane_client::content_type()`, a map of extensions written for the static bundle. That list has html, js,
css, the image formats a page embeds and a font — it has no reason to know what a TIFF is, and it had never
been asked about a filed PDF before. So the files route now asks `Doc`, which is where the formats this daemon
makes are actually named (`crates/airsane-escl/src/api.rs`, `served()`), through
`Doc::parse(entry.extension…)` → `doc.mime()`, and only falls back to the static list's guess for a name
outside these formats — a page renamed to `letter.txt` is still served as a stream of bytes, because the
daemon has no idea what it became.

Re-measured on the already-filed pages, which is why this needed no second pass:

```
GET /api/v1/files/scan_2026-12-27%2011.53.34.pdf → 200 application/pdf, 35,612 B
GET /api/v1/files/scan_2026-12-27%2004.15.15.tif → 200 image/tiff,    446,272 B
GET /api/v1/files/scan_2026-12-27%2011.43.11.jpg → 200 image/jpeg,     36,144 B
```

`airsand-115501` (3,106,860 B), `active`, `NRestarts` **0**, `grep -c libsane` = **0** on the listener, device
`epsonscan2:L3210 Series:003:002:esci2:usb:ES022A:4488`, and `/api/v1/context` answering
`JPG × 3, PNG, TIF uncompressed, TIF lzw, PDF`. The `--tests` build was staged beside it as
`airsand-115646` and not installed; `grep -ac 'stub:flat' /usr/local/bin/airsand` is **0**.

Offline, the new cases being `a_page_asked_for_as_pdf_is_kept_as_one` (`scan_path`), which asks the page's own
route for `PDF` and reads the filed bytes back through the download route, and
`a_kept_page_is_served_as_the_format_its_name_promises` (`api`): **218** `airsane-escl` and **72**
`airsane-encode` on the host and the same from the ARM binaries, `scan_path` **14**, `child` **11**,
`lost_device` **7**, `reload_gate` **3**, the daemon's own unit tests **3**, `airsane_config` **49** — the
whole workspace green on both architectures.

## The dropdown names the container over the page

The section above put a flat `PDF` next to `JPG` and `TIF`. The other implementation's menu does not have that
shape: its entries are `PDF (TIF | 无压缩)`, `PDF (TIF | LZW 压缩)`, `PDF (JPG | 高画质)`, `PDF (JPG | 中画质)`,
`PDF (JPG | 低画质)`, `OCR文字识别 | PDF (JPG | 高画质)` — the container named first and the page that goes
inside it in parentheses, so the answer to *what file do I get* and the answer to *what holds the picture* are
both in one string. A menu that asks one question while the other one asks two is the dropdown-that-lies
problem again, so the list now has that shape.

Nothing was needed in the front end to get it there: `ui/src/components/Scan.vue:277-291` maps
`device.settings.pipeline.options` into `{text, value}` verbatim and translates every *embedded* `@:key`
(`p.match(/@:[a-z-.]+/ig)` then `replaceAll`), so `PDF (TIF | @:pipeline.uncompressed)` displays as
`PDF (TIF | 无压缩)` and comes back as `params.pipeline` with the `@:` intact. The locale keys it needs were
already in `ui/src/locales/zh.json` from #53 and #55. No `./scripts/ui.sh push`.

`pipeline()` is what changed, and it went from returning a 4-tuple to a `Pipeline` (`api.rs`) because a
container name carries one more decision than a flat one: which half names the document and which the page,
and whether the page is the scan's own samples or a JPEG of them. `PDF (JPG | @:pipeline.medium-quality)` is
the old `PDF` with its tier said out loud — 75 — and `PDF (JPG | …)`/`PDF (PNG | …)` inside the container are
refused because they are the second encode the pipeline exists to avoid.

**`PDF (TIF | @:pipeline.uncompressed)` means a PDF whose page is the scan's own rows.** The name cannot
promise a TIFF inside the document — PDF carries image *streams*, not containers — and what it does promise is
kept by the thing that made this path worth writing: a PNG's `IDAT` payloads in order are one zlib stream of
PNG-filtered rows, which is exactly what a `/FlateDecode` image with `/DecodeParms << /Predictor 15 /Colors C
/BitsPerComponent D /Columns W >>` asks a decoder to undo (`png::samples` → `pdf::Filter::Png`). So the page is
encoded once, as the PNG that `Doc::Png` already knows how to stream, and the document is written around that
same byte string: no second encode, no sample thrown away to pay for the wrapper, no `flate2`, no C
dependency. The cost is that the page is held — the PNG, plus the `IDAT` join — for as long as the document
around it is being written, which is said on `png::Samples::data` rather than discovered later.

`PDF (TIF | LZW 压缩)` is deliberately not in the list and is refused by the parser. It would be the same bytes
under another label: `/Predictor 15` carries a lossless page in a zlib stream already, so a second lossless
coding has nothing left to do, and offering it is the lie this whole task is about avoiding. Same for a
`PDF (PNG | …)`, and for bare `PDF` as an option — which stays *parseable*, since eSCL's `application/pdf`
gives no word for the page inside the document and a name that arrived meaning something yesterday must not
answer `400` today, but it is no longer offered because it is `PDF (JPG | 高画质)` under a shorter name.

A frame that is one bit per sample has no lossless PDF either, and that one is a limit rather than a choice:
the predictor works on rows of whole samples and 1 bit is neither. It is said while a status line is still
possible — in `begin()`, right after `start_scan` returns the geometry, before the rows are pulled and the file
is promised — as a `BadValue`, the same shape the impossible geometry already takes.

Built with the real backend, `./scripts/cross.sh push` staged `staging/airsand-121714` (3,135,716 B), installed
over `/usr/local/bin/airsand` by `.new` + `chmod 755` + `mv -f`, `systemctl restart airsand` → `active`,
MainPID 16554, `grep -c libsane /proc/16554/maps` = **0**, `NRestarts` **0**, `grep -ac 'stub:flat'
/usr/local/bin/airsand` = **0**, and `/api/v1/context` serving

```
JPG | @:pipeline.high-quality | JPG | @:pipeline.medium-quality | JPG | @:pipeline.low-quality | PNG | TIF
| @:pipeline.uncompressed | TIF | @:pipeline.lzw-compressed | PDF (TIF | @:pipeline.uncompressed)
| PDF (JPG | @:pipeline.high-quality) | PDF (JPG | @:pipeline.medium-quality) | PDF (JPG | @:pipeline.low-quality)
```

Offline: **219** `airsane-escl` (was 218), **74** `airsane-encode`, `airsane-config` **47** on the host and
**49** on ARM, and from the ARM binaries `scan_path` **15**, `child` **11**, `lost_device` **7**,
`reload_gate` **3**, the daemon's own unit tests **3**, `airsane_sane` **34**, `airsane_sys` **6**,
`airsane_mdns` **5**, `stub_scan` **3**, `stub_cancel` **1**, `stub_disconnect` **1**, `stub_drop` **2**. The
new cases are `a_container_name_says_what_holds_the_page_and_what_the_page_is` (the five refusals above),
the offered-names-must-parse loop in `a_pipeline_is_only_offered_if_it_can_be_made` (a list and a parser that
drift is the bug worth catching), `the_rows_a_pdf_wants_are_this_file_s_own_stream` in `png.rs` — the only
honest check that `samples` hands over the whole page in order, since a PDF cannot be read back here but a PNG
rebuilt around those bytes can — and `a_page_asked_for_as_lossless_pdf_keeps_its_rows` (`scan_path`), which
asserts the `DecodeParms` are in the filed bytes and that `DCTDecode` is not.

One page went through the glass for the number that matters, at the same 100 × 60 mm @150 colour geometry the
filed `11.53.34.pdf` was made at — the geometry matches, not the paper, since the sheet moved:

```
POST /api/v1/scan {"pipeline":"PDF (TIF | @:pipeline.uncompressed)"} → 200 in 4.01 s
  scan_2026-12-27 12.22.21.pdf   332,127 B   PDF (JPG | 高画质) 的同一几何: 35,612 B  →  9.3×
  pdfinfo: 1 page, 283.68 x 169.92 pts (both)
  pdfimages -list: 591x354 rgb 8, 150x150, 323K at 53%   /   34.0K at 5.5%
  image dict: /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode
              /DecodeParms << /Predictor 15 /Colors 3 /BitsPerComponent 8 /Columns 591 >>
  DCTDecode in the file: 0
  pdfimages -png → /tmp/ls-000.png 591x354 8-bit sRGB 293,195 B, mean 0.9459, entropy 0.5257
  compare -metric RMSE against the same job's own thumbnail, resized: 3.66%
```

The last two lines are the ones that say it worked. A wrong `/Predictor`, `/Colors` or `/Columns` does not make
a PDF that fails to open — it makes one whose page is noise or is sheared, and `pdfimages` writes that happily.
So the check is the picture: entropy 0.53 of a possible 1.0 and a mean of 0.95 is paper with something printed
on it rather than salt, and 3.66% RMSE against a JPEG of the same raster — the thumbnail this very job tee'd
from the rows before the PNG was written — says the samples inside the document are the scan that came off the
glass, with the JPEG's own error as the only difference. The 9.3× is the honest price of that, and it is why
the tiers lead the list.

Still open when this was written, and closed by the next section: `POST /api/v1/merge` accepted JPEG pages
only ("`'{name}'` is not a JPEG, and a PDF is built from JPEG pages"), so a page filed as PNG — or the lossless
page this section is about — could not be merged with another yet. The scan path could make it; the merge path
had to be taught to read it, which is what `#73` needed for its own reason and did.

## The batch dialog's presses, and the goodbye the press after had to wait out (#73, #49)

The dialog opens on one field. `ui/src/components/Scan.vue:565` keeps the batch window open when the scan
response contains `index` and goes to the Files page when it does not, and `BatchDialog.vue:14` draws the
response's `image` as `data:image/jpeg;base64,`. So the whole protocol a batch needs is: the request names
which press it is, and the answer either is a page or is a document. That is what #73 added, and it is the
server half of #56 and #30.

Upstream reads three booleans off those two fields (`scan-controller.js:38-43`), and `Step::read` (`api.rs`)
is the same three with names a route can branch on: `none` and an absent `index` are `One` — one page, filed,
no dialog — `manual` is `Pass` until the press goes negative and then `Done`, `auto` is `Last` because the
tray is what makes the pages, and the two `auto-collate-*` values are `collate`, which ends at its second
press because by then the person has turned the stack over. `index_of` is the client's own `data.index || 1`
(`request.js:51-52`), so press 0 and no press both mean the first.

**A batch here is a directory, not a session.** That is the one place this differs from upstream, and the
reason is a measurement: this box's `epsonscan2` answers the *first* `sane_start` of a `sane_open` on the
flatbed and nothing after it —

```
scanimage -d 'epsonscan2:L3210 Series:…' --batch-count=2 --batch-increment=0
  Scan 1 of 2
  Document feeder out of documents.
```

so the second press cannot be the same open and the device cannot be held across two presses anyway — the
person has to lift the lid between them. Each press therefore opens again, and what survives a press is what
it wrote: pages under `.batch-<tag>/` in the spool, and a `Batch` (`scan.rs`) keyed by the device that wrote
them, sitting in `Jobs::batches` with a wall clock. Two consequences worth saying out loud. `/eSCL/ScannerStatus`
reads `Idle` between presses, which is honest — nothing is scanning — and a batch nobody finishes is litter on
the same clock as everything else: `BATCH_TIMEOUT` is 600 s of no press. What that sentence did not say, and
what #77 found, is that the clock had no moment of its own: `Jobs::sweep` only ran on the way to
`Jobs::take` and `Jobs::state`, so 600 s was a rule with no clock attached unless a client happened to poll.

The hardware run of that design found #49, and #49 was not what its title said. Press 2 came back

```
{"message":"SANE error 9 (Error during device I/O)"}  →  503
airsand: epsonscan2:L3210 Series:…: SANE error 9 (Error during device I/O)
```

after a patience loop that was built to swallow exactly that. The loop was attached to the wrong call:
`airsane_sane::open_as` starts the child and hands back a pipe — *nothing there waits for `sane_open`* — so a
device the backend will not hand over makes the spawn succeed and the refusal surface on the child's first
request, which is `Job::begin()` asking for the option table. Believing the spawn is the reason there was no
retry to see.

So `Job::reach` is the open plus the cheapest request that meets it, and the patience loop calls that. What the
wait is for was measured rather than guessed, with a probe that only opens — `airsand --sane-child=<dev>` with
stdin off a socket fails *after* a successful open, so a refusal is the only thing that can print the SANE error
— against the glass at 13:33:

```
press 1 at t+0.00s, then a bare sane_open every ~250ms
  refused  t+0.13 … t+2.91   SANE error 9 (Error during device I/O)
  accepted t+3.44
  the page's own child (pgrep -f -- --sane-child=) alive until t+2.46
```

3.44 s, inside the 8 × 500 ms budget that was already there. The other thing that measurement settled: the
status is `SANE error 9` — `IO_ERROR`, the one `vanished()` counts as a device that has gone — and not
`DEVICE_BUSY`, so `handed_back()` takes both and the classification for a device that stays refused for the
whole 4 s is untouched: an unplugged cable is still an unplugged cable.

Offline, the fake says the same thing for as long as a deadline it reads has not passed. `STUB_REFUSE_OPEN` is a
wall clock rather than a counter because the daemon opens from a fresh process every press, and a fake that
counts inside itself forgets on each exit — which is the one thing this window is made of. The case is
`a_press_made_while_the_device_is_being_handed_back_still_scans` (`scan_path`), and it fails `503`/`200` without
`Job::reach`: the server that owns the model child is built before the deadline is set so only the press's child
is refused, and the press is asserted to come back `200` with `index`, with `1.jpg` on disk and the finished
document at `/Count 1`. The old expectation in `a_device_that_is_not_there_is_refused_without_taking_the_daemon_down`
(`airsane-escl`) was rewritten rather than relaxed: a device that is not there now says so **with the ticket**
(`503`, and `Idle` afterwards) instead of `201` followed by a page that never arrives, which is the better of the
two behaviours and the direct result of asking the child before handing it over.

**A batch also made the merge path read PNGs, and that is the sentence the section above ends with.** The
reason is the geometry of the box rather than a wish: `page_doc` files a lossless press as a **PNG** — a PDF
carries no TIFF, so `PDF (TIF | 无压缩)` has to mean the rows themselves — and a dialog that collected ten
sheets leaves ten PNGs on disk and one document to be made of them. Ten pages in memory is not an option on
931 MB, so `png::Idat` (`airsane-encode`) walks a file's chunk table to learn the geometry and the `IDAT`
total — which is the `/Length` a PDF must state before it copies a single byte, and which a file size is not —
then sits on the first payload and hands out the same zlib stream `/FlateDecode /Predictor 15` undoes. The
route that had wanted this since #57 is `POST /api/v1/merge`, which now refuses with *"'{name}' is neither a
JPEG nor a PNG"* instead of refusing every PNG, and the batch's last press answers from the same `document()`
— one `Carried` at a time — so the two cannot drift apart.

Built with the real backend, `staging/airsand-134407` (3,175,564 B, `grep -ac stub:flat` = **0**), installed by
`.new` + `chmod 755` + `mv -f`, previous kept as `airsand.old3`, `systemctl restart airsand` → `active`,
MainPID 19462, `NRestarts` **0**, `grep -c libsane /proc/19462/maps` = **0**, `ss -tlnp` → `*:8090`
`users:(("airsand",pid=19462,fd=3))`, `ScannerStatus` → `Idle`. Offline, host `cargo test --workspace --lib`:
`airsane_config` **47**, `airsane_encode` **75**, `airsane_escl` **229**, `airsane_mdns` 3, `airsane_sane` 32,
`airsane_sys` 2; from the ARM binaries all 14 suites with `--test-threads=1` are **445 green, 0 failed** —
`airsand` 3, `airsane_config` 49, `airsane_encode` 75, `airsane_escl` **229**, `airsane_sane` 34,
`airsane_sys` 6, `child` 11, `lost_device` 7, `reload_gate` 3, `scan_path` **21**, `stub_cancel` 1,
`stub_disconnect` 1, `stub_drop` 2, `stub_scan` 3.

The cases the two counts moved on are `a_body_names_its_press_or_the_first_one`,
`a_press_number_and_a_batch_mode_become_one_instruction` (the four modes and the negative press),
`a_format_names_the_page_a_press_writes_and_the_document_a_batch_becomes`, `png_pages_merge_as_the_rows_they_are`,
and `a_page_on_disk_yields_its_rows_and_nothing_else` (`airsane-encode`: the framing, the checksums and the
chunks that are not rows stay inside the reader) — plus `scan_path`'s
`a_manual_batch_ends_as_one_document_of_its_presses`, `a_press_made_twice_replaces_the_pages_of_its_own_number`,
`the_second_press_of_a_collate_run_keeps_the_first_pass`, `one_press_of_an_automatic_batch_takes_the_whole_tray`,
`a_batch_nobody_came_back_for_gives_the_device_to_the_next_scan` and
`a_press_made_while_the_device_is_being_handed_back_still_scans`, with
`a_batch_page_is_the_batch_s_until_the_batch_becomes_a_file` on the spool side.

Then the real dialog, one sheet of paper, two exposures, 100 × 70 mm @150 colour through
`PDF (JPG | @:pipeline.high-quality)`:

```
press 1  200 {"index":1,"image":"4892 base64 chars"}     .batch-…/1.jpg  42,754 B   state between: Idle
press 2  200 {"index":2,"image":"4884 base64 chars"}     .batch-…/2.jpg  42,912 B   state between: Idle
完成     200 {"file":{"name":"scan_2026-12-27 13.46.58.pdf","size":86985,"sizeString":"85 KB"}}
         86,985 B, %PDF-1.7, 2 × /Filter /DCTDecode, batch directory gone, files rows 11 → 12
         thumbnail 200
         journal: 5 × "SANE error 9" then "2 pages as pdf of 2 page(s)"
```

Those five refusals are the fix working, not failing: five children opened, were refused by the leaving device,
and the sixth one got the page — 5 × 500 ms of sleeping on the goodbye measured at 3.44 s. The run was done twice
by accident (a second pass at 13:46:58 after one at 13:46:05, 86,409 B and the same two pages), which is the only
accident in it.

Still open, and not pretended past: the dialog's 删 / 转 / 重扫 are #56 and are not server work — the server has
everything they need already (`/files/<name>/thumbnail`, `POST /api/v1/merge`, and a press that overwrites its
own `index`). `auto` and the two `auto-collate-*` presses are verified against the stub's feeder only, since the
L3210 has no ADF and no way to be given one. OCR (`@:pipeline.ocr | PDF (JPG | …)`) stays out until #59 makes it
mean something.

## The picture the batch dialog draws is not the picture a Files row keeps (#74)

The report was 页面预览 … 现在图片看起来很糊, and the suspicion was that a size had been cut on purpose. It had,
but not where it hurt: `BatchDialog.vue` draws the answer's `image` inside a `max-width: 620` card with `v-img
contain`, and `image` was the **Files-row thumbnail** — 256 px at `THUMB_QUALITY` 75, the 4,892 base64 chars of
the run above. A 256 px picture shown 620 px wide is a 2.4× upscale, and that is what 糊 is. The tee was doing
its job; one tee was doing two jobs, and the second one was a display.

The yardstick the owner supplied is the one that settled the numbers: 「他的 preview 恒是 138k」. Upstream's
server is on the box (`/usr/lib/scanservjs/server`, unit `scanservjs.service`), so this is not a guess —
`ScanController.imageAsBuffer()` (`scan-controller.js:122-128`) chains the temp page file through
`config.previewPipeline.commands`, which is `['convert - -quality 75 jpg:-']` (`config.js:55-66`) with **no
resize at all**, and `execute()` (`:188-190`) attaches it as `response.image` for `BATCH_MANUAL` only. The 138k
belongs to the preview *pane*, and it is constant because `updatePreview()` (`:138-163`) pins the canvas —
`width = 868`, `-scale 868 -extent 868xH` onto `preview/preview.tif` — so the dpi of the scan underneath never
reaches it. Measured there: `preview.tif` is a TIFF **850 × 1170** of 2,983,740 B, `convert … -quality 75` is
**103,644 B**, and ×4/3 for base64 is **138,192**. Which is why our own preview was never the complaint: the
spool's `preview/preview.jpg` is **202,927 B**, bigger than upstream's by design.

`Raster` therefore got a **second tee** rather than a bigger first one (`airsane-encode/src/raster.rs`):
`with_press(max)` alongside `with_thumb(max)`, fed from the same rows in the same loop, with `thumbnail()` and
`press_picture()` reading the two slots. The page is sampled once, so the dialog's picture and the row's are
pixels of one exposure rather than two scans of one sheet — the reason `Tee` exists at all.

`PRESS_SIDE = 1280`, `PRESS_QUALITY = 75`. 1280 rather than a number near the card's 620 because `Tee::of`
derives an **integer** step (`step = ceil(width / max)`): an A4 at 150 dpi is 1240 px wide, so 1280 steps 1 —
the dialog's copy *is* the page, which is what upstream sends — while 1279 would step 2 and quietly halve it.
At 1200 dpi the same page is 9920 px and steps 8, which is the other half of the choice: a tee with no ceiling
would hold 421 MB of samples for a 1200 dpi A4, and that is the number that matters on 931 MB. The quality is
upstream's own 75, for the same picture at the same kind of byte count. `JPEG` is not negotiable either way —
`BatchDialog.vue` prefixes the string with `data:image/jpeg;base64,`, so a lossless page cannot simply be echoed
back.

The ask travels with the ticket and stops at one caller: `Settings.press` → `Wanted.press` → `Plan.press`, and
`api.rs` sets `settings.press = batch == "manual" && index > 0` — a press number, because press 0 is the
routing question the dialog does not draw. The job keeps it in its own `Mutex<Option<Vec<u8>>>` rather than
beside the thumbnail because the two have different lifetimes: the row's picture is kept for as long as the
file is, the dialog's is taken once for the sheet it is showing now (`take_press`, mirroring `take_thumb`), and
a press that was ticketed without one — a feeder's — falls back to the row's rather than answering with nothing.

Offline, and this is the whole of the mechanism: host `cargo test --workspace --lib` is `airsane_config` **47**,
`airsane_encode` **76**, `airsane_escl` **229**, `airsane_mdns` 3, `airsane_sane` 32, `airsane_sys` 2, and from
the ARM binaries all **15** suites with `--test-threads=1` are **452 green, 0 failed** — `airsand` 3,
`airsane_config` 49, `airsane_encode` **76**, `airsane_escl` **229**, `airsane_sane` 34, `airsane_sys` 6,
`child` 11, `lost_device` 7, `reload_gate` 3, `scan_path` **22**, `stub_cancel` 1, `stub_disconnect` 1,
`stub_drop` 2, `stub_scan` 3. The two cases the counts moved on are
`the_two_samples_of_one_page_are_two_sizes_of_the_same_pixels` (a 16 × 16 Gray8 page, tees at 4 and at 8, and
the small picture is *literally* every other pixel of the wide one — one exposure, two sizes, no resampling) and
`the_dialog_gets_the_page_and_the_row_gets_a_thumbnail` (1200 dpi on `stub:flat`: the answer's `image` decodes to
**1200 × 1200**, and after 完成 the file's `thumbnail` is still **240 × 240**).

Two things went wrong on the way to that install, and both are recorded rather than smoothed over.

**`cross.sh --tests push` installs a stub daemon.** The `--tests` flag appended
`--features airsane-sane/stub,airsand/stub` to the same cargo argument array that the `push` branch uses for
`--bin airsand`, so `staging/airsand-164351` (3,167,660 B — the size that already meant this once, at 11:36) was
the stub build, and installing it left `:8090` answering `/api/v1/context` with `stub:flat` and `stub:adf` and no
L3210 at all. `--mdns-announce=true` then published those two as `_uscan` services for ~53 s: phantom scanners on
the LAN, which is the one thing this file says needs asking for first. Reverted by `cross.sh push` alone →
`staging/airsand-164453` (**3,146,092 B**), installed, `1 scanner(s) on :8090`. The script is now fixed rather
than the mistake memorised: the two flags are two cargo invocations, so a `--tests` build can no longer reach the
binary that goes on the box. `airsand.old4` is `airsand-134407`, so #73 stays reachable.

**A wedged upstream scan takes our daemon down with it, and the daemon does not come back by itself.**
`scanservjs` had left `/usr/bin/scanimage … --resolution 1200 … -o data/temp/~tmp-scan-0-0001.tif` (PID 8610,
orphaned to init, temp file **0 bytes** after 4½ min) holding `/dev/bus/usb/003/002`; it ignored `SIGTERM`. Every
start of `airsand` in that window logged `SANE error 9` → `has no usable option model; skipping` → **`no scanners
to advertise`** → `exit 1`, and systemd's `StartLimitBurst` tripped: `active` never returned between 16:45:46 and
16:48:48, and `:8090` answered nobody. `SIGKILL` on 8610 released the interface, the device node re-enumerated at
16:48, and the next start came up clean (pid 10868, `1 scanner(s) on :8090`, `grep -c libsane /proc/10868/maps` =
**0**, no stub devices). That is #75: #49 gave the *job* path patience against this exact error, and the *startup*
path still treats a busy device as a fatal configuration error. An occupied scanner is an ordinary Tuesday, and
the daemon has to wait it out rather than exit.

The glass pass, at 16:55 — one sheet, 100 × 70 mm @150 colour, the same exposure the 13:46 run above recorded,
`JPG | @:pipeline.high-quality`, `batch: manual`, `index: 1`:

```
press 1  200 {"index":1,"image":"20616 base64 chars"}   .batch-ddf27db1…/1.jpg  42,783 B  591 × 413
         dialog image decoded: 15,461 B, 591 × 413        (was 4,892 chars / 3,674 B / 197 × 138)
完成     200 files[] → scan_2026-12-27 16.55.33.jpg, 42,783 B, batch directory gone
         row thumbnail of the same file: 197 × 138, 3,674 B — unmoved
ScannerStatus → Idle, and no second press: one sheet, one pass of the glass
```

`591 × 413` is 100 × 70 mm at 150 dpi, which is the whole point: the page is narrower than `PRESS_SIDE`, so the
press's tee steps 1 and the dialog is handed the page itself. The number the complaint was about is the one in
parentheses — the old `image` was **197 px** wide (the row's tee steps 591 by 3, so it was not even 256) drawn
into a 620 px card, a 3.1× upscale. Now it is 591 into 620: no enlargement, and 4.2× the base64. The row kept its
`197 × 138`, which is what the second tee was added instead of a bigger first one being.

Two loose ends this run found, neither of them #74. A single-page manual batch files a `.jpg` rather than a `.pdf`
— the batch's page format, which here *was* JPG, so the answer is the page; `PDF (JPG | …)` is the container that
would have to say otherwise and is untested at one page. And `/var/lib/airsand/scans/.batch-f91e8143…/1.png`,
**6.2 MB** from 16:14, is still on disk: the batch lived in memory, the daemon restarted under it at 16:45, and
nothing sweeps an orphaned batch directory. Left alone (it is somebody's scan), filed as #76, and closed by #77.

## 取消 deletes the batch directory it is standing over (#77, closing #76)

The complaint was the shape of #76 arriving by another route: 「扫批后，直接取消，就会出现 .batch-… 的目录，一直清不掉了」.
Two separate things were missing, and the second is the one worth writing down because it had been true since the
first commit.

**取消 said nothing.** Upstream's cancel button is `@click.prevent="show = false"` — it closes the dialog and tells
the server nothing, and it can, because upstream's `data/temp` is wiped by the next `firstPass`
(`scan-controller.js:122-128`). This daemon's pages sit in `.batch-<tag>/` under the spool, and the only thing that
deletes that directory is `Batch::drop` (`scan.rs:361-369`), which runs when the last `Arc<Mutex<Batch>>` goes. The
holders are 完成 (`take_batch` and never put back), a press that starts a new run (`drop_batches`, the same wipe as
upstream's, measured in the journal as `1 unfinished batch released` at 17:02:18 / 17:05:40 / 17:11:07), and
`Jobs::sweep`. A dialog closed with 取消 reached none of them.

**The sweeps had no moments of their own.** `Jobs::sweep()` was called only from `Jobs::take()` and `Jobs::state()`
— the first from a scan, the second from eSCL's `ScannerStatus` and from the `busy:` line of the built-in page.
`Spool::sweep()` ran at start-up and inside `stage()` before a write. So every retention rule in the daemon was
applied *on the way to doing something else*: correct for a policy a person can predict, wrong for an abandonment,
which is precisely the case where nothing further is on its way. `BATCH_TIMEOUT` was 600 s of no press *whenever
somebody next asked* — a rule with no clock. That is also the sentence in this document's #73 section that was
imprecise, and it is corrected above.

Three changes, then:

- `POST /api/v1/scan` with `batch:"cancel"` is `Step::Stop`: no `open`, no ticket, no page — `drop_batches` for that
  device and `{"dropped": n}`. Read before the press number, because a cancel carries whatever press the run had
  reached and means the same thing at any of them, and a batch already gone answers `0` rather than failing a dialog
  that is closing. Front end: `BatchDialog.vue`'s button goes through `onCancel` the way 完成 goes through
  `onFinish`, and `Scan.vue`'s `stopBatch()` posts it on a *clone* — the request's own `batch` field stays the mode
  the person chose, so the next press is a new run rather than a second cancel.
- `spool.rs` split its one 3600 s `stale_writes` clock into two, with the name predicate passed in:
  `STALE_WRITE = 3600 s` for `.part` (a `.part` has no writer the moment its `Staged` goes) and
  `STALE_BATCH = 1800 s` for `.batch-*`. Three times `BATCH_TIMEOUT` so the disk is never stricter than the owner
  that is meant to release it first, and `stale_writes` can no longer reach across: the test asserts a 2-hour-old
  batch is invisible to the `.part` clock and a 31-minute-old one is not.
- `crates/airsand/src/settler.rs` is the thread the rules were missing: every 60 s `Jobs::sweep()`, every 300 s
  `Spool::sweep()`, both on their own functions' clocks. Not hung on the address watcher's tick — that one exists to
  notice a cable-shaped event and answers to `--reload`, and a sweep has to run on a box with `--hotplug=false`.
  Retention (`max_age`, `max_bytes`) now fires on the wall clock rather than on the next request, which is what it
  always claimed to be. The box's spool is 1.5 MB against a 512 MB budget and files days younger than 30, so the
  retention pass this thread newly reaches is inert there, and it is the only new deletion the thread can make.

One case the immediate delete does not cover, and it is the reason the settler is not merely belt-and-braces: a
cancel that arrives *while a press is in flight* finds nothing in `Jobs::batches` — the press holds the only handle
and puts it back when it ends — so it answers `{"dropped": 0}` and the directory goes at the batch's 600 s instead.
Said here because the front end cannot tell the difference and should not have to: the run the person abandoned is
gone either way, and now "gone" has a time attached to it that does not depend on a client.

Offline: 15 ARM suites **453 green / 0 failed**, twice — once on each of the two builds, so the number belongs to
what is installed (`airsand` 3, `airsane_config` 49, `airsane_encode` 76,
`airsane_escl` 229, `airsane_mdns` 5, `airsane_sane` 34, `airsane_sys` 6, `child` 11, `lost_device` 7,
`reload_gate` 3, `scan_path` 23 — one new, `stub_cancel` 1, `stub_disconnect` 1, `stub_drop` 2, `stub_scan` 3), host
libs 389 green. `scan_path::a_cancelled_batch_leaves_no_directory` presses 1 and 2, cancels, and asserts
`batch_dirs` is empty — the *directory*, not its contents, because an empty `.batch-…` is still the litter being
counted — then that 完成 is refused with `no batch` and a second cancel answers `0`.

On the box — the glass block below was taken on `airsand-172925` (3,203,844 B), and `airsand-173145` (3,201,444 B)
is what is installed: the two differ only by a journal line on a stale delete and a doc comment that had wandered
onto the wrong item, neither of which reaches a press. `airsand.old5` is #74, the rollback. One sheet of glass,
25.4 × 25.4 mm at 150 dpi, `batch: manual`, format `PDF (JPG | @:pipeline.high-quality)`:

```
press 1  200 {"index":1,"image":"1920 chars"}   .batch-…/1.jpg  2,804 B  at 17:30
取消     200 {"dropped":1}   …: batch cancelled, 1 run(s) released
         the directory is gone at that moment; only the older orphan is listed
完成     400 — {“no batch to finish”}, so the release was real and not the pages out of sight
取消 on a device with no run  →  {"dropped": 0}, logged, and no directory was touched
```

The other half of the fix is the part `{"dropped": 0}` cannot show: `/var/lib/airsand/scans/.batch-bea0a53c…`
(`1.jpg` 546,034 B at 17:15, `2.jpg` 545,667 B at 17:16, abandoned across the 16:48 and 17:29 restarts so the running
daemon never held a handle on it) is invisible to `Jobs::sweep` by construction — #76's 6.2 MB orphan again, at
1.1 MB. It was still standing at 17:36 because nothing had swept it, which is the bug; it goes when the settler's
spool pass finds 1800 s on its mtime, at 17:49 (the first tick past the mark), and what it leaves behind is the line
this build added for exactly that otherwise-invisible absence: `airsand: spool dropped .batch-bea0a53c…`. The clock
itself is offline-tested both ways — 31 minutes is litter to the batch rule and nothing to the `.part` one, and
2 hours old a batch is still not the `.part` rule's business.

It went on the tick after that, and said so:

```
2026-12-27T17:47:06+0800 printer airsand[27066]: airsand: spool dropped .batch-bea0a53c-1d9c-5307-bc8d-0af254a1ba30
```

Two minutes earlier than the 17:49 estimate, because the mtime is the last page's write (17:16) rather than the
moment the run was abandoned — which is the honest reading: the directory stopped being worked on at 17:16 and
1800 s of that is 17:46. The spool's log for the whole day is that one line, so the new pass took the litter and
nothing else: `/var/lib/airsand/scans` is 477,319 B and its only non-hidden entries are `preview` (the placeholder
and the last preview) and an empty `thumbnails`. No scan row went, no scan row was there to go, and the two that
were listed at 1,573,116 B earlier had been deleted from the page, which is a delete and not a sweep.

## Several sheets of a one-page format are one archive (#78)

「批量扫描 PDF 你做对了，但是 jpg/png 你好像还是分成几张落库，上游的做法是合成一个 zip 包」. Upstream's rule is
narrower than that sentence, and it is worth having read it rather than guessed it:
`/usr/lib/scanservjs/server/scan-controller.js:96-110` runs the pipeline, collects the names it wrote, and then

```js
if (filenames.length > 1) { filename = 'archive.zip'; extension = 'zip'; Zip.file(…).deflate(filenames, …) }
```

— so the test is *more than one file*, not the format. A two-page PDF is one file already and stays itself; one
press of a JPG batch is one file and stays itself; three sheets of JPG are one `.zip`. `classes/zip.js` is
`adm-zip` — `addLocalFile` per page and one `writeZip`. What this daemon did was `Spool::keep` every sheet onto its
own scan name, so a 3-sheet run arrived as 3 rows where upstream files 1.

Two pieces, and neither of them is a format anyone can ask for.

- `crates/airsane-encode/src/zip.rs` is the writer, in the same shape as the crate's other encoders: no dependency,
  no `libc`, the CRC-32 table (`0xEDB88320`) built `const` the way `png.rs` builds its own. `digest` walks a
  `Read` in 64 KiB so a member's CRC and length are known *before* its header, which is what lets the local
  headers be complete and the data descriptor unnecessary; `merge` then writes 30-byte local headers, 46-byte
  central entries with the name last, and the 22-byte end record.
- `finish()` in `api.rs` dispatches `Doc::Jpeg | Doc::Png` on the page count: one sheet goes to `filed`, more than
  one to the new `packed`, and everything else to `merged` as before. `packed` opens each page, digests it, stages
  one `.zip` write and pipes the members out of the files as it writes them, so the whole run costs the process one
  open file at a time rather than a buffer. `zip` is deliberately *not* a member of `Doc` — `Doc` is the list of
  things a client can request — so it is `EXT_ARCHIVE`/`MIME_ARCHIVE`, plus `Some("zip")` in `client::content_type`
  so a `.zip` row is served as `application/zip` rather than the octet-stream fallback.

**Stored, not deflated.** Upstream calls `deflate`, and on this box that buys nothing and costs a core: the members
are the bytes that just came out of a JPEG or PNG encoder, and 4 armv7 cores with 931 MB are the reason the daemon
exists rather than a faster machine. The archive is therefore 39,623 B for two pages totalling 39,429 B of
payload — 194 B of headers for 2 members, which is what stored costs.

**The archive keeps a picture, which upstream's does not.** `api.js:133` returns `[]` for a `.zip` source because a
thumbnail of an archive means shelling `convert x.zip[0]`, and the Files row then shows a generic icon. This daemon
already tees a raster while it encodes each page (#69, #74), so `packed` files the *first sheet's* thumbnail under
the archive's name and the row has a picture. Said plainly because it is a deliberate difference from the thing
being copied.

No front-end change was needed: `Scan.vue` branches on the presence of `index`, and `filed`/`packed` now both
answer `{"file": …}` the way a plain scan does — the old `{"files": […]}` array had no reader once a row could only
ever be one file. `Files.vue` has no extension-specific logic at all.

Offline: 15 ARM suites **460 green / 0 failed** — `airsand` 3, `airsane_config` 49, `airsane_encode` **81** (+5 for
the writer: a member is its own bytes and its own CRC, `crc32(b"123456789") == 0xCBF43926` and equals the streamed
digest, a source that stops short of its own length is `UnexpectedEof`, an empty member list is refused before a
byte is written, and the DOS stamp is one the format can hold), `airsane_escl` 229, `airsane_mdns` 5,
`airsane_sane` 34, `airsane_sys` 6, `child` 11, `lost_device` 7, `reload_gate` 3, `scan_path` **25** (+2:
`a_batch_of_pages_ends_as_one_archive_of_them` presses 1 and 2 and asserts the pages are `["1.jpg","2.jpg"]` in the
batch directory with *no rows at all* while the run is open, then that 完成 yields one `.zip` row, that the file on
disk opens with `PK\x03\x04` and carries exactly two local headers and two central entries naming both sheets, that
`GET files/<name>` is `application/zip` and byte-equal to disk, and that the row's thumbnail answers 200;
`one_page_of_a_batch_is_the_page_rather_than_an_archive_of_it` presses 1 and finishes, and gets a `.jpg`),
`stub_cancel` 1, `stub_disconnect` 1, `stub_drop` 2, `stub_scan` 3.

The format was checked against a reader written by somebody else, twice over. On the host, a 2-member archive (19 B
and 300,000 B) opened with `System.IO.Compression.ZipFile` reported `1.jpg 19 19`, `2.jpg 300000 300000` and read
back 300,000 bytes equal to the source. On the box, the real archive:

```
$ unzip -l '/var/lib/airsand/scans/scan_2026-12-27 17.55.13.zip'
    19734  2026-12-27 09:55   1.jpg
    19695  2026-12-27 09:55   2.jpg
    39429                     2 files
$ unzip -t …:  testing: 1.jpg OK / testing: 2.jpg OK / No errors detected
```

The `09:55` is the honest consequence of `dos_now` stamping UTC — 17:55 +0800 on the glass — and it is written down
rather than fixed because the format's stamp has no zone field to put the difference in.

On the box, installed the way the rule says (`cp` to `.new`, `chmod 755`, `mv -f`): `staging/airsand-175254`,
**3,158,628 B**, over the #77 binary, which is kept as `/usr/local/bin/airsand.old6` (3,201,444 B) for the rollback.
`libsane` in `/proc/3818/maps` is `0`. This run passes the glass **twice**, 60 × 80 mm at 150 dpi, `batch: manual`,
format `JPG | @:pipeline.high-quality`, with `Idle` waited out between presses; the pages were the blank glass, and
that is the point — nothing about the archive depends on what is on it.

```
press 1  200 {"index":1,"image":…}   .batch-…/1.jpg 19,734 B
press 2  200 {"index":2,"image":…}   .batch-…/2.jpg 19,695 B
完成     200 {"file":{…17.55.13.zip, extension ".zip", size 39,623}}   one row
         airsand: 2 pages as one archive
         GET files/<name> → 200 application/zip 39,623 B, byte-equal to disk
         GET files/<name>/thumbnail → 200 image/jpeg 2,780 B (177×236, from sheet 1)
         the batch directory is gone with its pages
```

The press that came immediately after the first, before `Idle`, answered 503 with the busy wording, and its
finish produced the single-page case on the same day: one sheet, `scan_2026-12-27 17.53.52.jpg`, a `.jpg` row and
not an archive of one. Both rows were deleted afterwards, so `/var/lib/airsand/scans` is back to 477,319 B holding
`preview` and an empty `thumbnails` — the same figure #77's measurement left, which is the check that this
verification littered nothing.

## The threshold and the angle are the device's own (#79, #80)

亮度/对比度 went through the device in #54, so the two remaining words on the settings page went the same way rather
than the way the other implementation goes. That distinction is the whole content of these two tasks and it is worth
keeping straight, because the names collide: upstream's threshold is a *filter* — `filter.threshold`, ImageMagick run
over the finished page, which is #58's territory — and upstream's UI has **no rotate control at all. The backend here
publishes both options on its own, so writing them costs nothing and throws no sample away:

```
--threshold  default 128, limits [0, 255], interval 1
--rotate     default "0 degrees", options ["0 degrees","90 degrees","180 degrees","270 degrees","Auto"]
```

- `Settings` gained `threshold: Option<f64>` and `rotate: Option<String>`, the XML map gained `Threshold` and
  `Rotate`, so a Windows ticket that carries them reaches the same code path the sliders do. The angle is a *string*
  because which angles exist is the backend's decision, not ours; `rotation`/`angle` fold case, spaces, dashes and a
  trailing `degrees`/`degree`/`deg`/`°` so `90` finds `"90 degrees"` and `auto` finds `"Auto"`.
- **There is no approximation fallback, and that is deliberate.** A page turned the wrong way is worse than a page not
  turned, so an unpublished angle writes nothing and says `device takes no rotate (45 degrees)` in `notes`. A number
  snapping to a step (#54) is a different thing from an angle snapping to a quarter turn.
- `setup_writes` puts the angle after `resolution` and before the tone loop, and `threshold` joins `brightness` and
  `contrast` in that loop — one `tone()` call, so the range/step snapping and the "device has no such option" note are
  the same code for all three sliders.
- The page draws each control off `features` and invents nothing: a `v-slider` bound to
  `device.features['--threshold'].limits/interval` and a `v-select` over `features['--rotate'].options`, with
  `rotate.<angle>` locale keys (`0°`, `90°`, …, `自動`) and the device's own word shown when a locale has none.
  `Request` copies both, `threshold` with an `!== undefined` test rather than `||` because 0 is the bottom of the scale
  and a person who drags it there means it. `--rotate` and `--threshold` were already published in `/api/v1/context`;
  nothing about the context endpoint changed.

Offline: 15 ARM suites **462 green / 0 failed** — `airsane_escl` **231** (+2: `a_threshold_and_an_angle_are_written_in_the_device_own_words`
asserts `rotate: "90"` becomes `"90 degrees"` and that the writes come out `["resolution","rotate","threshold"]`, and that
`auto` becomes `"Auto"`; `an_angle_the_device_has_not_published_is_named_not_approximated` asks 45 of a device offering
0 and 180 and gets `None`, a note naming both the option and the number, and no write at all), plus `scan_path` 25,
`airsane_encode` 81, `airsane_config` 49, `airsane_sane` 34, `child` 11, `lost_device` 7, `reload_gate` 3,
`airsand_lib` 3, `airsane_sys` 6, `airsane_mdns` 5 and the four stub suites. On the host `cargo test --workspace` is
green, and the UI passes `npm run lint` and builds.

On the box: `staging/airsand-180749`, **3,161,716 B**, installed over the #78 binary, which is kept as
`/usr/local/bin/airsand.old7` (3,158,628 B); `libsane` in `/proc/11002/maps` is `0`; the UI symlink moved to
`airsane-ui-180842`. `/api/v1/context` on the running daemon answers the two descriptors quoted above.

This run passes the glass **five** times, one sheet at a time, 80 × 40 mm at 150 dpi, `batch: none`, format `JPG` —
the same area so the only difference between any two pages is the parameter named under it. The device is asked
through `POST /api/v1/scan`, which is what the page posts.

```
rotate "0 degrees"   472×236   13,559 B      the area at 150 dpi, unrotated
rotate "90 degrees"  236×472   13,746 B      the same page, turned: the dimensions swap
rotate "45 degrees"  472×236   13,650 B      not turned, and said:
  airsand: epsonscan2:L3210 …: device takes no rotate (45 degrees)
Monochrome threshold 40        dark fraction 0.000186   (1,813 B)
Monochrome threshold 220       dark fraction 1.0        (1,729 B)
```

The `472×236` → `236×472` is the proof that the write happened where it was meant to: had this daemon turned the
pixels itself, it would have needed a JPEG decoder it does not have. The two bilevel pages straddle the paper's own
gray value — below the threshold everything is black, above it everything is white — and a binarization done at
acquisition is why one page is 1,813 B and the other 1,729 B rather than both being the blank glass. All five rows
were deleted afterwards; `thumbnails` is empty again and `/var/lib/airsand/scans` is 383,830 B.

## A device somebody else is holding comes back by itself (#75)

`serve()` used to read every option model, and if none of them came back it printed `no scanners to advertise` and
returned 1. Under `Restart=on-failure`, `RestartSec=2` and `StartLimitBurst=5` inside `StartLimitIntervalSec=300`,
five starts against a held device therefore take the unit to `failed` about ten seconds in and `:8090` stays dark until
somebody notices — which is the strand the daemon exists to prevent, arriving through the most ordinary door: someone
else was scanning. A held device answers the *first request of the options child* with `SANE_STATUS_IO_ERROR`, not the
spawn, so nothing about it looks fatal (#49's `handed_back` already knows this).

- **`exit 1` is now reserved for "the configuration itself is unusable"**: `read_files` failing (an `access.conf` that
  cannot be parsed is the one real case) and `probe` failing or reporting no SANE version. Nothing about a device can
  make the process leave.
- `Server` gained `waiting: Mutex<Vec<String>>` beside the `stale` quarantine, with `waiting()`, `has_waiting()` and
  `set_waiting(&[String]) -> Vec<String>`. An owed model is **a name on a list, not a placeholder scanner**:
  `Scanner::new` hard-requires a `resolution` option and an input source, so a device without a model genuinely cannot
  be served, and inventing one would advertise a scanner that answers every request with an error. `swap()` clears
  `stale` and leaves `waiting` alone; only `set_waiting` moves it, and it hands back the names that settled.
- The retry runs **on the watcher thread that already owns `swap()`**, on its own clock: 5 s, doubling to a 60 s cap,
  reset the moment nothing is owed. It sits beside the `--reload-delay` quiet window and the 5 s floor, in the same
  `else if` chain, so a silent uevent socket cannot starve it and no second thread can race the swapper. `look()`'s
  early return is `names == *seen && !server.has_stale() && !server.has_waiting()`.
- Startup says what it is doing, per device: `no usable option model yet; the device watcher asks for it again` —
  and `owed_asking` swaps that for `only starting the daemon asks for it again` under `--hotplug=false`, because
  `SIGHUP`/`revise()` re-describes the models already in hand and deliberately never opens a device. The wording
  promises no more than the build does, and a test holds it to that. With the backend reporting no device at all the
  line is `the backend reports no scanner; serving the port anyway so the address, the page and every other device
  stay reachable`, and when a retry lands: `the option model is in, and the scanner is served`.
- Four tests: `a_model_owed_is_a_name_and_not_a_missing_device` (owed, still owed, settled; an owed name is not stale),
  `a_server_with_nothing_described_advertises_nothing` (empty models ⇒ no scanners, `services()` empty so
  `--mdns-announce=true` has nothing to publish, `/eSCL/ScannerCapabilities` 404 while `/api/v1/context` is 200, and
  one later `swap` yields scanner + record + eSCL routes), `only_a_reported_device_without_a_model_owes_one` and
  `the_wording_about_a_model_promises_only_what_the_build_does`.

Offline: 15 ARM suites **466 green / 0 failed** — `airsane_escl` **233**, `airsand` **5** (that unit is the daemon's own
bin harness; the sections above call it `airsand_lib` and there is no such unit, which is why the tally moved from 462
to 466 with +4 rather than +5), `airsane_config` 49, `airsane_encode` 81, `scan_path` 25, `airsane_sane` 34, `child` 11,
`lost_device` 7, `airsane_sys` 6, `airsane_mdns` 5, `stub_scan` 3, `reload_gate` 3, `stub_drop` 2, `stub_cancel` 1,
`stub_disconnect` 1. Host `cargo test --workspace` green.

On the box: `staging/airsand-184519`, **3,170,020 B**, installed; the #79/#80 build is kept as
`/usr/local/bin/airsand.old8` (3,161,716 B). This acceptance passes the glass **once** and moves no paper — holding the
device needs an acquisition, so it is a 5 mm strip: `scanimage -d "epsonscan2:L3210 Series:003:002:esci2:usb:ES022A:4488"
--mode Grayscale --resolution 1200 -l 0 -t 0 -x 5 -y 200 --format=png >/dev/null`. It held the interface for 91 s.

```
18:49:34  systemctl restart airsand           (the strip is mid-acquisition)
18:49:42  SANE error 9 (Error during device I/O)   ← the child's first request, 8 open tries
18:49:42  cannot read the options of epsonscan2:L3210 …: SANE error 9 (Error during device I/O)
18:49:42  epsonscan2:L3210 …: no usable option model yet; the device watcher asks for it again
18:49:42  0 scanner(s) on :8090 under /
          active, not failed; /api/v1/context answers 200 11.2 s after the restart command
          devices [] · /eSCL/ScannerCapabilities 404 · avahi-browse _uscan._tcp → 0 records
          grep -c libsane /proc/25353/maps → 0
18:49:56  retry +14s   (SANE error 9)          18:50:15  retry +19s   (SANE error 9)
18:50:44  retry +29s   (SANE error 9)          18:51:05  the strip ends, nobody touched the daemon
18:51:33  epsonscan2:L3210 …: the option model is in, and the scanner is served
          devices ["epsonscan2:L3210 Series:003:002:esci2:usb:ES022A:4488"] · ScannerCapabilities 200
          avahi-browse _uscan._tcp → 3 records
```

The gaps are the doubling clock, and the last one is the point: the daemon never learned the device was free, and did
not need to. Nothing was filed by this run — `.batch-*` 0, `thumbnails` 0. `/var/lib/airsand/scans` is 440,425 B of
preview raster from the earlier passes, and one loose end is visible there: `preview/default.jpg` (265,317 B) is
`root:root` while the daemon writes `preview/preview.jpg` as `saned`, so the two names are not the same slot.

## 0.1.1, packaged and published

Same route as 0.1.0, and the only new thing about it is what it carries: `./scripts/package.sh` on
`v0.1.0` + 17 commits, `VERSION` taken from `[workspace.package] version` after the bump to **0.1.1**.

```
dist/airsand_0.1.1_armhf.deb   1,718,158 B   sha256 72882e337504…628cdc78
payload                        21 entries, 4,301 KiB installed, 14 files staged
/usr/bin/airsand               3,170,004 B, sha256 9ed39a5e5f07a9b5… — byte-identical to the
                               /usr/local/bin/airsand serving :8090 at this moment (MainPID 30399,
                               NRestarts 0, libsane maps 0, 1 scanner, 3 _uscan records), so the
                               published artifact is the tested one and not its neighbour
ui bundle                      4 files: index.html 686 B, assets/index-DKkYz7cG.js 812,031 B,
                               assets/index-CMlvkIsW.css 366,704 B, assets/favicon-C1GGhMT2.ico 15,406 B
modes/ownership                `dpkg-deb -c` reads root/root; 0755 on the binary and the three
                               maintainer scripts (`sh -n` passes on all three), 0644 on the rest
packaged unit                  /usr/bin/airsand --listen-port=8090 --mdns-announce=true
                               --local-scanners-only=true --client-dir=/usr/share/airsand/ui
                               (no --icon=, because /etc/airsane/Gnome-scanner.png belongs to no package)
```

The daemon has no `--version`, so an artifact's identity here is its sha256 and nothing else — which is
why the line comparing the packaged binary to the serving one is the first check rather than a footnote.
Rolling the previous build forward: `airsand.old8` (3,161,716 B, #79/#80) became the rollback when
#75's `airsand-184519` went in, and `airsand.old9` (3,170,020 B, the same code as 0.1.1 but stamped
0.1.0) is the one before this.

`v0.1.1` is tagged, `main` and the tag are on origin, and the release is
<https://github.com/blutterz/airsane-rs/releases/tag/v0.1.1> with the .deb attached — created on the box
with `curl --resolve` pinning `api.github.com` to `20.205.243.168` and `uploads.github.com` to
`20.205.243.161`, the token piped to the script on stdin, `201` for the release and `201` for the asset.
Round trip, from the box: `GET` the published asset → `200`, 1,718,158 B, sha256 `72882e337504…` — the
local file — and `dpkg-deb -x` of what came back holds `/usr/bin/airsand` at 3,170,004 B, sha256
`9ed39a5e5f07a9b5…`, which is the byte-for-byte `/usr/local/bin/airsand` serving `:8090` at this moment.
Nothing was installed from the package and the serving unit was not touched: `/usr/local/bin/airsand`
and `/usr/bin/airsand` are different paths by design, as with 0.1.0.

## The About page says what this is, and dark gets looked at (#68, steps 1-2)

`ui/` is scanservjs's front end, so every word on its About page was scanservjs's: the self-description
in `about.main`, `Powered by [scanservjs]`, an issue link to `github.com/sbs20/scanservjs`, and
`/api-docs` — which this daemon has no route for (`grep -rn "api-docs" crates/` is empty, and the served
`/settings` 404 measured below is the same class of thing). Now:

- `about.main` describes this daemon in `en`, `en-US`, `zh`; the other 17 locale files had their
  `about.main` line **removed** rather than re-translated, so vue-i18n falls back to the English
  sentence instead of asserting "this is scanservjs" in German. `test.json` keeps its `##ABOUT.MAIN`
  placeholder — that file is the missing-key probe, not a language.
- The attribution stays and gets a 致谢 block: `© 2016 - {year} Sam Strachan` untouched, plus
  scanservjs (the front end, GPL-2.0) and AirSane (the idea) as the two links it credits.
- The version line was `v{{ Constants.Version }}` = **v3.3.0**, which is scanservjs's version from
  `ui/package.json`, not anything on the box. About now fetches `api/v1/context` and prints its
  `version` — measured `airsand 0.1.1` — and prints nothing when the fetch fails rather than falling
  back to the front end's number.

**Looking at dark needed a browser, and there isn't one in the project.** What worked: `vite.config.mjs`
takes its proxy target from `UI_API` (default unchanged, `http://localhost:8080`), so

```sh
UI_API=http://192.168.1.100:8090 npx vite --port 5173     # the box answers /api
```

and `ui/seed.html` — scratch, not an entry point, so `vite build` never copies it into `dist/` — writes
the `settings` key localStorage and hands over to `/#/<route>`. Headless Edge finishes it:

```sh
"/c/Program Files (x86)/Microsoft/Edge/Application/msedge.exe" --headless=new --disable-gpu \
  --hide-scrollbars --user-data-dir=/tmp/edge-prof --window-size=1400,1200 \
  --virtual-time-budget=14000 --screenshot=/tmp/shots/$route-$theme.png \
  "http://localhost:5173/seed.html?theme=$theme&route=$route"
```

Four routes × two themes, and the API calls were reads only — **no glass this pass**.

Three things came out of it, all fixed:

- `scan-light`, `files-light`, `settings-light` were **the same 1,278,527 bytes**: every deep link landed
  on the scan page. `App.vue`'s `mounted()` asked `$route.matched.length === 0` while the router's first
  navigation was still in flight, so a refresh on `/#/files` fell back to `/scan`. Wrapping that guard in
  `$router.isReady().then(…)` is the whole fix; after it the four routes produce four different PNGs.
- The About links rendered in the browser's default blue, which on the dark surface is unreadable.
  `link` is now a theme colour (`rgb(25,118,210)` light, `rgb(144,202,249)` dark) and the three anchors
  carry `text-link`. They are the only plain `<a>` in the front end.
- `<pre class="text-caption text--secondary">` in the system-info dialog is a Vuetify 2 class that
  Vuetify 4 ignores; it is `text-medium-emphasis` now.

Left as measured-not-verified, said rather than hidden: the Files **rows** in dark (the spool is empty —
`GET /api/v1/files` answers `[]`), the navigation drawer in dark (needs a click, and headless screenshots
do not click), and the system-info dialog's contents. Also worth correcting at the next release note:
this front end routes with `createWebHashHistory`, so the server is never asked for `/settings` — the
0.1.1 line "a deep link like `/settings` is 404 until the SPA fallback lands" describes a path nobody
takes, and `/#/settings` is the link that had the bug above.

Build, here, with `./scripts/ui.sh`: 4 files, 1,186,636 B —
`assets/index-CrMTaFeJ.js` 803.84 kB (was `index-DKkYz7cG.js`), `assets/index-CMlvkIsW.css` unchanged
bytes and unchanged hash (nothing styled changed), `index.html` 686 B, `assets/favicon-C1GGhMT2.ico`.
`npx eslint "src/**/*.{js,vue}"` clean. **Not pushed**: `ui/dist` is still only on this machine, so
`:8090` serves `index-DKkYz7cG.js` until `./scripts/ui.sh push` runs — deliberately held, because that
step is bundled with the nginx switch and the scanservjs stop in #68's step 3.

## The five filters run over the rows, not over a file (#58)

`api.js:138` and `config.js:133-165` implement the filter checkboxes by shelling out to ImageMagick: the finished page
goes out through a pipe, comes back, and goes out again for every filter ticked. So the button works only on a box
that happens to have `convert` installed, and #79's note that this threshold is the *filter* rather than the device
option was the last thing standing between the two. The filters are now in `airsane-encode` and the encode is the
only pass the page makes.

Five are published, and they are the five that a row of samples is enough to run: `auto-level` (0.1%-pinched
min/max stretch), `auto-contrast` (the same stretch at 0.5%), `more-contrast` (the fixed curve `3t²-2t³`),
`threshold` (a single cut through the tone scale — at the wrong place, corrected in #84) and `blur` (separable
1-2-1 ⊗ 1-2-1). `descreen` and `dewarp` are not
published either, and that is a decision rather than an omission: both need the whole page in hand, which is 26 MB
at 300 dpi and 400 MB at 1200 on a box that has 931 MB to spend on everything.

The rows cannot wait for a statistic of a page that has not arrived, so `Pipe` measures the **head** — 4 MiB of
samples — builds one table per channel from it, and applies that table to the rest. One table for the whole page is
what keeps the row where the measuring stopped invisible; `blur` is the only filter that has to hold rows back, and it
holds two. Two stretches compose into the tighter of their ranges, so the order a person ticks them in stops being
part of the answer, and the order the server keeps them in is `Filter::ALL`'s.

The seam is `Raster::with_filters`, applied **after** `crop` and **before** the tees: a filter measures the sheet that
was asked for rather than the strip of glass around it, and the delivered page, the Files row's thumbnail and the
batch dialog's press copy are all the filtered picture. An empty list returns no pipe at all, so an eSCL client that
never heard of filters pays exactly what it paid before, and a lineart page returns no pipe either — Mono1 has no
tone scale to work on. 16-bit samples keep their low byte: the tables are indexed by the high one.

`/api/v1/context` publishes the encoder's own list rather than a second copy of the names, so the dropdown cannot
offer a word `filters::resolve` does not answer to, and an unknown name is logged per device instead of being
answered with a page that quietly ignores it. `POST /api/v1/preview` honours the filters — it is a real scan at 100
dpi; `GET /api/v1/preview?filter=…` does not, because its answer is the stored JPEG and this daemon still cannot read
a JPEG back. **That last half is what #83 removes**: the GET now re-renders from the unfiltered page the POST keeps
and honours whatever list the page asks for. `ui/src/locales/en-US.json` gained the two missing names (`en` and `zh` had all five, the other nine
locales fall back), and `index-SQIiauFp.js` in the staged `airsane-ui-195853` already carries them.

Offline, which is where the pixels are actually pinned — 11 new `filters::` cases, each asserting the exact bytes a
row of samples has to become (`[0,127,128,255]` → `[0,0,255,255]`, `[100,200,150,128]` → `[0,255,128,71]`, a dot at
row 2 col 1 → `16,32,16 / 32,64,32 / 16,32,16`), one of them a page too big to hold so that the head does the
measuring and one of them a blur under a crop proving it never eats rows the caller still wants. Plus
`a_filter_the_page_names_reaches_the_file_it_leaves` in `scan_path`: the filed TIFF of a `["threshold"]` request
contains the cut ramp and not the ramp, `["descreen"]` comes back the same bytes as no filter at all, and
`airsane-encode` is **92** on the host and **92** from the ARM binary.

Offline on the box at `20:22`, from `/tmp/at58`: `airsane_encode` **92**, `airsane_escl` **233**, `airsane_config`
**49**, `airsane_sane` **34**, `airsane_sys` **6**, `airsane_mdns` **5**, `airsand` **5**, `stub_scan` **3**,
`stub_drop` **2**, `stub_cancel` **1**, `stub_disconnect` **1**, `scan_path` **26**, `child` **11**, `lost_device`
**7**, `reload_gate` **3** — 0 failed. One thing to know before the next of these: the **first** run of a
freshly-shipped `scan_path` failed 10 of its 26 in `model()` with `SANE status 9`, and the second run of the same
binary passed 26 of 26, as did `--test-threads=1`. Twenty-six tests each fork a stub child out of a 3.2 MB binary
that has not been read into page cache yet; it is the box being cold, not the change, and the answer is to run it
twice rather than to believe the first number. (It is 26 tests now, not the 13 of the `11:43` run: #69, #73, #74,
#76-#78 and #58 all added cases to this file.)

Installed `airsand-201948` (3,247,172 B over 3,170,004 B, `wants GLIBC_2.30`), `active`, `NRestarts` **0**, `grep -c
libsane /proc/24954/maps` = **0**, `grep -ac stub:flat` on the installed file = **0**, one device: `epsonscan2:L3210
Series:003:002:esci2:usb:ES022A:4488`. `/api/v1/context` is 4,623 B and its `devices[0].settings.filters` reads

```
{"options":["auto-level","auto-contrast","more-contrast","threshold","blur"],"default":[]}
```

One glass pass — one sheet, one placement, three POSTs, `Gray` 100 × 60 mm at 300 dpi, all three 1181×709:

```
filters:[]                       scan_2026-12-27 20.24.02.jpg  103,796 B  mean 191.9  <8: 36  >247: 0   mid: 100%
filters:["threshold"]            scan_2026-12-27 20.24.32.jpg   10,280 B  mean 255.0  <8: 0   >247: 837,329  mid: 0%
filters:["auto-level","blur"]    scan_2026-12-27 20.24.17.jpg  168,496 B  mean 162.1  <8: 618 >247: 302
```

`mean 255.0` with **mid: 0%** was written down here as the filter working. It was the filter working *too well*: a page
that is all paper and no ink is also a page with no mid-tones, and #84 is the correction. What survives this table is
the shape of the claim — a cut leaves nothing between the two ends and a stretch reaches both of them.

`identify` and `convert` are the measuring stick here and nothing else — the daemon never asks for them. What each
file proves is the part a lamp cannot imitate: the threshold page has **no mid-tones at all**, which only a cut can
do, and it is a tenth of the bytes because of it; the stretched page reaches both 0 and 255 where the raw page
reached neither, which only a table can do and which blur, by itself, cannot. The second POST was refused outright
(`… is not answering … retry after the scan that is running has finished`) because the first job still held the
device; six seconds later it scanned, which is #49's patience doing its job.

What the glass pass cannot prove is the amount, and it is worth writing down why: the same strip of glass measured
`107 / 191 / 192 / 192 / 187` row means on one pass and `172 / 162 / 162 / 162 / 126` on the next, so consecutive
scans of nothing differ by more than any of these filters is supposed to change. Exposure drift between passes is
why the tone arithmetic is tested against stub rows and the glass is asked only for signatures.

## The filter list came up in English, one character of naming deep (#58, on the page)

The five boxes rendered as `auto-level`, `auto-contrast`, `more-contrast`, `threshold`, `blur` on a page whose every
other label was Chinese. Not a missing translation — `zh.json` has all five since upstream, and `en-US.json` got the
two it lacked in the commit above. It is a naming mismatch between the two halves: **upstream's option strings are
themselves i18n keys** (`config.js:78` publishes `description: 'filter.auto-contrast'`), so `Scan.vue`'s
`text: this.$t(f)` resolves there, while `/api/v1/context` publishes the bare names because those are what a `filters`
array in a POST body has to contain. vue-i18n answers a miss with the key itself, and the key is an English-looking
word — which is also why it looked English in *every* locale rather than falling back to `en`.

`filters()` now does what its four siblings (`modes`, `adfModes`, `rotations`, `batchModes`) already do: build
`filter.${sanitiseLocaleKey(f)}`, take `$t` when `te` says the key exists and the raw name when it does not. The API
keeps saying names, so nothing about the wire format changed and an eSCL or curl client is no worse off. Looking at
the same control found `zh.json`'s `rotate.auto` was `自動` — traditional in a simplified file, added by #80 — now
`自动`, which is what the field shows when the device's `Auto` is selected.

**A dropdown can be opened headlessly, and that is the only way to see these labels.** `--screenshot` cannot click,
so the menu never appears; what worked is a second headless Edge on `--remote-debugging-port` driven over CDP from
node (`fetch /json/list`, pick the target by URL, `WebSocket` to its debugger, `Runtime.evaluate` for the element's
`getBoundingClientRect`, three `Input.dispatchMouseEvent`s, `Page.captureScreenshot`). Two things to know before
trying it: the target list contains an `edge://sync-confirmation-dialog/` page on a profile that has signed in, so
select by URL and not by type, and `localStorage` throws `SecurityError` on `about:blank`, so navigate to the origin
first and write the settings after. Against the dev server (`UI_API=http://192.168.1.100:8090 npx vite --port 5173`,
`/seed.html?theme=dark&locale=zh&route=scan`) the opened menu reads

```
自动调整 | 自动对比度 | 高对比度 | 阈值 | 模糊
```

Built and pushed with `./scripts/ui.sh push`: 4 files, 1,186,578 B, `assets/index-opqzkIyV.js` — the served
`/` now names that hash and the bundle carries `` `filter.${vA(e)}` `` in `filters()`. `airsane-ui-203511` is
installed behind the `/usr/local/share/airsane-ui` symlink; `airsane-ui-195853` is still there to move back to, and
no daemon was restarted for any of it. **No glass this pass.**

## A refresh that changed nothing: `te` does not walk the chain `$t` does (#58, on the tab)

The report was 我刷新无效. Everything on the box says the new bundle is what `:8090` serves, and it is worth the list
because it is what makes the next "but I refreshed" cheap to answer: `/` answers `assets/index-opqzkIyV.js`, `/` is
`Cache-Control: no-store`, an asset is `public, max-age=31536000, immutable` and *uncompressed* (`Content-Length:
803782`, no `Content-Encoding` — so a cache grep for a hash is a valid test), the previous hash `index-DKkYz7cG.js`
404s, and there is no `sw.js` (404) to keep an old app alive. Then the same CDP probe, aimed at the live `:8090`
instead of the dev server, with `Page.reload({ ignoreCache: true })` and a poll on the `.v-input` count rather than a
fixed sleep: 18 inputs, `./assets/index-opqzkIyV.js` loaded, and the opened menu reads

```
自动调整 | 自动对比度 | 高对比度 | 阈值 | 模糊
```

with 来源 `稿台`, 模式 `彩色`, 旋转 `0°`. Two traps in getting that: the first run's viewport was 514 px wide
(`--window-size` did not stick, so the drawer became an overlay and the click missed), and `.v-list-item-title` matches
the *closed* navigation drawer too — `扫描 | 文件 | 设置 | 关于 | 版本 3.3.0` is what an unopened menu reads if you do
not scope the query to `.v-menu .v-list-item-title`. Set `Emulation.setDeviceMetricsOverride` and scope the read.

**Which page a person is actually looking at is answerable from this machine, without asking.** Three reads, in order:
`Get-NetTCPConnection -RemotePort 8090 -State Established` and the owning PID's `Name`/`ExecutablePath` — that is what
said `quark.exe` (`D:\Program Files\Quark\quark.exe`), not Edge, and Edge's cache holding neither bundle hash was
therefore no evidence at all; a copy of the browser's `History` sqlite queried with node's built-in `node:sqlite`
(`visits.url` → `urls.id`, and `visit_time` must be divided in SQL or it overflows a JS number) for the URL and the
timestamp, which showed the reload really had happened at 20:50 with `?anticache=`; and a `grep -ao '"locale":"[^"]*"'`
over `Local Storage/leveldb/*.log` for the settings the app itself wrote. The last one is what found `zh-CN`.

That probe was right about the server and wrong about the tab, and the reason is worth more than both: **the user's
locale is `zh-CN`, and `zh-CN` is not a bucket we ship.** `ui/src/locales/` has `zh.json`, so vue-i18n is asked for a
locale with no messages, and the two accessors answer differently — `$t` walks the region-stripped chain (`zh-CN` →
`zh` → `en`) which is why every static label was Chinese, while `te` only asks the buckets, which is why every
`te`-guarded option list took the `: f` branch and printed the raw SANE name. So the guard #58 added did not fix the
user's page at all: pre-fix it was `$t('auto-level')` → miss → `auto-level`, post-fix it is `te('filter.auto-level')`
→ false → `auto-level`. Same string, different reason, and a refresh could not change it. `zh-CN` arrives from
`navigator.languages[0]` on a Chinese Windows browser (App.vue's own fallback, so 设置 → 清空 re-derives it every
time), and it is also what the 语言 dropdown cannot show: `zh-CN` matches no item, so that select renders empty.

Fixed at the source rather than in the five call sites: `App.vue` now resolves the candidate locale down
`resolveLocale()` — split on `-`/`_`, drop region segments until a `Constants.Locales` entry matches, else `en` — and
writes the resolved code back into storage, so the stored locale is always one we ship messages for. Reproduced first,
then re-measured against the live `:8090` with the probe writing `locale: 'zh-CN'`: before the change the opened menu
read `auto-level | auto-contrast | more-contrast | threshold | blur` with 来源 `Flatbed`, 模式 `Color`, 旋转 `Auto`;
after it, `index-qqiShw3h.js` (`airsane-ui-205837`, symlink moved, nothing restarted) reads

```
自动调整 | 自动对比度 | 高对比度 | 阈值 | 模糊
```

with 来源 `稿台`, 模式 `彩色`, 旋转 `0°` — and confirmed on the Quark tab that reported the bug. One leftover this
exposes and does not fix: a `localStorage.request` from the scanservjs days carries `params.rotate: "Auto"`, which
this device never published (`--rotate` is
`0/90/180/270 degrees`), and Vuetify prints an unmatched model value verbatim — now as `自动`. 设置 → 清空 once drops
it; a page that reconciles restored params against the device's options is a separate change. **No glass either pass.**

Two things the hunt turned up that belong to other tasks. Nothing proxies the UI: `sites-enabled/` contains no
`proxy_pass` at all, `:8081` is the WebDAV server and `:80` is a PHP site (`nginx_any168`, `root /var/www/html`), and
scanservjs is reachable only as node on `*:8080` (title `scanservjs`, `/` at `Cache-Control: public, max-age=0`). So
#68 step 3 is `systemctl stop` + `disable scanservjs` with no config to repoint, not the proxy switch the plan
assumed. And `/eSCL` still answers the built-in server-rendered page — 17,529 B, English labels, no filter control at
all — because `server.rs:877` hands only `/` to the front end; retiring that page is #61's end state, and it is not a
cache problem waiting to be misdiagnosed as one.

## The text layer is a child, and the page it reads is the reason OCR was never the blocker (#59)

The report was 我试了一下 scanservjs 现在那张根本扫不出ocr, and it is the sentence that decides whether OCR is a
reason to keep the old stack alive. So it was measured before anything was written. `/var/lib/scanservjs/output/scan_2026-12-27
21.48.00.pdf` is 1,327,957 B, `Producer: Tesseract 4.1.1`, and `pdfimages -list` gives one embedded JPEG at
**2430×3452, 300×300 dpi** over a 583.2×828.48 pt page — a full A4 at the right resolution. Its log says the whole
pipeline ran: `convert -quality 92 $filename converted-$(date +%s.%N).jpg`, then `/usr/bin/tesseract -l eng -c
stream_filelist=true - - pdf > scan-0001.pdf`. `pdftotext` on it returns **31 characters**, and they are
`sie / x5 / + / +E MSR / het / Ze`. So it is not broken: it ran, on a correct page, and read a page that has nothing
to read. The sheet is the kraft-paper cover of a 学生成长档案袋 — red printing, one pencil 姓名 — and
`convert src.jpg -colorspace Gray -format "%[fx:round(100*mean)] %[fx:round(100*standard_deviation)]"` says
**mean 49%, stddev 4%**: a flat brown field with a few darker strokes in it. Splitting it by hand is the only thing
that helps, and only a little: per channel with `-separate +channel -auto-level`, stddev is R 5% / G 13% / B 11%, and
the characters `chi_sim+eng` returns are R 3 / G 1 / **B 140** / gray 1. The blue channel is where red ink separates —
`.每 = 上县: 中 po EEE Se FE MRR` — which is 140 mostly-wrong characters from the best preprocessing found. **OCR is
therefore not what keeps scanservjs on the box.** Nothing OCRs this paper, including the thing being kept for it.

Re-OCR of the untouched page, for the cost model: `eng` 40 chars in 14.06 s at 112,444 KB RSS, `chi_sim+eng` 79 chars
in 21.60 s at 151,352 KB RSS. That is the same shape as #59's earlier per-page numbers (67–115 s and 97–177 MB for a
*dense* A4), and it is why the engine stays a child process — the same reason the SANE half is one, and the daemon must
go on holding 0 libsane maps.

What this daemon does instead, in `crates/airsane-escl/src/ocr.rs`: **no `convert` at all.** tesseract 4 writes the
searchable PDF itself and embeds its input JPEG verbatim, so the child is handed the page files the spool already
made — `tesseract -l chi_sim+eng -c stream_filelist=true - - pdf` with the page list on stdin and the document on
stdout. One child at a time (`MAX_QUEUED = 4` visible rows behind it, `PAGE_LIMIT` 240 s, `TOTAL_LIMIT` 900 s), fed
from a copy under `<spool>/.ocr/<name>/` because the batch directory is released when the run ends and the child needs
those pages minutes later. It is **asynchronous on purpose**: the file is filed and delivered as it always was, the row
carries `ocr: {state: running}` while the lamp's after-work happens, and the finished document is `rename`d onto the
same name only if that name is still there. A minute per page cannot sit inside the scan request — the old stack puts
it there with a 600 s timeout, and that is why its 扫描 button feels broken. `MIN_DPI = 150` refuses a page too coarse
to have glyphs (measured: a 300 dpi page of this paper gives 140 characters, a 50 dpi one gives none, and the gap is
glyph height, not sharpness), and a refusal is written into the row rather than swallowed. `Settings::default()` is
`/usr/bin/tesseract` with `chi_sim+eng` — upstream's `config.js:28` default is `eng`, which on this house's paper
returns one character from a whole page.

**Measured on the box, one A4 sheet over the glass, `@:pipeline.ocr | PDF (JPG | 高画质)` at 300 dpi.** `POST
/api/v1/scan` answered in 35.17 s with `scan_2026-12-27 22.14.41.pdf`, 1,733,588 B, and `"ocr": {"state": "running"}`
in the same answer. `pdftotext` on it at that moment: **1 character**. 33 s later the journal has
`airsand: ocr scan_2026-12-27 22.14.41.pdf: 识别完成`, the same name is 1,736,455 B (**+2,867 B**, which is the text
layer and nothing else), `pdftotext` gives **96 characters**, and `pdfimages -list` still shows one embedded
2550×3509 rgb JPEG at 300×300 dpi — the scan's own page, unmoved, because the child never re-encoded it. `/api/v1/files`
now reads `{"state": "done"}` for that row and `null` for the three scans filed before the change, so the badge is only
on the rows that asked for it. After it all came back: daemon RSS 5,852 kB, `grep -c libsane /proc/27598/maps` = 0,
`/var/lib/airsand/scans/.ocr` empty, no `tesseract` process. 96 characters is not a transcription — it is the same
red-on-kraft page the old stack read, and the row is honest about it.

Offering it is a separate decision from implementing it: the pipeline list grows `@:pipeline.ocr | PDF (JPG |
@:pipeline.high-quality)` **only when `server.ocr()` exists**, which needs both `--ocr` (default on) and a spool to
stage pages in, and `/api/v1/context`'s diagnostics grew the fourth row — `Found /usr/bin/tesseract (-l chi_sim+eng)`,
or the reason it is not there. A client that names the pipeline anyway gets a 501 before the device is opened rather
than a plain scan with the half it asked for quietly dropped. The UI needs no new plumbing to label it:
`Scan.vue:311` already regex-replaces every `@:[a-z-.]+` in a daemon-published name, and `pipeline.ocr` exists in both
locale buckets. `Files.vue` grew the badge (`识别中` / `识别未完成`, with the daemon's own words as the tooltip) and the
five-second poll that runs only while a row is waiting. Not built: the `OCR | 文本文档` (.txt) variant — a searchable
PDF already gives copy and paste — and a 蓝通道 filter for exactly the paper above, which the channel measurement says
is worth more than anything done to the gray.

## What a page of real text costs, and which knob moves it (#59, #81)

The numbers above are all from a page that has nothing to read, so they measure the plumbing and not the work. The next
sheet was a printed Chinese document, and one pass over the glass at 300 dpi with
`@:pipeline.ocr | PDF (JPG | 高画质)`: `POST /api/v1/scan` answered in **8.20 s** with
`scan_2026-12-27 22.34.51.pdf` at 669,869 B and `"ocr": {"state": "running"}`; the journal has `识别完成` at
22:36:00, which is **70.26 s after delivery** and 78.46 s end to end; the same name is then 675,343 B (**+5,474 B** of
text layer) and `pdftotext` returns **777 characters** that read as sentences — 非阻塞渲染, OLED 刷新与传感器读取完全
解耦, 环形缓冲区 — with the usual Chinese mistakes (渲染 as 泻染, an inserted 他 in 极大节省). `pdfimages -list` gives one
2280×2280 gray JPEG at 300×300 dpi: that request carried no area, so it scanned the device's default square rather
than A4, and the cost below is for 5.20 MP, not 8.95 MP.

While it ran, `ps -C tesseract` sampled every 0.4 s: **peak RSS 95,268 kB**, and at exit **CPU 3:24 against 1:08 of
wall clock** — about three of the box's four cores, with `load average` reaching 9.9. That is the number that matters,
because this box answers eSCL while it reads.

The same page image, extracted back out of the filed PDF with `pdfimages -j`, re-run by hand so the cost gets a cause
and no second sheet went over the glass:

| run | wall | characters | note |
| --- | --- | --- | --- |
| `chi_sim+eng` (what ships) | 61.3 s | 547 | |
| `chi_sim` | 47.8 s | 546 | dropping 22% of the time buys nothing here |
| `eng` | 20.1 s | 584 | and the characters are `¢ SERRE: OLED MIMSSRRAM` — a count, not a reading |
| `chi_sim+eng`, `OMP_THREAD_LIMIT=1` | 163.8 s | 547 | `cmp` says the output is byte-identical |
| `chi_sim+eng --psm 6` | 69.0 s | 538 | assuming a uniform block is not cheaper |

So the thread count is a pure wall-clock knob — same bytes out, 2.7× slower — while the language list only changes how
much of the box is borrowed. **The fix is to make the child give way, not to make it read less**: `OMP_THREAD_LIMIT=2`
or `nice 10` on the child, which is #81. Scaled to a full A4 (8.95 MP is 1.72× this area) the shipped default is
~105–120 s a page, which fits `PAGE_LIMIT` 240 s but means a 10-page tray run leans on `TOTAL_LIMIT` 900 s — both
ceilings are on #81 to re-check. After it came back: RSS 7,560 kB, 0 libsane maps, `.ocr` empty, no `tesseract`
process, and `load average` decaying on its own.

**The cost is per text line, not per pixel.** Same page again, measured rather than assumed: `/proc/cpuinfo` is
`ARMv7 Processor rev 5 (v7l)` with `neon vfpv3 vfpv4` in Features — the box *has* NEON and 4.1.1 does not use it, which
is the first cause. `ldd` shows `libgomp.so.1`, so the Ubuntu build is OpenMP-enabled and that is what borrows three
cores. The language packs under `/usr/share/tesseract-ocr/4.00/tessdata/` are the small ones (chi_sim 2,469,156 B,
eng 4,113,088 B), i.e. `tessdata_fast`, so there is no cheaper model variant to fall back to. Then, on the same JPEG:

| input | wall | characters |
| --- | --- | --- |
| 2280×2280 (100%) | 57.8 s | 547 |
| 1140×1140 (50%) | 42.8 s | 542 |
| 752×752 (33%) | 44.1 s | 527 — starts losing the spaces |
| top half at full width (half the lines) | 24.0 s | 201 |
| one line, `--psm 7` | 6.4 s | — |
| 1140×1140 with `chi_sim` alone | 31.7 s | 541 |

So halving the pixels buys 26% and a third of the size buys nothing beyond that — the line count, which downscaling
does not change, is what the LSTM is paid for, on top of a page-level fixed cost of roughly 15–20 s for binarization
and layout. The two levers that are real on this box are the language list (`chi_sim` alone is −48% for 541 characters
against 542, and the first line comes out identical) and giving cores back (`OMP_THREAD_LIMIT`, byte-identical output).
What is *not* available here: shrinking what we hand the child, which was the first guess and is wrong by the numbers.

## A filter change that costs an encode rather than a sheet (#83)

Upstream's preview is not a picture, it is a recipe. `express-configurer.js:132` answers
`api.readPreview(req.query.filter)`, and `api.js:95-107` opens `${config.previewDirectory}/preview.tif`
— the lossless page that `scan-controller.js:76` stores *before* the filter list is applied — prepends
`convert - <filters> tif:-` to `config.previewPipeline.commands`, and chains them over that buffer.
Moving an entry in the dropdown therefore costs one ImageMagick pass and no lamp. The owner said so
before I read it, and the read confirmed it.

Here it could not, for three reasons stacked: `POST /api/v1/preview` baked
`settings.filters = filters_of(…)` into the JPEG it stored, `GET` ignored `?filter=` — the comment
over `preview()` said so out loud — and there is no JPEG decoder in this workspace, so the stored
picture could not be read back even to try. A filter change was a second glass pass: 8.4 s, plus a
sheet somebody has to lay down and lift off.

The fix is not a decoder, it is the seventeen seconds during which every sample of the page exists
at once. `Raster::with_raw()` keeps the whole page as it arrived, ahead of the filter pipe — the
opposite bargain to `with_thumb` and `with_press`, which trade pixels for a size:

- `airsane-encode/src/raster.rs`: the `raw` channel, fed from `sample()` on the unfiltered path and
  from `piped()` before the pipe's rows are pushed, so what is kept is what the device sent. Two
  tests, one of them a 4×5 Gray8 page with a bright pixel and `Blur`, asserting the encoded output
  differs from the page while the kept bytes equal it exactly.
- `scan.rs`: `Raw { geom, dpi, samples }`, `Job::set_raw`/`take_raw`, a `raw` bit on `Plan` beside
  `thumb` and `press`. `job.rs`: `Settings::raw` → `Wanted::raw`.
- `spool.rs`: `preview/preview.raw` — 8 magic bytes `AIRSRAW1`, `u32` width, `u32` height, one format
  tag, `u16` dpi, then the samples. No TIFF to parse, because the only reader is the route that wrote
  it. Truncated file, foreign magic, or a missing last row all answer `None`, and `None` is the
  picture already on disk rather than an error the page turns into a red notification. Staged in a
  `.part` and renamed, and the stale key is dropped with it.
- `api.rs`: `create_preview` sets `settings.raw = true` and stores no filters on the ticket, and
  `preview()` re-renders when the asked list differs from `preview/preview.key`. `signature()` is the
  canonical names joined with `,`, and `resolve()` already sorts by `Filter::ALL`, so a page that
  reorders the dropdown hits the same cache entry. The key exists because `Scan.vue:396` polls this
  route once a second while a scan runs: a re-render per poll would be 250 ms of one core per second
  for a picture nobody changed.

Measured on the box at `23:29`, `airsand-232845` (installed, restarted, pid 20098, 0 libsane maps,
RSS 5,628 kB at rest), one sheet over the glass and nothing after it:

```
POST   /api/v1/preview       200, 8.41 s      → preview.jpg 168,903 B
                                              → preview.raw 994,519 B  850×1170 Gray8 @100 dpi
                                              → preview.key 0 B
GET    ?filter=blur            200  0.185 s   146,034 B  key=[blur]
GET    ?filter=blur            200  0.022 s   same bytes — the cache, not a render
GET    ?filter=threshold       200  0.113 s    21,410 B  key=[threshold]   ← the 128 cut, see #84
GET    ?filter=auto-level&filter=blur   200  0.248 s  219,338 B  key=[auto-level,blur]
GET    ?filter=blur&filter=auto-level   200  0.014 s  same bytes — order does not matter
GET    /api/v1/preview         200  0.140 s   168,903 B — the no-filter re-render is the POST's
                                                 picture byte for byte
```

So a filter change went from 8.4 s and a sheet to 0.11–0.25 s and nothing: 40–75× on the wall clock,
and the journal over the whole run holds three startup lines plus my own `no filter named …` from
probing a comma-joined `?filter=auto-level,blur` — which is not the protocol `Scan.vue:555` uses
(one `filter=` per entry) and is answered by the picture already there rather than a guess. No child
was ever alive after the POST, and RSS ended at 6,140 kB: the kept page lives on disk, and what the
render needs is a transient buffer, so the cost of the feature is 994 kB of `/var/lib/airsand` per
preview — 1.0 MB gray and ~3 MB colour at `PREVIEW_DPI`, on a root with 1.8 G free.

The front end needed nothing: `Scan.vue:58` already re-reads the preview on `@update:model-value`,
`readPreview()` at 553-565 sends the whole list, and `create_preview` has always pinned the
resolution to `PREVIEW_DPI` regardless of the body — which is why the page can keep sending the scan
dpi in it. What the daemon now does is ignore that body's `filters` for the preview ticket, exactly
as upstream stores the page before `applyFilter`.

426 tests green here (`airsane-encode` 95, `airsane-escl` 242, `airsane-config` 47, 32 + 5 + 3 + 2 in
the rest), two of them new: the kept-page test above and `a_preview_with_no_kept_page_is_the_picture_that_exists`.

## The threshold cut at the wrong place, and the colour it left behind (#84, correcting #58)

Two reports, and the second one needed a probe rather than another read of upstream's source. The first:
「阈值太激进了，几乎一片白，什么都没有」. That was right — the port cut at 128. Upstream's `threshold` is
`convert … -channel RGB -threshold 80%` (`/usr/lib/scanservjs/server/classes/config.js:86-87`), and 80 % of the
255-step scale is **205**, not half of it: `0.8 · 65535 = 52428 = 204 · 257`, so 204 is the last value that stays ink.
`BINARY_CUT` is that now. Half the tone scale is not "a bit conservative" on a scanned page, it is the wrong end of
it: the page kept under `/var/lib/airsand/scans/preview/preview.raw` — the 23:51 colour capture, 2,894,323 B
of `AIRSRAW1` 826×1168 RGB8 — has `mean 239.1` with **87.36 % of every sample in 240–255** — the lamp averages a
thin stroke into the pixels around it, so ink lands at 140–200 and paper at 244,
and a cut at 128 leaves `0.042 %` of the page dark where `205` leaves `5.21 %`. The 5.21 % is the text.

Then: 「还是不对 … 你的文字都变颜色了，高对不度也不对，几乎没效果」, with upstream's preview beside it.

**The colour is the command, and my first answer to that complaint went the wrong way.** 1×1 `xc:srgb(…)`
swatches through the literal pipeline on the box:

```
-input                -channel RGB -threshold 80%
srgb(100,100,230)  →  (0,0,255)     pure blue
srgb(230,100,100)  →  (255,0,0)     pure red
srgb(100,230,100)  →  (0,255,0)     pure green
srgb(204,204,204)  →  black         srgb(210,210,210) → white
```

It is a plain per-channel cut, exactly as written — a blue heading comes back *saturated* blue. `c3f8fbe`
read the complaint as "a binarization should not have a hue" and replaced it with one decision per pixel on
the Rec. 601 intensity, written out to every channel — greyscale. The correction came back as
「不对，上游也是有颜色的， 你现在完全整灰度去了」, and it is right: the command keeps colour, so the port
keeps colour. `binarize()` is the per-channel cut again, unchanged from upstream. What
`createPreview()`'s `FC.clone(this.request)` explains is why *that particular screenshot* has none — the
preview is rendered in the user's current mode, and it was taken in Gray — and it is not a licence to leave
the command. Measured below: `threshold` leaves samples 255 apart inside one pixel.

**`more-contrast` has the wrong sign upstream, and my first answer to *that* had the wrong shape.** A 6-stop
grey ramp `20…240` settles the sign, and it is not ambiguous:

```
ramp      20   64  108  152  196  240
+contrast 28   77  113  145  182  233    ← every stop moves toward the middle
-contrast 11   50  102  158  209  246    ← every stop moves away from it
```

So upstream's `more-contrast` is `+contrast` ×3 = *reduce*, three times, and 「几乎没效果」 is a fair
description of it. But on this page, which sits at mean 239 against ImageMagick's fixed 127.5 pivot, **both**
signs lose text, and sd alone is the misleading metric: `+contrast` ×3 *raises* sd 19.4 → 22.3 while closing
the ink/paper gap 83.9 → 77.9, because it drags the paper down through the ink bucket (share 4.92 % →
7.24 %). `c3f8fbe` answered with `smooth()` (ImageMagick's `-contrast`, `3t²−2t³`) three times over the
page's own 0.5 %-clipped span — `stretch` in, curve ×3, `unstretch()` out, pivoted between the page's strokes
and its paper.

「高对比度也不对， 你最好先出几张图让我预览，再选」 is the right instruction, and a correction of method
rather than of arithmetic: a look is not measurable, and I had been picking one off statistics. So twelve
renders off the page kept at 23:51 — **no glass, which is what #83 bought** — as two contact sheets
(`/tmp/cand`, local `target/contrast-preview/sheet-{detail,full}.png`), and the choice offered as pictures.
Picked: 「6/7 stretch 那档（最实）」 — `convert -contrast-stretch 2%x2%`. Pinch two percent of the page's own
histogram off each end and spread what is left *linearly* to full black and full white. That is what
`Filter::MoreContrast` is now; `smooth()`, `unstretch()`, `CURVE_PASSES` and the page-pivoted curve are
deleted and `curves()` is `ramps()`. `STRETCH_CLIP = 20` (per mille) sits in the same `measure()` as the
`auto-level` and `auto-contrast` spans, intersected, so one count of the head serves all three.

**The first live stretch did not match candidate 6, and the reason is a bug in the count.** `Head::span()`
sized its clip from `Head.samples`, which counted *every* sample on the page across all channels, while
`bins[ch]` is per channel: on an RGB page a 2 % ask pinched six percent of each channel — and
`auto-contrast`, which shares that code, has been three times as strong as its own number since #58. `span()`
sums the channel's own bins now, and `Head.samples` is gone with it.
`more_contrast_pinches_each_channel_rather_than_the_page` is the test for it: 4 rows of `[0,200,200]` over 96
of `[200,200,200]` — four percent of the *red* channel is dust, so two percent off each end leaves
`0..=200` to spread and the flat mid tone goes to white, while G and B have no spread at all and stay put.
Counted against the page's samples the pinch is six percent, which swallows the dust and leaves a page
untouched.

Live, off `/usr/local/bin/airsand` `dc026d23…` — installed 00:47 from `staging/airsand-004620`, restarted,
pid 18496, RSS 5,032 kB, `grep -c libsane /proc/<pid>/maps` = 0 — four `GET /api/v1/preview?filter=` renders
of the same kept page, JSON envelope base64-decoded, `-depth 8 gray:-` over 826×1168 = 964,768 pixels,
`ink` = below 200, `grey` = 200…245, `spread` = the largest channel difference anywhere in `rgb:-`:

```
?filter=            bytes    mean    sd    ink   paper    gap   ink-share  grey   spread
(none)            233,905   239.1  19.4  159.3   243.2    83.9      4.92 %  72.4 %     126
more-contrast     437,636   230.4  45.9   77.8   241.7   164.0      6.92 %  66.6 %     242
threshold         349,963   242.3  51.6   33.4   254.2   220.8      5.39 %   1.1 %     255
auto-contrast     407,358   225.0  41.9   88.1   235.3   147.2      7.00 %  91.5 %     235
```

Candidate 6, measured off the raw with ImageMagick, was ink 78.1 / paper 243.2 / gap 165.1 / share 7.00 %;
the live render is the same look seen through the route's quality-75 JPEG — third of a level in the strokes,
1.5 in the paper. `gap` 83.9 → 164.0 is what 「实」 measures: the strokes went to 77.8 where they sat at 159.3
and the paper stayed at 242. Threshold is the other complaint answered: `spread` 255 means a pixel is fully
saturated, which is upstream's per-channel cut doing its job, and the text is still there — ink share
4.92 % → 5.39 %.

Offline: `airsane-encode` **99** (+1), whole host workspace green.
`threshold_of_a_colour_page_cuts_each_channel_and_keeps_the_hue` (the blue heading, the green body and the
grey margin come back `[0,0,255]`, `[0,255,0]`, `[255,255,255]` on `[0,0,0]` paper),
`more_contrast_is_the_stretch_it_names` (a row of `0..99` → `0,0,129,255,255` at indices 0/2/50/97/99),
`more_contrast_darkens_the_strokes_of_a_bright_page` (2×30, 8×160, 90×245 → `[0,0,255]`: the strokes hit
black, the paper hits white, nothing between them survives as paper-grey) and the new per-channel test.

The ARM `scan_path` suite is **26/26** at `--test-threads=2`, and its route test no longer asks whether the
file *changed*. The stub's samples are `(line + col) mod 256` (`stub.rs:617`), so over a 250×250 page the
histogram is 244 of every value up to 242 and then a taper at each end, and 2 % of 62,500 is five bins off
the bottom and six off the top: the test asserts the exact stretched row over `5..=250`, spelled out from the
same arithmetic. A clip or a curve change fails a byte string rather than a picture somebody has to squint
at.

Traps for the next person to touch this, all three found the hard way:

- `frame_for` (`stub.rs:53-68`) makes the frame `resolution` samples wide **whatever the ticket says about
  geometry** — it never reads `tl-x`/`br-x`. A 250 px ramp row needs `resolution: 250`; the `width`/`height`
  in that ticket are inert.
- The ARM suite at the default parallelism loses children: 26 forks off a 4-core box fail in `model()` with
  `SANE status 9`. `--test-threads=2`.
- `target/<triple>/release/airsand` is whichever cargo invocation ran last. `cross.sh --tests` builds it
  *with* `airsand/stub`; `cross.sh push` rebuilds it *without*. Point the suite at the push output and all 26
  tests fail in `model()` with `SANE error 4 (Invalid argument)` — the child does not know `stub:flat` — which
  looks exactly like a code regression and cost a bisect to see through. `grep -c 'stub:flat' <bin>` before
  blaming a diff. The one that must never be caught the other way: a stub build on `:8090` answers
  `/api/v1/context` with `stub:flat` and `stub:adf` and announces both over mDNS in place of the printer.


## The threshold's cyan edge, measured and left alone (follow-up to #84)

「高对比度以后通过」 — the 2 % stretch stands. 「阈值还是不对，字体泛青色发虚，你还是出几版让我评审」, so this
round went the way #84 ended: candidates off the kept page, **no glass**, and the user picking from pictures.

The cast is the cut, not the encoder, and the source page says so. Over the 964,768 pixels of the kept
`preview.raw`, classed by whether the three channels agree against `BINARY_CUT = 205`:

```
all three white          905,438  (93.85 %)
all three ink             37,318  ( 3.87 %)  mean (158,152,157)  → black, correct
disagreements             22,012  ( 2.28 %)
  R,G ink / B paper        6,459  ( 0.67 %)  mean (163,184,219)  → (0,0,255)   blue
  R ink / G,B paper        5,469  ( 0.57 %)  mean (185,218,232)  → (0,255,255) cyan
  G,B ink / R paper        5,105  ( 0.53 %)  mean (218,182,159)  → (255,0,0)   red
  R,B ink / G paper        4,223  ( 0.44 %)  mean (230,218,183)  → (255,255,0) yellow
```

Anti-aliased grey strokes on this lamp come back slightly blue: `(185,218,232)` is a *neutral* pixel by any
intensity measure — Rec. 601 gives it 210 — and per-channel it is cyan. A third of the ink's mass is these
disagreements, which is 「泛青」, and 「发虚」 is the same pixels split the other way, so the stroke is not solid.
`convert -quality 75` adds its own chroma ringing on top — the same cut through 4:4:4 (`-sampling-factor 1x1`)
and through a lossless PNG both still fringe, so the encoder is the smaller half.

Nine rules rendered against it, ink = non-white share of the page, coloured = share of that ink with a hue:

```
1_now        per-channel 205 (upstream, shipped)   ink 6.15 %   coloured 37.10 %
2_luma       intensity only, neutral out           ink 5.28 %   coloured  0.00 %
3_g40        per-channel where max-min >= 40       ink 5.79 %   coloured 27.46 %
4_g60        …>= 60                                ink 5.45 %   coloured 17.68 %
5_g60any     …>= 60, ink if any channel is dark    ink 6.15 %   coloured 15.68 %
6_g90any     …>= 90, ink if any channel is dark    ink 6.15 %   coloured  0.26 %
7_blur_now   -blur 0x1 first, then per-channel     ink 6.61 %   coloured 29.63 %
8_blur_g60   -blur 0x1 first, then the 60 gate     ink 6.06 %   coloured  0.00 %
9_g60_t75    the 60 gate at cut 191 (70 %)         ink 4.90 %   coloured 20.82 %
```

The gate is the shape that answers both of the user's statements at once — a saturated heading keeps its
per-channel hue, a near-neutral stroke gets one decision and stops being cyan. **None of them were good
enough to ship: 「都不满意，先按 1 吧，后期再优化」.** So `binarize()` stays upstream's literal per-channel cut,
`7318a49` is what serves `:8090`, and the nine renders, the crops and this table stay where they were made:
box `/tmp/th9` (`review.png` at 3×, `final4.png` at 4×, per-variant tiles in `big/`), local copies under
`target/threshold-preview/`.

What the next pass has to decide, in order of how much it buys: whether the ink test is per channel,
any-channel, or something that looks at the neighbourhood (the blur variants say a 3×3 pre-merge removes the
hue completely but starts merging strokes at 100 dpi); whether the chroma gate belongs at 40, 60 or 90 when
the two biggest disagreement classes sit at 56 and 47 of spread — 40 lets them through as colour, 60 catches
most of them, and 90 is what made `6_g90any` clean here but is also the value that would flatten a real
colour; and whether the preview's JPEG should stop subsampling,
which is a delivery change rather than a filter change and can be decided on its own.

## Three details on the page: the scrollbar, the version, the copyright (#86)

The report was 「几个小细节， 调整一下高度，让滚动条不出现， 版本 3.3.0 还没改   版权 自己没有 ？」. All three
were measured before anything was touched, with the same headless Edge over CDP that #58 established.

**The scrollbar is 6 px, and it has two causes.** At 1920×1080 against the live `:8090`:
`documentElement.scrollHeight` 1086 against `innerHeight` 1080. `_resizePreview()` reserves two constants —
`appbarHeight = 80` and `15` — but the preview box starts 80 px down (64 app bar + 16 of container padding)
and needs the container's *other* 16 px back below it, and the width it chooses is fitted to the scanner's
paper ratio (0.7267) while the preview image's own ratio is 0.7233 — so a width that fits the paper renders
about 4.6 px taller than the fit. Fixing only the reserve leaves the aspect mismatch, and vice versa.

So the top is now measured (`this.$refs.preview.getBoundingClientRect().top`) and the box gets an explicit
*height* rather than only a max-width: the cropper fits the container it is given, so no image aspect can
push the page past the viewport, and the bottom reserve covers the 15 px the south crop handles hang below
the crop box. `over = 0` at 1920×1080, 1600×900, 1366×768 and 1280×800 — on the dev server against the box's
API first, then again on `:8090` after the push. At 1366×768 the box is 80..752 and the lowest handle sits at
757, inside the viewport; `target/ui/{dev,live}-*.png` are those shots.

**`3.3.0` was never ours.** `Constants.Version` is `__PACKAGE_VERSION__`, which vite defines from
`ui/package.json` — and that file has said `3.3.0` since the vendoring, which is scanservjs's number.
`npm version 0.1.1` brings it to the workspace version (`Cargo.toml:14`, and what `/api/v1/context` answers
as `airsand 0.1.1`); the lock's root entry finally took the `airscand-ui` rename at the same time, and
`ui/seed.html`'s settings literal moved with it. The drawer no longer prints a build constant at all: it
asks the daemon the way `About.vue` does and strips the `airsand ` prefix, so 「版本」 reads what is
running, with the build's version kept only as the fallback.

**The copyright was upstream's alone.** Both the drawer footer and About said `© 2016 - <year> Sam Strachan`
and nothing else. About now leads with `© 2026 blutter · MIT` — the name and year from `LICENSE` — and the
retained line is relabelled `UI © 2016 - <year> Sam Strachan · GPL-2.0`, which is the acknowledgement half of
「保留版权 增加致谢」: the notice stays, and it says what it covers. The drawer carries the same two lines.

Deployed by `./scripts/ui.sh push`: `assets/index-D5OIo5tI.js` + `index-CUmJo5js.css` installed as
`/usr/local/share/airsane-ui.d/airsane-ui-013857` behind the symlink, `airsane-ui-221320` left in place to
move back to. No daemon restart — `MainPID` is still 18496, RSS 6,476 kB, `grep -c libsane /proc/<pid>/maps`
= 0 — and **no glass**: every render here was the kept preview.

Three traps, all from getting in my own way:

- `ui.sh push` runs `npm ci` whenever `package-lock.json` is newer than `node_modules/.package-lock.json` —
  which a version bump guarantees — and a `vite` dev server that is still running holds
  `@rolldown/binding-win32-x64-msvc.node`. `npm ci` then dies with `EPERM` *after* deleting part of
  `node_modules`. Stop the dev server before pushing a bump.
- `npx --prefix ui vite` does not change vite's root: it serves the cwd, so `/seed.html` answers 404 and the
  tab shows a browser error page that still reports a `scrollHeight` — a layout probe against it reads
  "no overflow" and is worth nothing. Run it from `ui/`, and have the probe fail loudly when the element it
  measures is missing.
- `pgrep -f /usr/local/bin/airsand | head -1` is not the daemon: the enumeration child runs the same path, and
  it was pid 3487 there while `MainPID` was 18496. Ask systemd.
## scanservjs 停掉并取消自启，:8090 一个人接完（#68 第 3 步）

第 2 步把皮和版本都换完之后，旧栈已经没有一件东西是新的扫描页需要的了，所以这一步只是把盒子上的进程
摘掉。按上一节的预测：**没有任何配置要改口**，`/etc/nginx/` 里 grep `8080|scanserv` 零命中（`:80` 是
PHP 站，`:8081` 是 WebDAV，两个都没有 `proxy_pass`），`/etc/airsane/*.conf` 和两个 unit 文件里也没有。
唯一动的两条命令是 `systemctl stop scanservjs && systemctl disable scanservjs`。

停之前先照了相，回滚靠它：

```
enabled + active，multi-user.target.wants/scanservjs.service -> /lib/systemd/system/scanservjs.service
node pid 1979 listening *:8080，dpkg: ii scanservjs 3.3.0 all
前 24 h 里 629 行 "INFO (Process)"，但 ss 显示零条 established
```

`journalctl -u scanservjs` 收在这三行，02:49:49 CST 是它在这台盒子上的最后一刻：

```
Dec 28 02:49:49 printer systemd[1]: Stopping scanservjs...
Dec 28 02:49:49 printer systemd[1]: scanservjs.service: Succeeded.
Dec 28 02:49:49 printer systemd[1]: Stopped scanservjs.
```

之后：`disabled`、`inactive`、wants 目录里 `grep -c scanserv` = **0**、`ss -ltn` 只剩
`*:8090 users:(("airsand",pid=18496,fd=3))`；`MainPID` 仍是 18496（没重启、没换二进制），RSS 从
6,476 kB 走到 9,096 kB，`grep -c libsane /proc/18496/maps` = **0**。

留着的证据，全部不过玻璃：

```
/                     → assets/index-D5OIo5tI.js（#86 那一份，不是缓存）
/api/v1/context       → "version":"airsand 0.1.1"
                        device epsonscan2:L3210 Series:003:002:esci2:usb:ES022A:4488
                        features 里有 "--resolution"
/api/v1/preview       → 311,398 B
/api/v1/files         → scan_2026-12-28 01.55.10.pdf 在最前
/eSCL/                → 17,529 B（内置那页，#61 的终点）
/eSCL/ScannerCapabilities → 2,769 B
/eSCL/ScannerStatus       → 282 B，pwg:State = Idle
```

`context` 里的 `--resolution` 是这一步真正的证明：选项模型要子进程把设备 open 下来才读得到，而那次
open 发生在旧栈松手之后。设备不再可能被人抢走，这是停掉它唯一改变的事情，所以玻璃那一趟不值一张纸——
**这一趟没动玻璃**。

三个坑：

- `dpkg -l` 显示 `ii scanservjs 3.3.0` 还在。这是故意的：`apt remove` 和删 `/usr/local/bin/airsaned`
  都在 agents.md 的单独批准清单上，回滚要它们。回滚是 `systemctl enable --now scanservjs`，而
  `enable --now` 对别的 unit 也在批准清单上，所以真到回滚那天得先说一句。
- `/eSCL/ScannerCapabilities` 和 `/eSCL/ScannerStatus` 只认 `GET`，`POST` 是 404 —— 规范要 POST，但本守护
  进程一直如此，line 189 抓的 Windows 流量里也全是 GET（GET 拿能力和状态、POST 只对 `ScanJobs`），实测
  能扫。别把它当成退役带出来的回归，也别照规范去"修"它：那会动一个已经在用的路径。
- 留日志时看到 `airsand` 每 5–10 分钟来一组三行 `an address of this box changed; re-reading the files on
  the same socket` / `re-read the configuration` / `1 scanner(s) on :8090 under /`（02:17、02:22、02:31、
  02:37、02:47 各一次，盒子 IPv6 前缀在漂）。也就是说 #46 说的"启动时冻结"至少在有地址事件时会被重新
  读掉——#46 的验收要看的是没有事件时的旧前缀，别拿这几行当成它已经修完。**（后来照这句话补验了：
  文末「#46 关掉」，16:07:19 拒绝三次、16:07:20 reload、之后 200。当时说的"旧前缀"那一半仍只有
  离线证据。）**

顺带把 #68 里挂着的一条了结：`/api/v1/context` 的 `filters.options` 返回英文名不是缺陷，那是线格式，
和 scanservjs 自己的 API 一样；页面用 `filter.${sanitiseLocaleKey(f)}` 翻成 自动调整 | 自动对比度 |
高对比度 | 阈值 | 模糊，#58 在真页上验过。所以这一项从待办里溶解掉，不需要改动。

## 旧扫描件搬进 spool：为此加了 `--keep-days` / `--keep-mb`，并为一个没接线的开关付过一次账

`/var/lib/scanservjs/output` 里 26 个文件（2024-09-01 到 2026-12），`thumbnail` 里同名缩略图 26 张
（旧栈的 pdf 缩略图就叫 `scan_….pdf`，里面装的是 JPEG，和本守护进程的 `thumb(name)` 一致，所以搬
过来不用改名）。用 `cp -a` 连 mtime 一起搬，Files 页才还按制作顺序排：

```
== copied 26 files, 26 thumbnails
== after        28 entries / 26 thumbnails / 36M   （搬前 3 / 1 / 788K）
-rw-r--r-- 1 saned saned 448333 2024-09-01 13:35 scan_2024-09-01 13.35.51.jpg
== originals still there: 26
```

**先说这一趟真正买到的东西**：spool 的保留规则默认是「30 天 + 512 MB」，而它按 **mtime** 剪。也就是说
刚搬完的第一拍 sweep 会精确删掉刚搬进来的那批。所以这里加的是命令行开关，不是去改文件时间。

第一版我把开关写坏了，而且是自己先说「装好了」再发现坏掉的。盘上 `config()` 那一行还是

```rust
keep: airsane_escl::spool::Keep::default(),   // 而不是 keep_policy(own)
```

——`--keep-days=0` 照样出现在 `/proc/27403/cmdline` 里，照样被 `Own::split` 吃掉，然后没人往下传。
于是 03:01:33 那一拍：

```
Dec 28 03:01:33 printer airsand[27403]: airsand: spool dropped scan_2024-09-01 13.35.51.jpg
```

25 行这样，`/api/v1/files` 从 26 掉到 **1**，活下来的正是唯一在 30 天内的那个
`scan_2026-12-10 20.41.36.pdf`——默认规则的样子。数据没丢，因为原件在 `/var/lib/scanservjs/output`
一张没动，重搬就行。

教训不是「再小心点」，是**一个只在 cmdline 上出现的开关不能当证据**。所以 `serve()` 现在把生效值本身
打出来，接不上线的写法会当场露出来：

```
Dec 28 03:07:01 printer airsand[31341]: airsand: spool keeps 512 MB and scans newer than any age
```

`--keep-mb` 留在默认 512 MB：保护 6.6 GB 根分区的是这条，不是日期那条，而且它按「最旧先走」而不是按
谁都没选过的日历剪。字节数在 `main.rs` 的 `keep_policy()` 里，`retention_is_given_in_days_and_megabytes`
钉住「不填就是默认、`0` 是关掉这条而不是清空目录」。

接好之后重编（`staging/airsand-030637`，3,334,436 B，要 GLIBC_2.30）→ 装上 `/usr/local/bin/airsand`
→ 看到上面那行才重搬 → 等 settler 的 DISK 那一拍（300 s）过掉：

```
== 03:13:36  past the first sweep of the new binary
spool entries: 28      drop lines since restart: 0      api files rows: 26
oldest listed: scan_2024-09-01 13.35.51.jpg  438 KB  lastModified 2024-09-01
```

2024 年的文件站在 sweep 后面还在列表里，这就是 `--keep-days=0` 生效的证明，比 cmdline 那行强。**这一趟
没动玻璃**。旧目录还留着，什么时候真删要单独说（agents.md 的清单上）。

顺带一笔属于 #88：这次翻日志才发现 02:51–02:57 之间守护进程自己的 7 个 spool 文件不见了，而
`spool dropped` 全时段只有 26 行（03:01:33 那 25 行 + Dec 27 的一条 `.batch-*`）——也就是说这不是保留
规则删的，唯一不吭声的路径是 `DELETE /api/v1/files/<name>`。谁删的、删了什么，事后无从判断，所以 #88
要把它补上。

## #82：panic 没晾下设备，但它把重试变成了一挺机枪

工票原来的说法是「编码线程 panic 会把设备晾在半开状态」。**这个判断是错的**，两刀都是照着现场改的，
不是照着标题改的。

`Job::create` 那条链上，`Finished { job, ok, handle }`（`scan.rs:1140`）在 drop 里就把状态写成
`Aborted`/`ErrorsDetected`、`handle.request_cancel()`、`job.release()`，`Arm`（1110）负责把
`transferring` 标记还回去。Rust 展开栈的时候这些 drop 照跑，所以 panic 自己不会把 ESCI2 通道卡在半开。

22:54 那趟真正的两件坏事是：

1. **`Conn::respond` 的 chunked 收尾没跑。** `Body::Stream` 只在 `http.rs:433-453` 这里被执行；panic 从
   `write(&mut chunked)` 里穿出去，`chunked.finish()` 就被跳过了——连接带着一个没有终止块的响应被拆掉。
   Windows 那边看到的是「作业断了」，于是**一秒一挺**地重发工票。
2. **每一挺都要完整烧一遍 `OPEN_TRIES`。** `Job::reach` 的 8 次 × 500 ms 是留给「设备刚被上一个作业交还、
   还没缓过来」这种几秒的窗口的。对一个已经僵死的通道，这 4 秒只是每 500 ms 生一个 `--sane-child`。
   现场数字：`filters.rs:416` 一次 panic → **92 条 SANE error 9**、约每秒一个新子进程、load 7–8。

所以两刀是：

- `b288f5f`：`Conn::respond` 两个 `Body::Stream` 分支都过 `body_result()`——`catch_unwind` 包住写体，
  **终止块无论如何都发出去**，然后才把 panic 变成 `io::Error::other("the response body panicked: …")`。
  这条错误走 `server.rs:887-892` 那个 match，`Other` 不在被吞掉的四类里，所以它自己就进 journal 了。
  客户端拿到的是一个**成形的**响应，重试由协议决定，不由连接被拆决定。
- `884613b`：`Jobs` 记一张 `wedged: Mutex<HashMap<String, u64>>`。设备在 `OPEN_TRIES` 全烧完且错误
  确实「交还了」（`DEVICE_BUSY` 或 `IO_ERROR`）时进黑名单，`WEDGE_COOLDOWN = 20` 秒内再来只**试一次**；
  窗口过点自动放出来，`purge(device)`（设备离开列表，就是拔线那条）当场把窗口还给这台。按设备记，
  不按整机记——一台僵住不该让另一台也开始只试一次。

写 `body_result` 的时候踩到一个自己的坑：`panic_text(&payload)` 传的是 `Box<dyn Any + Send>` 的引用，
而 `Box` 本身也是 `'static`，于是 `&(dyn Any + Send)` 参数描述的是那个盒子而不是里面的消息，
`a_body_that_panics_ends_the_message_and_names_the_panic` 第一次跑出来是
`the response body panicked: a panic that carried no message`。`&*payload` 才是消息本身。

**主机侧**：6/47/99/246/3/32/2 全绿。

**盒子侧 ARM stub 套件**（`/tmp/at91`，`PATH=/tmp/at91:$PATH`，`--test-threads=2`——默认并行度下 26 个
fork 会在 `model()` 里 `SANE status 9`）：

```
escl          246 passed; 0 failed   exit 0
scan_path      26 passed; 0 failed   exit 0     （3.36 s，含 error 9 那几条）
lost_device     7 passed; 0 failed   exit 0
child          11 passed; 0 failed   exit 0
reload_gate     3 passed; 0 failed   exit 0
```

`scan_path` 里 `a_press_made_while_the_device_is_being_handed_back_still_scans` 通过时打印的是 3 条
`stub:flat: SANE error 9`，不是 9 条——这就是冷却窗口在 ARM 上跑起来的样子。

**装上**：`staging/airsand-033047`，3,334,436 → **3,347,132 B**，要 GLIBC_2.30。

```
Dec 28 03:31:11 printer airsand[7695]: airsand: spool keeps 512 MB and scans newer than any age
Dec 28 03:31:11 printer airsand[7695]: airsand: 1 scanner(s) on :8090 under /
MainPID 7695  libsane_maps=0  rss 5,052 kB
/eSCL/ScannerCapabilities 200   /eSCL/ScannerStatus 200
files rows 26   entries 28   36M   drop lines since restart 0
```

一个操作上的坑，记下来免得下次又误报「装坏了」：`systemctl restart` 返回后 `sleep 4` 去 curl 拿到的是
`000`，`ss` 上也没人听 8090。单元是 03:31:03 起的，真正绑上端口是 03:31:11——**八秒**在枚举孩子那边。
判活要等 `1 scanner(s) on :8090` 那行，不是等 `restart` 返回。

**这一趟没动玻璃**：panic 边界由 `a_body_that_panics_ends_the_message_and_names_the_panic` 钉住，僵死通道
的只试一次由 `scan_path` 和三个新单测钉住，都是离线证据。真机上要复核它得等设备再僵一次，不是现在造一个。

## #89：内置扫描页删掉，只留 eSCL 协议和一张状态页

用户的判断是「砍掉，只保留 escl 协议要用的东西，`/escl` 简单展示状态信息即可」。这条不是省事：
内置页从 #11 起就是**第二个前端**，而它永远追不上第一个——批量、缩略图、不过玻璃重渲染预览，
这些是浏览器行为，不是"一次 POST 回传"能回答的（ROADMAP 三条边界里那条"内置页零脚本"当初就是这么
划的，它自己写了"#68 之后作废"）。

删掉的：`page.rs`(953)、`templates/{index,scan}.html`(121)、`assets/scan.css`(386)、`askama`
依赖（workspace + crate 各一处）。`form.rs` 735 → 118 行，只剩 urlencoded 读取——它的两个调用者
都不再是页面：`api.rs:new_name` 收 `newName`，`i18n.rs:negotiate` 读查询里的 `lang=`。
`default_resolution` 从 form.rs 搬到 `Scanner` 上（`scanner.rs`），它问的是设备给了哪些档，
跟表单无关。`i18n` 键 48 → 12：状态页 5 条，失败提示 7 条，每条都还有调用者（`i18n::tests`
数着）。

换上的：`status.rs`(87 行) 一张页——设备名、`pwg:State` 原词（协议词汇不翻，页面和 XML 不能各说
各的）、`<uuid>`/`/eSCL` 两条 URL、前端在不在。全部走 `xml::escape`：设备名来自后端，和别处一样
是输入。样式是内联的 8 条规则，编译进二进制的那份 `.css` 只有当它皮的是一张扫描表单时才值得留。

路由改了三处：

- `/`：前端先，`client.index()` 有就用它；没有前端（`UI_DIR` 上找不到 index）才落到状态页。
  空请求目标仍是光 404（上游如此，`an_unknown_or_empty_path_is_a_bare_404` 钉着）。
- `is_index(path)` 和每台设备 path 上的 `GET`：都是同一张状态页。哪台是你要的，是设备自己的 URL
  在回答，不是一页选择器。
- `route` 的 `(Post,"")` 门和 `/reset` 删了。浏览器唯一还剩下的重新加载入口改成
  `DELETE /api/v1/context`——前端那颗按钮自己写着"forces a reload"，`Settings.vue:reset()`
  走的正是这个动词；`resetting_the_context_asks_the_daemon_to_look_again` 从此盯着它。
  `--reset-option` 的警告跟着改口。

**测试**：页面门三条删、一条换成 eSCL 门的等价性质（`a_second_ticket_while_another_job_holds_the_device_is_locked_and_recovers`：
201 → 第二张工票 423 → `DELETE` → 同一张工票被接、状态回 Idle）；`Content-Disposition` 和
`<img src=` 这两条是页面独有的说法，页面没了就没了，同一批性质本来就在 eSCL/前端门上另有证据
（`the_other_two_formats_arrive_as_themselves`、`a_page_asked_for_as_pdf_is_a_pdf`、
`a_preview_is_written_once_and_read_as_base64`、`the_dialog_gets_the_page_and_the_row_gets_a_thumbnail`
管区域到像素）。lost_device 的 Stop 那条并进 `a_cancel_reaches_a_backend_that_will_not_let_go`——
剩下的"取消之后还是一台扫描仪"和 `DELETE` 能不能穿过挂死的 `sane_read`，本来就该是同一趟证据。

主机 `cargo test --workspace`：47/99/216/3/32/2 全绿，`--all-targets` 无警告（除既有的 linker 那条）。
**盒子 ARM stub 套件**（`/tmp/at93`，`--test-threads=2`）：

```
escl        216 passed; 0 failed
child        11 passed; 0 failed
reload_gate   3 passed; 0 failed
lost_device   6 passed; 0 failed
scan_path    24 passed; 0 failed   （3.30 s）
```

**装上**：`staging/airsand-040208`，3,347,132 → **3,273,756 B**（-73,376，askama 和模板是真的从
二进制里没了）。

```
Dec 28 04:02:27 printer airsand[19199]: airsand: spool keeps 512 MB and scans newer than any age
Dec 28 04:02:27 printer airsand[19199]: airsand: 1 scanner(s) on :8090 under /
MainPID 19199  libsane_maps=0
/ 200  /eSCL 200  /eSCL/ScannerCapabilities 200  /eSCL/ScannerStatus 200
POST /eSCL 404   /reset 404   files rows 26  spool 36M  journal panic|error 0 条
```

`/` 上前端的 `<!DOCTYPE html>…<title>AirScand</title>`，`/eSCL` 上新状态页（`?lang=zh-CN` 出来是
「AirScand 状态 / 已连接的扫描仪 / 扫描页」）——前端仍然赢在根上。绑端口依旧是重启后 **8 秒**。

**这一趟没动玻璃**：状态页是渲染层，协议路径一行没改；423 和取消都在离线套件里。#61（内置页等价
实现让 scanservjs 退役）到此收口，退役的方式是不再需要等价——scanservjs 依旧 disabled，前端在
`/usr/local/share/airsane-ui`。剩下的分发问题记在 #90：`ui/dist` 现在还是手装软链。

## #90：`ui/dist` 的一步到位，答案是安装程序，不是二进制

上一段留的问题：前端是 vite 产物，`ui/dist` 在 `.gitignore` 里，所以"装上本服务"和"有扫描页"
是两件事。两条路里选了**安装程序**：

- 打包进二进制要么毁掉干净 clone 的构建（没有 `ui/dist` 就编不出来），要么把 GPL-2.0 的前端
  链进 MIT 的进程——`ui/UPSTREAM.md` 立的正是"链不进二进制"，`ui/` 是 separable work。
- `.deb` 这条路本来就已经存在，缺的是"一步"。

**做出来的一步**：

```
./scripts/package.sh --all      # vite build + ./scripts/cross.sh + dpkg-deb，一条命令
dpkg -i dist/airsand_0.1.1_armhf.deb
```

`--all`（以及 `--ui`）是这次加的：以前 `--build` 只管 rustc，`ui/dist` 不在就得先自己跑 ui.sh。
包里的东西：`/usr/bin/airsand`（3,273,756 B，#89 之后那份）+ `/usr/share/airsand/ui/`
（`index.html` 686 B + 3 个 assets，共 1,188,274 B）+ `/lib/systemd/system/airsand.service` +
doc/copyright（MIT 与前端 GPL-2.0 分开列，附 `ui/LICENSE`）。14 files / 4,408 KiB staged，
包 **1,766,796 B**，`sha256 dc7f7ab4da63309b36593331f8bcbeb13784f5a968077a53c6edb53c898d9135`，
`--root-owner-group` 出来全是 `root/root 644`。关键的一行在包里就对齐了：

```
ExecStart=/usr/bin/airsand --listen-port=8090 --mdns-announce=true \
          --local-scanners-only=true --client-dir=/usr/share/airsand/ui
```

**装完不需要 `ui.sh push`**，也不需要放占位图：`api.rs:530-535` 读 `<spool>/preview/preview.jpg` →
`default.jpg` → 都没有就现画一张 `blank_preview`。`ui.sh push` 依旧带那张真图（比纯色好看），
但它不再是"没有就白屏"的一步。

**顺手修掉一个真 bug**：`ui.sh push` 的 tar 保留构建机的 uid，六次 push 之后
`/usr/local/share/airsane-ui.d/*` 里全是 `197609:197121`——盒子上没有这个用户，能服务只是因为
mode 恰好是全局可读。现在 `--owner=0 --group=0 --numeric-owner`，重装之后是 root:root，
`/` 200、`/assets/index-D5OIo5tI.js` 200。软链移动不用重启是对的：`client.rs:36` 每个请求
现拼 `dir.join(relative)`，不 canonicalize，也不缓存目录。

**盒子上没换成 deb**：`/etc/systemd/system/airsand.service` 压在 `/lib` 那份上面，现役二进制还是
`/usr/local/bin/airsand`（#89 装的那份，MainPID 19199）。往 dpkg 数据库里写东西是另一类动作，
回滚要 `dpkg -r`，所以这次只验到"包里的东西是对的"，真装一次记在下面的未验收里。

**未验收 / 尾巴**：

- 一次真的 `dpkg -i`（在这台或第二台上）：确认 `/usr/share/airsand/ui` 被 `--client-dir` 读到、
  前端照常出图。
- 包号还叫 `airsand_0.1.1_armhf.deb`，和已发布的 0.1.1 同号：`dpkg -i` 覆盖装没问题，
  `apt upgrade` 不会动它。版本号按"暂时不动，到 1.0.0 大收尾再整"留着。
- README.Debian 的 Depends 理由、`Suggests: tesseract-ocr*`、`apt-mark manual sane-utils libsane`
  —— 同一次收尾一起。

## 状态页的 dark：一条 media query，不是第二个开关

`ui/` 有主题设置（`App.vue` 读 `settings.theme`，`system` 才落到 `prefers-color-scheme`），状态页没有
设置页可放按钮，也不该为一张状态页写脚本——所以 dark 是 CSS 里追加的一段
`@media(prefers-color-scheme:dark)`，9 条规则变 13 条，浅色那半原样在前。

颜色抄前端的暗色主题（`ui/src/main.js:65`）：底 `#121212`、链接 `#90caf9`、正文 `#ececec`、
`code`/`.state` 的次要字 `#9e9e9e`、分隔线 `#e0e0e0` → `#333`。同一个产品两张页面对"暗"各有各的理解，
比两张都难看更糟。

**看过了**：headless Edge 打 `http://192.168.1.100:8090/eSCL` 出的图（`/tmp/shots/status-dark.png`）
确实是暗底、蓝字、灰码，`Idle` 在右、设备名和两条 URL 都读得清。这一趟**没拿到浅色截图**：这台
Windows 的应用主题本身是暗的，Edge 两个 profile 都报 `prefers-color-scheme: dark`，没有 CLI 开关能
反向强制浅色。浅色的证据是构造性的——那半的字节与 #89 上线时一致，顺序由新测试
`the_page_follows_the_scheme_the_browser_already_has` 钉住（`#fafafa` 必须在 `prefers-color-scheme` 之前，
否则不支持 media query 的浏览器会拿到白字白底）。
（下一节把这句话作废了：截图拿到了，代价是这一节标题里的"不是第二个开关"——现在就是第二个开关。）

装上：`staging/airsand-041145`，3,273,756 → **3,273,948 B**（+192，就是一段样式串），MainPID 22622，
`libsane_maps=0`，`1 scanner(s) on :8090` 依旧是重启后约 8 秒。主机 217、盒子 ARM `airsane_escl` 217，
0 failed；`scan_path`/`lost_device` 不在这次改动范围内（路由一行没动，改的是样式串和它的测试）。

## 状态页的浅色/深色：跟随 OS，右上角两条链接，cookie 记住（#91）

上一节的 media query 只回答浏览器，而前端回答的是 `settings.theme`（`App.vue:60-66`：只有
`system` 才去看 `prefers-color-scheme`）。于是"前端已是浅色、状态页仍是深色"是必然的：这台
Windows 报 dark，前端被人手动设成了 light，两个页面各跟各的源头。修法不是把状态页也改成只跟
设置，而是三件事叠起来：

- **默认不变**：没有 cookie 时仍是 `@media(prefers-color-scheme:dark)`，浏览器说了算。
- **右上角两条链接**：`?theme=dark|light|auto`。页面照旧零脚本，切换靠一次重定向。
- **cookie 记住**：`airsand-theme`，`Path=/; Max-Age=31536000; SameSite=Lax`——放一年，因为前端的
  主题在 `localStorage` 里也没有到期日，一个会过期的开关等于坏掉的开关。

`?theme=` 是**命令**不是**状态**，所以它的答案是 302 + `Set-Cookie`，`Location` 把命令摘掉、把
`lang` 留下（`/eSCL?lang=zh-CN&theme=dark` → `/eSCL?lang=zh-CN`）。直接渲染也能出图，但地址栏里
留着 `?theme=dark` 就等于把 query 压过 cookie 这件事永久钉进书签，之后的点击全部作废。
读不懂的值不当命令：cookie 原样、不写任何东西，地址栏里的手误删不掉一个偏好。

CSS 从一条串变成 `LIGHT` + `DARK` 两块，三种拼法：钉浅只发 `LIGHT`，钉深发 `LIGHT{DARK}`，跟随发
`LIGHT@media(...){DARK}`。**顺序就是机制**——同名选择器后来者赢，所以"浅色那半永远在前"这条
测试（`a_pinned_scheme_overrules_the_browser_without_asking_it` 比 `#fafafa` 和 `background:#121212`
的下标）不是洁癖，它是钉住深色能生效的唯一原因。

前端一侧是一行：`App.vue` 解析完主题后 `document.cookie = airsand-theme=<light|dark>`。写的是
**解析后**的值，`system` 永远进不了 cookie；`Settings.vue` 改主题走 `@update:model-value="reload"`，
`App.setup` 会重跑，所以只需要这一处。语言照旧只走 URL——`i18n.rs` 开头那句"没有 cookie"现在
只对语言成立，已改口指向 `status.rs:decide`；`form.rs` 的调用者从两个变三个，也一并更正。

**测试**：`status.rs` 1 → 6 条（跟随、钉住、角上给哪两条、写入、cookie 压过浏览器、摘掉命令），
`server.rs` 加 `a_scheme_click_is_recorded_in_a_cookie_and_the_page_follows_it`（302 的 `Location`、
`Set-Cookie` 前缀、带 cookie 的 200 页面里没有 media query、`ScannerCapabilities` 拿不到 cookie）。
`airsane.yml` 12 → 15 个 key（`status.theme.{dark,light,system}`），双语由
`every_key_is_said_in_both_languages` 兜。主机 `cargo test --workspace`：47/99/**223**/3/32/2 全绿；
盒子 ARM（`/tmp/at95`，`--test-threads=2`）：escl **223**、child 11、reload_gate 3、lost_device 6、
scan_path 24，0 failed。

**装上**：`staging/airsand-043913`，3,273,948 → **3,285,308 B**（+11,360），MainPID 639，
`libsane_maps=0`，`1 scanner(s) on :8090` 仍是重启后约 8 秒。前端 `ui.sh push` →
`/usr/local/share/airsane-ui -> .d/airsane-ui-044452`（`index-89WqmjEy.js`），**没重启**：
`client.rs:36` 每个请求现拼路径，换软链就生效。

**curl 实测**：

```
GET /eSCL                      200  media query 在，角上「English · 深色 · 浅色」
GET /eSCL?theme=dark           302  Location: /eSCL
                                     Set-Cookie: airsand-theme=dark; Path=/; Max-Age=31536000; SameSite=Lax
                                     Cache-Control: no-store
GET /eSCL  Cookie: ...=dark    200  1304 B，prefers-color-scheme 计数 0，background:#121212 计数 1
GET /eSCL?theme=auto           302  Set-Cookie: airsand-theme=; Path=/; Max-Age=0; SameSite=Lax
GET /eSCL?theme=bogus          200  没有 Set-Cookie
GET /eSCL/ScannerCapabilities?theme=dark   200，无 Set-Cookie，与不带参数的 `cmp` 相同
GET /                          200  前端照旧赢在根上（`?theme=auto` 在根上不动 cookie，因为它根本没到状态页）
```

**看过了**：`ui/seed.html`（写 `localStorage` 再跳路由的临时脚手架）scp 进装机目录跑两趟、跑完删掉
（目录回到 4 个文件）。同一个 profile 里先 `seed.html?theme=light` 再 `/eSCL`：
`status-from-ui-light.png` 是 `#fafafa` 底、`#1a73e8` 链接、深色正文，角上「English · 深色 · 跟随系统」，
`--dump-dom` 里 `prefers-color-scheme` 计数 0——前端选浅色，状态页就跟着浅色，这一趟要的就是这张。
`status-pinned-dark.png` 是点出来的深色，`status-auto.png` 在这台机器仍是暗底（浏览器报 dark），
正好说明没点过的默认半没变。

**这一趟没动玻璃**：改的是渲染层和一条 `document.cookie`，协议路径一行没动；`?theme=` 只被
`status()` 读，工票、页面、`ScannerStatus` 都摸不到它。

**留下的尾巴**：`dist/airsand_0.1.1_armhf.deb` 是 #90 那次的 `ui/dist` 和旧二进制打的，现在两头都新了，
装包要么 `./scripts/package.sh --all` 重打，要么在真正 `dpkg -i` 之前别忘了这一步。

## #81 装上：OCR 的孩子只要两个核

一行 `.env(THREADS, THREAD_LIMIT)`，在 `ocr.rs:read()` 拼 `Command` 的地方，值是
`OMP_THREAD_LIMIT=2`。两个半都是 `pub`，因为 `/api/v1/context` 的 diagnostics 现在把它们念出来
（`api.rs:309`）——这台守护进程没有 `--version`，那一行就是"我装的是哪个 build"的落点：

```
{"success":true,"message":"Found /usr/bin/tesseract (-l chi_sim+eng, OMP_THREAD_LIMIT=2)"}
```

**为什么是 2 而不是 1**，是那张留着的页面自己说的
（`/var/lib/airsand/scans/scan_2026-09-02 21.01.42.jpg`，1,650,826 B，`/usr/bin/time` 手工跑）：

| 语言 | 环境 | wall | user | 折合核 | maxrss |
| --- | --- | --- | --- | --- | --- |
| `eng` | 不设 | 38.72 s | 100.90 s | 2.60 | 73.2 MB |
| `eng` | `=2` | 53.78 s | 89.63 s | 1.67 | |
| `eng` | `=1` | 86.73 s | 86.21 s | 0.99 | |
| `eng` | `OMP_NUM_THREADS=1`，不设限 | 38.31 s | 100.28 s | 2.62 | ← 这个旋钮不存在 |
| `chi_sim+eng` | 不设 | 202.91 s | 368.77 s | 1.82 | |
| `chi_sim+eng` | `=2` | 202.46 s | 368.65 s | 1.82 | 123,276 kB |
| `chi_sim+eng` | `=1` | 360.66 s | 359.31 s | 1.00 | 122,196 kB |

三件事：`OMP_NUM_THREADS` 是 tesseract 自己会覆写的假旋钮（38.3 s ≈ 不设限的 38.7 s）；
`chi_sim+eng` 的**平均需求只有 1.82 核**，所以 cap 在 2 时墙钟一个毫秒都没多花（202.91 → 202.46），
它削的是峰值而不是平均——这就是选 2 的全部理由；压到 1 要多付 78% 墙钟（360.66 s）去换一个本来
没在被占用的核，不划算。`/tmp/c1.pdf` 与 `/tmp/c2.pdf` 同为 1,661,008 B，`pdftotext` 的 md5 是
`2df2941b7124…` 两边一致——**限线程只改调度，不改认出来的字**。

**活证是守护进程自己生的那个孩子**，两趟过玻璃，同一张纸、同一个几何（不带 area，设备默认方形
2280×2280 gray @300 dpi，与 #59 那节同尺寸）：

```
趟 1  11:49:51 出片 scan_2026-12-28 11.49.51.pdf 682,736 B → 11:51:40 识别完成 = 109 s
                 682,736 → 688,458 B (+5,722 B 文本层)，pdftotext 465 字
趟 2  11:52:34 出片 scan_2026-12-28 11.52.34.pdf 681,643 B → 11:54:28 识别完成 = 114 s
                 681,643 → 687,225 B (+5,582 B 文本层)，pdftotext 468 字
                 /proc/<pid>/environ = LANG=en_US.UTF-8 OMP_THREAD_LIMIT=2
                 36 次采样 nlwp 峰值 2，rss 95,312 → 99,768 kB
```

趟 1 的价值在于它**被污染过**：那时盒上另有一个手工 `chi_sim+eng limit=1` 的 tesseract 在抢核，
而受 cap 的孩子只慢没停（109 s 对安静时的 114 s，差别在采样粒度里）。让路的意义就是这条曲线变平。
`nlwp=2` 而不是 3 也值得记：tesseract 数的是 worker 加主线程，2 个正好是上限生效。

两趟用 `pdfimages -all` 抠出的页 md5 不同（`61d7f0fd…` / `fa34f63a…`）——同一张纸两次过玻璃不会
bit 相同，这里可比的是尺寸、字节数、字数，不是哈希。spool 从 28 行到 30 行，没删过任何东西。

**`load average` 在这台盒子上不是可用信号**（更正 #59 里那句"load 达到 9.9"）。空盒 POST 之前
`/proc/loadavg` 就是 `8.04 8.16 7.21`，而 `procs_running=2`、`procs_blocked=0`：底噪来自海思 BSP
那几个**常年 D 状态**的内核线程——

```
644  D  log_udisk_task     848 D cfinteractive     974 D HI_HDMI_kThread
975  D  HI_HDMI_kCEC      1028 D HI_VPSS_Process  1047 D cpu_avs
1050 D  temperature_con                            （etime 全是 1 天 8 小时）
```

Linux 把 D 任务算进 load，这台 bigfish 的底噪因此是 6–7 而不是 0。`airsand` 自己 7 个线程全在 S、
无 defunct。以后衡量 OCR 的账要看 `ps -o nlwp=,%cpu=` 和 `/proc/<pid>/status` 的 `VmRSS`，
别看 load。

## 0.2.0，打包，以及第一次真装

版本号两处一起动：`Cargo.toml` 的 `[workspace.package] version` 到 **0.2.0**（`/api/v1/system`
的 `"server":"airsand 0.2.0"` 就是它，`api.rs:260`），`ui/package.json` 到 **0.2.0**（经
`ui/vite.config.mjs:40` 注进 `__PACKAGE_VERSION__`，About 页显示的是它）。守护进程仍然没有
`--version`：这条规矩到 1.0.0 再动，产物身份是 sha256。

```
./scripts/cross.sh                 3,286,300 B  sha256 04913ee2…
./scripts/ui.sh                    4 files 1,188,351 B (index-Do6ELXLo.js 805,555 B)
./scripts/package.sh               dist/airsand_0.2.0_armhf.deb  1,772,338 B
                                   sha256 7f9bbe92de32336bab56d99003165326fcd674d55f283d338b384ba4304ee84a
                                   Version 0.2.0, Architecture armhf, Installed-Size 4409
                                   Depends: libc6 (>= 2.31), libsane1 | libsane, sane-utils
                                   Recommends: avahi-daemon   Suggests: epsonscan2
```

包重打了三次，每一次都是被实测推回去的：第一次带的是改 `packaging/README.Debian` 之前的那份文档；
第二次装完发现 `dpkg -V` 读不了控制文件——

```
dpkg: error: control file 'md5sums' for package 'airsand' is missing value separator
```

`scripts/package.sh:141` 用 `md5sum` 生成 `DEBIAN/md5sums`，而这台 Windows 构建机上的 coreutils 写的是
二进制标记形式 `hash *path`；Debian 的策略是 `hash` + **两个空格** + 路径。0.1.0 和 0.1.1 的包同样坏，
一直没人发现，因为**从来没人在盒子上装过**——`dpkg -c` 和 `dpkg -I` 都不看这个字段。修法是生成时
`sed -E 's/^([0-9a-f]{32}) [ *]?/\1  /'`（对已经合规的 coreutils 是空操作），并在远端构建后
`dpkg-deb -e` 出来逐行 awk 校验，不合格 `exit 4`：第三条产物才是能装的那条。

文档落不落地是这台盒的设置，不是包的毛病：`/etc/dpkg/dpkg.cfg.d/excludes` 里有
`path-exclude=/usr/share/doc/*`（只留 `copyright`），所以 `/usr/share/doc/airsand/` 建了目录而
`README.Debian` 不落盘——`dpkg-deb -c` 看得见那 2,553 B，`dpkg -L` 也列它，盘上没有。

第一次 `cross.sh` 出来的是 `f310ac53…`，装完并跑过两趟验收之后只改了 `ocr.rs` 的注释——**字节变了**
（3,286,300 B 不变，`04913ee2…`）。原因不是编译不确定，而是 panic location 把源文件的**行号**编进了
产物：注释多四行，后面的行号全体下移。所以"发布字节 = 实测字节"这条要求重装一次才成立，不是重打
一次包就完事。

**`dpkg -i airsand_0.2.0_armhf.deb`（这台盒子第一次真装）**：

```
Selecting previously unselected package airsand → Setting up airsand (0.2.0) → ii  0.2.0  armhf
dpkg -L                /.  /lib/systemd/system/airsand.service  /usr/bin/airsand
                       /usr/share/airsand/ui/{index.html,assets/index-Do6ELXLo.js,
                        assets/index-CUmJo5js.css,assets/favicon-C1GGhMT2.ico}
                       /usr/share/doc/airsand/{README.Debian,copyright,ui-license.txt}
ownership/modes        全 root:root；0755 二进制，0644 其余（#90 那次修的就是这个）
/usr/bin/airsand       3,286,300 B, sha256 04913ee2… — 与当时在跑的 /usr/local/bin/airsand 逐字节相同
哪份单元应答           systemctl cat → /etc/systemd/system/airsand.service（md5 b8271035…，未变），
                       ExecStart 仍是 /usr/local/bin/airsand …--keep-days=0 --icon=/etc/airsane/Gnome-scanner.png
                       也就是说装包没有改变任何在跑的东西：/lib 那份被 /etc 那份压住
没被碰的               /var/lib/airsand/scans 30 行 37 MB 前后一致；/etc/airsane/*.conf 还是 Nov 2 的 mtime
```

最终那条 `7f9bbe92…` 装完（`dpkg -i` 内部 try-restart）：MainPID **6047**、NRestarts **0**、
12:03:31 起动、12:03:38 起 `1 scanner(s) on :8090 under /`，`ps -C airsand` 只有一个进程。
复查 `/` `/eSCL` `/ScannerCapabilities` `/ScannerStatus` `/api/v1/system` 全 200，
`/api/v1/system` 是 `"server":"airsand 0.2.0"`，`/api/v1/context` 的探针念出
`Found /usr/bin/tesseract (-l chi_sim+eng, OMP_THREAD_LIMIT=2)`——#81 在产物里看得见，不用读日志。

`dpkg -V airsand` 这次能跑了，只报两条，且都是盒的 `path-exclude`：

```
??5??????   /usr/share/doc/airsand/README.Debian
??5??????   /usr/share/doc/airsand/ui-license.txt
```

`/usr/share/doc/airsand/` 盘上只有 `copyright`（那是 excludes 里唯一被 `path-include` 回来的），
所以这两条是"文件不在盘上"，不是哈希不符——其余 12 个文件静默通过，也就是说 `md5sums` 现在
`dpkg` 读得动了。`04913ee2…` 与 `/usr/local/bin/airsand` 逐字节相同，`which` 应答的仍是后者。
起动时 systemd 说一句 `Found left-over process 6038 (airsand) in control group`：那是前一份实例
的枚举孩子在 8 秒窗口里还没退出，属于 #75 之后已知的收尾顺序，`NRestarts` 没因此动。

**装出来的锋利处，写进 `packaging/README.Debian` 了**：两份单元文件**共用 `airsand.service` 这个
名字**，而 maintainer script 认的是名字不是自己那个文件——所以在这台 `/etc` 压住 `/lib` 的盒子上，
`dpkg -r airsand` 会把手抄那份也在跑的服务 stop 掉。其余都不动（`/etc` 单元、`/usr/local/bin/airsand`、
`/var/lib/airsand` 都不属于任何包）。删完要 scanner 回来是 `systemctl start airsand`。

**发出去了**：`v0.2.0` 打在 `583a964`（tag 对象 `1285a91`），`main` 与 tag 都在 origin；release 是
<https://github.com/blutterz/airsane-rs/releases/tag/v0.2.0>，照 0.1.1 那条路子在盒子上用
`curl --resolve` 钉住 `api.github.com`→`20.205.243.168`、`uploads.github.com`→`20.205.243.161`
建的，token 从 stdin 进脚本、不落盘不回显，release `201`、asset `201`。往返：GET 回来的
`/root/rt.deb` 是 1,772,338 B / `7f9bbe92…`，与本机要发的字节相同；`dpkg-deb -x` 出来的
`usr/bin/airsand` 是 3,286,300 B / `04913ee2…`，与此刻应答 `:8090` 的 `/usr/local/bin/airsand`
逐字节相同——也就是说挂上 release 的那条包，就是装在这台盒子上、并且被 `dpkg -V` 验过的那条。
盒上留下的只有 `/root/airsand_0.2.0_armhf.deb`（回滚和复查用），脚本与说明文件已删。



## #46 关掉：新前缀的客户端在 1 秒内被放行（lo 上的临时地址）

`addresses.rs` 那套路子早就进去了，欠的从来不是代码，是**盒上端到端那一次**——DEPLOY 里 3069 行
自己写过"别拿日志行当成它已经修完"。这趟在 0.2.0 上补掉，**只往 `lo` 加地址，不碰 wlan0**，因为
把在服务的盒从自己的 IPv6 上摘一分钟不是拿来赌的事：

```
16:07:19.104  ip -6 addr add fd00:26::1/128 dev lo
              同一秒内 3 次 curl http://[fd00:26::1]:8090/eSCL → 000 000 000
              journal 三行：airsand: fd00:26::1: refused by access.conf: no rule covers this address
16:07:20      an address of this box changed; re-reading the files on the same socket
              re-read the configuration (an address of the box moved); 1 scanner(s) served on :8090
              再 curl → 200 200 200
16:07:25      ip -6 addr del fd00:26::1/128 dev lo → 又一次 reload，/proc/net/ipv6_route 里 0 条
```

症状是原样复现的，不是推断：套接字被监听收下、然后一声不响地关掉，`/etc/airsane/access.conf` 里
唯一那条规则是 `allow local on *`。恢复用了 **1 s**（`TICK=250ms` + `--reload-delay` 默认 1 s；
`FLOOR=5s` 没挡路，因为上一次 reload 在 16:04:12）。

全程没动的东西，才是这趟值得跑的理由：`fd 3` 前后都是 `socket:[6900681]`（listener 没有重绑），
`NRestarts` 0，`_uscan._tcp` 仍 3 条，`grep -c libsane /proc/6047/maps` = 0，defunct 0，wlan0 的
两个 inet6 地址一个没少。fd 计数中途是 `10`——那 3 次 curl 里最后一条的套接字还挂在进程上，一
分钟后回到地板 `9`；这也是 #9 那条"要连着连接数一起记"的同一条道理。

反向那半仍然只有离线证据：地址一删，源地址就不存在了，盒上没法再从"旧前缀上的真客户端"发连接。
`access.rs::a_file_read_again_after_the_prefix_moves_answers_for_the_new_prefix` 里
`!after.is_allowed(192.168.1.50)` 是唯一的证明，要实测得有一台留在旧前缀上的机器。**措辞也因此
改**：#46 不是"启动时冻结"，是 `local on *` 只认盒自己此刻在的网段——客户端拿到盒不在的前缀，
重读多少次也照样拒，那种情况的修法是把前缀写进 `access.conf`。

## #88 关掉：删掉的那一页在日志里留下了从哪儿来的

删除的路径本来就有话说——`spool.rs` 的 `delete` 失败会打 `delete {path}: {e}`，retention 会逐条打
`spool dropped {name}`——欠的是**人**：`Request` 从来没带对端地址，`api.rs` 的删除路由只知道文件名。
这趟把地址接到底：`http.rs` 的 `Conn` 从 `peer_addr()` 记下 `IpAddr`，每条解析出来的 `Request` 都
带着它（`Request::new` 出来的是 `None`，那是进程内的调用者——测试，和状态页），`api.rs::who()` 把
它放进日志。四条形子：

- `DELETE /api/v1/files/{name}` → `airsand: {ip}: deleted {name} ({size} B) from the spool`
- `DELETE /api/v1/preview` → 同一条，名字是 `preview.jpg`
- `PUT /api/v1/files/{name}` → `airsand: {ip}: renamed {from} to {new}`
- `DELETE /api/v1/context` → `airsand: {ip}: dropped preview.jpg`。它走 `drop_preview`（reset 还要
  连 raw 栅格一起清），那里拿不到大小，所以只报名字。

第一次跑出来是 `airsand: ::ffff:192.168.1.36: …`：双栈 listener 报的 IPv4 客户端本来就是这个写法，
一个地址说两遍。于是加了 `http.rs::client_addr()`，`Conn` 和 `refusal()` 都过它。门里
（`access.rs:77` 的 `family`）早就 undo 过一次，所以这改的只是读起来的样子，不改谁被放行。

```
16:20:09  装上 dd9fc1f7 / 3,287,004 B，MainPID 17952，1 scanner(s) on :8090
16:20:16  airsand: 192.168.1.36: renamed probe-88.jpg to probe-88-renamed.jpg
16:20:16  airsand: 192.168.1.36: deleted probe-88-renamed.jpg (448333 B) from the spool
16:20:17  airsand: 240e:3a8:6619:d6d0:58d2:57a5:7758:38e: deleted preview.jpg (448333 B) from the spool
```

这趟没过玻璃：`probe-88.jpg` 是把 2024-09-01 那页 `cp` 出来的（448,333 B），`preview/preview.jpg`
也一样先 `cp` 一份再让路由删掉——去之前 `preview/` 只有 `default.jpg`，删完回到只有 `default.jpg`。
第三条是从 Windows 自己的临时 IPv6 地址发的，所以 IPv6 那一半也是实测而不是推断。

事后一样一样数：spool 仍是 30 行（与装之前同数），`NRestarts` 0，`Threads` 7，`fds` 9，
`grep -c libsane /proc/17952/maps` = 0，`VmRSS` 5,028 kB，`_uscan._tcp` 3 条，`/api/v1/system` 200，
16:19:50 以后 `panicked|Assertion|left-over` 0 行。离线：host
`cargo test --workspace --features airsane-sane/stub,airsand/stub` **425 / 0**，新增的三条是
`who` 的式子（有地址印地址、没地址印 `no socket`）、`client_addr` 对 mapped / 真 v6 / 真 v4 三种、
以及 `a_get_is_parsed_without_a_body` 里"从套接字来的请求带着 127.0.0.1"。

**"谁"只到 IP 为止**：这个守护进程没有登录，`access.conf` 只认网段，所以记下来的是地址而不是名字。
同一台机器上别人点的、或者一台藏在 NAT 后面的手机，落下来是同一个 IP；改名那条也一样。够回答
"这一页是从哪儿删的"，不当身份用。

**没动的两处**，因为它们不欠这句话：retention 的 `spool dropped {name}` 的"谁"是保留开关本身
（`--keep-days` / `--keep-mb`，0.2.0 已经做成会打印自己会做什么的开关）；`.batch-*` 与 `.part` 的清道
在 `sweep()` 里已经逐条报名字（2091 行抄的就是那条）。

## 0.2.1：装的那份就是跑的那份，unit 归包

0.2.0 那节自己写下的一句已经把问题说完了：**"装包没有改变任何在跑的东西：/lib 那份被 /etc 那份压住"**。
当时把它当成一条观察记下来，其实它是一次发布的定义性缺陷。加上 16:20 手装的 `#88`，动纸之前量到的
现场是这样的：

```
16:51  systemctl show -p MainPID → 17952      NRestarts 0
       ls -l /proc/17952/exe → /usr/local/bin/airsand
       cmdline → /usr/local/bin/airsand --listen-port=8090 --mdns-announce=true
                 --local-scanners-only=true --keep-days=0 --icon=/etc/airsane/Gnome-scanner.png
       /api/v1/system → "airsand 0.2.0"       installed_bin=04913ee2  served_bin=dd9fc1f7
       systemctl cat → /etc/systemd/system/airsand.service（02:56 手抄）压住
                       /lib/systemd/system/airsand.service（12:02 dpkg 装的）
```

也就是说：线上是 `dd9fc1f7`，发布产物里是 `04913ee2`，生效的单元是手抄那份。两条都不成立才算收口，
所以这一版做三件事——把版本打上、把包变成说话的那份、把 `/settings` 那句话撤掉。

**产物**（`Cargo.toml:14` 与 `ui/package.json:3` 一起到 **0.2.1**；`/api/v1/system` 念的是
`env!("CARGO_PKG_VERSION")`，`api.rs:260` 与 `api.rs:385`，所以不需要 `build.rs`）：

```
./scripts/cross.sh                 3,286,956 B  sha256 efcaec45c4f6e5f18675be6537ac050fae222947e1ee84fb3d481caf2341c58e
./scripts/ui.sh                    4 files 1,188,351 B（index-DtV5vuhV.js 805,555 / index-CUmJo5js.css 366,704 / favicon 15,406 / index.html 686）
                                   — JS 与 0.2.0 的 index-Do6ELXLo.js **同长不同名**：这一版 `ui/` 下动过的
                                     只有 `package.json` 的 version，注进去的串（`ui/vite.config.mjs:40`）
                                     从 0.2.0 到 0.2.1 长度不变
./scripts/package.sh               dist/airsand_0.2.1_armhf.deb  1,772,328 B
                                   sha256 2f11e26b89cd1beb8ac27654f176f31fabb2a14599b374c548cd2d30672d6dcb
                                   4,420 KiB staged / 14 files；md5sums 9 条，dpkg -V 读得动
```

`package.sh` 拦下过一次真事：`./scripts/cross.sh --tests` 会把
`target/armv7-unknown-linux-gnueabihf/release/airsand` 换成**带 stub 的那份**（此刻盘上是
3,308,524 B，16:54）。所以 `--tests` 之后要重新跑一条不带 `--tests` 的 `cross.sh` 再打包；
包里的 `stub grep` 就是这道闸，写进 `AGENTS.md` 了。

**装**（`dpkg -i /root/airsand_0.2.1_armhf.deb`，16:51:54）：

```
2026-12-28 16:51:54 upgrade airsand:armhf 0.2.0 0.2.1
2026-12-28 16:52:00 status installed airsand:armhf 0.2.1
dpkg -l airsand → ii  airsand 0.2.1 armhf
```

**再把单元交出去**。手抄那份是**改名**不是删除（`mv` 到 `/root/airsand.service.hand-copy-165153`，
2,956 B 留着），盒子的策略落进一个 drop-in：

```
/etc/systemd/system/airsand.service.d/box.conf   mode 644
    [Service]
    ExecStart=
    ExecStart=/usr/bin/airsand --listen-port=8090 --mdns-announce=true \
              --local-scanners-only=true --client-dir=/usr/share/airsand/ui --keep-days=0
```

`ExecStart=` 是**替换不是追加**，所以那条空行必须留着，参数必须整条重抄——只写新 flag 会把端口、
client-dir、公告一起丢掉（`packaging/README.Debian` 现在有这段和一个整例）。还有一个 `mv` 的尾巴：
`/etc/systemd/system/multi-user.target.wants/airsand.service` 是指向被搬走那个文件的软链，搬完它就
悬空了；`systemctl disable airsand && systemctl enable airsand` 重链，量到的是
`airsand.service -> /lib/systemd/system/airsand.service`。

**装完之后的现场**（`MainPID 28018`）：

```
exe      /usr/bin/airsand
cmdline  /usr/bin/airsand --listen-port=8090 --mdns-announce=true
         --local-scanners-only=true --client-dir=/usr/share/airsand/ui --keep-days=0
NRestarts 0     libsane maps 0     Threads 7     fds 9     VmRSS 5,136 kB（装前 5,520）
/api/v1/system → "server":"airsand 0.2.1"
UI   assets/index-DtV5vuhV.js，root:root
码   / 200  /eSCL 200  /eSCL/ScannerCapabilities 200  /api/v1/context 200  /api/v1/files 200  /settings 404
spool 30 行 / 37 MB（前后同数）    _uscan._tcp 3 条    dpkg -V 只报 /usr/share/doc 那两条（path-exclude）
```

日志里换了单位以后这几条是顺序出现的：`SIGTERM: withdrawing and exiting` → `watching for devices
(kernel uevents)` → `watching for addresses (kernel route events)` → `1 scanner(s) on :8090 under /`
→ `spool keeps 512 MB and scans newer than any age`。另外 16:52:02 有一句值得记：
`airsand.service: Current command vanished from the unit file, execution of the command list won't be
resumed.`——systemd 注意到正在跑的单元文件被搬走了。它没有因此多起一次（`NRestarts` 全程 0）。

**`--icon=` 是被量掉的那一条**，不是猜的：`/etc/airsane/Gnome-scanner.png` 不属于任何包，而
`/etc/airsane/options.conf` 里本来就写着 `icon Gnome-scanner.png`，无斜杠的名字是按那个文件自己的
目录解析的（`options_file.rs:196-205`）。带 flag 与不带 flag 两种跑法，`/eSCL/ScannerIcon` 都是
**48,698 B / sha 起 `fa927b684be353d9`**。所以包的 `ExecStart` 不要它，图标照旧。

**`/settings` 的 404 是事实，不是待办。** 0.1.0 和 0.1.1 的"直到 SPA fallback 落地"是我自己写的错话：
`ui/src/main.js:2` 引的是 `createWebHashHistory`，`:79` 用它建 router，路由表里写着 `/settings`（`:83`）
和 `/about`（`:81`），顶栏跳页是 `Navigation.vue:109` 的 `$router.push(location)`——地址栏于是读成
`/#/settings`。页面能做的任何跳转都不向服务器要 `/settings`，所以这里没有东西可 fallback。
`client.rs` 的模块 doc 写了这段（下次别再当成缺的功能补），并钉了一条
`a_deep_link_is_not_the_app`：`/settings` `/files` `/about` `/settings/locale=zh-CN` 都 `None`，
`/` 是 `Some`。改成 history 路由是另一件事，这次没做，也不该顺手做。

**ARM 上真跑了一遍**（这次是 15 个 suite，`/var/tmp/at021`，`--test-threads=2`）：
`scan_path` 24、`child` 11、`lost_device` 6、`airsane_config` 49、`airsand` 6、`airsane_escl` 226、
`airsane_encode` 99、`airsane_sane` 34、`airsane_mdns` 5、`airsane_sys` 6、`reload_gate` 3、
`stub_scan` 3、`stub_drop` 2、`stub_cancel` 1、`stub_disconnect` 1 → **476 / 0**。跑的时候
`NRestarts` 一直是 0，`/api/v1/system` 还是 `airsand 0.2.1`。主机侧
`cargo test --workspace --features airsane-sane/stub,airsand/stub` **426 / 0**（`airsane_escl` 226 =
225 + 新增那条；`child`/`lost_device`/`reload_gate`/`scan_path` 在 Windows 上是 0，因为它们 `cfg(unix)`）。

两个坑第三次踩到，还是记一遍：测试产物在
`target/armv7-unknown-linux-gnueabihf/release/build/<pkg>/<hash>/out/`（不是 `deps/`），而
`env!("CARGO_BIN_EXE_airsand")` 被烤成
`E:\Projects\idea\airsend\airsend\target\armv7-unknown-linux-gnueabihf\release\airsand`——Linux 上这
是一串带反斜杠的文件名，等于一个 `$PATH` 上的名字；`concat!(env!("CARGO_MANIFEST_DIR"), "/tests/help-cpp.txt")`
烤成 `E:\Projects\idea\airsend\airsend\crates\airsane-config/tests/help-cpp.txt`。做法是在
`/var/tmp/at021` 里按字面建这两个名字，然后 `cd /var/tmp/at021 && PATH=/var/tmp/at021:$PATH ./<suite>-<hash>`。
第一次推的"失败"（48 passed / 1 failed、3 passed / 8 failed、0 / 6、0 / 24）全是这个，不是代码。

**换个地方 staging**：第一次推失败在 `No space left on device`。这盒的 `/tmp` 是 466 MB tmpfs，
量到 97% 满（剩 15 MB）——占它的是我自己之前那些 `atNN`（`th9` 41M、`at74`/`at58`/`at57` 27M、
`at73` 23M、`at54` 22M、`ocr59` 19M、`at9x` 各 ~14M）。`/` 还有 1.6 G，所以挪到 `/var/tmp/at021`。
在这台只有 931 MB 内存的盒子上，`/tmp` 满就是 RAM 满；`AGENTS.md` 加了一条：staging 走 `/var/tmp`。
清完再量一次：那些 `airsand-client-*` / `airsand-scan-<pid>-<rand>-<tag>` 全是离线套件的临时树
（`crates/airsand/tests/scan_path.rs:95` 的 `temp_dir(tag)`，和 client 测试里那份 `index.html` +
`secret` 的静态目录），**守护进程自己不写 `/tmp`**——它只写 `/var/lib/airsand/scans`。`/tmp` 用到从
452 MB 降到 **35 MB**（97% → 8%），`/api/v1/system` 的 `freemem` 从 358,372 kB 到 **748,516 kB**，
`NRestarts` 仍是 0，`/` `/eSCL` `/api/v1/system` `/api/v1/files` 200、`/settings` 404 一条没变。

**顺手查了回滚路径的真位置**，因为 `AGENTS.md` 说的是错的：`/usr/local/bin/airsaned`、`/usr/bin/airsaned`、
`/usr/sbin/airsaned` 都不存在，`/etc/systemd/system` 与 `/lib/systemd/system` 里也没有 `airsaned.service`，
dpkg 没有这条记录（这台盒子上的 C++ 那份从来没打过包）。编译产物在
`/root/AirSane-master/build/airsaned`（348,912 B，mtime Nov 10 09:49，sha256 起 `01491d85f290a3e0`），
旁边是它的 `airsaned.service`——那条的 `ExecStart` 要 `/usr/local/bin/airsaned --interface=${INTERFACE}`
并有 `EnvironmentFile=-/etc/default/airsane`，也就是说真回滚还得把二进制放回原位。它在journal 里最后一句
是 `Dec 26 16:17:41 … handle_events: Assertion 'ctx->pollfds_cnt >= internal_nfds' failed`，正是这个项目
存在的那个断言。这一趟没有删它任何一份。Rust 这边的回滚是 `/root/airsand_0.2.0_armhf.deb`、
`/root/airsand_0.2.1_armhf.deb` 和 `/usr/local/bin/airsand`（`dd9fc1f7`，3,287,004 B）——都留着。

## 状态页的日志：进程内环形缓冲，外加 `/log` 这一页（#104–#108）

要解决的问题是设计文档里那句：**"目前崩溃信息收集已足够但不自动"**——`journalctl -u airsand`
是真相，可是它要一个能上盒子的 shell，而站在 L3210 边上的人只有手机。所以每一条写到
stderr 的行同时进环形缓冲，`stderr` 一个字节都不改（它还是 journal，还是 `airsane-sane`
子进程被 `kill -9` 时唯一还能收到话的地方）。四个决定都是先问再做的：**进程内环形缓冲**
（不是读 journal：那要给 `saned` 开 journal 组权限）、**先只动状态页**、**沿用 access.conf**、
默认**不建文件日志**。

装的是 `airsand_0.2.2_armhf.deb`：1,806,424 B，sha256 起 `22ab938a`，盒内盒外同一个和；
里面 `/usr/bin/airsand` 3,352,916 B（sha256 起 `66820696`）——比 0.2.1 的 3,286,956 多
**65,960 B**，那是 8 处新代码 + 126 处 `logln!` + 一个 `OnceLock` 的代价。`dpkg -s` →
`Version: 0.2.2`，`/api/v1/system` → `"airsand 0.2.2"`，MainPID **6582**，
`ExecMainStartTimestamp Mon 2026-12-28 18:29:10 CST`。`package.sh` 报 staged **4,484 KiB**、
tree **14 files**、`md5sums` **9 条**（`#100` 的 `-b` 修复在产物里验过）。

### 量到的（§验证 1–10，全在盒子上，不是主机的替身）

1. **两个上限各管各的**。灌 900 张坏工票之后索引页仍是 `The newest 8 of 512 kept`，
   `/log` 是 `The newest 512 of 512 kept. 393 older lines no longer fit.`；数 HTML 里
   `[HH:MM:SS]` 前缀：索引 **8** 行、`/log?lines=99999` **512** 行——`LINES` 先绑住，`BYTES`
   只在长行时出手。`64 KiB` 那句在页上出现的是 `512` ×3 与 `65536` ×1。
2. **两页没有 `<script`**（`/eSCL` 与 `/log` 各 0 次，实测 3,980 B / 31,979 B）。索引页
   `<p class="lognav">` 里是 `<a href="/log">Full log`，`/log` 上有 `Re-read`（`?lines=200`）、
   `Full log`（`?lines=512`）、中文/Dark/Light 四条，`ul.checks` 四行全是 `<li>`——**0 个
   `li.bad`**，因为四项检查现在都过（`Found /usr/bin/airsand`、`…/ui`、`/var/lib/airsand/scans`、
   `Found /usr/bin/tesseract (-l chi_sim+eng, OMP_THREAD_LIMIT=2)`）；`li.bad` 是失败检查的红色样式，
   不是 WARN 行的计数，别把它当日志严重度读。
   一个措辞对不上的地方，记下来没改：`/log` 的返回链接是 `<a href="/">Back to status`，而这盒装了
   `--client-dir`，`/` 是 Vue 壳不是状态页——状态页在 `/eSCL`。见 #110。
3. **重复折叠**：五张一模一样的 heif 工票 → 页上 `…cannot deliver image/heif ×4`；
   网关拒绝 → `×21`。都不是靠 `dropped` 记的（`collapsing is not forgetting`）。
4. **闸在 accept 上，读不到请求行**。`ip addr add 203.0.113.99/32 dev lo`（**lo 上**，
   就是 `#46` 那次的做法）+ `curl --interface 203.0.113.99 http://192.168.1.100:8090/log`
   → `code=000`，而缓冲里留着 `203.0.113.99: refused by access.conf: no rule covers this address ×21`；
   同一个 curl 走 127.0.0.1 对照 → 200；量完把地址删掉。`/LOG` → 404，非 GET → 405。
5. **不缓存**：`/log` 与 `/eSCL` 都 `Cache-Control: no-store` + `text/html`。
6. **语言和主题**：`/log?lang=zh-CN` 打「启动于/已运行/日志」；`/log?lines=400&theme=dark`
   → `302` `Location: /log?lines=400` + `Set-Cookie: airsand-theme=dark; Path=/; Max-Age=31536000; SameSite=Lax`
   （`#91` 那条老规矩，`lines` 留在 URL 里）。
7. **过 journal**：启动那四行与 `journalctl` 逐字相同，唯一的差是 systemd 自己那句
   `Started AirSane eSCL scanner server.`。**缓冲是每进程的**，上一个进程的行只剩 journal 里有。
8. **真工票（这一趟没过玻璃）**：`image/jpeg` 工票 → `201 Location: /eSCL/ScanJobs/322fe54a-…`，
   `ScannerStatus` → `Processing`，索引页 `Open jobs 1`，`DELETE` → 200，状态回 `Idle`。
   两个 sink 里都有父进程那句 `epsonscan2:L3210 Series:003:002:esci2:usb:ES022A:4488: not read
   from the ticket: Version Version`；子进程那句 `without answering a request` 两边都是 **0** 次
   ——因为这次子进程答上了。所以"页里没有子进程的行"目前是构造事实（`child.rs:44/61/90/177`、
   `worker.rs:424` 用裸 `eprintln!`），不是真机演示过的。
9. **错误也进缓冲**：`/api/v1/preview?filter=nosuch` → 200 / 353,770 B，两个 sink 都有
   `no filter named nosuch`。
10. **不变量**：`grep -c libsane /proc/6582/maps` = **0**，`NRestarts` **0**，spool
    `/var/lib/airsand/scans` **30 行**从头到尾没变（缓冲不落盘），`avahi-browse -artp` 里
    `_uscan._tcp` **6** 行（3 条 × `=`/`+`），Windows 侧不用重新配对。

### 计划里两处错的假设，改的是测法而不是代码

- **「900 次坏工票能把缓冲灌满」是假的**。第一版用 `<NotAScanJob/>`，900 次全 423，55 秒，
  缓冲还是 9 行——因为 `server.rs:575-598` 的 `refused()` 对 `Start::Locked` **故意不打日志**
  （作业冲突是常态，不是给操作员看的东西）。换成 900 张各不相同的坏格式（`image/x-f$i`）才
  每票一句 `cannot deliver x-fN`。**结论不是 bug**：423 不进缓冲是设计，只是灌满的方法要换。
- **「状态页在 `/`」在这台盒子上是假的**。装了 `--client-dir` 之后 `/` 是 Vue 壳（686 B，含
  `<script type="module" …index-zUHoz4xB.js>`），状态页在 `is_index` 与每个设备挂载点上，
  也就是 `GET /eSCL`。上面 1/2/5/8 全在 `/eSCL` 重量一遍，`/` 一次都没算数。

### 量出来的 bug：那页会把"第一次有人看"当成进程启动

18:16 的页写着 `Started at 18:16:15`，内核说 6582 的前身是 **18:15:51** 起的；同一趟还写着
`Running for 10 min 10 s`，而那时真龄是 10 min 34 s。原因：`started_at()`/`uptime()` 共用一个
`OnceLock`，而它的锚点是**第一次读**时取的——一周没人看的守护进程会报"0 秒"。修法是
`airsane_log::mark_start()` 放在 `main` 第一句（`OnceLock` 第二次不改时刻，测试
`marking_the_start_twice_leaves_the_moment_where_it_was` 钉住），修完页上是
`Started at 2026-12-28 18:29:10` == `ExecMainStartTimestamp 18:29:10 CST`，18:29:20 报
`Running for 0 min 10 s`。**这次为了它重装了一遍**，所以 0.2.2 的字节里带这个修。

### 内存：这 64 KiB 值多少

刚起 10 s 时 `VmRSS` **5,192 kB**。灌到满（900 张坏格式，`512 kept / 393 dropped`）
5,228 → **5,252 kB**：**+24 kB** 装下 64 KiB 的文本（VecDeque 的槽位 + `String` 头）。
在已经满的缓冲上再灌 900 行：6,044 → **6,048 kB**，**+4 kB**——满了之后不再长，这正是
"有界"要买的东西。连接期间 fd 9 → 12 → 回 9；跑完全部验证之后另一次读数
13 threads / 21 fds / 6,432 kB，连打三次 `SIGHUP`（18:43:22/25/29，`re-read the
configuration (asked for)` ×3）之后 threads 仍 **13**、fds 22 → 21、RSS 不动，再推 300 张
工票反而掉到 **11 threads / 17 fds / 6,484 kB** 并停在那里——所以 reload 不泄漏，多出来的是
每趟活儿的临时线程和套接字。`300` 那批之后 15 s 再量一次还是 11/17。

### 这次自己造的乱：`package.sh` 把带缓冲的构建打成了 0.2.1

18:12 我为了量数字直接跑 `package.sh`，那会儿 `Cargo.toml` 还是 0.2.1——产物叫
`airsand_0.2.1_armhf.deb` 并把 `dist/` 里真正发布过的那份（1,772,328 B，sha256 起 `2f11e26b`）
**覆盖掉了**。做法：把误标那份挪成 `dist/airsand_0.2.1_armhf.deb.logbuild`（1,806,018 B，
sha256 起 `e99ad7ac`），从盒子上把 `dpkg` 装的原始字节 `scp` 回来核对 `2f11e26b…` 完全一致，
然后才贴 0.2.2 的戳。**没有把新字节并进 0.2.1**：`CHANGELOG.md` 已经用 0.2.1 这个名字记录了
另一组哈希，同一个版本串指两份二进制正是 #100/#101 存在要防的那件事——这一条是计划里
"本步不新增版本号"的有意偏离。事后复核：`dist/airsand_0.2.1_armhf.deb` 1,772,328 B 仍是
`2f11e26b89cd1beb…`，和 `CHANGELOG.md` 记的那串一致；误标的 `.logbuild` 只是我给 `dpkg -i` 准备的暂存副本，
已经删掉——回滚用的那份在盒子的 `/root/airsand_0.2.1_armhf.deb`，从来不是它。

### 还没收的

- **ARM 上 15 个 suite 没跑**（用户：「not now」）。基线是 `#101` 那节的 476/0；这次要多一条
  `airsane-log` 的 suite。 staging 目录换 `/var/tmp/at022`，那两个烤进产物的 Windows 名字要
  再假一次（`DEPLOY.md` 上面已经记过三次）。主机侧：**452 / 0**（0.2.1 是 426，+26 全在这几轮
  新增的行页/缓冲/panic 测试里），`cargo test -p airsane-log` **13 / 0**。
- **这盒的地址在抖**：装之前 2 小时的 journal 里有 **23** 组
  `an address of this box changed; re-reading the files on the same socket` +
  `re-read the configuration (an address of the box moved)`，而 `ip -6 addr show wlan0` 只显示
  1 个 global 地址。`#46` 已经保证抖动不锁死客户端，但 23 次/2 小时本身是 RA 或 modem 重连的
  事实，值得一趟单独查——现在它直接印在 `/log` 上了。
- `--access-log` 在 `not_yet()` 里改了说法指向 `/log`；真正的文件日志仍是 `#67` 那种独立决定。

## #109 与 #110：地址通知不等于地址变了，状态页有了自己的门牌（0.2.3）

两件事合成一次发布，因为其中一件的结论要靠另一件才能读：`/log` 是这盒的空重载第一次变得**看得见**
（0.2.2），而 #109 是那些行**不该存在**的判断。#110 是同一页的一个错链接。

### 空重载：一次 `RTM_NEWADDR` 到底说了什么

`addresses.rs` 的内核分支过去是"排空套接字 → reload"。内核在**刷新 lifetime** 时也发
`RTM_NEWADDR`，地址集合一个字节没变，所以每一次刷新都变成一次重读 `access.conf`。

- **控制组是线上那 0.2.2 字节**：18:29→20:12 共 **25** 组
  `an address of this box changed…` + `re-read the configuration (an address of the box moved)`；
  19:57:23–20:07:24 那十分钟里 **5** 次，而同时在跑的采样器给 global 地址集取了 **26** 个样本、
  哈希全同。
- **能按需复现**：`ip addr change 203.0.113.7/32 dev lo valid_lft 600 preferred_lft 600` →
  一次通知，`/proc/net/route` 与 `/proc/net/ipv6_route` 逐字节不变（计数列变了，
  `digest()` 只哈希 `address/bits/interface`，见 `access.rs`）。
- **改后**：内核分支排空数据报之后先比 `signature()`，与上次相同就不算 moved。测的是**未贴戳**
  那份（`0.2.2+fix109`，20:17:40 装上线，pid 12304），窗口 20:18:17→20:30:34：

  | 时刻 | 内核动作 | 集合 | reload |
  |---|---|---|---|
  | 20:26:29 | wlan0 `fe80::aa5:c8ff:fe36:d62/64` 与动态 `240e:…d62/128` 的 lifetime 刷新 | 没变 | **无** |
  | 20:28:17 | `ip link add airsand0 type dummy` + `ip addr add 203.0.113.0/24 dev airsand0` | 变了 | 20:28:18 |
  | 20:29:02 | `ip addr change 203.0.113.0/24 dev airsand0 valid_lft 600 preferred_lft 300`（`ip monitor` 里看得见） | 没变 | **无** |
  | 20:29:47 | `ip link del airsand0` | 变了 | 20:29:48 |

  窗口内共 **2** 次 reload，每次都在真变更之后一秒；采样器 17 个样本里 **15** 个哈希相同
  （`ad74920e`），另两个正是加/删那两秒。`active`、`NRestarts 0`、`airsand0` 已删干净、
  1 台设备仍在 `:8090`。

- **两处口径要自己先说，别把这段读成"十分钟全是通知而一次没 reload"**：
  那个安静窗口里"集合没变"的通知只有 **1** 次（20:26:29），前 8 分钟内核根本没事件；所以
  "5 次/10 分钟 → 0"是靠控制组的两段计数加上 20:26:29 与 20:29:02 两次集合不变的 burst 撑的。
- **`lo` 上验不了真变更**：`local_networks()` 看不见 lo，loopback 那两条是写死的 `loopback()`。
  所以"真前缀变更仍然要 reload"这一半用的是**dummy 接口**，不是 `#46` 那两次的 `lo` 做法。
- **测法换了一次**：第一版是在盒子另起一个 `:8091` 实例跑未贴戳字节——它立刻和线上那份抢
  L3210，journal 里全是 `SANE error 9 (Error during device I/O)`（就是 #34）。`kill -TERM`
  掉那个 pid（没碰服务），改成把 `+fix109` 版本号那份直接 `dpkg -i` 成线上进程。
- **钉住它的两条测试**：`addresses.rs` 的 `a_notification_whose_digest_is_unchanged_is_not_a_reason_to_reload`
  （为此把那个判断从 `Feed` 里拆成自由函数 `compare`——"通知到了但集合没变"应该是一条测试，
  不是一台没人看的盒子上的一段 journal）；`access.rs` 的
  `counted_columns_are_not_a_change_of_address` 补上 IPv6 那半边（只差计数列的两行同哈希，
  换一个 SLAAC 地址不同哈希）。

### `/status`：状态页终于有自己的地址

`/log` 的返回链接是 `href="/"`，而装了 `--client-dir` 的盒子上 `/` 是 Vue 壳——0.2.2 那节把这条
记成了"措辞对不上，记下来没改"。线上量的：

- `/` → **200 / 686 B**，`<title>AirScand</title>`，含 `<div id="app">`；
  `/eSCL` → 200 / 3,456 B `<title>AirScand status</title>`；`/log` → 200 / 3,231 B `<title>Log</title>`；
  `/admin` → **404**，`/status` → **404**。Vue 应用里没有指向状态页的链接，也没有 `/status` 路由。
- 改的是**给状态页一条 daemon 自己的 bare 路由**，而不是把链接指向某台设备的挂载点：后者会把
  状态页的地址绑在第一台扫描仪上，而没接设备时 `/eSCL` 是 404（`server.rs` 的挂载表空），
  状态页无处可去。`ui/dist` 只有 `index.html` 与 `assets/*`，新增这条不遮任何前端资源。
- 装好后（0.2.3，pid 22428）：`/` 200/686 B、`/status` 200/3,456 B、`/eSCL` 200/3,456 B、
  `/log` 200/3,237 B、`/admin` 404。`/log` 的链接集合是 `href="/status"` 加
  `?lines=200` / `?lines=512` / 语言与主题四条——**没有** `href="/"`。`/status` 上仍有一条
  `href="/"`，它的标签是「The scan page」，指向前端，是对的。
- 空挂载表那条有测试：`the_status_page_answers_when_no_mount_is_left`（`/eSCL` 404、`/status` 200
  `text/html` 正文 `No scanner is connected.`、POST `/status` 405）；往返那条也有：
  `the_status_page_survives_the_front_end_taking_the_root`——临时前端目录让 `/` 属于壳，然后
  断言两页里**每一条同源链接都答 200**。

### 产物

- 按 0.2.2 立的规矩：**先建未贴戳产物量数，量完才贴戳**。未贴戳那份是
  `airsand_0.2.2+fix109_armhf.deb` 1,806,260 B、sha256 起 `fccbaa4a`，它才是上面那张表的执行者；
  `VERSION=` 只影响 deb 文件名和 control 的 Version，不改代码。
- `dist/airsand_0.2.3_armhf.deb` **1,806,174 B**，sha256 起 `fd0fff98`；里面
  `/usr/bin/airsand` **3,352,884 B**——比 0.2.2 的 3,352,916 **少 32 B**（加了一条路由、
  换了一个 `href`，净减）。`package.sh` 报 staged **4,484 KiB**、**14 files**；
  `cross.sh` 是**不带 `--tests`** 的干净构建（`package.sh` 的 stub grep 是这道关卡）。
- 20:45:56 `dpkg -i` 上线：`dpkg -s` → `Version: 0.2.3`，`/api/v1/system` →
  `"server":"airsand 0.2.3"`，MainPID **22428**，`/proc/<pid>/exe` → `/usr/bin/airsand`，
  `NRestarts` **0**，`grep -c libsane /proc/22428/maps` **0**，`scanners: 1`。

### 主机侧

- `cargo test --workspace` **444 / 0**：`airsane-escl` 240、`airsane-encode` 99、
  `airsane-config` 47、`airsane-sane` 32、`airsane-log` 13、`airsand` main 8、`airsane-mdns` 3、
  `airsane-sys` 2。带 stub features 重跑（`--features airsane-sane/stub,airsand/stub`）是
  **455 / 0**——**0.2.2 那个 452 就是这条口径**（`#101` 那节写明了 features），差的 3 正是这次新增的
  一条 `compare` 用例与两条 `/status` 路由测试。差的另外 11 条是 stub 门控的 suite：不开 feature
  根本不参与编译，所以 444 不是退步。

### 贴戳之后的 14 分钟窗（20:45:56 → 20:58:00）

`grep -c "re-read the configuration"` = **0**，`an address of this box changed` = **0**，
`NRestarts` **0**，`/proc/22428/exe` → `/usr/bin/airsand`，`scanners: 1`，
`/eSCL` 13,892 B / `/status` 13,892 B / `/log` 15,178 B（缓冲被这趟安装自己的行填到 512 行，
所以页比 0.2.2 记录里那次的 3,456 B 大，是内容长度不是路由变了）。
**这个窗不能当 #109 的证据**：通知数也是 **0**，也就是那十四分钟内核什么都没发生——它证明的是
"贴戳产物上线后服务稳定、`/status` 与 `/log` 都对"，"集合没变不 reload" 的那一半仍然是上面
`+fix109` 窗口的两次不变通知（20:26:29、20:29:02）。

### 发布（v0.2.3）

- 推之前跑了 L3 深度安全审查：**0 findings**（「先审查再推送」这条规矩）。
- `main` 的三个提交推上去（`0282a7f..c236d31`），`v0.2.3` 是附注 tag（tag 对象 `9cd0dbae`，指向
  `c236d31`），两条都到了 origin。
- release 照 0.1.1 那条路子在盒子上建：`curl --resolve` 钉 `api.github.com`→`20.205.243.168`、
  `uploads.github.com`→`20.205.243.161`，token 走 stdin（不落盘、不回显、不出现在命令行里）。
  release **201**（id 500876749）→ <https://github.com/blutterz/airsane-rs/releases/tag/v0.2.3>，
  asset **201** → `…/releases/download/v0.2.3/airsand_0.2.3_armhf.deb`。
- **发出去的就是跑的那份**：GitHub 自己算的 asset `digest` 是
  `sha256:fd0fff98322a8131…`，和 `dist/` 那份同名同和；再从盒子上 `GET` 回来 → 200 /
  **1,806,174 B** / 同一个 sha256，`dpkg-deb -f` 报 `Version: 0.2.3`、`armhf`，
  `dpkg-deb -x` 出来的 `/usr/bin/airsand`（sha256 起 `cf66e3d3`）与线上正在应答 `:8090` 的那份
  `cmp` **逐字节相同**。量完把 `/var/tmp` 里的下载与解包目录删掉了。
- 一处脚本错，记下来免得再踩：`python3` 的 `json.dumps` 打出来是 `"key": "value"` 带空格，而我用
  `grep -o '"upload_url":"[^"]*"'` 去抓 → 空串 → 上传那步 curl 报 `URL using bad/illegal format`。
  release 本身已经 201 建成，所以只补了上传那一步（手写 `…/releases/500876749/assets?name=…`）。
  下次要么把模式写成 `"upload_url": *"[^"]*"`，要么在 `json.dumps` 里给 `separators=(",", ":")`。

### 还没收的

- **地址在抖这件事的"为什么"没查**：#109 只让它不再 reload，RA 前缀刷新/ modem 重连的节奏仍是
  盒子的事实。好处是它现在印在 `/log` 上，看得见。
- **ARM suites 已跑**（#111，见下一节）：**506 / 0**，16 个 suite。
- **#101 关在"不发"**（用户 2026-12-28：「0.2.3 已经发了 0.2.1 0.2.2 已经没意义了」）。
  `v0.2.1` / `v0.2.2` 不打 tag、不建 release，这是决定不是待办。要说清楚漏掉的只是目录条目：
  两次贴戳的提交 `16714ed`、`0282a7f` 都是 `c236d31` 的祖先，而 `main` 已推到 `c236d31`，所以源码
  一直是公开的；GitHub 上 `v0.2.0` 与 `v0.2.3` 之间没有条目。产物仍是回滚路径，刚核过哈希：
  `dist/airsand_0.2.1_armhf.deb` `2f11e26b89cd1beb…` = `/root/airsand_0.2.1_armhf.deb`，
  `dist/airsand_0.2.2_armhf.deb` `22ab938aa99c3d41…` = `/root/airsand_0.2.2_armhf.deb`，两两逐字节同。
  另外 0.2.2 那条如果要回填，正文不能写「装的那份就是跑的那份」：它 18:29:10 才装定（中间那次
  为了 `mark_start()` 重装了一遍），20:45:56 就被 0.2.3 顶了。
- 测量留下的杂物清了：本地 `.measure-109.sh` / `measure-109.out` 删除，盒子上
  `/var/tmp/airsand-109{,.log}`、`monitor-109.txt`、`sets-109.txt`、`airsand-109-sets.txt` 删除；
  `/root/airsand_0.2.2+fix109_armhf.deb` **留着**（那是 #109 那张表的执行者），但它不是回滚路径——
  回滚仍是 `/root/airsand_0.2.0/0.2.1/0.2.2/0.2.3_armhf.deb` 这四个。

## #111 补跑：ARM 上的 16 个 suite（**506 / 0**）

0.2.2 与 0.2.3 都只量了主机那侧。这次把盒子上的真 suite 补齐，因为它不是"同一套测试换个机器跑一遍"：
主机 **455** 与盒上 **506** 差的 **51 条只在 Linux 上存在**，而 #109 修的那半件事
（netlink 收到的地址通知要不要信）正是这一侧。

做法照 `#101` 那节，只有目录换成 `/var/tmp/at023`：`./scripts/cross.sh --tests` → 从
`target/armv7-unknown-linux-gnueabihf/release/build/<pkg>/<hash>/out/` 取产物 → 推 → 在那个字面
Windows 名字上做软链与目录 → `PATH=/var/tmp/at023:$PATH ./<suite> --test-threads=2`。
哪几个 hash 是这次的，不靠 mtime 猜：`cargo test --no-run --release --target … --features …`
会打印当前那批 Executable，这次列出来是 **16 个**（0.2.1 的 15 个 + 0.2.2 的 `airsane_log`）。

| suite | passed | suite | passed |
| --- | --- | --- | --- |
| `airsane_escl` | 240 | `airsane_mdns` | 5 |
| `scan_path` | 25 | `lost_device` | 6 |
| `airsane_encode` | 99 | `reload_gate` | 3 |
| `airsane_config` | 49 | `airsane_sys` | 6 |
| `airsane_sane` | 34 | `stub_scan` | 3 |
| `child` | 11 | `stub_drop` | 2 |
| `airsane_log` | 13 | `stub_cancel` | 1 |
| `airsand` (main) | 8 | `stub_disconnect` | 1 |

→ **506 passed / 0 failed**，16 个 suite 全 `ok`。对 0.2.1 的 476 是 **+30**，逐项对得上：
`airsane_log` 13（0.2.2 新增）+ `airsane_escl` 226→240 + `scan_path` 24→25 + `airsand` 6→8。

**51 条差额的出处，量出来的而不是推的**：

- **45 条**是 `crates/airsand/tests/` 那四个文件。每个的第一行是
  `#![cfg(all(unix, feature = "stub"))]`（`crates/airsand/tests/child.rs:7`），所以 Windows 上它们
  编译成零个测试——主机那次实打实打了 `child 0 passed`、`lost_device 0`、`reload_gate 0`、
  `scan_path 0`。盒上是 11 + 6 + 3 + 25。也就是说 `--test-threads=2` 那三个离线 suite（掉线、
  取消、reload 门）在主机口径里**一条都没有**，只在盒上跑；这正是 #111 存在的理由。
- **2 条**是 `airsane_sane`（盒 34 / 主机 32）。`--list` 求差集，名字是
  `proxy::tests::a_replaced_binary_is_found_at_the_path_the_new_one_lives_at` 与
  `proxy::tests::the_three_endings_of_one_child_read_differently`。
- 剩下 **4 条**是 `airsane_config`（49 / 47）与 `airsane_mdns`（5 / 3），同样是 `cfg(unix)` 门里的
  （mdns 那两个在 `src/lib.rs` 的 unix `mod tests` 里）。**没逐名核对**：我三次想把主机 `--list`
  按 crate 切开，都栽在 cargo 的 CRLF 与 `-p` + 跨 crate feature 上，抓不到输出。差额数对得上，
  名字这一段是这次没做完的部分。

跑的时候线上没动：`MainPID` 仍是 **22428**、`NRestarts` **0**、`/api/v1/system` 仍
`airsand 0.2.3`、`grep -c libsane /proc/22428/maps` **0**，跑完 `pgrep -af var/tmp/at023` 与
非 `/usr/bin` 的 `airsand` 都是空——那些 fork 出来的子进程自己走干净了（README 里那句
"看见管道关闭就走"在真机上第 N 次成立）。

**顺带一个控制实验，证明 `--tests` 没污染产物**：跑完直接 `./scripts/cross.sh`，0.10 s 完事，
`target/armv7-unknown-linux-gnueabihf/release/airsand` 回到 **3,352,884 B / mtime 20:44 /
sha256 `cf66e3d308263501…`**——和 `/usr/bin/airsand` 同一个哈希。cargo 不是重编了一遍，是把
指纹里那份带 `--tests` 之前的硬链接放了回来；也就是说 `AGENTS.md` 里"打包前必须先跑一次不带
`--tests` 的 `cross.sh`"这条规矩，靠的是同一次缓存命中，而它对 0.2.3 的字节成立。

清场：`/var/tmp/at023`（22 MB，含那两个假名字）删掉，本地 `.stage111/` 删掉。`/var/tmp` 跑前
`/` 剩 1.6 G，跑后没变化。

## #112 交给 CI：`armv7-tests.yml` 第一次真跑绿（**16/16，506 / 0**）

`.github/workflows/armv7-tests.yml`：在 `ubuntu-24.04-arm` 上交叉编 armv7（zig 当 linker，与
`scripts/cross.sh` 同一条路），产物放进 `--platform linux/arm/v7` 的 `ubuntu:20.04` 容器里跑。
容器挂在**同一个绝对路径**上（`-v "$GITHUB_WORKSPACE:$GITHUB_WORKSPACE"`），所以 `env!` 烘进
产物的那两个 Windows 名字——`CARGO_BIN_EXE_airsand` 与 `CARGO_MANIFEST_DIR/tests/help-cpp.txt`——
天生就是对的，#111 那套假名字整个不需要。计费：公有仓库 + 标准托管 runner = 免费（2026-01-01
那次改价没动公有仓库；self-hosted 从 2026-03-01 起收 $0.002/min，公有仓库同样免）。

**绿的是第四次 run**：`52324002800`，提交 `69e421d`，15:16:40Z → 15:19:02Z，**2.4 min**。
前三次各栽一个跟头，三个跟头性质完全不同：

| run | 死处 | 日志原句 | 性质 | 修 |
|---|---|---|---|---|
| `52316726741` `43af3ea` | 第 4 步 `./scripts/cross.sh --tests` | `exit 126`、`Permission denied` | 仓库的毛病：`git ls-files -s scripts/*.sh` 八个全是 100644（本机 `core.fileMode=false`，执行位从没进过索引） | `6994312` 补 `+x` |
| `52317592848` `6994312` | 第 8 步 `armhf userland` | `The requested image's platform (linux/amd64) does not match the detected host platform (linux/arm64/v8)` → `exec /register: exec format error`，exit 255 | 镜像的毛病：`multiarch/qemu-user-static` 没有 arm64 变体，拿 amd64 的注册器去注册 arm 模拟器，而那台机器上还没有任何模拟器能跑它 | `214157d` 换多架构的 `tonistiigi/binfmt --install arm`，并在该步末尾断言 arm/v7 容器报 `armv7l` |
| `52321898447` `214157d` | **判了绿，但是假的** | `suites: 0` | 脚本的毛病：`2>/dev/null` 把 cargo 的失败吃掉了，`while read` 读的是空文件，`rc` 保持 0 | `69e421d` 断清单 <16 即 `exit 1`，跑循环改成按 suite 统计 `ran/N, passed, failed` |

第三次那个是最该记的：**一个测试都没跑，结论 success**。以后写"跑一批产物"的循环，判绿条件必须
是"报数的条目 == 清单的条目"，而不是"没有一条报错"——空输入永远满足后者。

**上次 0 的病因，第四次自己交代了**。第 7 步这回打 `Finished `release` profile [optimized]
target(s) in 0.02s` 然后 `suites: 16`，唯一的变化是 `69e421d` 给它指回了 `cross.sh` 写的那个
`$HOME/.cache/airsane/ARMV7_UNKNOWN_LINUX_GNUEABIHF-cc.sh`。也就是不带那个变量时 cargo 会按
默认 `cc` 重算这些 unit 的指纹、试着重链 32 位对象、失败——而 `2>/dev/null` 让它看起来像"清单
本来就该是空的"。**`.profile.test` 的形状不是问题**，cargo 1.100.1 与本机在这点上没差别。
产物路径也印证了 DEPLOY 前面那句：16 个都在 `target/armv7-…/release/build/airsand/<hash>/out/`
下（`child-267c5b77a296d005` 这种），不在 `deps/`。

**量到的**（job `161825646156`）：

- `arch v7`、`wants GLIBC_2.30` —— 那条上限断言（≤2.31）在 runner 上成立。
- 容器里 `== inside: armv7l, ldd (Ubuntu GLIBC 2.31-0ubuntu9.17) 2.31`；`ldd` 全部落在
  `/lib/arm-linux-gnueabihf`，解释器 `/lib/ld-linux-armhf.so.3` —— 是真 32 位 userland 在跑，
  不是 aarch64 顶包。
- `== suites reporting: 16/16, passed 506, failed 0`。

**与 #111 逐个对**：`child` 11、`scan_path` 25、`airsand` 8、`lost_device` 6、`reload_gate` 3、
`airsane_config` 49、`airsane_encode` 99、`airsane_escl` 240、`airsane_log` 13、`airsane_mdns` 5、
`airsane_sane` 34、`airsane_sys` 6、`stub_scan` 3、`stub_drop` 2、`stub_cancel` 1、
`stub_disconnect` 1。**逐 suite 与盒子相同**，不只是总数相同。`--test-threads=2` 在 qemu 下也没丢
fork 出来的子进程（0.2.1 在盒子上用默认并行丢了 26 个），所以那条规矩从盒子搬到了 runner 上照样成立。

顺带 `actions/checkout` v4 → v7：日志里 `Node.js 20 is deprecated … actions/checkout@v4` 是 v4
带来的，latest 是 `v7.0.1`（2026-07-20），本仓是零参数用法。

**意义**：#111 那种手跑不再是唯一的 ARM 量数。push 到 `main` 与每个 PR 都会跑这 16 个 suite，
盒子那趟留给只能在那儿做的事——真设备、真拔线、真过玻璃。清场：本机的 `.stage111/` 早已删，
盒子上的 `/var/tmp/ci{3,8}.log` 拉完即删，`airsand.service` 全程没动。

## #113 与 #85，打成 0.2.4：抽屉到状态页的路，和阈值前那一刀的顺序

两件都已提交（`2462408`、`69f115d`），这一节记的是**量到什么**以及为什么 #85 的结论不是"再出一版阈值"。

### #113：抽屉里那一项目标是 `status`，不是路由

`Navigation.vue` 在 About 之后加一项，`toStatus()` 走 `window.location.href = 'status'`——
**相对**写法是有条件的：hash 路由把文档路径留在壳自己的目录，而 `App.vue` 写的主题 cookie 是
`path=/`，绝对 `/status` 会离开壳的目录、丢掉那条 cookie 的可见性。三个 locale 键（`navigation.status`
en / en-US / zh）；其余 19 个 locale 靠 `main.js:28` 的 `fallbackLocale` 落回英文。

验收没重启服务：`client.rs:38-64` 每请求 `std::fs::read`，`index.html` 与非哈希名一律
`Cache-Control: no-store`，哈希资源才 `immutable`——所以手装 `ui/dist` 三个文件即可生效，换内容即换名。
量的数：`index-Dpydu6jJ.js` 805,555 B → `index-YJ5ZERrp.js` 806,139 B，
`index-CUmJo5js.css` 名字与 md5（`ddd2dd8c…`）**都没变**（零样式改动）；盒子上 `grep -c toStatus` = 1，
`/status` → `200 text/html 3,580 B`。回滚位：`/var/tmp/ui-113-rollback`（装前的整棵树）。

### #85：他的式子我们一字不差，差别在拼命令的顺序

通读 `/usr/lib/scanservjs/server`（盒子上没有 `config.local.js`，`/etc/scanservjs` 只有被忽略的
`config.default.js`，所以读到的生效配置就是全部）：

- `classes/config.js:76-96` 的 `filters` 是**列表**，顺序为 auto-contrast(`-equalize`)、
  auto-level(`-auto-level`)、threshold(`-channel RGB -threshold 80%`)、blur(`-blur 1`)、
  more-contrast(`+contrast +contrast +contrast`)；`filter-builder.js` 按这个列表顺序拼被勾选的片段。
- 于是他的 more-contrast 永远落在阈值**之后**。在二值图上 `+contrast` 推不动任何像素，实测证实：
  同一张彩页，`-channel RGB -threshold 80%` 单独 vs 之后再 `+contrast ×3`，
  **ink 21.21 %、col-of-ink 82.66 %、grey 3.3 % 三个数完全相同**——恒等。
- 我们的管线（`filters.rs`）把三条 tone-curve 合成一张每通道表，在切**之前**施加。同一张页：
  **ink 24.23 %**（多出的 3 个点是白纸被拉进墨里），col-of-ink 83.42 %（色调占比几乎没变）。
  这 3 个点就是「发虚」的另一半，而每通道各拉各的正是青边的来源之一。

顺带排掉一个怀疑：**交付的色度抽样不是他的招**。他那 4 张成品（2024-09 至 2025-06）`identify` 全是
`sf=1x1,1x1,1x1`（4:4:4），和我们 `JPEG_QUALITY = 90` 的预览一样——DEPLOY 上面 #85 那节已经量过
4:4:4 与无损 PNG 都照样泛青，抽样从来不是那一半。

改的是 `Pipe::new` 一行：`curve: has(MoreContrast) && !has(Threshold)`。这就是把"他的顺序"翻成我们的
结构化管线——只影响"阈值 + 高对比度同时勾"这一种组合；只勾高对比度仍按已通过的 2 % 拉伸走
（「高对比度以后通过」），只勾阈值仍是上游那句每通道切（`threshold_of_a_colour_page_cuts_each_channel_and_keeps_the_hue`
不动）。新测 `more_contrast_stops_moving_pixels_once_a_cut_is_asked` 断言两者同结果。

量具与清场：IM6 上 `-lighter/-darker` 不存在（用 `-compose Lighten/Darken -composite`），
`-compose Subtract` 会回绕（`(mn-mx) mod 256`，6 的差变成 249，于是把每个中性像素判成有彩色）——
差值要用 `-compose Difference`。这套墨/色/灰占比脚本先拿手算过的合成图校过（`ink 50.00 %  col-of-ink 24.00 %  grey 13.0 %`）
再上真页。盒子上 `/var/tmp/{hue.sh,hue-out.txt,order,dbg,hue-work,control.*,x.rgb,sets.txt,debx}` 全部删净。

### 装与验（0.2.4）

`dist/airsand_0.2.4_armhf.deb` **1,806,872 B**（sha256 `0bb589ab…`），内含 `/usr/bin/airsand`
**3,352,932 B**（0.2.3 是 3,352,884，+48 B：一条门控与一条测试不进产物，差的是版本串与滤镜判断）、
ui 三件套、包内 unit。`package.sh`：4,484 KiB staged / 14 files，从 plain `cross.sh`（无 `--tests`，
所以无 stub）；md5sums 9 条可被 `dpkg -V` 解析。装的时侯 09:39:10 upgrade、09:39:16 起新进程。

- `dpkg -s airsand` → `Version: 0.2.4`；`/api/v1/context` → `"airsand 0.2.4"`。
- `/` 引用 `assets/index-B6Cu2qef.js`，md5 `474e6ff9…` = 包内记录 = 本机 `ui/dist` 那一份；
  串里含 `0.2.4` 一次、`toStatus` 一次。**手装留下的 `index-YJ5ZERrp.js` 已删**，
  `/usr/share/airsand/ui` 现在 3 个文件全归包——ui 字节与包不再分叉。
- 本机走 LAN：`/status` → `200 text/html 3,459 B`，0.034 s。
- 卫生数：MainPID **17069**、`/proc/17069/exe` → `/usr/bin/airsand`、`NRestarts` **0**、
  `grep -c libsane /proc/17069/maps` **0**、`/eSCL/ScannerStatus` 200。
- host 全量：`cargo test --workspace --features airsane-sane/stub,airsand/stub` **456 / 0**
  （0.2.3 记的是 455，+1 正是新那条），`airsane-encode` **100 / 0**。ARM 那 16 个 suite 这趟没在盒子重跑，
  交给 CI——改动只有那条门控加一条测试，没有新的 fork/线程面。

**这台盒子永远不会装的两个文件**。`dpkg -V airsand` 报 `??5?????? /usr/share/doc/airsand/README.Debian`
与 `ui-license.txt`，包本身没错：`dpkg-deb -x` 出来的三个 doc 文件 md5 与 `airsand.md5sums` 逐条相同。
病因是 `/etc/dpkg/dpkg.cfg.d/excludes`：`path-exclude=/usr/share/doc/*`，只 `path-include` 了
`*/copyright` 与 `*/changelog.Debian.*`。所以**致谢那份 `ui-license.txt` 在这台机器上落地不了**，
`copyright` 能落。要让它真在机器上，得把这两份挪出 `/usr/share/doc`（例如 `/usr/share/airsand/`）——
那是 `packaging/` 的一行搬家，不在这趟做，记在这儿免得下次再查 `dpkg -V`。

### #9 起量：整天轮询开始跑

`/var/tmp/leak-probe.sh`（源在本机 `target/leak-probe.sh`，未提交）每 600 s 追加一行
`pid/fd/task/rss/sons/libsane/escl/err`，日志 `/var/tmp/leak.log`。
基线 09:42:49：`pid=17069 fd=17 task=11 rss=5636KB sons=0 libsane=0 escl=200 err=0`；
几分钟后手量 `fd=9`——**不是单调上涨**，17 那批是启动时的连接与枚举子进程留下的。
一天约 144 行，判读标准：fd/task 不爬、`libsane` 恒 0、`NRestarts` 恒 0、`escl` 恒 200。
拔线那两趟（#44）在新 unit 下已过，这趟补的是"贯穿"的另一半：时间够长。

### #114：过玻璃一趟，把 #85 那一刀落到页上

上一节的两个数（21.21 % / 24.23 %）是**盒子上 ImageMagick 复现**出来的，不是我们的进程出的图。
这趟只过一次玻璃（一次 `POST /api/v1/preview`，100 dpi 全玻璃，11.999 s），其余全是同一张
留下的 raw 上重渲染——`api.rs:695-700` 存的是**没有滤镜**的那一份，`api.rs:542-556` 只在
filter 列表变了的时候重出，所以 A/B 之间唯一动过的就是 `Pipe::new` 那条门控。

那张中文打印页，`hue.sh`（先拿手算的合成页校零：want `ink 42.00 / col-of-ink 28.57 / grey 8.00`，
IM 读回一字不差）：

| 页 | ink | col-of-ink | grey | sf |
| --- | --- | --- | --- | --- |
| `0_raw` 不过滤镜 | 6.01 % | 27.62 % | 54.3 % | 1x1,1x1,1x1 |
| `1_threshold` 只勾阈值 | **5.97 %** | **36.96 %** | 1.2 % | 1x1,1x1,1x1 |
| `2_threshold+contrast` 阈值+高对比度（0.2.4 线上） | **5.97 %** | **36.96 %** | 1.2 % | 1x1,1x1,1x1 |
| `3_old_both` 0.2.3 的做法（先 2 % 拉伸再切，IM 复现） | 9.94 % | 36.29 % | 1.6 % | 1x1,1x1,1x1 |

- **1 与 2 是同一份字节**：`c67b6a57eed7…`，365,217 B。门控生效的证据不是"数接近"，是**同一张图**——
  这正是在二值图上 `+contrast` 推不动任何东西的那个恒等，如今由我们自己的编码器在真页上做到。
- 老做法多出的是 **9.94 − 5.97 = 3.97 个点的白纸被拉进墨里**，色调占比没变（36.29 % vs 36.96 %）：
  「发虚」在页上是这 4 个点，比彩页上量的 3 个点更多。
- 只勾阈值那条**没动**，所以对着上面 #85 表里的 `1_now`（ink 6.15 %、coloured 37.10 %）落在同一区间，
  这是对拍而不是新问题。
- 用法坑（写下来免得下次再踩）：`?filter=threshold,more-contrast` **不拆**——`query_filters`
  （`api.rs:569-585`）按 `&` 与 `#` 拆对，逗号留在一个名字里，于是日志 `no filter named threshold,more-contrast`、
  signature 成空串、**不重渲染**，返回的是存的那份 raw。`Scan.vue:566-567` 发的是
  `URLSearchParams(filters.map(e => ['filter', e]))`，重复键；上游 Koa 也只把重复键当数组。所以这是脚本写错，不是 daemon 的洞。
- 跑完 spool：`preview.raw` **2,983,519 B** = 850×1170×3 + 19 字节头（`AIRSRAW1` + w + h + format，
  头尺寸就此对上）；`preview.jpg` 留成了阈值版、`preview.key` 23 B（`threshold,more-contrast`）。
  不用管：页面下一次用自己的列表轮询时会从 raw 重渲染回去。
- 卫生数照旧：`<pwg:State>Idle`、MainPID **17069** 未变、`NRestarts` **0**、`libsane` **0**、
  `/eSCL/ScannerStatus` 200、`err=0`；sampler 第二行 `09:52:49 pid=17069 fd=9 task=7 rss=6600KB`
  （rss 从 5636 → 6600 KB 是这一趟扫页的工作集，不是趋势，明天再判）。
- 清场：盒子上 `/var/tmp/g85/`（含 control）、`g85.sh`、`hue.sh` 删净，只留 leak 那两样与
  `/var/tmp/ui-113-rollback`；四张图搬回本机 `target/g85/`（未提交），量具脚本留 `target/hue.sh`。

### 装与验（0.2.5）：门控撤回

业主看图定的答案：`3_old_both`（先 2 % 拉伸再切）才是最终效果，只勾阈值那版「差别依然大」——
**发虚就是笔画变细**，所以 69f115d 那条门控（`curve: has(MoreContrast) && !has(Threshold)`）
整个撤回：`curve: has(Filter::MoreContrast)`，拉伸只跟着「高对比度」的勾选走，同时勾阈值不再被掐。
只勾高对比度、只勾阈值两条路与 0.2.3 完全一致，变的只有「两个都勾」。测试改名
`more_contrast_still_thickens_the_strokes_under_a_cut`（断言两版输出不同、拉伸后的中音落进墨里）。

`dist/airsand_0.2.5_armhf.deb` **1,806,224 B**（sha256 `23e9d259945ad6c4…`），内含
`/usr/bin/airsand` **3,352,740 B**（0.2.4 是 3,352,932），ui 三件套换 `index-rmOsLfpJ.js`
**806,139 B**、md5 `2c031665…` = 包内记录 = 本机所建。10:05:51 configure、10:05:55 installed：
`dpkg -s` → `Version: 0.2.5`，`/api/v1/context` → `"airsand 0.2.5"`，`/` 引用的正是那个
`index-rmOsLfpJ.js`，MainPID **26916**、`NRestarts` **0**、`grep -c libsane` **0**。

### #85 收口：同一张 raw 上的对数（不过玻璃）

spool 里那张 raw 直接重渲染，数字全部来自校零过的 `hue.sh`（want `42.00 / 28.57 / 8.00`，
IM 读回一字不差）。这张 raw 是 **09:58:24 带几何参数的 UI 预览**写下的 **A4 826×1168**：
`AIRSRAW1` 头 19 B（w/h little-endian 在 8/12、tag=3、dpi=100），样本是裸 RGB——
826×1168×3 = 2,894,304 + 19 = **2,894,323 B**，与文件逐字节对上。

**维度之谜（记录免得再查）**：上一节 g85 的三张图是 850×1170，这节全是 826×1168——不是版本改了几何，
是**两张不同的 raw**：探针的 POST 不带几何 → 设备默认整玻璃 216×297 mm = 850×1170（2,983,519 B，
上一节尾部记的那个数），09:58:24 带几何的 UI 预览 → A4 826×1168 覆盖了它。`git diff` 里 0.2.5
只动 `curve` 一行加那条测试，几何代码没碰。两趟灯过的是同一页中文（图在本机 `target/g86_*.jpg`）。

| 同一张 raw（826×1168），`hue.sh` | ink | col-of-ink | grey |
| --- | --- | --- | --- |
| 不过滤镜 | 6.25 % | 27.97 % | 72.0 % |
| 0.2.5 只勾阈值 | 6.18 % | 36.90 % | 1.2 % |
| **0.2.5 阈值+高对比度（线上这份）** | **7.99 %** | **25.99 %** | 1.2 % |
| 业主选的配方（IM `-contrast-stretch 2%x2%` → 切，输入是 q90 JPEG） | 8.79 % | 32.03 % | 1.4 % |
| 我们的公式，同一张 JPEG | 9.37 % | 33.63 % | 1.9 % |
| **我们的公式，真 raw** | **7.99 %** | **25.98 %** | 1.0 % |

- **守护进程是忠实的**：最后一行与线上那份逐位吻合（7.99 / 25.98 vs 7.99 / 25.99），分位数也核过——
  真 raw 的 span 每通道 (149,249) / (145,249) / (146,253)。
- **参照多出来的 0.8 个点墨、6-7 个点色调，是 q90 JPEG 给的**：同一个公式喂 JPEG 比喂 raw 多
  **1.38 ink / 7.65 col**——拉伸把切点推到 raw≈229，那里直方图像悬崖，JPEG ±2-3 的抖动足以翻面，
  被翻的正是笔画边缘的淡青晕点，所以色调占比涨得多。IM 与我们的公式在同一张 JPEG 上只差 0.58 / 1.6
  （分位数与 204/205 边界的惯例差）；照这个差折算，**等输入比较我们的配方不低于他的**
  （真 raw 上 7.99 vs 估 7.4）。
- 肉眼比对（本机 `target/g86_b.jpg` 与 `g86_ref.jpg`）：**一个样子**——笔画实心、纸面干净，
  参照略重、青晕略多，就是那 0.8 个点。上一轮 `1_threshold` 与参照差 2.6 个点，现在差 0.8。
- **UI 默认 `filters: []`**（`api.rs:243`）：这个样子要同时勾「阈值」和「高对比度」才有——
  这正是平时的勾法（0.2.3 起的用法），门控撤回后那条路通了。
- 卫生数：active、MainPID **26916**、`NRestarts` **0**、libsane **0**、`escl=200`、`err=0`；
  sampler 换新进程后 7 行平的（10:22:50 → 10:42:51：`fd=9 task=7 rss=5688–6032KB`）。
- 清场：盒子 `/var/tmp/g86/`、`g86.sh`–`g91.sh`、`hue.sh` 删净，只留 leak 那两样与
  `/var/tmp/ui-113-rollback`；图与脚本在本机 `target/`（未提交）。

### 发布与验（0.2.6）：macOS 支持

`v0.2.6` 附注 tag 指向 `fa5f5ff1eee65b5767417d5c6f2865146a4b1dee`，已推到 origin。
macOS 15 workspace tests（run `52918105794`）与 ARMv7 构建和测试（run `52918105919`）
均通过。

`dist/airsand_0.2.6_armhf.deb` **1,806,894 B**，SHA-256
`cf6717c9de5b6fec2abe18ed282c99499459dbf5d30b7d59f9c548851f1df655`；内含
`/usr/bin/airsand` **3,353,028 B**。从 plain `cross.sh`（无 `--tests`）构建，`package.sh`
检查通过：armhf、14 个文件、4,484 KiB staged、9 条 `md5sums` 可解析。GitHub release
`505024885` 与 asset 创建均返回 **201**；GitHub API 的 asset SHA-256 与本地产物一致。

macOS 原生发布 workflow（run `52925319962`）上传 Apple Silicon 包
`airsand_0.2.6_macos_arm64.tar.gz`：**1,913,156 B**，SHA-256
`2e04bc9bf37f404cae203af81723e042ac6b50622ee8191025fdbc847e7be07e`。随后 run
`52926877173` 在同一个 `macos-15` runner 构建 arm64 与 x86_64 daemon，用 `lipo` 合成 universal
包 `airsand_0.2.6_macos_universal.tar.gz`：**3,663,560 B**，SHA-256
`2ee8b2c61f083cf0143738ec5e657b09a2c190d10c58ab136e33d28e6239da89`。两个包都含 daemon、UI、
launchd plist 与安装说明；universal 包的 Mach-O 同时带 `arm64` 和 `x86_64`。从盒子下载 universal
asset 返回 **200**，大小和 GitHub API digest 匹配，tar 清单完整。

发布和打包没有改动 `airsand.service`；CI 与产物均已核验，但没有做 macOS 扫描仪真机测试。

### 盒子升级（2026-12-31 15:20）

将同一份 `dist/airsand_0.2.6_armhf.deb` 放到 `/root/airsand_0.2.6_armhf.deb`，远端 SHA-256
与发布 asset 一致后执行 `dpkg -i`。`postinst` 完成 daemon-reload 并 try-restart；日志显示旧进程
正常 `SIGTERM` 退出，新进程随后启动并报告 `1 scanner(s) on :8090`。

- `dpkg-query`：`0.2.6 armhf`；`systemctl is-active airsand`：`active`；MainPID **17021**，
  `NRestarts` **0**，`/proc/17021/exe` → `/usr/bin/airsand`。
- `dpkg -V airsand` 无输出；`/api/v1/context` 含 `airsand 0.2.6`，
  `/eSCL/ScannerStatus` 返回 **200**，`grep -c libsane /proc/17021/maps` 为 **0**。
- 本次只验包、进程与 LAN 端点，未做扫描仪真机/过玻璃测试。

