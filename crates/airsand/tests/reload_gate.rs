//! A gate swapped on a socket that is already bound: the one thing the address watcher
//! buys, and the part of it that a unit test of `access.conf` cannot show.
//!
//! The file's own half is settled in `airsane-config`: `local on *` is expanded from the
//! route tables at the moment the file is read, so reading the same text again after a
//! prefix moves gives a different answer, and the new answer is the one that is wanted.
//! What is left, and what this file is about, is whether a daemon that is *already
//! answering the LAN* can be handed that new answer without moving its socket — the
//! reload has to stop the accept loop, take the gate the caller re-read, and go on serving
//! from the listener it had, so that the client refused before the swap is answered after
//! it.
//!
//! The reload is named here too. A journal line that says only "re-read the files" cannot
//! tell an operator whether the router moved or a person sent a signal, which is the
//! question they are asking.

#![cfg(unix)]

use airsane_config::OptionsFile;
use airsane_escl::{Config, Gate, Model, ReloadReason, Server, Stop};
use airsane_sane::{Constraint, DeviceInfo, Kind, OptionDescriptor, Unit, Value};
use std::io::{Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc::channel;
use std::sync::Arc;

/// A file in the shape `access.conf` has: one line, quoted as the reason, and everything
/// beside it not covered by it. `covers` stands in for the route tables the line was
/// expanded from, `follows` for whether the line was written as `local on …` at all.
struct Rules {
    covers: bool,
    follows: bool,
}

impl Gate for Rules {
    fn refusal(&self, _peer: IpAddr) -> Option<String> {
        (!self.covers).then(|| "refused by access.conf: allow local on lo".to_string())
    }

    fn responds_to_addresses(&self) -> bool {
        self.follows
    }
}

/// The smallest device the server accepts: one resolution, so that describing it works
/// and there is a status page to be answered with.
fn scanner() -> Model {
    Model::new(
        DeviceInfo {
            name: "test:flat".into(),
            vendor: "TEST".into(),
            model: "FLATBED".into(),
            stype: "flatbed scanner".into(),
        },
        vec![OptionDescriptor {
            index: 1,
            name: "resolution".into(),
            title: "Resolution".into(),
            desc: String::new(),
            kind: Kind::Int,
            unit: Unit::Dpi,
            size: 4,
            cap: 0,
            constraint: Constraint::Range {
                min: Value::Int(75),
                max: Value::Int(600),
                quant: Some(Value::Int(25)),
            },
        }],
    )
}

fn config(covers: bool, follows: bool) -> Config {
    Config {
        port: 0,
        base_path: String::new(),
        hostname: "stub".into(),
        webinterface: false,
        icon: None,
        options: OptionsFile::empty(),
        job_timeout: std::time::Duration::from_secs(120),
        mdns_secure: false,
        gate: Some(Arc::new(Rules { covers, follows })),
        client_dir: None,
        spool: None,
        keep: Default::default(),
        ocr: None,
    }
}

fn server(covers: bool, follows: bool) -> Arc<Server> {
    let (server, skipped) = Server::new(&config(covers, follows), vec![scanner()]);
    assert!(skipped.is_empty(), "{skipped:?}");
    Arc::new(server)
}

/// One question asked over a real socket, so that the answer is the gate's rather than the
/// router's. `None` is the silence a refusal is: the connection closed with nothing on it.
fn ask(addr: SocketAddr) -> Option<String> {
    let mut sock = TcpStream::connect(addr).expect("the listener is still bound");
    let _ = sock.write_all(b"GET /eSCL/ScannerStatus HTTP/1.1\r\nHost: printer\r\n\r\n");
    let _ = sock.shutdown(Shutdown::Write);
    let mut text = String::new();
    match sock.read_to_string(&mut text) {
        Ok(_) if !text.is_empty() => Some(text),
        _ => None,
    }
}

/// The reload the watcher asks for is answered on the socket the daemon already had, and
/// the client it refused before the reload is served after it.
#[test]
fn a_gate_read_again_on_the_same_socket_starts_answering() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("loopback binds");
    let addr = listener
        .local_addr()
        .expect("a bound listener knows its own address");
    let server = server(false, true);
    assert!(
        server.gate_follows_addresses(),
        "a file whose line is `local on …` is the watcher's business"
    );

    // The daemon's own loop: serve, stop when asked, wait for the files to be read
    // again, serve from the same listener. Whoever calls `serve` is what re-reads, so
    // this is `main`'s shape rather than a second mechanism standing beside it.
    let (stopped, reasons) = channel::<ReloadReason>();
    let (resume, wait) = channel::<()>();
    let looped = Arc::clone(&server);
    let serving = std::thread::spawn(move || loop {
        match looped.serve(&listener) {
            Ok(Stop::Reload) => {}
            Ok(Stop::Exit) | Err(_) => break,
        }
        let reason = looped.take_reload_reason();
        if stopped.send(reason).is_err() || wait.recv().is_err() {
            break;
        }
    });

    assert_eq!(
        ask(addr),
        None,
        "the file read while the box was elsewhere refuses the address it has since moved to"
    );

    server.request_reload_for(ReloadReason::Address);
    assert_eq!(
        reasons.recv(),
        Ok(ReloadReason::Address),
        "the accept loop stops on the request rather than waiting for the next client"
    );
    assert_eq!(
        server.take_reload_reason(),
        ReloadReason::Asked,
        "the reason is read once, so the next ask starts from the plain meaning again"
    );

    // The same text, read again now that the prefix has moved. Everything else about
    // the daemon stays where it was: the listener, the scanner, the jobs.
    server.set_config(&config(true, true));
    resume
        .send(())
        .expect("the loop is waiting to be told to serve again");

    let answered = ask(addr).expect("the re-read file answers the address it now covers");
    assert!(answered.starts_with("HTTP/1.1 200"), "{answered}");
    assert!(answered.contains("<pwg:State>Idle"), "{answered}");
    assert_eq!(server.scanners().len(), 1, "with the scanner it already had");

    server.request_stop();
    serving.join().expect("the serving loop ends on the stop");
}

/// A file of written-out numbers is the same statement whatever the kernel does, so a
/// watcher has to be able to be told that — mid-run, by the file the operator just saved.
#[test]
fn a_file_that_says_nothing_about_this_box_is_not_a_reason_to_reload() {
    let server = server(true, false);
    assert!(
        !server.gate_follows_addresses(),
        "`allow 192.168.1.0/24` does not care where the box is standing"
    );
    // Not a question answered once at start: a file can gain its first `local on` line
    // while the daemon runs, and the reload that notices that file is the one that then
    // needs noticing a second time for the address.
    server.set_config(&config(true, true));
    assert!(server.gate_follows_addresses());
}

/// The reason the journal prints, and the code that carries it across the atomic.
#[test]
fn a_reload_says_which_of_the_two_things_asked_for_it() {
    assert_eq!(ReloadReason::Asked.what(), "asked for");
    assert!(
        ReloadReason::Address.what().contains("address of the box"),
        "the line has to blame the router rather than a person: {}",
        ReloadReason::Address.what()
    );
    // The codes are all that cross the flag, so a third reason cannot be added without
    // one of these assertions noticing that it was never read back.
    let server = server(true, true);
    assert_eq!(server.take_reload_reason(), ReloadReason::Asked);
    server.request_reload_for(ReloadReason::Address);
    assert!(server.reload_pending());
    assert_eq!(server.take_reload_reason(), ReloadReason::Address);
    assert_eq!(server.take_reload_reason(), ReloadReason::Asked);
    server.request_reload();
    assert_eq!(server.take_reload_reason(), ReloadReason::Asked);
}
