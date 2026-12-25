//! The command line, which is the whole of the C++ daemon's configuration: there
//! is no `airsaned.conf`, only these flags and the three files they name.
//!
//! Two places where this parser refuses what `airsaned` accepts, both deliberate.
//! A boolean is `true` or `false` here; upstream compares the text with `"true"`
//! (`server.cpp:215-225`), so a unit file that says `--hotplug=1` silently turns
//! hotplug off. And a number is the whole string here; upstream reads it through
//! `std::istringstream`, which stops at the first non-digit, so
//! `--listen-port=8090x` listens on 8090. Both typos are worth the one line it
//! costs to say so, and a startup failure is seen the once whereas a silent
//! behaviour change is not seen at all.

use std::path::PathBuf;
use std::time::Duration;

/// What the C++ daemon listens on. The Rust one starts elsewhere while both run;
/// see [`Defaults`].
pub const DEFAULT_PORT: u16 = 8090;

/// Where the shipped unit file expects its three files.
pub const DEFAULT_OPTIONS_FILE: &str = "/etc/airsane/options.conf";
pub const DEFAULT_IGNORE_LIST: &str = "/etc/airsane/ignore.conf";
pub const DEFAULT_ACCESS_FILE: &str = "/etc/airsane/access.conf";

/// The two defaults that cannot be upstream's while the C++ daemon is still the
/// one in service: its port, and the fact that it announces by default. Everything
/// else is the table `airsaned --help` prints.
#[derive(Debug, Clone, Copy)]
pub struct Defaults {
    pub listen_port: u16,
    pub mdns_announce: bool,
}

impl Defaults {
    /// Upstream's own table, for the day this daemon replaces that one.
    pub const UPSTREAM: Defaults = Defaults {
        listen_port: DEFAULT_PORT,
        mdns_announce: true,
    };
}

/// Where the URLs handed to a client say this box is called.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hostname {
    /// `gethostname`, which is what the daemon answers with unless
    /// `--announce-base-url` says otherwise.
    System,
    /// Spelled out in the base url.
    Given(String),
    /// `%h` and `%H`: the name avahi publishes, short form or fully qualified.
    /// Only avahi can answer these, so they are resolved at startup rather than
    /// at parse time.
    Avahi { fqdn: bool },
}

impl Hostname {
    /// `system` from `gethostname`, and `avahi` the FQDN avahi-daemon publishes if
    /// the client could be asked. `%h` is that FQDN with its first label dropped,
    /// which is upstream's `mdnspublisher-avahi.cpp:235-244`; where avahi cannot be
    /// asked, both fall back to the name this host answers with.
    pub fn resolve(&self, system: &str, avahi: Option<&str>) -> String {
        match self {
            Hostname::Given(name) => name.clone(),
            Hostname::System => system.to_string(),
            Hostname::Avahi { fqdn: false } => avahi
                .map(|fqdn| fqdn.split('.').next().unwrap_or(fqdn).to_string())
                .unwrap_or_else(|| system.to_string()),
            Hostname::Avahi { fqdn: true } => {
                avahi.map(str::to_string).unwrap_or_else(|| system.to_string())
            }
        }
    }
}

