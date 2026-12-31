//! macOS DNS-SD publication through the system Bonjour daemon.

use crate::{txt_pairs, Publisher, Service};
use airsane_log::logln;
use libloading::Library;
use std::ffi::{c_char, c_void, CStr, CString};
use std::ptr::NonNull;
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const LIBRARIES: &[&str] = &[
    "/usr/lib/system/libsystem_dnssd.dylib",
    "/usr/lib/libdns_sd.dylib",
    "libdns_sd.dylib",
];
const POLL_TIMEOUT_MS: i32 = 250;

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

unsafe extern "C" {
    fn poll(descriptors: *mut PollFd, count: u32, timeout_ms: i32) -> i32;
}

type RegisterCallback =
    extern "C" fn(*mut c_void, u32, i32, *const c_char, *const c_char, *const c_char, *mut c_void);
type Register = unsafe extern "C" fn(
    *mut *mut c_void,
    u32,
    u32,
    *const c_char,
    *const c_char,
    *const c_char,
    *const c_char,
    u16,
    u16,
    *const c_void,
    RegisterCallback,
    *mut c_void,
) -> i32;
type RefSocket = unsafe extern "C" fn(*mut c_void) -> i32;
type ProcessResult = unsafe extern "C" fn(*mut c_void) -> i32;
type Deallocate = unsafe extern "C" fn(*mut c_void);

struct Api {
    _library: Library,
    register: Register,
    ref_socket: RefSocket,
    process_result: ProcessResult,
    deallocate: Deallocate,
}

impl Api {
    fn open() -> Result<Api, String> {
        let library = LIBRARIES
            .iter()
            .find_map(|name| unsafe { Library::new(*name).ok() })
            .ok_or_else(|| "the system Bonjour DNS-SD library is unavailable".to_string())?;
        Ok(Api {
            register: symbol(&library, "DNSServiceRegister")?,
            ref_socket: symbol(&library, "DNSServiceRefSockFD")?,
            process_result: symbol(&library, "DNSServiceProcessResult")?,
            deallocate: symbol(&library, "DNSServiceRefDeallocate")?,
            _library: library,
        })
    }
}

fn symbol<F: Copy>(library: &Library, name: &str) -> Result<F, String> {
    unsafe {
        library
            .get::<F>(name.as_bytes())
            .map(|found| *found)
            .map_err(|e| format!("{name}: {e}"))
    }
}

enum Command {
    Publish(Service, SyncSender<Result<(), String>>),
    Withdraw(String, SyncSender<Result<(), String>>),
    Quit,
}

struct Registration {
    error: Option<i32>,
    registered_name: Option<String>,
}

extern "C" fn registration_reply_with_context(
    _reference: *mut c_void,
    _flags: u32,
    error: i32,
    name: *const c_char,
    _service_type: *const c_char,
    _domain: *const c_char,
    context: *mut c_void,
) {
    if context.is_null() {
        return;
    }
    let context = unsafe { &mut *context.cast::<Registration>() };
    if error != 0 {
        context.error = Some(error);
    } else if !name.is_null() {
        context.registered_name = Some(
            unsafe { CStr::from_ptr(name) }
                .to_string_lossy()
                .into_owned(),
        );
    }
}

struct Entry {
    service: Service,
    reference: NonNull<c_void>,
    socket: i32,
    registration: Box<Registration>,
    _txt: Vec<u8>,
}

pub struct BonjourPublisher {
    tx: Sender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl BonjourPublisher {
    pub fn new() -> Result<BonjourPublisher, String> {
        let api = Api::open()?;
        let (tx, rx) = channel();
        let thread = thread::Builder::new()
            .name("bonjour-dns-sd".to_string())
            .spawn(move || run(api, rx))
            .map_err(|e| format!("cannot start Bonjour publisher: {e}"))?;
        Ok(BonjourPublisher {
            tx,
            thread: Some(thread),
        })
    }

    fn send(&self, command: Command, response: Receiver<Result<(), String>>) -> Result<(), String> {
        self.tx
            .send(command)
            .map_err(|_| "the Bonjour publisher thread is gone".to_string())?;
        response
            .recv_timeout(Duration::from_secs(3))
            .map_err(|e| format!("the Bonjour publisher did not answer: {e}"))?
    }
}

impl Publisher for BonjourPublisher {
    fn publish(&mut self, service: Service) -> Result<(), String> {
        let (response_tx, response_rx) = sync_channel(1);
        self.send(Command::Publish(service, response_tx), response_rx)
    }

    fn withdraw(&mut self, instance: &str) -> Result<(), String> {
        let (response_tx, response_rx) = sync_channel(1);
        self.send(
            Command::Withdraw(instance.to_string(), response_tx),
            response_rx,
        )
    }
}

impl Drop for BonjourPublisher {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Quit);
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                logln!("the Bonjour publisher thread panicked");
            }
        }
    }
}

fn run(api: Api, rx: Receiver<Command>) {
    let mut entries: Vec<Entry> = Vec::new();
    let mut done = false;
    while !done {
        while let Ok(command) = rx.try_recv() {
            match command {
                Command::Quit => {
                    done = true;
                    break;
                }
                Command::Publish(service, response) => {
                    let result = publish(&api, &mut entries, service);
                    let _ = response.send(result);
                }
                Command::Withdraw(instance, response) => {
                    withdraw(&api, &mut entries, &instance);
                    let _ = response.send(Ok(()));
                }
            }
        }
        if done {
            break;
        }
        process_ready(&api, &mut entries);
    }
    for entry in entries {
        unsafe { (api.deallocate)(entry.reference.as_ptr()) };
    }
}

