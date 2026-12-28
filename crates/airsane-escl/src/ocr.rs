//! Making a scan searchable, in somebody else's process.
//!
//! This daemon does not recognise glyphs and will not: the engine that works on this box is
//! tesseract 4.1.1, and the rows it needs are a JPEG of the page rather than a re-encoding of
//! one. So the OCR half of a scan is a child process, the same way the SANE half is, and the
//! reason is the same one — an engine that eats a page's worth of memory in a process of its
//! own can be killed by the kernel without taking the daemon, the device, or the next client
//! with it. Measured on the box (`DEPLOY.md`, #59): a dense A4 at 300 dpi peaks at 97–177 MB
//! and takes 67–115 s per page with `chi_sim+eng`, and the RSS does not accumulate across
//! pages, so one child at a time is both the safe concurrency and the only one worth having.
//! The spread is the paper's, not the engine's: one kept page took 202.9 s at the cores the
//! child gets by itself.
//!
//! That timing is the other half of the design. A minute per page cannot sit inside the scan
//! request — the other implementation does exactly that, with a 600 s timeout, and it is why
//! its scan button feels broken. So the file is filed and delivered as it always was, the
//! child runs behind it, and the Files row carries the state until the text layer lands. The
//! page the person gets while `Running` is the plain PDF of the same JPEGs; when the child
//! finishes, the same name holds the searchable one. Nothing about the scan can be lost to a
//! failed OCR, which is the same rule [`crate::spool`] applies to a half-written file.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, SendError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Where the engine is when nothing says otherwise — the path the other implementation's
/// `config.js:50` names, and the one `apt install tesseract-ocr` puts it at.
pub const DEFAULT_PROGRAM: &str = "/usr/bin/tesseract";

/// The other implementation's default is `eng` (`config.js:28`), which on this box's paper —
/// a school form with red Chinese printing — returns one character from a whole page. The
/// pages this house scans are Chinese with Latin digits and dates in them, and `chi_sim+eng`
/// is the pair tesseract is meant to be handed for that. It is not cheap: one kept page
/// measured 38.7 s of wall for `eng` against 202.9 s for the pair (5.2× the wall, 3.7× the CPU),
/// which is why the wait sits behind the delivery rather than inside the scan request.
pub const DEFAULT_LANGUAGE: &str = "chi_sim+eng";

/// The one environment the child is handed. Tesseract's LSTM runs under OpenMP and the Ubuntu
/// armhf build links libgomp, so a child left alone takes the box: one page at `eng` measured
/// 38.7 s of wall over 2.60 cores. `OMP_THREAD_LIMIT=2` is the same text at 53.8 s and 1.67
/// cores, `=1` at 86.7 s and 0.99, and the total CPU the page costs goes *down* as the threads go
/// down (100.9 → 89.6 → 86.2 s) — the extra cores were buying latency, not work.
///
/// Two rather than one is decided by the pair that actually ships: the same page at
/// `chi_sim+eng` measured 202.9 s / 368.8 s CPU left alone against 202.5 s / 368.7 s at `=2`, so
/// the cap costs nothing here — the pair only ever wants 1.82 cores, and a limit of two trims the
/// peaks without touching the average. One core buys the box a core it was not being asked for:
/// 360.7 s for bytes `pdftotext` cannot tell apart.
///
/// `OMP_NUM_THREADS` is not this knob: tesseract overwrites it from the limit above, measured at
/// 38.3 s with `OMP_NUM_THREADS=1` and no limit set. Both halves are `pub` because the About page
/// says them — the daemon has no `--version`, and that probe line is where a person checks which
/// build serves them.
pub const THREADS: &str = "OMP_THREAD_LIMIT";
pub const THREAD_LIMIT: &str = "2";

/// A page has to be worth reading before a child is asked. Tesseract's own guidance is 300 dpi;
/// what was measured here is that a 300 dpi page of this box's paper gives 140 characters and a
/// 50 dpi one gives none, and the gap is glyph height rather than sharpness. Below this the
/// child is not started, and the row says why — a silent empty text layer is the failure mode
/// this constant exists to avoid.
pub const MIN_DPI: u32 = 150;