/// Everything the daemon was told. The names are upstream's, so that a working
/// systemd unit is a working systemd unit.
#[derive(Debug, Clone)]
pub struct Options {
    pub listen_port: u16,
    /// Upstream binds one socket per address of this interface. This daemon binds
    /// the wildcard instead, which is what survives a dynamic address being
    /// withdrawn under it, so the name is only a description of where the box is
    /// reachable. `access.conf`'s `local on <interface>` is what actually narrows
    /// who is answered.
    pub interface: String,
    pub unix_socket: String,
    pub access_log: String,
    pub hotplug: bool,
    pub reload_delay: u32,
    pub network_hotplug: bool,
    pub mdns_announce: bool,
    pub announce_secure: bool,
    pub announce_base_url: String,
    pub web_interface: bool,
    pub reset_option: bool,
    pub disclose_version: bool,
    pub random_paths: bool,
    pub compatible_path: bool,
    pub local_scanners_only: bool,
    pub persistent_sane_init: bool,
    pub job_timeout: Duration,
    pub purge_interval: Duration,
    pub options_file: PathBuf,
    pub ignore_list: PathBuf,
    pub access_file: PathBuf,
    pub debug: bool,
    pub hostname: Hostname,
    /// The base url's path, without its trailing slash: every URI the daemon hands
    /// out starts with it.
    pub base_path: String,
    /// Things worth saying that are not reasons to stop. Upstream writes these to
    /// `std::clog`, which it silences unless `--debug=true`.
    pub warnings: Vec<String>,
    /// The option names that were actually typed, in order, repeats included. A
    /// daemon that does not implement every knob has to be able to say so about the
    /// ones somebody asked for, rather than about a default nobody set.
    pub given: Vec<String>,
}

impl Options {
    fn new(defaults: Defaults) -> Options {
        Options {
            listen_port: defaults.listen_port,
            interface: String::new(),
            unix_socket: String::new(),
            access_log: String::new(),
            hotplug: true,
            reload_delay: 1,
            network_hotplug: true,
            mdns_announce: defaults.mdns_announce,
            announce_secure: false,
            announce_base_url: String::new(),
            web_interface: true,
            reset_option: false,
            disclose_version: true,
            random_paths: false,
            compatible_path: true,
            local_scanners_only: false,
            persistent_sane_init: false,
            job_timeout: Duration::from_secs(crate::DEFAULT_JOB_TIMEOUT_SECS),
            purge_interval: Duration::from_secs(crate::DEFAULT_PURGE_INTERVAL_SECS),
            options_file: PathBuf::from(DEFAULT_OPTIONS_FILE),
            ignore_list: PathBuf::from(DEFAULT_IGNORE_LIST),
            access_file: PathBuf::from(DEFAULT_ACCESS_FILE),
            debug: false,
            hostname: Hostname::System,
            base_path: String::new(),
            warnings: Vec::new(),
            given: Vec::new(),
        }
    }
}

/// A command line the daemon will not run with. Upstream sends the complaints to
/// stderr and the table to stdout, and shows the table only for the tokens it did
/// not recognise — so the two are kept apart here too.
#[derive(Debug, Default, Clone)]
pub struct Failure {
    pub messages: Vec<String>,
    /// Print [`table`] after the messages: `--help`, an unknown option, or an
    /// option given without its value.
    pub show_table: bool,
}

impl Failure {
    /// The user asked what the options are; nothing went wrong.
    pub fn is_help(&self) -> bool {
        self.messages.is_empty()
    }
}

