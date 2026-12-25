//! Publication through `libavahi-client`, loaded at run time.
//!
//! avahi-daemon owns port 5353, so being found on the LAN means asking it to
//! hold the record. The library is opened with `dlopen` rather than linked: a box
//! without avahi must still serve eSCL on its URL, and the decision that it
//! cannot is an `Err` from [`AvahiPublisher::new`], not a failed start.
//!
//! Upstream drives avahi with `avahi_threaded_poll` and locks that poll around
//! every call made from a request thread. Here one thread owns everything avahi
//! and commands reach it over a channel, so no call has two callers and there is
//! nothing for a lock to protect. `avahi_simple_poll_wakeup` is the one
//! documented thread-safe entry point, and it is all the sending side touches.

use crate::{Publisher, Service};
use libloading::Library;
use std::ffi::{c_void, CString};
use std::os::raw::c_char;
use std::ptr::null_mut;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread::{self, JoinHandle};

/// `AVAHI_IF_UNSPEC`: announce on every interface the box has. Upstream passes
/// the index of the interface it bound to, which the wildcard listener has not got.
const IF_UNSPEC: i32 = -1;
/// `AVAHI_PROTO_UNSPEC`: A and AAAA both, which is the reason for the box.
const PROTO_UNSPEC: i32 = -1;
/// `AVAHI_CLIENT_NO_FAIL`: come up before avahi-daemon has, and wait for it.
const CLIENT_NO_FAIL: i32 = 2;

const CLIENT_RUNNING: i32 = 2;
const CLIENT_FAILURE: i32 = 100;
const GROUP_COLLISION: i32 = 3;
const GROUP_FAILURE: i32 = 4;
const ERR_COLLISION: i32 = -8;

/// How long the poll waits when nothing has been asked of it. A tick, not a
/// latency: `wakeup` ends the wait as soon as a command is sent.
const TICK_US: i32 = 5_000_000;

/// How many names one entry may try before the attempt is left for the next client
/// state change. Two daemons that both rename on collision would otherwise go round
/// forever, and this is the loop the command channel has to be able to reach.
const RENAME_LIMIT: usize = 5;

enum Command {
    Publish(Service),
    Withdraw(String),
    Quit,
}

/// What avahi has reported and the loop has not acted on yet.
///
/// Acting inside the callback is what upstream does, and it means renaming and
/// re-announcing an entry while avahi is still inside the call that reported it —
/// the nested pass writes the same entry group the outer one is holding, and the
/// group a failed `commit` left behind belongs to neither. Queuing instead keeps one
/// owner for every group: the callbacks only say what happened.
enum Event {
    ClientRunning,
    ClientFailure,
    Collided(*mut c_void),
    GroupFailed(*mut c_void),
}

/// The symbols this module needs, with the library that keeps them valid.
/// Resolved at start, so a missing one is an error naming it rather than a fault
/// the first time a scanner turns up.
struct Api {
    _library: Library,
    poll_new: unsafe extern "C" fn() -> *mut c_void,
    poll_get: unsafe extern "C" fn(*mut c_void) -> *const c_void,
    poll_iterate: unsafe extern "C" fn(*mut c_void, i32) -> i32,
    poll_wakeup: unsafe extern "C" fn(*mut c_void),
    poll_free: unsafe extern "C" fn(*mut c_void),
    client_new: unsafe extern "C" fn(
        *const c_void,
        i32,
        extern "C" fn(*mut c_void, i32, *mut c_void),
        *mut c_void,
        *mut i32,
    ) -> *mut c_void,
    client_free: unsafe extern "C" fn(*mut c_void) -> i32,
    client_errno: unsafe extern "C" fn(*mut c_void) -> i32,
    strerror: unsafe extern "C" fn(i32) -> *const c_char,
    group_new: unsafe extern "C" fn(
        *mut c_void,
        extern "C" fn(*mut c_void, i32, *mut c_void),
        *mut c_void,
    ) -> *mut c_void,
    group_add_strlst: unsafe extern "C" fn(
        *mut c_void,
        i32,
        i32,
        i32,
        *const c_char,
        *const c_char,
        *const c_char,
        *const c_char,
        u16,
        *mut c_void,
    ) -> i32,
    group_commit: unsafe extern "C" fn(*mut c_void) -> i32,
    group_free: unsafe extern "C" fn(*mut c_void) -> i32,
    list_add_pair: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> *mut c_void,
    list_free: unsafe extern "C" fn(*mut c_void),
    alternative_name: unsafe extern "C" fn(*const c_char) -> *mut c_char,
    free: unsafe extern "C" fn(*mut c_void),
}

