//! IOKit USB notifications for the scanner watcher.

use libloading::Library;
use std::ffi::{c_char, c_void, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

const USB_DEVICE_CLASSES: &[&str] = &["IOUSBHostDevice", "IOUSBDevice"];
const FIRST_MATCH: &str = "IOServiceFirstMatch";
const TERMINATED: &str = "IOServiceTerminate";
const RUN_LOOP_DEFAULT_MODE: &str = "kCFRunLoopDefaultMode";
const UTF8_ENCODING: u32 = 0x0800_0100;

type NotificationCallback = extern "C" fn(*mut c_void, u32);
type IoServiceMatching = unsafe extern "C" fn(*const c_char) -> *mut c_void;
type IoNotificationPortCreate = unsafe extern "C" fn(u32) -> *mut c_void;
type IoNotificationPortDestroy = unsafe extern "C" fn(*mut c_void);
type IoNotificationPortGetRunLoopSource = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type IoServiceAddMatchingNotification = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    *mut c_void,
    NotificationCallback,
    *mut c_void,
    *mut u32,
) -> i32;
type IoIteratorNext = unsafe extern "C" fn(u32) -> u32;
type IoObjectRelease = unsafe extern "C" fn(u32) -> i32;
type CfRunLoopGetCurrent = unsafe extern "C" fn() -> *mut c_void;
type CfRunLoopAddSource = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void);
type CfRunLoopRemoveSource = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void);
type CfRunLoopRunInMode = unsafe extern "C" fn(*mut c_void, f64, u8) -> i32;
type CfRunLoopStop = unsafe extern "C" fn(*mut c_void);
type CfStringCreateWithCString =
    unsafe extern "C" fn(*mut c_void, *const c_char, u32) -> *mut c_void;
type CfRelease = unsafe extern "C" fn(*const c_void);

struct Api {
    _iokit: Library,
    _core_foundation: Library,
    service_matching: IoServiceMatching,
    notification_port_create: IoNotificationPortCreate,
    notification_port_destroy: IoNotificationPortDestroy,
    notification_port_get_run_loop_source: IoNotificationPortGetRunLoopSource,
    service_add_matching_notification: IoServiceAddMatchingNotification,
    iterator_next: IoIteratorNext,
    object_release: IoObjectRelease,
    run_loop_get_current: CfRunLoopGetCurrent,
    run_loop_add_source: CfRunLoopAddSource,
    run_loop_remove_source: CfRunLoopRemoveSource,
    run_loop_run_in_mode: CfRunLoopRunInMode,
    run_loop_stop: CfRunLoopStop,
    string_create_with_c_string: CfStringCreateWithCString,
    release: CfRelease,
}