fn publish(api: &Api, entries: &mut Vec<Entry>, service: Service) -> Result<(), String> {
    if service.instance.is_empty() {
        return Err("a service needs an instance name".to_string());
    }
    let txt = encode_txt(&service)?;
    if let Some(at) = entries
        .iter()
        .position(|entry| entry.service.instance == service.instance)
    {
        if entries[at].service == service {
            return Ok(());
        }
        let old = entries.remove(at);
        unsafe { (api.deallocate)(old.reference.as_ptr()) };
    }

    let name = CString::new(service.instance.as_str())
        .map_err(|_| "a service name cannot contain NUL".to_string())?;
    let service_type = CString::new(service.service_type()).expect("static service type");
    let mut registration = Box::new(Registration {
        error: None,
        registered_name: None,
    });
    let mut reference = std::ptr::null_mut();
    let txt_len =
        u16::try_from(txt.len()).map_err(|_| "the DNS-SD TXT record is too large".to_string())?;
    let error = unsafe {
        (api.register)(
            &mut reference,
            0,
            0,
            name.as_ptr(),
            service_type.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            service.port.to_be(),
            txt_len,
            txt.as_ptr().cast::<c_void>(),
            registration_reply_with_context,
            (&mut *registration as *mut Registration).cast::<c_void>(),
        )
    };
    if error != 0 {
        if !reference.is_null() {
            unsafe { (api.deallocate)(reference) };
        }
        return Err(format!("DNSServiceRegister failed ({error})"));
    }
    let reference = NonNull::new(reference)
        .ok_or_else(|| "DNSServiceRegister returned a null reference".to_string())?;
    let socket = unsafe { (api.ref_socket)(reference.as_ptr()) };
    if socket < 0 {
        unsafe { (api.deallocate)(reference.as_ptr()) };
        return Err("DNSServiceRefSockFD returned an invalid descriptor".to_string());
    }
    entries.push(Entry {
        service,
        reference,
        socket,
        registration,
        _txt: txt,
    });
    Ok(())
}

fn withdraw(api: &Api, entries: &mut Vec<Entry>, instance: &str) {
    if let Some(at) = entries
        .iter()
        .position(|entry| entry.service.instance == instance)
    {
        let entry = entries.remove(at);
        unsafe { (api.deallocate)(entry.reference.as_ptr()) };
    }
}

fn process_ready(api: &Api, entries: &mut Vec<Entry>) {
    if entries.is_empty() {
        thread::sleep(Duration::from_millis(POLL_TIMEOUT_MS as u64));
        return;
    }
    let mut descriptors: Vec<PollFd> = entries
        .iter()
        .map(|entry| PollFd {
            fd: entry.socket,
            events: 1,
            revents: 0,
        })
        .collect();
    let ready = unsafe {
        poll(
            descriptors.as_mut_ptr(),
            descriptors.len() as u32,
            POLL_TIMEOUT_MS,
        )
    };
    if ready <= 0 {
        return;
    }
    let mut failed = Vec::new();
    for (index, descriptor) in descriptors.iter().enumerate() {
        if descriptor.revents == 0 {
            continue;
        }
        let entry = &mut entries[index];
        let error = unsafe { (api.process_result)(entry.reference.as_ptr()) };
        if error != 0 {
            logln!(
                "Bonjour lost {} while processing a DNS-SD reply ({error})",
                entry.service.instance
            );
            failed.push(index);
            continue;
        }
        if let Some(error) = entry.registration.error.take() {
            logln!(
                "Bonjour could not register {} ({error})",
                entry.service.instance
            );
            failed.push(index);
            continue;
        }
        if let Some(name) = entry.registration.registered_name.take() {
            if name != entry.service.instance {
                logln!(
                    "Bonjour renamed {} to {name} after a collision",
                    entry.service.instance
                );
            }
        }
    }
    for index in failed.into_iter().rev() {
        let entry = entries.remove(index);
        unsafe { (api.deallocate)(entry.reference.as_ptr()) };
    }
}

fn encode_txt(service: &Service) -> Result<Vec<u8>, String> {
    let mut record = Vec::new();
    for (key, value) in txt_pairs(service) {
        if key.contains('=') {
            return Err(format!("DNS-SD TXT key {key:?} contains '='"));
        }
        if key.as_bytes().contains(&0) || value.as_bytes().contains(&0) {
            return Err(format!("DNS-SD TXT pair {key:?} contains NUL"));
        }
        let pair = format!("{key}={value}");
        let bytes = pair.as_bytes();
        let length = u8::try_from(bytes.len())
            .map_err(|_| format!("DNS-SD TXT pair {key:?} exceeds 255 bytes"))?;
        record.push(length);
        record.extend_from_slice(bytes);
    }
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::encode_txt;
    use crate::Service;
    use std::collections::BTreeMap;

    fn service(pairs: &[(&str, &str)]) -> Service {
        Service {
            instance: "Scanner".to_string(),
            secure: false,
            port: 8090,
            txt: pairs
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect::<BTreeMap<_, _>>(),
        }
    }

    #[test]
    fn encodes_txt_pairs_as_dns_sd_length_prefixed_strings() {
        assert_eq!(
            encode_txt(&service(&[("ty", "Scanner"), ("rs", "eSCL")])).unwrap(),
            [
                7, b'r', b's', b'=', b'e', b'S', b'C', b'L', 10, b't', b'y', b'=', b'S', b'c',
                b'a', b'n', b'n', b'e', b'r'
            ]
        );
    }

    #[test]
    fn rejects_txt_fields_that_dns_sd_cannot_represent() {
        let long = "x".repeat(252);
        assert!(encode_txt(&service(&[("key", &long)]))
            .unwrap_err()
            .contains("exceeds 255 bytes"));
    }
}