/// Every option upstream accepts, in its order, with the description it prints.
/// The table is the record of the interface, which is why the wording is copied
/// rather than rewritten: `tests/help-cpp.txt` is the live daemon's own output and
/// the two are compared verbatim.
const FLAGS: &[(&str, &str, &str)] = &[
    ("listen-port", "8090", "listening port"),
    ("interface", "", "listen on named interface only"),
    ("unix-socket", "", "listen on named unix socket"),
    ("access-log", "", "HTTP access log, - for stdout"),
    ("hotplug", "true", "repeat scanner search on hotplug event"),
    (
        "reload-delay",
        "1",
        "how long a hotplug reload is delayed (seconds)",
    ),
    (
        "network-hotplug",
        "true",
        "restart server on network change",
    ),
    ("mdns-announce", "true", "announce scanners via mDNS"),
    ("announce-secure", "false", "announce secure connection"),
    (
        "announce-base-url",
        "",
        "optional base url, overrides listen-port and announce-secure options",
    ),
    ("web-interface", "true", "enable web interface"),
    ("reset-option", "false", "allow server reset from web interface"),
    (
        "disclose-version",
        "true",
        "disclose version information in web interface",
    ),
    (
        "random-paths",
        "false",
        "prepend a random uuid to scanner paths",
    ),
    (
        "compatible-path",
        "true",
        "use /eSCL as path for first scanner",
    ),
    ("local-scanners-only", "false", "ignore SANE network scanners"),
    (
        "persistent-sane-init",
        "false",
        "keep SANE initialized for the process lifetime rather than per reload (avoids a file descriptor leak, see issue #154; do not enable with a backend that needs sane_exit() between scans, see issue #149)",
    ),
    ("job-timeout", "120", "timeout for idle jobs (seconds)"),
    (
        "purge-interval",
        "5",
        "how often job lists are purged (seconds)",
    ),
    (
        "options-file",
        DEFAULT_OPTIONS_FILE,
        "location of device options file",
    ),
    (
        "ignore-list",
        DEFAULT_IGNORE_LIST,
        "location of device ignore list",
    ),
    ("access-file", DEFAULT_ACCESS_FILE, "location of access file"),
    ("debug", "false", "log debug information to stderr"),
];

/// The default a flag prints with, which is upstream's except for the two the
/// build overrides.
fn printed_default(name: &str, defaults: &Defaults) -> String {
    let from_table = || FLAGS.iter().find(|(n, _, _)| *n == name).map(|(_, d, _)| *d);
    match name {
        "listen-port" => defaults.listen_port.to_string(),
        "mdns-announce" => defaults.mdns_announce.to_string(),
        other => from_table().unwrap_or(other).to_string(),
    }
}

/// The `--help` body, in upstream's shape: `" --name=default"` then a tab then the
/// description, one line per option and `--help` last, all of it on stdout.
pub fn table(defaults: &Defaults) -> String {
    let mut out = String::from("options, and their defaults, are:\n");
    for (name, _, info) in FLAGS {
        out.push_str(&format!(
            " --{name}={}\t{info}\n",
            printed_default(name, defaults)
        ));
    }
    out.push_str(" --help\tshow this help\n");
    out
}

fn is_known(arg: &str) -> bool {
    let Some(name) = arg.strip_prefix("--") else {
        return false;
    };
    FLAGS.iter().any(|(n, _, _)| *n == name)
}

/// Upstream's wording, because a person reading a failure may have read the C++
/// daemon's.
fn bad(option: &str, value: &str, failure: &mut Failure) {
    failure
        .messages
        .push(format!("invalid {option}: {value} (want true or false)"));
}

fn boolean(option: &str, value: &str, failure: &mut Failure) -> bool {
    match value {
        "true" => true,
        "false" => false,
        other => {
            bad(option, other, failure);
            false
        }
    }
}

fn seconds(option: &str, value: &str, least: i64, failure: &mut Failure) -> Option<u64> {
    // Upstream parses seconds as `int` and then bounds them; reload-delay is the
    // only one allowed to be zero, because a zero there means "reload at once".
    match value.parse::<i64>() {
        Ok(n) if n >= least => Some(n as u64),
        _ => {
            failure
                .messages
                .push(format!("invalid {option}: {value}"));
            None
        }
    }
}

/// The pieces of `--announce-base-url`. Not a URL parser in general: it splits
/// where upstream's `basic/url.cpp:45-83` splits, including the host:port it finds
/// in a url that has no `://` at all.
#[derive(Debug, Default)]
struct BaseUrl {
    protocol: String,
    user: String,
    password: String,
    host: String,
    port: String,
    path: String,
}