impl Api {
    fn open() -> Result<Api, String> {
        let library = ["libavahi-client.so.3", "libavahi-client.so"]
            .iter()
            .find_map(|name| unsafe { Library::new(*name).ok() })
            .ok_or_else(|| {
                "libavahi-client.so.3 is not available; no mDNS publication".to_string()
            })?;
        // Each pointer is copied out of the `Symbol` guard, whose lifetime is the
        // library's; `_library` is what holds the mapping up.
        Ok(Api {
            poll_new: symbol(&library, "avahi_simple_poll_new")?,
            poll_get: symbol(&library, "avahi_simple_poll_get")?,
            poll_iterate: symbol(&library, "avahi_simple_poll_iterate")?,
            poll_wakeup: symbol(&library, "avahi_simple_poll_wakeup")?,
            poll_free: symbol(&library, "avahi_simple_poll_free")?,
            client_new: symbol(&library, "avahi_client_new")?,
            client_free: symbol(&library, "avahi_client_free")?,
            client_errno: symbol(&library, "avahi_client_errno")?,
            strerror: symbol(&library, "avahi_strerror")?,
            group_new: symbol(&library, "avahi_entry_group_new")?,
            group_add_strlst: symbol(&library, "avahi_entry_group_add_service_strlst")?,
            group_commit: symbol(&library, "avahi_entry_group_commit")?,
            group_free: symbol(&library, "avahi_entry_group_free")?,
            list_add_pair: symbol(&library, "avahi_string_list_add_pair")?,
            list_free: symbol(&library, "avahi_string_list_free")?,
            alternative_name: symbol(&library, "avahi_alternative_service_name")?,
            free: symbol(&library, "avahi_free")?,
            _library: library,
        })
    }

    /// `avahi_strerror` for a code we were handed.
    fn error(&self, code: i32) -> String {
        let text = unsafe { (self.strerror)(code) };
        let text = if text.is_null() {
            "no description".to_string()
        } else {
            unsafe { std::ffi::CStr::from_ptr(text) }
                .to_string_lossy()
                .into_owned()
        };
        format!("{text} ({code})")
    }

    /// The client's own last error, which is the one to print when a call failed
    /// without returning a code.
    fn client_error(&self, client: *mut c_void) -> String {
        if client.is_null() {
            return "no client".to_string();
        }
        self.error(unsafe { (self.client_errno)(client) })
    }
}

/// One function pointer out of the library, typed by the field it is bound to.
fn symbol<F: Copy>(library: &Library, name: &str) -> Result<F, String> {
    unsafe {
        library
            .get::<F>(name.as_bytes())
            .map(|found| *found)
            .map_err(|e| format!("{name}: {e}"))
    }
}

/// `AvahiSimplePoll*` with the one call that may be made on it from another
/// thread, so that sending a command cannot touch the state the poll thread is
/// walking.
#[derive(Clone, Copy)]
struct Poll(*mut c_void, unsafe extern "C" fn(*mut c_void));

// SAFETY: the only use is `avahi_simple_poll_wakeup`, which avahi documents as
// safe to call from any thread while the poll exists.
unsafe impl Send for Poll {}
unsafe impl Sync for Poll {}

pub struct AvahiPublisher {
    tx: Sender<Command>,
    poll: Poll,
    thread: Option<JoinHandle<()>>,
}

impl AvahiPublisher {
    /// `Err` says what could not be loaded or started. The caller logs it once and
    /// serves without discovery; publication is never a reason to not start.
    pub fn new() -> Result<AvahiPublisher, String> {
        let api = Api::open()?;
        let poll = unsafe { (api.poll_new)() };
        if poll.is_null() {
            return Err("avahi_simple_poll_new() answered null".to_string());
        }
        let (tx, rx) = channel::<Command>();
        let poll = Poll(poll, api.poll_wakeup);
        let thread = thread::spawn(move || run(api, poll, rx));
        Ok(AvahiPublisher {
            tx,
            poll,
            thread: Some(thread),
        })
    }

    fn send(&mut self, command: Command) -> Result<(), String> {
        self.tx
            .send(command)
            .map_err(|_| "the avahi thread is gone".to_string())?;
        unsafe { (self.poll.1)(self.poll.0) };
        Ok(())
    }
}