/// How long one page may take, and how long a whole document may take. The per-page number is
/// the measured 115 s of a dense Chinese A4 with `chi_sim+eng` rounded up for a slower tray
/// pass; the total is what stops a 40-page feeder run from holding the queue for an hour.
const PAGE_LIMIT: Duration = Duration::from_secs(240);
const TOTAL_LIMIT: Duration = Duration::from_secs(900);

/// How many documents may wait behind the one being read. Each is minutes of work on a box
/// with 931 MB, and a client that presses 扫描 twenty times is a client that should be told to
/// wait rather than one that gets an hour of queue it cannot see.
const MAX_QUEUED: usize = 4;

/// Where a scan's state is kept while its child runs.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Filed, queued or running: the plain file is there, the text layer is not.
    Running,
    /// The name now holds the searchable document.
    Done,
    /// Nothing was recognised, or the child could not be asked. The plain file is untouched,
    /// and these are the words the Files row shows.
    Failed(String),
}

impl State {
    fn word(&self) -> &'static str {
        match self {
            State::Running => "running",
            State::Done => "done",
            State::Failed(_) => "failed",
        }
    }

    fn reason(&self) -> Option<&str> {
        match self {
            State::Failed(why) => Some(why),
            _ => None,
        }
    }
}

/// What the daemon was told about the engine. Built by the binary from its own flags; the
/// defaults are the ones this box answers to, not the other implementation's `eng`.
#[derive(Debug, Clone)]
pub struct Settings {
    pub program: PathBuf,
    pub language: String,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            program: PathBuf::from(DEFAULT_PROGRAM),
            language: DEFAULT_LANGUAGE.to_string(),
        }
    }
}

/// One document waiting to be read.
struct Task {
    /// The scan's name in the spool, which is what the Files row keys its badge on.
    name: String,
    /// The page JPEGs, copied out of the batch directory into `dir` because that one is
    /// deleted when the run is released and the child needs them minutes later.
    pages: Vec<PathBuf>,
    dir: PathBuf,
    /// The filed scan the result is renamed onto.
    target: PathBuf,
}

/// The queue: a thread, one child at a time, and the table the Files page reads.
///
/// Cloned freely — every clone hands work to the same thread. The thread ends when the last
/// `Queue` goes, because its `Receiver` sees the channel close.
pub struct Queue {
    tx: Sender<Task>,
    shared: Arc<Shared>,
}

struct Shared {
    program: PathBuf,
    language: String,
    root: PathBuf,
    states: Mutex<HashMap<String, State>>,
    queued: AtomicUsize,
}

impl Queue {
    /// Start the worker over `root` (the spool's `.ocr`), which is where a task's pages wait.
    ///
    /// `Err` is the one case the caller cannot serve around: no directory to stage pages in.
    /// A missing `program` is not an error here — it is answered when a scan asks for OCR, in
    /// the words the row shows, so that a box without the engine still lists the pipeline it
    /// would use.
    pub fn start(settings: Settings, root: &Path) -> io::Result<Queue> {
        fs::create_dir_all(root)?;
        // A restart means no child of ours is running, so whatever is in here is the work of
        // one that was killed with the daemon. Taking the directory back is what keeps a box
        // that has been restarted a lot from accumulating pages nobody will ever read.
        if let Ok(left) = fs::read_dir(root) {
            for stale in left.flatten() {
                let path = stale.path();
                let gone = if path.is_dir() {
                    fs::remove_dir_all(&path)
                } else {
                    fs::remove_file(&path)
                };
                if gone.is_ok() {
                    eprintln!(
                        "airsand: ocr dropped {}",
                        path.file_name().and_then(|n| n.to_str()).unwrap_or("?")
                    );
                }
            }
        }
        let shared = Arc::new(Shared {
            program: settings.program,
            language: settings.language,
            root: root.to_path_buf(),
            states: Mutex::new(HashMap::new()),
            queued: AtomicUsize::new(0),
        });
        let (tx, rx) = channel();
        let worker = Arc::clone(&shared);
        thread::spawn(move || worker_loop(rx, worker));
        Ok(Queue { tx, shared })
    }