fn base_url(text: &str) -> BaseUrl {
    let mut url = BaseUrl::default();
    let mut rest = text;
    if let Some(after) = text.split_once("://") {
        url.protocol = after.0.to_string();
        rest = after.1;
    }
    if let Some((credentials, authority)) = rest.split_once('@') {
        match credentials.split_once(':') {
            Some((user, password)) => {
                url.user = user.to_string();
                url.password = password.to_string();
            }
            None => url.user = credentials.to_string(),
        }
        rest = authority;
    }
    let (authority, path) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, String::new()),
    };
    url.path = path;
    // A bracketed address is upstream's blind spot and every client's IPv6 literal,
    // so it is handled here even though `airsaned` would split `[::1]` at its first
    // colon and produce nonsense.
    if let Some(bracketed) = authority.strip_prefix('[').and_then(|a| a.split_once(']')) {
        url.host = bracketed.0.to_string();
        url.port = bracketed.1.trim_start_matches(':').to_string();
    } else if let Some((host, port)) = authority.split_once(':') {
        url.host = host.to_string();
        url.port = port.to_string();
    } else {
        url.host = authority.to_string();
    }
    url
}

/// Read the command line. `defaults` carries the port and the announcing default a
/// given build starts from; everything else is upstream's table.
///
/// Internal flags — how the daemon asks a child to hold a device — are not part of
/// this interface and belong to the binary; the caller checks for them first.
pub fn parse(argv: &[String], defaults: Defaults) -> Result<Options, Failure> {
    let mut opts = Options::new(defaults);
    let mut failure = Failure::default();
    let mut port_text = defaults.listen_port.to_string();
    let mut given_url: Option<String> = None;

    for arg in argv {
        // Only `--name=value` carries a value. `--hotplug true` is two tokens
        // upstream does not know, and a bare `--hotplug` is an error rather than
        // an implied `true`.
        let Some((name, value)) = arg
            .strip_prefix("--")
            .and_then(|rest| rest.split_once('='))
        else {
            failure.show_table = true;
            if arg != "--help" {
                if is_known(arg) {
                    failure
                        .messages
                        .push(format!("missing argument for option {arg}"));
                } else {
                    failure
                        .messages
                        .push(format!("unknown option: {arg}"));
                }
            }
            continue;
        };

        if FLAGS.iter().any(|(n, _, _)| *n == name) {
            opts.given.push(name.to_string());
        }

        match name {
            "listen-port" => port_text = value.to_string(),
            "interface" => opts.interface = value.to_string(),
            "unix-socket" => opts.unix_socket = value.to_string(),
            "access-log" => opts.access_log = value.to_string(),
            "hotplug" => opts.hotplug = boolean(name, value, &mut failure),
            "reload-delay" => {
                if let Some(n) = seconds(name, value, 0, &mut failure) {
                    opts.reload_delay = n as u32;
                }
            }
            "network-hotplug" => opts.network_hotplug = boolean(name, value, &mut failure),
            "mdns-announce" => opts.mdns_announce = boolean(name, value, &mut failure),
            "announce-secure" => opts.announce_secure = boolean(name, value, &mut failure),
            "announce-base-url" => {
                opts.announce_base_url = value.to_string();
                given_url = Some(value.to_string());
            }
            "web-interface" => opts.web_interface = boolean(name, value, &mut failure),
            "reset-option" => opts.reset_option = boolean(name, value, &mut failure),
            "disclose-version" => opts.disclose_version = boolean(name, value, &mut failure),
            "random-paths" => opts.random_paths = boolean(name, value, &mut failure),
            "compatible-path" => opts.compatible_path = boolean(name, value, &mut failure),
            "local-scanners-only" => {
                opts.local_scanners_only = boolean(name, value, &mut failure)
            }
            "persistent-sane-init" => {
                opts.persistent_sane_init = boolean(name, value, &mut failure)
            }
            "job-timeout" => {
                if let Some(n) = seconds(name, value, 1, &mut failure) {
                    opts.job_timeout = Duration::from_secs(n);
                }
            }
            "purge-interval" => {
                if let Some(n) = seconds(name, value, 1, &mut failure) {
                    opts.purge_interval = Duration::from_secs(n);
                }
            }
            "options-file" => opts.options_file = PathBuf::from(value),
            "ignore-list" => opts.ignore_list = PathBuf::from(value),
            "access-file" => opts.access_file = PathBuf::from(value),
            "debug" => opts.debug = boolean(name, value, &mut failure),
            // `--help=x` is not the help and not an option, which is upstream's
            // answer too.
            _ => {
                failure.show_table = true;
                failure
                    .messages
                    .push(format!("unknown option: {arg}"));
            }
        }
    }

    // The base url is applied after the whole line has been read because it
    // overrides the flags ahead of it and behind them alike (server.cpp:230-265).
    if let Some(text) = given_url {
        let url = base_url(&text);
        match url.protocol.as_str() {
            "" => {}
            "http" => opts.announce_secure = false,
            "https" => opts.announce_secure = true,
            other => failure
                .messages
                .push(format!("invalid protocol: {other}")),
        }
        if !url.user.is_empty() || !url.password.is_empty() {
            failure
                .messages
                .push("cannot specify user name in base url".to_string());
        }
        if !url.host.is_empty() {
            opts.hostname = match url.host.as_str() {
                "%h" => Hostname::Avahi { fqdn: false },
                "%H" => Hostname::Avahi { fqdn: true },
                other => Hostname::Given(other.to_string()),
            };
        }
        opts.base_path = url.path.trim_end_matches('/').to_string();
        if !url.port.is_empty() && url.port != "%p" {
            port_text = url.port;
        }
    }

    match port_text.parse::<u16>() {
        Ok(port) => opts.listen_port = port,
        Err(_) => {
            failure
                .messages
                .push(format!("invalid port number: {port_text}"))
        }
    }

    // Upstream only warns, through a stream it has silenced unless --debug is on.
    // A job that is reclaimed before it is even looked at is worth saying out loud.
    if opts.job_timeout <= opts.purge_interval {
        opts.warnings
            .push("job timeout must be greater than purge interval".to_string());
    }

    if !failure.messages.is_empty() || failure.show_table {
        return Err(failure);
    }
    Ok(opts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|a| (*a).to_string()).collect()
    }

    fn run(list: &[&str]) -> Options {
        run_with(list, Defaults::UPSTREAM)
    }

    fn run_with(list: &[&str], defaults: Defaults) -> Options {
        match super::parse(&args(list), defaults) {
            Ok(opts) => opts,
            Err(failure) => panic!("command line refused: {failure:?}"),
        }
    }

    fn refusal(list: &[&str]) -> Failure {
        super::parse(&args(list), Defaults::UPSTREAM).unwrap_err()
    }

    /// The empty line is what the daemon runs with, and it has to agree with the
    /// C++ one on everything this build does not deliberately change.
    #[test]
    fn defaults_are_the_other_daemons() {
        let opts = run(&[]);
        assert_eq!(opts.listen_port, DEFAULT_PORT);
        assert!(opts.hotplug);
        assert!(opts.network_hotplug);
        assert!(opts.web_interface);
        assert!(opts.compatible_path);
        assert!(opts.disclose_version);
        assert!(!opts.announce_secure);
        assert!(!opts.random_paths);
        assert!(!opts.reset_option);
        assert!(!opts.local_scanners_only);
        assert!(!opts.persistent_sane_init);
        assert!(!opts.debug);
        assert_eq!(opts.reload_delay, 1);
        assert_eq!(opts.job_timeout, Duration::from_secs(120));
        assert_eq!(opts.purge_interval, Duration::from_secs(5));
        assert_eq!(opts.options_file, PathBuf::from("/etc/airsane/options.conf"));
        assert_eq!(opts.hostname, Hostname::System);
        assert!(opts.base_path.is_empty());
    }

    /// A build that coexists says so in its own defaults, because starting it
    /// should not move anything the running daemon owns.
    #[test]
    fn a_build_beside_the_running_daemon_keeps_quiet() {
        let beside = Defaults {
            listen_port: 8091,
            mdns_announce: false,
        };
        let opts = run_with(&[], beside);
        assert_eq!(opts.listen_port, 8091);
        assert!(!opts.mdns_announce);
        // ... and the table it prints says the same, so `--help` is not a
        // description of some other build.
        let printed = table(&beside);
        assert!(printed.contains(" --listen-port=8091\t"));
        assert!(printed.contains(" --mdns-announce=false\t"));
        assert!(table(&Defaults::UPSTREAM).contains(" --mdns-announce=true\t"));
    }

    /// `tests/help-cpp.txt` is `/usr/local/bin/airsaned --help` recorded on the
    /// box. Comparing the two verbatim is the only honest way to claim the flag
    /// set matches, because the flag set is what a unit file is written against.
    #[test]
    fn help_says_what_the_other_daemon_says() {
        let recorded = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/help-cpp.txt"
        ))
        .expect("tests/help-cpp.txt, the live daemon's --help");
        assert_eq!(recorded, table(&Defaults::UPSTREAM));
    }

    /// The value forms, including the ones upstream accepts quietly and this parser
    /// does not.
    #[test]
    fn flags_carry_their_values() {
        let opts = run(&[
            "--listen-port=9000",
            "--interface=eth0",
            "--hotplug=false",
            "--web-interface=false",
            "--job-timeout=300",
            "--purge-interval=10",
            "--options-file=/tmp/o.conf",
            "--debug=true",
            "--local-scanners-only=true",
        ]);
        assert_eq!(opts.listen_port, 9000);
        assert_eq!(opts.interface, "eth0");
        assert!(!opts.hotplug);
        assert!(!opts.web_interface);
        assert_eq!(opts.job_timeout, Duration::from_secs(300));
        assert_eq!(opts.purge_interval, Duration::from_secs(10));
        assert_eq!(opts.options_file, PathBuf::from("/tmp/o.conf"));
        assert!(opts.debug);
        assert!(opts.local_scanners_only);
        assert!(opts.warnings.is_empty());
    }

    /// The last of a repeated flag wins, as it does when the loop overwrites the
    /// same variable twice.
    #[test]
    fn a_repeated_flag_is_the_last_one() {
        let opts = run(&["--listen-port=1", "--listen-port=2"]);
        assert_eq!(opts.listen_port, 2);
        // Both are remembered: what the operator typed is not the same question as
        // what the value ended up being.
        assert_eq!(opts.given, ["listen-port", "listen-port"]);
    }

    /// A daemon that does not implement every knob has to be able to say so about
    /// the ones that were asked for, and to stay quiet about the defaults nobody
    /// set. The names are recorded for exactly that.
    #[test]
    fn the_options_that_were_typed_are_kept() {
        let opts = run(&["--debug=true", "--job-timeout=9", "--access-file=/tmp/a"]);
        assert_eq!(opts.given, ["debug", "job-timeout", "access-file"]);
        assert!(run(&[]).given.is_empty(), "an empty line asks for nothing");
    }

    #[test]
    fn only_the_equals_form_carries_a_value() {
        let err = refusal(&["--hotplug"]);
        assert_eq!(
            err.messages,
            ["missing argument for option --hotplug".to_string()]
        );
        assert!(err.show_table);

        // Two tokens, not one flag with a value, and the second is not an option.
        let err = refusal(&["--hotplug", "true"]);
        assert_eq!(err.messages.len(), 2);
        assert!(err.messages[1].starts_with("unknown option: true"));

        let err = refusal(&["--hotplug=1"]);
        assert_eq!(
            err.messages,
            ["invalid hotplug: 1 (want true or false)".to_string()]
        );
        // Upstream prints no table for a value it could not use, only for a token
        // it could not place.
        assert!(!err.show_table);
    }

    #[test]
    fn help_is_not_an_error() {
        let err = refusal(&["--help"]);
        assert!(err.is_help());
        assert!(err.show_table);
        assert!(err.messages.is_empty());
    }

    #[test]
    fn a_number_is_a_whole_number_here() {
        let err = refusal(&["--listen-port=8090x"]);
        assert_eq!(err.messages, ["invalid port number: 8090x".to_string()]);
        let err = refusal(&["--job-timeout=0"]);
        assert_eq!(err.messages, ["invalid job-timeout: 0".to_string()]);
    }

    #[test]
    fn a_job_reclaimed_before_it_is_looked_at_is_worth_mentioning() {
        let opts = run(&["--job-timeout=5", "--purge-interval=5"]);
        assert_eq!(
            opts.warnings,
            ["job timeout must be greater than purge interval".to_string()]
        );
    }

    #[test]
    fn the_base_url_overrides_whatever_order_it_came_in() {
        let opts = run(&[
            "--listen-port=9000",
            "--announce-base-url=https://scanner.example:9443/airsane/",
        ]);
        assert_eq!(opts.listen_port, 9443);
        assert!(opts.announce_secure);
        assert_eq!(opts.hostname, Hostname::Given("scanner.example".into()));
        assert_eq!(opts.base_path, "/airsane");

        // Before the flag it overrides, as upstream's single pass makes it.
        let opts = run(&[
            "--announce-base-url=http://h:1/eSCL",
            "--announce-secure=true",
            "--listen-port=9",
        ]);
        assert_eq!(opts.listen_port, 1);
        assert!(!opts.announce_secure);
        assert_eq!(opts.base_path, "/eSCL");
        assert_eq!(opts.hostname, Hostname::Given("h".into()));
    }

    #[test]
    fn a_url_needs_no_scheme_to_be_a_host() {
        let url = base_url("printer:8090/eSCL");
        assert!(url.protocol.is_empty());
        assert_eq!(url.host, "printer");
        assert_eq!(url.port, "8090");
        assert_eq!(url.path, "/eSCL");
    }

    #[test]
    fn percent_host_needs_avahi_and_falls_back_without_it() {
        let opts = run(&["--announce-base-url=http://%h/"]);
        assert_eq!(opts.hostname, Hostname::Avahi { fqdn: false });
        assert_eq!(
            opts.hostname.resolve("printer", Some("printer.local")),
            "printer"
        );
        assert_eq!(opts.hostname.resolve("printer", None), "printer");

        let opts = run(&["--announce-base-url=http://%H:80/x"]);
        assert_eq!(opts.hostname, Hostname::Avahi { fqdn: true });
        assert_eq!(
            opts.hostname.resolve("printer", Some("printer.local")),
            "printer.local"
        );
        assert_eq!(opts.hostname.resolve("printer", None), "printer");
    }

    /// `%p` means "the port the daemon listens on", which is the one thing a base
    /// url should not be able to contradict.
    #[test]
    fn percent_port_leaves_the_listening_port_alone() {
        let opts = run(&["--announce-base-url=http://h:%p/eSCL"]);
        assert_eq!(opts.listen_port, DEFAULT_PORT);
        assert_eq!(opts.base_path, "/eSCL");
    }

    #[test]
    fn credentials_are_not_a_way_to_reach_a_scanner() {
        let err = refusal(&["--announce-base-url=http://user:pw@h/"]);
        assert_eq!(
            err.messages,
            ["cannot specify user name in base url".to_string()]
        );
        let err = refusal(&["--announce-base-url=ftp://h/"]);
        assert_eq!(err.messages, ["invalid protocol: ftp".to_string()]);
    }

    #[test]
    fn an_ipv6_literal_is_still_one_host() {
        let url = base_url("http://[fe80::1%25eth0]:9000/eSCL");
        assert_eq!(url.host, "fe80::1%25eth0");
        assert_eq!(url.port, "9000");
    }
}