impl Publisher for AvahiPublisher {
    fn publish(&mut self, service: Service) -> Result<(), String> {
        if service.instance.is_empty() {
            return Err("a service needs an instance name".to_string());
        }
        self.send(Command::Publish(service))
    }

    fn withdraw(&mut self, instance: &str) -> Result<(), String> {
        self.send(Command::Withdraw(instance.to_string()))
    }
}

impl Drop for AvahiPublisher {
    fn drop(&mut self) {
        // Best effort: a thread that died alongside avahi must not hang the daemon
        // on its way out. Withdrawing everything is what avahi-daemon notices, and
        // it happens when the poll is freed.
        let _ = self.send(Command::Quit);
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                eprintln!("airsand: the avahi thread panicked");
            }
        }
    }
}

/// One service we want on the network and the entry group holding it while avahi
/// has it. A null group means wanted-but-not-registered: no client yet, or the
/// last attempt failed and will be retried at the next state change.
struct Entry {
    service: Service,
    group: *mut c_void,
}

/// The avahi thread's whole state. The two callbacks are handed a pointer to it,
/// so it lives in a Box and is never moved.
struct Loop {
    api: Api,
    poll: *mut c_void,
    client: *mut c_void,
    entries: Vec<Entry>,
    events: Vec<Event>,
    rx: Receiver<Command>,
    done: bool,
}

fn run(api: Api, poll: Poll, rx: Receiver<Command>) {
    let mut this = Box::new(Loop {
        api,
        poll: poll.0,
        client: null_mut(),
        entries: Vec::new(),
        events: Vec::new(),
        rx,
        done: false,
    });
    this.run();
    // `this` is dropped here, after the loop; nothing avahi can call is left.
    let this = *this;
    for entry in &this.entries {
        if !entry.group.is_null() {
            unsafe { (this.api.group_free)(entry.group) };
        }
    }
    if !this.client.is_null() {
        unsafe { (this.api.client_free)(this.client) };
    }
    unsafe { (this.api.poll_free)(this.poll) };
}

impl Loop {
    fn run(&mut self) {
        self.create_client();
        while !self.done {
            while let Ok(command) = self.rx.try_recv() {
                self.apply(command);
                if self.done {
                    break;
                }
            }
            if self.done {
                break;
            }
            self.drain();
            if self.done {
                break;
            }
            // A positive return is the tick expiring; negative is an error, or the
            // quit that only `avahi_simple_poll_quit` asks for and we do not.
            if unsafe { (self.api.poll_iterate)(self.poll, TICK_US) } < 0 && !self.done {
                eprintln!("airsand: the avahi poll failed; discovery is off for this run");
                self.done = true;
            }
        }
    }

    /// What avahi reported since the last pass. Newest first, which is the order
    /// that matters: the state of the client is what the entries below it belong to,
    /// and a client that has gone takes their groups with it.
    fn drain(&mut self) {
        while let Some(event) = self.events.pop() {
            match event {
                Event::ClientRunning => self.reannounce(),
                Event::ClientFailure => self.on_client_failure(),
                Event::Collided(group) => self.on_collision(group),
                Event::GroupFailed(group) => self.on_group_failure(group),
            }
        }
    }

    fn create_client(&mut self) {
        self.client = unsafe {
            let mut err = 0i32;
            let client = (self.api.client_new)(
                (self.api.poll_get)(self.poll),
                CLIENT_NO_FAIL,
                client_callback,
                // The `Loop` itself, which the callback is handed back. It lives in
                // a `Box` nothing moves, and `client_new` returns before avahi may
                // call, so nothing else borrows `self` while the pointer is out.
                self as *mut Loop as *mut c_void,
                &mut err,
            );
            if client.is_null() {
                eprintln!("airsand: no avahi client: {}", self.api.error(err));
            }
            client
        };
    }

    fn apply(&mut self, command: Command) {
        match command {
            Command::Quit => self.done = true,
            Command::Withdraw(instance) => {
                if let Some(at) = self
                    .entries
                    .iter()
                    .position(|e| e.service.instance == instance)
                {
                    // Freeing the group is what withdraws the records it holds.
                    self.forget(at);
                    self.entries.remove(at);
                }
            }
            Command::Publish(service) => match self
                .entries
                .iter()
                .position(|e| e.service.instance == service.instance)
            {
                // The same announcement again is what a reload sends; nothing to do.
                Some(at) if self.entries[at].service == service => {}
                Some(at) => {
                    self.forget(at);
                    self.entries[at].service = service;
                    self.announce(at);
                }
                None => {
                    self.entries.push(Entry {
                        service,
                        group: null_mut(),
                    });
                    self.announce(self.entries.len() - 1);
                }
            },
        }
    }