    pub fn program(&self) -> &Path {
        &self.shared.program
    }

    pub fn language(&self) -> &str {
        &self.shared.language
    }

    /// Whether the engine is where it was said to be, for `/api/v1/context`'s diagnostics.
    pub fn found(&self) -> bool {
        fs::metadata(&self.shared.program).is_ok()
    }

    /// A scan's state, for the Files row and for the answer that filed it.
    pub fn state(&self, name: &str) -> Option<State> {
        self.shared
            .states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .cloned()
    }

    /// Copy the pages of a finished scan aside and ask for its text layer.
    ///
    /// `Err` is a reason the row cannot show a badge at all — the pages could not be copied, or
    /// the queue is full. The caller keeps the scan either way: an OCR that was not started is a
    /// notification, not a failed scan.
    pub fn offer(&self, name: &str, target: &Path, pages: &[PathBuf], dpi: u32) -> Result<(), String> {
        if dpi < MIN_DPI {
            self.note(name, State::Failed(format!("分辨率 {dpi}dpi 低于识别所需的 {MIN_DPI}dpi")));
            return Ok(());
        }
        if !self.found() {
            self.note(name, State::Failed(format!("没有找到 {}", self.shared.program.display())));
            return Ok(());
        }
        if self.shared.queued.load(Ordering::SeqCst) >= MAX_QUEUED {
            return Err("识别队列已满，稍后再试".to_string());
        }
        let dir = self.shared.root.join(name);
        if let Err(e) = fs::create_dir_all(&dir) {
            return Err(format!("识别用的目录建不起来: {e}"));
        }
        let mut held = Vec::with_capacity(pages.len());
        for (at, page) in pages.iter().enumerate() {
            let to = dir.join(format!("{}.jpg", at + 1));
            if let Err(e) = fs::copy(page, &to) {
                let _ = fs::remove_dir_all(&dir);
                return Err(format!("识别用的页面留不住: {e}"));
            }
            held.push(to);
        }
        self.shared.queued.fetch_add(1, Ordering::SeqCst);
        self.note(name, State::Running);
        let task = Task {
            name: name.to_string(),
            pages: held,
            dir,
            target: target.to_path_buf(),
        };
        match self.tx.send(task) {
            Ok(()) => Ok(()),
            Err(SendError(dropped)) => {
                // The worker is gone, which only happens when the daemon is coming down. The
                // pages go with it and the row says so; the scan itself was filed either way.
                self.shared.queued.fetch_sub(1, Ordering::SeqCst);
                let _ = fs::remove_dir_all(&dropped.dir);
                Err(format!("识别线程已经不在了: {}", dropped.name))
            }
        }
    }

    /// Say what happened to a name without running a child: the refused cases (too few dots per
    /// inch, no engine, a queue that would not take it) reach the row the same way a finished one
    /// does.
    pub fn note(&self, name: &str, state: State) {
        self.shared
            .states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.to_string(), state);
    }
}

/// What the row's `ocr` field looks like: a word and, when there is a reason, the reason.
pub fn json(state: &State) -> serde_json::Value {
    let mut out = serde_json::Map::new();
    out.insert("state".into(), serde_json::Value::String(state.word().into()));
    if let Some(why) = state.reason() {
        out.insert("message".into(), serde_json::Value::String(why.into()));
    }
    serde_json::Value::Object(out)
}

fn worker_loop(rx: Receiver<Task>, shared: Arc<Shared>) {
    for task in rx {
        let state = match read(&shared, &task) {
            Ok(state) => state,
            Err(why) => State::Failed(why),
        };
        if let Err(e) = fs::remove_dir_all(&task.dir) {
            if e.kind() != std::io::ErrorKind::NotFound {
                eprintln!("airsand: ocr {}: {}", task.name, e);
            }
        }
        let shown = match &state {
            State::Done => "识别完成".to_string(),
            State::Failed(why) => why.clone(),
            State::Running => unreachable!(),
        };
        eprintln!("airsand: ocr {}: {shown}", task.name);
        shared
            .states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(task.name.clone(), state);
        shared.queued.fetch_sub(1, Ordering::SeqCst);
    }
}