impl Api {
    fn open() -> Result<Api, String> {
        let iokit = unsafe { Library::new("/System/Library/Frameworks/IOKit.framework/IOKit") }
            .map_err(|e| format!("cannot load IOKit: {e}"))?;
        let core_foundation = unsafe {
            Library::new("/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation")
        }
        .map_err(|e| format!("cannot load CoreFoundation: {e}"))?;
        Ok(Api {
            service_matching: symbol(&iokit, "IOServiceMatching")?,
            notification_port_create: symbol(&iokit, "IONotificationPortCreate")?,
            notification_port_destroy: symbol(&iokit, "IONotificationPortDestroy")?,
            notification_port_get_run_loop_source: symbol(
                &iokit,
                "IONotificationPortGetRunLoopSource",
            )?,
            service_add_matching_notification: symbol(&iokit, "IOServiceAddMatchingNotification")?,
            iterator_next: symbol(&iokit, "IOIteratorNext")?,
            object_release: symbol(&iokit, "IOObjectRelease")?,
            run_loop_get_current: symbol(&core_foundation, "CFRunLoopGetCurrent")?,
            run_loop_add_source: symbol(&core_foundation, "CFRunLoopAddSource")?,
            run_loop_remove_source: symbol(&core_foundation, "CFRunLoopRemoveSource")?,
            run_loop_run_in_mode: symbol(&core_foundation, "CFRunLoopRunInMode")?,
            run_loop_stop: symbol(&core_foundation, "CFRunLoopStop")?,
            string_create_with_c_string: symbol(&core_foundation, "CFStringCreateWithCString")?,
            release: symbol(&core_foundation, "CFRelease")?,
            _iokit: iokit,
            _core_foundation: core_foundation,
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

struct CallbackContext {
    changed: Arc<AtomicBool>,
    iterator_next: IoIteratorNext,
    object_release: IoObjectRelease,
}

extern "C" fn device_changed(context: *mut c_void, iterator: u32) {
    if context.is_null() {
        return;
    }
    let context = unsafe { &*(context.cast::<CallbackContext>()) };
    loop {
        let service = unsafe { (context.iterator_next)(iterator) };
        if service == 0 {
            break;
        }
        context.changed.store(true, Ordering::SeqCst);
        let _ = unsafe { (context.object_release)(service) };
    }
}

pub struct NativeWatcher {
    changed: Arc<AtomicBool>,
    stop: Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl NativeWatcher {
    pub fn open() -> Result<NativeWatcher, String> {
        let changed = Arc::new(AtomicBool::new(false));
        let thread_changed = Arc::clone(&changed);
        let (ready_tx, ready_rx) = channel();
        let (stop, stop_rx) = channel();
        let thread = thread::Builder::new()
            .name("usb-iokit".to_string())
            .spawn(move || watch(thread_changed, stop_rx, ready_tx))
            .map_err(|e| format!("cannot start IOKit watcher: {e}"))?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(NativeWatcher {
                changed,
                stop,
                thread: Some(thread),
            }),
            Ok(Err(reason)) => {
                let _ = thread.join();
                Err(reason)
            }
            Err(e) => {
                let _ = stop.send(());
                let _ = thread.join();
                Err(format!("IOKit watcher did not start: {e}"))
            }
        }
    }

    pub fn take_changed(&self) -> bool {
        self.changed.swap(false, Ordering::SeqCst)
    }
}

impl Drop for NativeWatcher {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn watch(changed: Arc<AtomicBool>, stop: Receiver<()>, ready: Sender<Result<(), String>>) {
    let api = match Api::open() {
        Ok(api) => api,
        Err(reason) => {
            let _ = ready.send(Err(reason));
            return;
        }
    };
    let port = unsafe { (api.notification_port_create)(0) };
    if port.is_null() {
        let _ = ready.send(Err("IONotificationPortCreate returned null".to_string()));
        return;
    }
    let source = unsafe { (api.notification_port_get_run_loop_source)(port) };
    let run_loop = unsafe { (api.run_loop_get_current)() };
    let mode_name = match CString::new(RUN_LOOP_DEFAULT_MODE) {
        Ok(mode) => mode,
        Err(_) => unreachable!(),
    };
    let mode = unsafe {
        (api.string_create_with_c_string)(std::ptr::null_mut(), mode_name.as_ptr(), UTF8_ENCODING)
    };
    if source.is_null() || run_loop.is_null() || mode.is_null() {
        if !mode.is_null() {
            unsafe { (api.release)(mode) };
        }
        unsafe { (api.notification_port_destroy)(port) };
        let _ = ready.send(Err("IOKit could not create its run-loop source".to_string()));
        return;
    }

    let context = Box::new(CallbackContext {
        changed: Arc::clone(&changed),
        iterator_next: api.iterator_next,
        object_release: api.object_release,
    });
    let context_ptr = (&*context as *const CallbackContext)
        .cast_mut()
        .cast::<c_void>();
    let notifications = [
        CString::new(FIRST_MATCH).expect("static notification name"),
        CString::new(TERMINATED).expect("static notification name"),
    ];
    let classes: Vec<CString> = USB_DEVICE_CLASSES
        .iter()
        .map(|class| CString::new(*class).expect("static class name"))
        .collect();
    let mut iterators = vec![0; classes.len() * notifications.len()];
    let mut next_iterator = 0;
    for class in &classes {
        for notification in &notifications {
            let iterator = &mut iterators[next_iterator];
            next_iterator += 1;
            let error = unsafe { register(&api, port, notification, class, context_ptr, iterator) };
            if error != 0 {
                for iterator in iterators.iter().copied().filter(|iterator| *iterator != 0) {
                    unsafe { (api.object_release)(iterator) };
                }
                unsafe {
                    (api.release)(mode);
                    (api.notification_port_destroy)(port);
                }
                let _ = ready.send(Err(format!(
                    "IOServiceAddMatchingNotification failed for {} {} ({error})",
                    notification.to_string_lossy(),
                    class.to_string_lossy(),
                )));
                return;
            }
        }
    }

    unsafe { (api.run_loop_add_source)(run_loop, source, mode) };
    for iterator in &iterators {
        if *iterator != 0 {
            device_changed(context_ptr, *iterator);
        }
    }
    let _ = ready.send(Ok(()));
    loop {
        if stop.try_recv().is_ok() {
            unsafe { (api.run_loop_stop)(run_loop) };
            break;
        }
        unsafe {
            (api.run_loop_run_in_mode)(mode, 0.25, 1);
        }
    }
    unsafe {
        (api.run_loop_remove_source)(run_loop, source, mode);
        for iterator in iterators {
            if iterator != 0 {
                (api.object_release)(iterator);
            }
        }
        (api.release)(mode);
        (api.notification_port_destroy)(port);
    }
    drop(context);
}

unsafe fn register(
    api: &Api,
    port: *mut c_void,
    notification: &CString,
    class: &CString,
    context: *mut c_void,
    iterator: &mut u32,
) -> i32 {
    let matching = (api.service_matching)(class.as_ptr());
    if matching.is_null() {
        return -1;
    }
    (api.service_add_matching_notification)(
        port,
        notification.as_ptr(),
        matching,
        device_changed,
        context,
        iterator,
    )
}