    fn forget(&mut self, at: usize) {
        let group = self.entries[at].group;
        if !group.is_null() {
            unsafe { (self.api.group_free)(group) };
            self.entries[at].group = null_mut();
        }
        // Whatever the queue still says about that group is now about nothing: the
        // allocator hands the same address to the next one, and an event that
        // arrived late would withdraw a record that has just gone live.
        self.events
            .retain(|event| match event {
                Event::Collided(g) | Event::GroupFailed(g) => *g != group,
                _ => true,
            });
    }

    /// Register one entry, under a different name if its name is taken.
    ///
    /// A collision means something else on the LAN already answers for this
    /// scanner — while both daemons run, the C++ one — and taking an alternative
    /// name is what keeps this announcement from stealing that scanner's entry from
    /// a phone that already saved it. Upstream loops on the synchronous code; the
    /// asynchronous `AVAHI_ENTRY_GROUP_COLLISION` below is the one that fires once
    /// the probe records come back, and both land here.
    fn announce(&mut self, at: usize) {
        if self.client.is_null() {
            return;
        }
        // avahi splits a value over 255 bytes into more than one TXT string, and a
        // client that cannot reassemble them reads a truncated list. That is worth one
        // line, because it is the device's `pdl` and `cs` growing: the announcement is
        // still the right one to make.
        for key in self.entries[at].service.over_long() {
            eprintln!(
                "airsand: {} is over the 255 byte TXT limit; some clients will read it truncated",
                key
            );
        }
        let mut renames = 0;
        loop {
            let Ok(name) = CString::new(self.entries[at].service.instance.clone()) else {
                eprintln!("airsand: cannot announce a name holding a NUL");
                return;
            };
            let kind = CString::new(self.entries[at].service.service_type())
                .expect("a service type cannot hold a NUL");
            let txt = self.txt(&self.entries[at].service);
            let group = unsafe {
                (self.api.group_new)(
                    self.client,
                    group_callback,
                    // The same `Loop` pointer, held for the group's lifetime.
                    self as *mut Loop as *mut c_void,
                )
            };
            if group.is_null() {
                unsafe { (self.api.list_free)(txt) };
                eprintln!(
                    "airsand: no entry group: {}",
                    self.api.client_error(self.client)
                );
                return;
            }
            let port = self.entries[at].service.port;
            let err = unsafe {
                (self.api.group_add_strlst)(
                    group,
                    IF_UNSPEC,
                    PROTO_UNSPEC,
                    0,
                    name.as_ptr(),
                    kind.as_ptr(),
                    // NULL domain and NULL host: this box, every interface, the
                    // port this daemon is answering on.
                    std::ptr::null(),
                    std::ptr::null(),
                    port,
                    txt,
                )
            };
            // The call copies the list, so it is ours to free either way.
            unsafe { (self.api.list_free)(txt) };
            if err == ERR_COLLISION {
                unsafe { (self.api.group_free)(group) };
                if !self.retry(at, &mut renames) {
                    return;
                }
                continue;
            }
            if err != 0 {
                unsafe { (self.api.group_free)(group) };
                eprintln!(
                    "airsand: cannot add {}: {}",
                    self.entries[at].service.instance,
                    self.api.error(err)
                );
                return;
            }
            // A failed commit takes nothing back: this pass still owns the group, and
            // the FAILURE or COLLISION the commit reports through the callback is
            // queued rather than acted on — otherwise the same pointer is freed from
            // both, and an entry renamed inside the callback is renamed again here.
            let err = unsafe { (self.api.group_commit)(group) };
            if err == ERR_COLLISION {
                unsafe { (self.api.group_free)(group) };
                if !self.retry(at, &mut renames) {
                    return;
                }
                continue;
            }
            if err != 0 {
                unsafe { (self.api.group_free)(group) };
                eprintln!(
                    "airsand: cannot commit {}: {}",
                    self.entries[at].service.instance,
                    self.api.error(err)
                );
                return;
            }
            self.entries[at].group = group;
            return;
        }
    }