/// One child, one document. The result is renamed onto the scan only when it is there to be
/// renamed onto: a person who deleted or renamed the file while the lamp was still reading it
/// must not find it back in the list.
fn read(shared: &Shared, task: &Task) -> Result<State, String> {
    let out = task.dir.join("searchable.pdf");
    let log = task.dir.join("tesseract.log");
    let pages = task.dir.join("pages.txt");
    let mut list = File::create(&pages).map_err(|e| format!("识别清单写不了: {e}"))?;
    for page in &task.pages {
        writeln!(list, "{}", page.display()).map_err(|e| format!("识别清单写不了: {e}"))?;
    }
    drop(list);

    let started = Instant::now();
    let child = Command::new(&shared.program)
        .env(THREADS, THREAD_LIMIT)
        .arg("-l")
        .arg(&shared.language)
        .arg("-c")
        .arg("stream_filelist=true")
        .arg("-")
        .arg("-")
        .arg("pdf")
        .stdin(Stdio::from(File::open(&pages).map_err(|e| format!("识别清单读不了: {e}"))?))
        .stdout(Stdio::from(File::create(&out).map_err(|e| format!("识别结果写不了: {e}"))?))
        .stderr(Stdio::from(
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log)
                .map_err(|e| format!("识别日志写不了: {e}"))?,
        ))
        .spawn()
        .map_err(|e| format!("{}: {e}", shared.program.display()))?;
    let status = match wait(child, started, task.pages.len())? {
        Some(status) => status,
        None => return Err("识别超时，页面已经交回原样".to_string()),
    };
    let said = fs::read_to_string(&log).unwrap_or_default();
    if !status.success() {
        return Err(format!("识别没有成功: {}", tail(&said)));
    }
    let made = fs::metadata(&out).map_err(|e| format!("识别结果不在: {e}"))?;
    if made.len() == 0 {
        return Err(if said.contains("Empty page") {
            "页面上没有可识别的文字".to_string()
        } else {
            "识别出来的文件是空的".to_string()
        });
    }
    if !task.target.is_file() {
        return Err("原来的文件已经不在了，识别结果没有留下".to_string());
    }
    fs::rename(&out, &task.target).map_err(|e| format!("识别结果换不进去: {e}"))?;
    Ok(if said.contains("Empty page") {
        State::Failed("页面上没有可识别的文字".to_string())
    } else {
        State::Done
    })
}

/// `None` once the deadline passed and the child was put down. The pipe is not read here — the
/// child's stderr goes to a file, so nothing can wedge on a full buffer while this waits.
///
/// The deadline is per page, capped by the whole document's: a 40-page feeder run is 40 pages of
/// measured work, and it is the document that has to come back, not the page.
fn wait(
    mut child: std::process::Child,
    started: Instant,
    pages: usize,
) -> Result<Option<std::process::ExitStatus>, String> {
    let limit = PAGE_LIMIT
        .saturating_mul(pages as u32)
        .min(TOTAL_LIMIT);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(Some(status)),
            Ok(None) => {
                if started.elapsed() > limit {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(None);
                }
                thread::sleep(Duration::from_millis(200));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("识别子进程问不上了: {e}"));
            }
        }
    }
}

/// The last line the engine complained about, which is the only part of its output that means
/// anything: `Tesseract Open Source OCR Engine v4.1.1 with Leptonica` is a banner, and
/// `Empty page!!` is the answer.
fn tail(text: &str) -> &str {
    text.lines()
        .rev()
        .find(|line| !line.trim().is_empty() && !line.starts_with("Tesseract Open Source"))
        .unwrap_or("没有更多信息")
        .trim()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// A directory of its own per test: one test's leftover pages are not another's expectation.
    fn root(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "airsand-ocr-{}-{}-{tag}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    /// The three words the Files row keys its badge on, and the reason that comes with one.
    #[test]
    fn a_state_is_one_word_and_maybe_a_reason() {
        assert_eq!(json(&State::Running), serde_json::json!({"state": "running"}));
        assert_eq!(json(&State::Done), serde_json::json!({"state": "done"}));
        assert_eq!(
            json(&State::Failed("页面上没有可识别的文字".into())),
            serde_json::json!({"state": "failed", "message": "页面上没有可识别的文字"})
        );
    }

    /// The banner is not a complaint; `Empty page!!` is the answer, and it is the line a person
    /// can act on.
    #[test]
    fn the_engine_said_it_in_its_last_line() {
        assert_eq!(
            tail("Tesseract Open Source OCR Engine v4.1.1 with Leptonica\n"),
            "没有更多信息"
        );
        assert_eq!(
            tail("Tesseract Open Source OCR Engine v4.1.1 with Leptonica\nEmpty page!!\n"),
            "Empty page!!"
        );
    }

    /// A restart means no child of ours survived it, so whatever is in the staging directory is
    /// the work of one that was killed with the daemon.
    #[test]
    fn a_started_queue_takes_back_its_directory() {
        let dir = root("stale");
        let queue = Queue::start(Settings::default(), &dir).unwrap();
        assert!(dir.is_dir());
        fs::create_dir_all(dir.join("scan-1")).unwrap();
        fs::write(dir.join("scan-1").join("1.jpg"), b"not read").unwrap();
        drop(queue);
        let again = Queue::start(Settings::default(), &dir).unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0, "a dead child's pages outlive it");
        assert!(again.state("scan-1").is_none(), "and so does its badge");
        drop(again);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Below the floor there are no glyphs to find, and the row has to say so now rather than
    /// forty seconds later with an empty text layer.
    #[test]
    fn a_page_too_coarse_to_read_is_answered_before_a_child_starts() {
        let dir = root("coarse");
        let queue = Queue::start(Settings::default(), &dir).unwrap();
        assert_eq!(queue.offer("scan.pdf", Path::new("scan.pdf"), &[], 50), Ok(()));
        match queue.state("scan.pdf") {
            Some(State::Failed(why)) => {
                assert!(why.contains("50dpi") && why.contains("150dpi"), "{why}");
            }
            other => panic!("{other:?} is not the refusal the row shows"),
        }
        assert_eq!(queue.shared.queued.load(Ordering::SeqCst), 0, "a refused offer never queues");
        drop(queue);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A box without the engine still lists the pipeline it would use, and answers a scan that
    /// asks in the words the row shows — the missing program is not a reason to hide the option.
    #[test]
    fn a_missing_engine_is_a_reason_not_an_error() {
        let dir = root("engine");
        let mut settings = Settings::default();
        settings.program = dir.join("nowhere");
        let queue = Queue::start(settings, &dir).unwrap();
        assert!(!queue.found());
        assert_eq!(queue.offer("scan.pdf", Path::new("scan.pdf"), &[], 300), Ok(()));
        match queue.state("scan.pdf") {
            Some(State::Failed(why)) => assert!(why.contains("nowhere"), "{why}"),
            other => panic!("{other:?} is not the answer a box without tesseract gives"),
        }
        drop(queue);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The pages are copied out of the batch directory because that one is released when the run
    /// ends and the child needs them minutes later. When the copy cannot be made, the half-built
    /// directory goes with it and nothing is queued.
    #[test]
    fn a_page_that_cannot_be_held_back_leaves_nothing_behind() {
        let dir = root("pages");
        let mut settings = Settings::default();
        settings.program = dir.clone();
        let queue = Queue::start(settings, &dir).unwrap();
        assert!(queue.found(), "the engine is where it was said to be");
        let missing = dir.join("gone.jpg");
        let err = queue.offer("scan.pdf", Path::new("scan.pdf"), &[missing], 300).unwrap_err();
        assert!(err.contains("页面留不住"), "{err}");
        assert!(!dir.join("scan.pdf").exists(), "the staging directory is not left half built");
        assert_eq!(queue.shared.queued.load(Ordering::SeqCst), 0);
        assert!(queue.state("scan.pdf").is_none(), "no badge for a job never offered");
        drop(queue);
        let _ = fs::remove_dir_all(&dir);
    }
}