    /// One more name for an entry the LAN will not take this one under. `false` once
    /// the attempts run out: the entry is left for the next client state change,
    /// because spinning here is a loop the command channel cannot interrupt.
    fn retry(&mut self, at: usize, renames: &mut usize) -> bool {
        *renames += 1;
        if *renames == RENAME_LIMIT {
            eprintln!(
                "airsand: {} collides however it is named; leaving it withdrawn",
                self.entries[at].service.instance
            );
            return false;
        }
        self.rename(at);
        true
    }

    fn rename(&mut self, at: usize) {
        let Ok(current) = CString::new(self.entries[at].service.instance.clone()) else {
            return;
        };
        let alt = unsafe { (self.api.alternative_name)(current.as_ptr()) };
        if alt.is_null() {
            return;
        }
        let renamed = unsafe { std::ffi::CStr::from_ptr(alt) }
            .to_string_lossy()
            .into_owned();
        unsafe { (self.api.free)(alt as *mut c_void) };
        eprintln!(
            "airsand: {} is already on the LAN, announcing {renamed} instead",
            current.to_string_lossy()
        );
        self.entries[at].service.instance = renamed;
    }

    fn txt(&self, service: &Service) -> *mut c_void {
        let mut list = null_mut();
        for (key, value) in crate::txt_pairs(service) {
            let (Ok(key), Ok(value)) = (
                CString::new(key.as_str()),
                CString::new(value.as_str()),
            ) else {
                continue;
            };
            list = unsafe { (self.api.list_add_pair)(list, key.as_ptr(), value.as_ptr()) };
        }
        list
    }

    fn reannounce(&mut self) {
        for at in 0..self.entries.len() {
            if self.entries[at].group.is_null() {
                self.announce(at);
            }
        }
    }

    fn on_client_failure(&mut self) {
        if self.client.is_null() {
            // Asked for twice is the same thing: a client that was lost before the
            // loop got to it needs one, not two.
            self.create_client();
            return;
        }
        let why = self.api.client_error(self.client);
        eprintln!("airsand: lost avahi ({why}); waiting for it to come back");
        // Freeing the client frees its groups with it, so nothing may name them
        // afterwards — which is why the reports queued about them go too.
        unsafe { (self.api.client_free)(self.client) };
        self.client = null_mut();
        for entry in &mut self.entries {
            entry.group = null_mut();
        }
        self.events.retain(|event| match event {
            Event::Collided(_) | Event::GroupFailed(_) => false,
            _ => true,
        });
        self.create_client();
    }

    fn on_collision(&mut self, group: *mut c_void) {
        let Some(at) = self.entries.iter().position(|e| e.group == group) else {
            return;
        };
        self.forget(at);
        self.rename(at);
        self.announce(at);
    }

    fn on_group_failure(&mut self, group: *mut c_void) {
        let Some(at) = self.entries.iter().position(|e| e.group == group) else {
            return;
        };
        let instance = self.entries[at].service.instance.clone();
        self.forget(at);
        eprintln!("airsand: {instance} could not be announced; leaving it withdrawn");
    }
}

/// avahi calls these from `poll_iterate` — and, for a commit that fails on the spot,
/// from inside `avahi_entry_group_commit` — so always from this thread. What they say
/// is recorded for the loop to act on; see [`Event`].
extern "C" fn client_callback(client: *mut c_void, state: i32, userdata: *mut c_void) {
    let _ = client;
    let event = match state {
        CLIENT_RUNNING => Some(Event::ClientRunning),
        CLIENT_FAILURE => Some(Event::ClientFailure),
        _ => None,
    };
    let Some(event) = event else { return };
    let this = unsafe { &mut *(userdata as *mut Loop) };
    // Unwinding into C is not a thing that may happen, and a panic here would take
    // the daemon's discovery thread with it.
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        this.events.push(event);
    }))
    .is_err()
    {
        this.done = true;
    }
}

extern "C" fn group_callback(group: *mut c_void, state: i32, userdata: *mut c_void) {
    let event = match state {
        GROUP_COLLISION => Some(Event::Collided(group)),
        GROUP_FAILURE => Some(Event::GroupFailed(group)),
        _ => None,
    };
    let Some(event) = event else { return };
    let this = unsafe { &mut *(userdata as *mut Loop) };
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        this.events.push(event);
    }))
    .is_err()
    {
        this.done = true;
    }
}
