//! The life of one scan: a ticket, a child process holding the device, and the
//! pages a client pulls out of it.
//!
//! Upstream queues the job at `POST ScanJobs` and opens the session at the first
//! `GET …/NextDocument`, which is what this does too. One thing is deliberately
//! different: the child that owns the device starts at `ScanJobs`, so a second
//! client is refused while a ticket is alive instead of colliding inside
//! `sane_open`, where the answer depends on which backend is on the other end.
//!
//! `NextPage` — the PWG spelling — is not served. The C++ daemon does not answer
//! it either, and the clients that work against this protocol (`Image Capture`,
//! sane-airscan, the Windows 10/11 eSCL class driver) are the ones asking for
//! `NextDocument`.

use crate::http::Response;
use crate::job::{self, Doc, Settings, Wanted};
use crate::scanner::{Model, Scanner};
use airsane_config::ScannerOptions;
use airsane_encode::raster::{Format, Geometry, Raster};
use airsane_encode::{jpeg, pdf, png, tiff};
use airsane_sane::sys::{
    SANE_Parameters, SANE_STATUS_COVER_OPEN, SANE_STATUS_DEVICE_BUSY, SANE_STATUS_EOF,
    SANE_STATUS_GOOD, SANE_STATUS_INVAL, SANE_STATUS_IO_ERROR, SANE_STATUS_JAMMED,
    SANE_STATUS_NO_DOCS, SANE_STATUS_NO_MEM, SANE_STATUS_UNSUPPORTED, SANE_Status,
};
use airsane_sane::{Frame, Handle, SaneError};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Upstream's own number (`scanjob.cpp`, `setQualityPercent(90)`), kept so a
/// client that saw the C++ daemon gets the same file size and the same artefacts. The
/// page's quality tiers override it; a client that names no quality is this client.
const JPEG_QUALITY: u8 = 90;

/// The Files page row: upstream shrinks the stored file with
/// `convert '<file>'[0] -resize 256 -quality 75` (`api.js:138`). Nothing here can read a
/// JPEG back, so the same picture is sampled from the rows while they go past instead.
const THUMB_SIDE: u32 = 256;
const THUMB_QUALITY: u8 = 75;

/// Bytes asked for per `sane_read`: big enough that the encoder is not waiting on
/// the lamp between MCU bands, small enough that a hung-up client stops the scan
/// soon after it hangs up.
const READ_CHUNKS: usize = 64 * 1024;

/// How long a job may go without handing out a page before the device it holds is
/// given back — upstream's `--job-timeout`, which it sweeps from a thread
/// (`purgethread.cpp`). Here the sweep happens where somebody would otherwise be
/// told the scanner is busy, which is the moment the difference matters. A page in
/// flight is not idle: a backend stuck in `sane_read` is what `cancel` is for.
const JOB_TIMEOUT: Duration = Duration::from_secs(120);

/// Why a ticket was not accepted, in the status a client can act on.
pub enum Start {
    /// The scanner is already working for somebody else.
    Locked,
    /// The ticket names a format no client of ours ever asks for.
    Unsupported(String),
    /// The device is not there, or the process that holds it will not start.
    Unavailable(String),
    /// The device answered as one that has gone: the name this server holds is not the
    /// name the backend has, or the process holding it died with it.
    ///
    /// Spelled apart from [`Start::Unavailable`] because what the daemon should *do*
    /// differs. An unavailable device is a device somebody else is using, or one that is
    /// wedged, and the client's own retry is the cure. A gone device stays gone however
    /// often it is asked, and only a fresh look at the backend can change the answer —
    /// so the refusal is also what wakes that look, and what stops a phone polling a
    /// dead name until the user gives up.
    Gone(String),
}

impl Start {
    pub fn status(&self) -> u16 {
        match self {
            Start::Locked => 423,
            Start::Unsupported(_) => 400,
            // Both are "not right now" to a client; 503 is upstream's answer to a
            // device it cannot open. What differs is the journal and the daemon's next
            // move, not the status.
            Start::Unavailable(_) | Start::Gone(_) => 503,
        }
    }

    /// The daemon's own conclusion, for the caller that decides whether to go and ask
    /// the backend again.
    pub fn is_gone(&self) -> bool {
        matches!(self, Start::Gone(_))
    }
}

/// Why no page was handed out. These are upstream's answers, not inventions: 404
/// when the job has nothing left, 409 when the feeder is complaining, 503 while
/// the page is still coming. A device that refused to start answers a client the
/// same way — ask again — but it is not a page on its way, and a person reading
/// about one would wait for something that is not running.
pub enum Refused {
    Gone,
    Conflict,
    Unavailable,
    Fault,
}

impl Refused {
    pub fn status(&self) -> u16 {
        match self {
            Refused::Gone => 404,
            Refused::Conflict => 409,
            Refused::Unavailable | Refused::Fault => 503,
        }
    }
}

/// Where a job has got to, spelled the way `ScannerStatus` wants it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Pending,
    Processing,
    Completed,
    Canceled,
    Aborted,
}

impl Phase {
    /// `ScanJob::Private::statusString`.
    fn text(self) -> &'static str {
        match self {
            Phase::Pending => "Pending",
            Phase::Processing => "Processing",
            Phase::Completed => "Completed",
            Phase::Canceled => "Canceled",
            Phase::Aborted => "Aborted",
        }
    }
}

/// One client's scan. Dropping it takes the child with it, which is what makes a
/// client that walks away release the scanner.
pub struct Job {
    id: String,
    device: String,
    /// The descriptors the ticket was matched against, kept so the geometry can be
    /// recomputed from a model read after a mode change.
    model: Model,
    /// What `options.conf` says about this device: the writes it adds to every
    /// scan, and the curve the samples go through.
    options: ScannerOptions,
    wanted: Wanted,
    doc: Doc,
    handle: Mutex<Option<Arc<Handle>>>,
    state: Mutex<State>,
    /// The small copy of the last page, JPEG, made while its rows went past the encoder.
    /// Only a job ticketed with a `Wanted::thumb` fills it, and the route that files the
    /// scan is the only reader — it has the name the picture belongs to.
    thumb: Mutex<Option<Vec<u8>>>,
    created: Instant,
    /// When a page was last asked for or handed out, which is the clock the
    /// abandonment sweep reads.
    last: Mutex<SystemTime>,
}

/// The half of a job a status document reports, plus who may touch the device.
struct State {
    phase: Phase,
    reason: &'static str,
    images: u32,
    /// The status a frame ended with, which is what the next request answers with.
    adf: SANE_Status,
    /// What the backend said when it refused, kept for the two places a person
    /// reads: the journal line and the scan page. `reason` is the eSCL keyword a
    /// client parses; this is the sentence that explains it.
    detail: String,
    /// Whether the failure that ended it said the device is not there, rather than
    /// busy or empty. Read by the server to decide whether the name it is serving is
    /// the one the backend has.
    vanished: bool,
    transferring: bool,
}

/// A job as `ScannerStatus` sees it.
pub struct JobInfo {
    pub uri: String,
    pub uuid: String,
    pub age: u64,
    pub state: &'static str,
    pub images: u32,
    pub reason: &'static str,
}

/// What a page is made of: the geometry the backend answered with, plus the two
/// numbers an encoder needs that a frame does not carry.
struct Plan {
    geom: Geometry,
    /// The window inside that frame, when the device drew from the glass origin and the
    /// ticket asked for an offset. `None` is a page that goes out as it arrived.
    window: Option<(u32, u32, u32, u32)>,
    dpi: u16,
    doc: Doc,
    /// The JPEG compressibility, already settled: a ticket that named none got
    /// [`JPEG_QUALITY`] at the plan, so the encoder has one number to trust.
    quality: u8,
    /// Which TIFF, settled at the plan the same way `quality` is. The other three documents
    /// have one encoding each, so this says nothing to them.
    compression: tiff::Compression,
    /// Whether the PDF's page is the rows or a JPEG of them, settled with the rest of the
    /// ticket so that a frame this cannot be done with is refused here rather than after it
    /// has been scanned. See the field of the same name on `Wanted`.
    lossless: bool,
    /// Sample a thumbnail from the same rows, for the caller that files the page.
    thumb: bool,
    /// The brightness curve `options.conf` asks for, in the flavour that matches
    /// the frame the backend agreed to send.
    gamma: Option<Arc<Gamma>>,
    /// One sample's width, so that the table is applied to whole samples.
    sample: usize,
}

/// `ScanJob::Private::initGammaTable`: the curve as a table over one sample.
///
/// Upstream builds `1 << bitdepth` entries and leaves the table empty at gamma 1,
/// which is the same thing as no table here. A 16-bit frame is indexed big-endian:
/// SANE's samples are MSB first, and upstream's `uint16_t*` cast reads them in host
/// order, which on this box's ARM means every 16-bit sample is byte-swapped before
/// it is looked up.
struct Gamma {
    table: Vec<u16>,
}

impl Gamma {
    fn of(gamma: f64, bits: u8) -> Option<Gamma> {
        if gamma == 1.0 || (bits != 8 && bits != 16) {
            return None;
        }
        let size = 1usize << bits;
        let (scale, inv) = (1.0 / (size - 1) as f64, (size - 1) as f64);
        Some(Gamma {
            table: (0..size)
                .map(|i| ((i as f64 * scale).powf(gamma) * inv + 0.5).floor() as u16)
                .collect(),
        })
    }
}

static COUNTER: AtomicU64 = AtomicU64::new(1);

/// How long a new job waits for the child of the job before it to finish letting go.
///
/// The window is not invented: a backend that has been told to leave keeps the USB
/// interface until the kernel takes it back, and `epsonscan2` on this box takes
/// seconds. Three hundred milliseconds of patience turned the second press of a
/// scan page into "busy" — a person pressing a button twice is not two clients
/// fighting over a scanner. Four seconds is the compromise: long enough that the
/// page's next press waits rather than refuses, short enough that a scanner really
/// held by another house is reported busy while the person is still reading the
/// first answer. It costs a request thread, never the job list's lock.
const BUSY_TRIES: usize = 8;
const BUSY_RETRY: Duration = Duration::from_millis(500);

impl Job {
    /// Take the device and remember what was asked for. The scan does not start
    /// here: a client that creates a job and never asks for a page has cost a
    /// process and no lamp time.
    pub fn create(
        scanner: &Scanner,
        settings: Settings,
        accept: Option<&str>,
        program: Option<&std::path::Path>,
    ) -> Result<Arc<Job>, Start> {
        let doc = Doc::wanted(&settings, accept).map_err(Start::Unsupported)?;
        // A child that has been told to leave is no longer anybody's job, but it is
        // still the process holding the device until the kernel takes the interface
        // back — and since the goodbye is now waited out on a thread of its own, a
        // client that comes straight after a finished page can meet that window.
        // Saying "locked" for a device nobody is scanning is a lie the client acts on,
        // so the open is given a few hundred milliseconds to stop being true. A device
        // another client really holds still ends up locked, a moment later.
        let mut opened = airsane_sane::open_as(program, scanner.device_name());
        for _ in 0..BUSY_TRIES {
            match &opened {
                Err(e) if busy(e) => std::thread::sleep(BUSY_RETRY),
                _ => break,
            }
            opened = airsane_sane::open_as(program, scanner.device_name());
        }
        let handle = match opened {
            Ok(handle) => Arc::new(handle),
            Err(e) if busy(&e) => return Err(Start::Locked),
            Err(e) if vanished(&e) => return Err(Start::Gone(e.to_string())),
            Err(e) => return Err(Start::Unavailable(e.to_string())),
        };
        let device = handle.name().to_string();
        let wanted = job::want(scanner.model(), &settings);
        for note in &wanted.notes {
            eprintln!("airsand: {device}: {note}");
        }
        Ok(Arc::new(Job {
            id: scanner.job_id(now(), COUNTER.fetch_add(1, Ordering::SeqCst)),
            device,
            model: scanner.model().clone(),
            options: scanner.options().clone(),
            wanted,
            doc,
            handle: Mutex::new(Some(handle)),
            thumb: Mutex::new(None),
            state: Mutex::new(State {
                phase: Phase::Pending,
                reason: "JobQueued",
                images: 0,
                adf: SANE_STATUS_GOOD,
                detail: String::new(),
                vanished: false,
                transferring: false,
            }),
            created: Instant::now(),
            last: Mutex::new(SystemTime::now()),
        }))
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn device(&self) -> &str {
        &self.device
    }

    /// The URL the client was pointed at, which is also what it reports as the
    /// `JobUri` of a live job.
    pub fn uri(&self, scanner_path: &str) -> String {
        format!("{scanner_path}/ScanJobs/{}", self.id)
    }

    pub fn info(&self, scanner_path: &str) -> JobInfo {
        let state = self.state();
        JobInfo {
            uri: self.uri(scanner_path),
            uuid: self.id.clone(),
            age: self.created.elapsed().as_secs(),
            state: state.phase.text(),
            images: state.images,
            reason: state.reason,
        }
    }

    /// Whether a request for this job can still produce anything.
    pub fn is_finished(&self) -> bool {
        matches!(
            self.state().phase,
            Phase::Completed | Phase::Canceled | Phase::Aborted
        )
    }

    /// The moment a page was asked for or delivered. A client that comes back for
    /// the next one is why the job still owns its device.
    fn touch(&self) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = SystemTime::now();
    }

    /// How long that is ago. A clock moved backwards is a job that has not been
    /// idle at all.
    fn idle(&self) -> Duration {
        let last = *self.last.lock().unwrap_or_else(|e| e.into_inner());
        SystemTime::now().duration_since(last).unwrap_or_default()
    }

    /// Give up the device: a client that cancels, and the purge that follows a job
    /// nobody came back for.
    pub fn cancel(&self) {
        {
            let mut state = self.state();
            state.phase = Phase::Canceled;
            state.reason = "JobCanceledByUser";
            state.transferring = false;
        }
        // Only means anything while a read is in flight; the child treats a cancel
        // after the fact as nothing at all.
        if let Some(handle) = self.locked() {
            handle.request_cancel();
        }
        self.release();
    }

    /// The next page, as a chunked body filled while the scanner sends.
    ///
    /// Everything that can fail before a byte of the answer is committed — the
    /// option writes, `sane_start`, the geometry — happens here, in the request.
    /// What is left for the body is the read loop, and a failure in *that* one has
    /// nowhere to go but a short body and a job that says so when asked again.
    pub fn next_document(self: &Arc<Self>) -> Result<Response, Refused> {
        let mut state = self.state();
        if state.phase == Phase::Processing || state.transferring {
            // One page at a time: two bodies in one chunked response is not a
            // thing a client can use.
            return Err(Refused::Unavailable);
        }
        if state.phase != Phase::Pending {
            return Err(match state.phase {
                Phase::Aborted => ended(state.adf),
                _ => Refused::Gone,
            });
        }
        state.transferring = true;
        state.phase = Phase::Processing;
        state.reason = "JobScanning";
        drop(state);
        self.touch();
        let mut arm = Arm {
            job: Some(Arc::clone(self)),
        };

        let handle = match self.locked() {
            Some(handle) => handle,
            None => {
                // `Pending` with no child is the residue of a failure this job has
                // already been told about — the reason is in `detail`, written by the
                // `fail` that let the child go. Repeating only "gone" here is what made
                // a real wedge untraceable on the box: the client saw 503 and the journal
                // saw four words, and nothing separated a backend that took its own
                // process down from a session somebody else closed.
                let why = self.state().detail.clone();
                arm.run();
                self.fail(&SaneError::Gone(why));
                return Err(Refused::Gone);
            }
        };
        match self.begin(&handle) {
            Ok(plan) => Ok(self.transfer(handle, arm, plan)),
            Err(e) => {
                // `fail` owns the flag from here: it puts the job where the next
                // request can read the reason off it.
                arm.run();
                self.fail(&e);
                let state = self.state();
                Err(refused(state.adf))
            }
        }
    }

    /// The body: rows out of the child, encoded straight into the socket.
    fn transfer(self: &Arc<Self>, handle: Arc<Handle>, mut arm: Arm, plan: Plan) -> Response {
        let job = Arc::clone(self);
        Response::stream(200, self.doc.mime(), move |w| {
            // The body is running, so `Finished` owns the flag from here. Armed
            // before, this closure being dropped without being called is what gave
            // the page back.
            arm.run();
            let mut done = Finished {
                job: Arc::clone(&job),
                ok: false,
                handle: Arc::clone(&handle),
            };
            let mut raster = Raster::new(
                Pixels::new(handle, job, plan.gamma, plan.sample),
                plan.geom,
            );
            if let Some((left, top, width, height)) = plan.window {
                raster = raster.crop(left, top, width, height);
            }
            if plan.thumb {
                raster = raster.with_thumb(THUMB_SIDE);
            }
            let rows = match plan.doc {
                Doc::Jpeg => jpeg::encode(w, &mut raster, plan.quality, plan.dpi),
                Doc::Png => png::encode(w, &mut raster, plan.dpi),
                // The header states where every strip sits, so an uncompressed page — whose
                // strips are all the same length — goes out as the rows come. A compressed
                // one is measured first, which is why the coding is the ticket's choice and
                // not this one's: a 1200 dpi colour page is not something to hold.
                Doc::Tiff => tiff::encode(w, &mut raster, plan.dpi, plan.compression),
                // The lossless half of the container's name: a PNG's `IDAT` payloads are
                // already one zlib stream of PNG-filtered rows, which is what `/FlateDecode`
                // with `/Predictor 15` asks a decoder to undo — so the page enters the
                // document as the bytes that just came out of the encoder. One squeeze, and
                // no sample thrown away to pay for it.
                Doc::Pdf if plan.lossless => {
                    let mut page = Vec::new();
                    let rows = png::encode(&mut page, &mut raster, plan.dpi)?;
                    let carried = png::samples(&page).ok_or_else(|| {
                        io::Error::other("the PNG this daemon wrote is not one it can read back")
                    })?;
                    let mut stream = io::Cursor::new(&carried.data[..]);
                    let mut source = pdf::Source {
                        width: carried.width,
                        height: carried.height,
                        components: carried.colors,
                        dpi: 0,
                        len: carried.data.len() as u64,
                        filter: pdf::Filter::Png {
                            bit_depth: carried.bit_depth,
                        },
                        body: &mut stream,
                    };
                    pdf::merge(w, std::slice::from_mut(&mut source), plan.dpi).map(|_| rows)
                }
                // The page is encoded as the JPEG the scanner's raster becomes, and PDF then
                // holds those bytes untouched — one encode, not two, which is why the format
                // the client picked is not the format they get if this ever re-encodes. This
                // is also what eSCL's `application/pdf` gets, since the standard has no word
                // for the page inside the document and a JPEG is what every client opens.
                Doc::Pdf => {
                    let mut jpeg = Vec::new();
                    let rows = jpeg::encode(&mut jpeg, &mut raster, plan.quality, plan.dpi)?;
                    let page = pdf::Image {
                        width: raster.geometry().width,
                        height: rows,
                        components: u8::try_from(plan.geom.format.channels())
                            .unwrap_or(u8::MAX),
                        jpeg,
                    };
                    pdf::encode(w, &[page], plan.dpi).map(|_| rows)
                }
            }?;
            // The sampled page goes out as the rows do, so this is the last moment it
            // exists. Kept on the job rather than filed here because the name belongs to
            // whoever is keeping the scan, and a client that never asked for it to be
            // kept never sees it.
            if let Some((geom, samples)) = raster.thumbnail() {
                let mut small = Vec::new();
                match jpeg::encode(
                    &mut small,
                    &mut Raster::new(io::Cursor::new(samples), geom),
                    THUMB_QUALITY,
                    0,
                ) {
                    Ok(_) => done.job.set_thumb(small),
                    Err(e) => eprintln!(
                        "airsand: {}: the thumbnail did not encode: {e}",
                        done.job.device()
                    ),
                }
            }
            // The frame is not over when the row count says so; it is over when the
            // backend says so. Asking for the rest is what lets a feeder start the
            // next sheet at all — a session left on an unfinished frame answers the
            // next `sane_start` with the page it thinks is still going.
            raster.into_inner().drain()?;
            done.job.count(rows);
            done.ok = true;
            Ok(())
        })
    }

    /// The ticket written to the device, then the scan started.
    fn begin(&self, handle: &Handle) -> Result<Plan, SaneError> {
        let mut notes = Vec::new();
        let presets = job::preset_writes(&self.model, &self.options.sane, &mut notes);
        for note in &notes {
            eprintln!("airsand: {}: options.conf {note}", handle.name());
        }
        // A key of the file that the backend will not take — out of range, not
        // active with this tray, a name from a scanner that has since been renamed —
        // is said and walked past. Upstream ignores the return of the same write,
        // and a scan that happens with the brightness the operator asked for beats
        // a scan that does not happen because one of six keys was wrong. What the
        // client asked for is the opposite case: a refused `mode` is a wrong
        // picture, so those still end the job.
        let from_file: Vec<&str> = presets.iter().map(|(name, _)| name.as_str()).collect();
        for (name, value) in job::setup_writes(&self.model, &self.wanted, &presets) {
            match handle.set(name.as_str(), value) {
                Ok(_) => {}
                Err(e) if from_file.contains(&name.as_str()) => {
                    eprintln!("airsand: {}: options.conf {name} refused: {e}", handle.name());
                }
                Err(e) => return Err(e),
            }
        }
        // Reading the model again is not paranoia: a backend that reloads it on a
        // mode change has moved the maximum scan area under the geometry, and a
        // `PIXEL`-unit backend needs the resolution actually in effect to convert
        // millimetres into pixels.
        let resolution = handle.get("resolution").ok();
        let model = Model::new(self.model.info.clone(), handle.options()?)
            .with_values(
                resolution
                    .clone()
                    .map(|v| vec![("resolution".to_string(), v)])
                    .unwrap_or_default(),
            );
        let dpi = model
            .value("resolution")
            .or_else(|| self.wanted.dpi.map(f64::from))
            .unwrap_or(300.0);
        for (name, value) in job::geometry_writes(&model, &self.wanted, dpi) {
            handle.set(name.as_str(), value)?;
        }
        let params = handle.start_scan()?;
        let geom = geometry(&params, handle.name())?;
        // A lineart frame has no lossless PDF to be made from it: the predictor a page is
        // carried by works on rows of whole samples, and 1 bit is neither. Said here, while
        // refusing is still a status line, rather than after the rows have been pulled and
        // the file has been promised.
        if self.wanted.lossless && geom.format == Format::Mono1 {
            return Err(SaneError::BadValue(format!(
                "{}: a lossless PDF needs a byte per sample; this frame gives one per pixel",
                handle.name()
            )));
        }
        let window = match window(self.wanted.area.as_ref(), dpi, &geom) {
            Window::Whole => None,
            Window::Off(note) => {
                eprintln!("airsand: {}: {note}", handle.name());
                None
            }
            Window::Cut(cut, note) => {
                eprintln!("airsand: {}: {note}", handle.name());
                Some(cut)
            }
        };
        // The curve is chosen by the frame the backend actually agreed to send, not
        // by the colour space the client named: the samples going through the table
        // are what the table was built for. `options.conf`'s two gammas are
        // otherwise one number, and a device that answers a colour request with
        // `GRAY` would get the wrong one.
        let color = matches!(geom.format, Format::Rgb8 | Format::Rgb16);
        let bits = geom.format.bits_per_sample();
        let gamma = Gamma::of(
            if color {
                self.options.color_gamma
            } else {
                self.options.gray_gamma
            },
            bits,
        )
        .map(Arc::new);
        Ok(Plan {
            geom,
            window,
            dpi: u16::try_from(dpi.round().max(0.0) as i64).unwrap_or(0),
            doc: self.doc,
            quality: self.wanted.quality.unwrap_or(JPEG_QUALITY),
            compression: self.wanted.compression.unwrap_or(tiff::Compression::None),
            lossless: self.wanted.lossless,
            thumb: self.wanted.thumb,
            gamma,
            sample: if bits == 16 { 2 } else { 1 },
        })
    }

    /// One page accounted for. On the platen that is the scan, so the device goes
    /// back here rather than at some later purge: somebody who closes the scan dialog
    /// without pressing cancel should not have to unplug the scanner to free it. A
    /// feeder has a next page to be asked for.
    fn count(&self, rows: u32) {
        // A page that came out is the clearest possible evidence the job is alive.
        self.touch();
        let mut state = self.state();
        state.images += 1;
        // A page that encoded but had no rows in it is not a document.
        if rows == 0 {
            state.phase = Phase::Aborted;
            state.reason = "ErrorsDetected";
            state.adf = SANE_STATUS_IO_ERROR;
            return;
        }
        if self.wanted.feeder {
            // A feeder page that came out is a page, not a scan. Upstream returns
            // the job to `pending` on the `EOF` of every feeder page and keeps the
            // session open (`scanjob.cpp:519-522`), because the tray holds whatever
            // comes next and only the client knows when it has stopped asking. The
            // device stays taken with it — which is what the abandonment sweep is for.
            state.phase = Phase::Pending;
            state.reason = "None";
            state.adf = SANE_STATUS_GOOD;
            return;
        }
        state.phase = Phase::Completed;
        state.reason = "JobCompletedSuccessfully";
        state.adf = SANE_STATUS_GOOD;
    }

    /// A start that failed: the reason goes where the next request can answer
    /// with it, and the child is told to stop whatever it is doing.
    fn fail(&self, e: &SaneError) {
        let status = status_of(e);
        {
            let mut state = self.state();
            if status == SANE_STATUS_NO_DOCS && self.wanted.feeder && state.images > 0 {
                // The tray went empty between pages, which after a page is the end of
                // the document rather than a fault: `scanjob.cpp:528-538` calls it a
                // completed job, and a client that polls `JobInfo` and reads
                // `ErrorsDetected` stops trusting the pages it already holds.
                state.phase = Phase::Completed;
                state.reason = "JobCompletedSuccessfully";
            } else {
                state.phase = Phase::Aborted;
                state.reason = reason(e);
            }
            state.adf = status;
            state.detail = e.to_string();
            state.vanished = vanished(e);
            state.transferring = false;
        }
        eprintln!("airsand: {}: {e}", self.device);
        match e {
            // The child is gone: there is nothing to cancel and nothing to close.
            SaneError::Gone(_) => self.release(),
            // An empty tray has nothing in flight to cancel, and the device is of no
            // further use to a job that has just completed.
            _ if status == SANE_STATUS_NO_DOCS => self.release(),
            _ => {
                if let Some(handle) = self.locked() {
                    handle.request_cancel();
                }
            }
        }
    }

    /// What the backend's refusal actually said, empty while nothing has failed. A
    /// status code alone tells a person that the scan did not happen; this tells them
    /// which end to look at.
    pub fn detail(&self) -> String {
        self.state().detail.clone()
    }

    /// Pages delivered so far. The one caller that is not an eSCL client needs it to
    /// know whether the sheet it kept was the whole feeder or the first of many.
    pub fn pages(&self) -> u32 {
        self.state().images
    }

    /// Whether the failure that ended this job said the device is not there. The
    /// server's cue to ask the backend what it has, rather than wait for its own tick.
    pub fn lost(&self) -> bool {
        self.state().vanished
    }

    fn set_thumb(&self, jpeg: Vec<u8>) {
        *self.thumb.lock().unwrap_or_else(|e| e.into_inner()) = Some(jpeg);
    }

    /// The small copy of the page, as JPEG, for whoever is keeping the file. Taken rather
    /// than borrowed because there is one page's worth and one place it goes; a second
    /// read is a second scan's thumbnail, which the next `next_document` overwrote.
    pub fn take_thumb(&self) -> Option<Vec<u8>> {
        self.thumb.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn locked(&self) -> Option<Arc<Handle>> {
        self.handle.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Let the child go, which is what closes the device.
    fn release(&self) {
        *self.handle.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// The page flag, with the promise that a body which never runs gives it back.
///
/// `next_document` raises `transferring` before a response exists, and three things
/// can then keep that response from ever being written: a `HEAD`, which is answered
/// from the headers alone, a socket that dies before the first byte of the head, and
/// a response dropped on the way to a caller. A flag left standing by any of them is
/// a scanner that is busy forever — the client that pressed a button can never ask
/// again, and the sweep cannot help, because the job looks like one in use. So the
/// flag is carried by something that runs on the way out of every one of those paths.
struct Arm {
    job: Option<Arc<Job>>,
}

impl Arm {
    /// Hand the flag over: the body is running, or the failure path has taken the
    /// job's state in hand, and `Arm` must not correct either of them on the way out.
    fn run(&mut self) {
        self.job = None;
    }
}

impl Drop for Arm {
    fn drop(&mut self) {
        let Some(job) = self.job.take() else {
            return;
        };
        let mut state = job.state();
        state.transferring = false;
        if state.phase == Phase::Processing {
            // Nothing was lost. The page is still the one the ticket asked for, and
            // a client that looked with `HEAD` is expected to come back for it.
            state.phase = Phase::Pending;
            state.reason = "JobQueued";
        }
    }
}

/// The bookkeeping that has to happen whether the page went out or not, which is
/// why it is a drop guard rather than a line at the end of the closure.
struct Finished {
    job: Arc<Job>,
    ok: bool,
    handle: Arc<Handle>,
}

impl Drop for Finished {
    fn drop(&mut self) {
        {
            let mut state = self.job.state();
            state.transferring = false;
            if !self.ok && state.phase != Phase::Aborted {
                // Either the socket closed under us or the scan stopped
                // mid-page. The first is the client's business, the second the
                // device's; either way this job has no honest page left.
                state.phase = Phase::Aborted;
                state.reason = "ErrorsDetected";
                state.adf = SANE_STATUS_IO_ERROR;
            }
        }
        if !self.ok {
            self.handle.request_cancel();
        }
        if !self.ok || !self.job.wanted.feeder {
            // A feeder page that came out leaves the child holding the tray: the next
            // `NextDocument` is another `sane_start` on the same session, and closing
            // the device between pages is how a scanner ends up reported busy to the
            // client that is still scanning. Everything else — the last platen page,
            // the page that failed — is the end of the job's use of the device.
            self.job.release();
        }
    }
}

/// The raster's byte source: one child's `sane_read`, wearing the trait the
/// encoders read rows through.
struct Pixels {
    handle: Arc<Handle>,
    /// The page's owner, ticked every time the child answers. It is what tells a
    /// scan that is slow from a page that was abandoned: the sweep reads the last
    /// sign of life, and rows moving are the only sign a running scan gives.
    job: Arc<Job>,
    /// Bytes from the last `sane_read` the raster has not taken yet: a backend
    /// answers in units of its own buffer, and a row is not one of them.
    pending: Vec<u8>,
    eof: bool,
    gamma: Option<Arc<Gamma>>,
    /// Bytes in one sample. Two, because a 16-bit frame that has a read end in the
    /// middle of a pixel has a byte that belongs to the next one, and looking a
    /// half-sample up in the table is a pixel of the wrong brightness.
    sample: usize,
}

impl Pixels {
    fn new(
        handle: Arc<Handle>,
        job: Arc<Job>,
        gamma: Option<Arc<Gamma>>,
        sample: usize,
    ) -> Pixels {
        Pixels {
            handle,
            job,
            pending: Vec::new(),
            eof: false,
            gamma,
            sample,
        }
    }

    /// Read the rest of the frame, which is what ends it.
    ///
    /// An encoder stops when it has the rows the geometry announced; a backend stops
    /// when it has said `EOF`. The bytes between the two are a frame the next
    /// `sane_start` would otherwise find still open, so the difference is drained
    /// rather than assumed to be nothing. It goes through the same reader as the rows:
    /// a few kilobytes of table lookups at the end of a page are not worth a path of
    /// their own, and a path of their own is a status check that can be forgotten.
    fn drain(&mut self) -> io::Result<()> {
        let mut sink = [0u8; 16 * 1024];
        while io::Read::read(self, &mut sink)? > 0 {}
        Ok(())
    }
}

impl io::Read for Pixels {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if !self.pending.is_empty() {
                let mut n = buf.len().min(self.pending.len());
                if self.sample == 2 {
                    n -= n % 2;
                }
                if n > 0 {
                    match (&self.gamma, self.sample) {
                        // The table is applied as the bytes leave, so `pending`
                        // stays what the backend sent and a sample split across two
                        // reads is still one sample.
                        (None, _) => buf[..n].copy_from_slice(&self.pending[..n]),
                        (Some(g), 1) => {
                            for (out, taken) in buf[..n].iter_mut().zip(&self.pending[..n]) {
                                *out = g.table[*taken as usize] as u8;
                            }
                        }
                        (Some(g), _) => {
                            for (out, taken) in buf[..n]
                                .chunks_exact_mut(2)
                                .zip(self.pending[..n].chunks_exact(2))
                            {
                                let v = u16::from_be_bytes([taken[0], taken[1]]);
                                out.copy_from_slice(&g.table[v as usize].to_be_bytes());
                            }
                        }
                    }
                    self.pending.drain(..n);
                    return Ok(n);
                }
            }
            if self.eof {
                return Ok(0);
            }
            let (data, status) = self.handle.read(READ_CHUNKS).map_err(|e| {
                io::Error::other(format!("{}: {e}", self.handle.name()))
            })?;
            if !matches!(status, SANE_STATUS_GOOD | SANE_STATUS_EOF) {
                return Err(io::Error::other(format!(
                    "{}: {}",
                    self.handle.name(),
                    // The status arrived as a number over the socket, and this is
                    // the table's own name for it: asking the backend to word its
                    // own status would mean loading the backend here.
                    airsane_sane::sys::status_str(status)
                )));
            }
            // `GOOD` with no bytes is a backend that has nothing yet, not the end
            // of the page; asking again is the whole difference between a slow
            // lamp and a truncated scan. It is not a sign of life, which is why the
            // clock is not moved by it.
            self.eof = status == SANE_STATUS_EOF;
            if !data.is_empty() {
                self.job.touch();
            }
            self.pending.extend_from_slice(&data);
        }
    }
}

/// What to do with a frame that is not the box the ticket named.
#[derive(Debug)]
enum Window {
    /// Nothing to take off: no offset was asked for, or the device drew what it was told.
    Whole,
    /// The window inside the frame — samples, rows, across and down — with the sentence for
    /// the log.
    Cut((u32, u32, u32, u32), String),
    /// A frame that is neither reading. The page goes out as it came and the log says so,
    /// because cutting on a guess is how a scan loses the part somebody wanted.
    Off(String),
}

/// The window to cut a frame down to, decided from its size alone.
///
/// epsonscan2 takes `tl-x`/`tl-y`, answers `sane_get_parameters` with a frame whose far edge
/// is the one it was given and whose near edge is zero: an 80 × 40 mm box at 10 / 5 mm comes
/// back as 90 × 45 mm of glass. The two readings of one ticket are then two different sizes —
/// `left + width` for the origin, `width` for the offset — so which one arrived is a fact about
/// the frame rather than a hope, and the answer is a crop of the margin off the leading edge.
/// A frame that is neither of the two is reported rather than cut: it is a device doing
/// something nobody here has evidence about, and a wrong crop loses picture.
///
/// The tolerance is the backend's snapping rather than the ticket's: a frame is rounded to a
/// block, and one per cent of the page, never less than eight pixels, is a millimetre at 300.
fn window(asked: Option<&job::Area>, dpi: f64, geom: &Geometry) -> Window {
    let Some(asked) = asked else {
        return Window::Whole;
    };
    let px = |mm: f64| (mm * dpi / 25.4).round().max(0.0) as u32;
    let (left, top) = (px(asked.left), px(asked.top));
    let (wide, tall) = (px(asked.width), px(asked.height));
    if left == 0 && top == 0 {
        return Window::Whole;
    }
    let near = |got: u32, want: u32| got.abs_diff(want) <= 8.max(want / 100);
    let says = |what: &str, got: u32| {
        format!(
            "asked {}x{} mm at {}+{} mm, the device drew {got} {what}; scanned as it came",
            whole(asked.width),
            whole(asked.height),
            whole(asked.left),
            whole(asked.top),
        )
    };
    // `(skip, keep, cut)`: which axis is being moved, and by how far. An offset of a few
    // pixels fits both readings, so the frame decides rather than the order of the tests:
    // reading it as the offset the client wanted must not cut picture that is wanted.
    let across = |want: u32| geom.width.abs_diff(want);
    let kept_across = near(geom.width, wide);
    let columns = if left > 0 && near(geom.width, left + wide)
        && (!kept_across || across(left + wide) <= across(wide))
    {
        (left, wide, true)
    } else if kept_across {
        (0, geom.width, false)
    } else {
        return Window::Off(says("px across", geom.width));
    };
    let rows = match geom.height {
        // A frame that will not say how tall it is is taken at the ticket's word, which is
        // what the client asked for either way.
        None => (top, tall, top > 0),
        Some(said) => {
            let down = |want: u32| said.abs_diff(want);
            let kept_down = near(said, tall);
            if top > 0 && near(said, top + tall) && (!kept_down || down(top + tall) <= down(tall))
            {
                (top, tall, true)
            } else if kept_down {
                (0, said, false)
            } else {
                return Window::Off(says("rows", said));
            }
        }
    };
    if !columns.2 && !rows.2 {
        return Window::Whole;
    }
    Window::Cut(
        (columns.0, rows.0, columns.1, rows.1),
        format!(
            "the frame came from the glass origin, not the offset the ticket asked for: \
             {}x{} cut to {}x{}",
            geom.width,
            geom.height.unwrap_or(top + tall),
            columns.1,
            rows.1
        ),
    )
}

/// Millimetres as whole ones, because that is how a ticket says them and how the log reads.
fn whole(mm: f64) -> u32 {
    mm.round() as u32
}

/// The frame a backend says it will send, as the geometry the encoders want.
///
/// A planar `RED`/`GREEN`/`BLUE` frame has one channel but is not grey, and no
/// backend this daemon has met sends one; refusing it costs less than carrying an
/// interleaving path nobody exercises.
fn geometry(params: &SANE_Parameters, device: &str) -> Result<Geometry, SaneError> {
    let frame = Frame::from_raw(params.format);
    let depth = params.depth;
    let format = match (frame.is_gray(), frame.is_rgb(), depth) {
        (true, false, 1) => Format::Mono1,
        (true, false, 8) => Format::Gray8,
        (true, false, 16) => Format::Gray16,
        (false, true, 8) => Format::Rgb8,
        (false, true, 16) => Format::Rgb16,
        _ => {
            return Err(SaneError::BadValue(format!(
                "{device}: nothing to encode in a {} frame at {depth} bits",
                frame.text()
            )))
        }
    };
    Ok(Geometry::new(
        params.pixels_per_line.max(0) as u32,
        params.lines,
        format,
        params.bytes_per_line,
    ))
}

/// One device that somebody is opening, which gives the right back when they stop.
struct Opening<'a> {
    jobs: &'a Jobs,
    device: String,
}

impl Drop for Opening<'_> {
    fn drop(&mut self) {
        let mut opening = self.jobs.opening.lock().unwrap_or_else(|e| e.into_inner());
        opening.retain(|d| d != &self.device);
    }
}

/// Every job the daemon has alive, which is also the answer to "is this scanner
/// busy".
pub struct Jobs {
    inner: Mutex<Vec<Arc<Job>>>,
    /// The devices someone is opening right now, which is a job that does not exist
    /// yet and so cannot be in `inner`.
    opening: Mutex<Vec<String>>,
    /// The program the children are made from, where a caller has to name one.
    /// `None` is the daemon's own executable, which is what it always runs.
    program: Option<std::path::PathBuf>,
    /// How long a job that nobody came back for keeps its device.
    timeout: Duration,
}

impl Default for Jobs {
    fn default() -> Jobs {
        Jobs::new(JOB_TIMEOUT)
    }
}

impl Jobs {
    pub fn new(timeout: Duration) -> Jobs {
        Jobs {
            inner: Mutex::new(Vec::new()),
            opening: Mutex::new(Vec::new()),
            program: None,
            timeout,
        }
    }

    /// Jobs whose children come from `program`. Only a test has a reason to say
    /// which binary it wants.
    pub fn with_program(program: std::path::PathBuf, timeout: Duration) -> Jobs {
        Jobs {
            program: Some(program),
            ..Jobs::new(timeout)
        }
    }

    /// Let go of every job that has not handed out a page in `timeout`.
    ///
    /// A phone that takes a ticket and then sleeps owns that scanner until the
    /// daemon is restarted, which is the failure that makes a house's scanner
    /// appear to die on its own. Cancelling each one is what closes its child —
    /// done after the list is released, because closing a child waits on a backend
    /// that may be the very thing that is stuck, and this lock is on every request.
    ///
    /// A page in flight is not exempt. It is instead the reason the clock is moved
    /// by the rows themselves: a scan that is 40 seconds into a 1200 dpi sheet has
    /// touched the job within the last second, and a page whose socket died, whose
    /// backend stopped answering, or whose response was never written at all goes
    /// quiet and is taken away. The old exemption for the in-flight flag was a
    /// permanent lock waiting for anyone who found a path that left it standing.
    pub fn sweep(&self) -> usize {
        let mut gone = Vec::new();
        {
            let mut jobs = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            jobs.retain(|j| {
                if j.idle() <= self.timeout {
                    return true;
                }
                gone.push(Arc::clone(j));
                false
            });
        }
        for job in &gone {
            job.cancel();
        }
        gone.len()
    }

    /// Accept a ticket, or refuse it because the scanner is already spoken for.
    ///
    /// The check is ours rather than the backend's because a second `sane_open`
    /// on one device is a different answer per backend — some say `DEVICE_BUSY`,
    /// some succeed, and then two clients read halves of each other's page.
    ///
    /// Opening is not done under the list's lock. It has to be allowed to take a
    /// few seconds — the child of the page before is still handing the interface
    /// back, and that is a device nobody is scanning — and this lock is on every
    /// request the daemon answers, including the `ScannerStatus` a browser polls
    /// while a person waits. What keeps two clients from both opening is the claim
    /// in `opening`, which says the same thing the list would and does not have to
    /// wait for a job that does not exist yet.
    pub fn take(
        &self,
        scanner: &Scanner,
        settings: Settings,
        accept: Option<&str>,
    ) -> Result<Arc<Job>, Start> {
        self.sweep();
        let device = scanner.device_name();
        if self.held(device) {
            return Err(Start::Locked);
        }
        let opening = self.claim(device).ok_or(Start::Locked)?;
        let job = Job::create(scanner, settings, accept, self.program.as_deref());
        drop(opening);
        let job = job?;
        let mut jobs = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if jobs.iter().any(|j| j.device == device && !j.is_finished()) {
            // Someone got their ticket through while this one was opening. The
            // device is theirs; this job has held it for no reason and says so.
            drop(jobs);
            job.cancel();
            return Err(Start::Locked);
        }
        jobs.push(Arc::clone(&job));
        Ok(job)
    }

    /// Whether a device has a job that is not finished.
    fn held(&self, device: &str) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|j| j.device == device && !j.is_finished())
    }

    /// Take the right to open one device, which is `None` when somebody else is
    /// already opening it. The returned guard gives it back on every exit path,
    /// including a panic in the open: a claim left standing by a panic is a device
    /// nothing can ever take again.
    fn claim(&self, device: &str) -> Option<Opening<'_>> {
        let mut opening = self.opening.lock().unwrap_or_else(|e| e.into_inner());
        if opening.iter().any(|d| d == device) {
            return None;
        }
        opening.push(device.to_string());
        Some(Opening {
            jobs: self,
            device: device.to_string(),
        })
    }

    pub fn find(&self, id: &str) -> Option<Arc<Job>> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|j| j.id == id)
            .cloned()
    }

    /// Drop one job, which closes its child.
    pub fn remove(&self, id: &str) -> bool {
        let mut jobs = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let before = jobs.len();
        jobs.retain(|j| j.id != id);
        jobs.len() != before
    }

    /// The jobs one scanner reports, for `scan:Jobs`.
    pub fn status(&self, device: &str, path: &str) -> Vec<JobInfo> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|j| j.device == device)
            .map(|j| j.info(path))
            .collect()
    }

    /// `Scanner::Private::statusString`: the device is open, so the scanner is
    /// working, whether or not a page is moving right now.
    pub fn state(&self, device: &str) -> &'static str {
        self.sweep();
        if self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|j| j.device == device && !j.is_finished())
        {
            "Processing"
        } else {
            "Idle"
        }
    }

    /// The page's Stop button: let the device go now instead of at the timeout, and
    /// say how many scans were let go. A finished job stays where it is — its page is
    /// somebody's file, and forgetting it would take a document nobody asked for.
    pub fn stop(&self, device: &str) -> usize {
        let mut jobs = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut stopped = 0;
        jobs.retain(|j| {
            if j.device != device || j.is_finished() {
                return true;
            }
            j.cancel();
            stopped += 1;
            false
        });
        stopped
    }

    /// Forget every job of one scanner, cancelling the ones still alive.
    pub fn purge(&self, device: &str) -> usize {
        let mut jobs = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut gone = 0;
        jobs.retain(|j| {
            if j.device != device {
                return true;
            }
            if !j.is_finished() {
                j.cancel();
            }
            gone += 1;
            false
        });
        gone
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Whether a failure is the "somebody else has it" one.
fn busy(e: &SaneError) -> bool {
    status_of(e) == SANE_STATUS_DEVICE_BUSY
}

/// Whether an open failure means the device is not there any more, as opposed to
/// busy, empty, or merely slow.
///
/// Narrower than the `is_gone()` the frame path uses, on purpose: that one counts
/// `NO_DOCS`, and an empty feeder is a device that is plugged in and working.
/// Quarantining its name would withdraw a scanner over a sheet of paper.
fn vanished(e: &SaneError) -> bool {
    match e {
        SaneError::Sane { status, .. } => {
            // `INVAL` is what a name the backend no longer knows looks like, and
            // `IO_ERROR` is what this box's `epsonscan2` answers with once the device
            // behind the name has been unplugged.
            matches!(
                *status,
                SANE_STATUS_IO_ERROR | SANE_STATUS_NO_MEM | SANE_STATUS_INVAL
            )
        }
        // The process that held the device is gone: the other way a replug arrives,
        // when the child dies with the interface under it.
        SaneError::Gone(_) => true,
        // Busy, stuck inside the backend, no library, a bad value — none of them say
        // the cable moved, and re-detecting fixes none of them.
        _ => false,
    }
}

fn status_of(e: &SaneError) -> SANE_Status {
    match e {
        SaneError::Sane { status, .. } => *status,
        // Everything else — a dead child, a socket, a name the backend will not
        // parse — is a device that is not answering, which to a client is an I/O
        // error.
        _ => SANE_STATUS_IO_ERROR,
    }
}

/// The reason a status document reports for a failure, in upstream's words.
fn reason(e: &SaneError) -> &'static str {
    match status_of(e) {
        SANE_STATUS_NO_DOCS => "DocumentPermissionError",
        SANE_STATUS_DEVICE_BUSY => "ResourcesAreNotReady",
        SANE_STATUS_UNSUPPORTED => "UnsupportedDocumentFormat",
        SANE_STATUS_JAMMED | SANE_STATUS_COVER_OPEN => "ErrorsDetected",
        _ => "ErrorsDetected",
    }
}

/// Upstream's answer to a job that cannot hand out a page, keyed by the status its
/// last frame ended with.
fn refused(status: SANE_Status) -> Refused {
    match status {
        SANE_STATUS_NO_DOCS | SANE_STATUS_EOF => Refused::Gone,
        SANE_STATUS_JAMMED | SANE_STATUS_COVER_OPEN | SANE_STATUS_DEVICE_BUSY => Refused::Conflict,
        _ => Refused::Fault,
    }
}

/// What a job that has already ended says to one more request for a page.
///
/// A jam and an open cover are the device asking to be attended to, and a client
/// that clears it can ask again; everything else a finished job has to say — the
/// lamp that went out mid-page, the page nobody cancelled but nobody will get
/// either — is that there is nothing left, which is what 404 is for. Upstream
/// answers its `isFinished()` jobs the same way, and 503 forever is how a phone
/// ends up polling a dead job until the user gives up.
fn ended(status: SANE_Status) -> Refused {
    match status {
        SANE_STATUS_JAMMED | SANE_STATUS_COVER_OPEN | SANE_STATUS_DEVICE_BUSY => Refused::Conflict,
        _ => Refused::Gone,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use airsane_sane::sys::{SANE_FRAME_GRAY, SANE_FRAME_RGB, SANE_STATUS_CANCELLED};

    fn params(format: SANE_Status, depth: i32) -> SANE_Parameters {
        SANE_Parameters {
            format,
            last_frame: 1,
            bytes_per_line: 1700 * depth / 8,
            pixels_per_line: 1700,
            lines: 2200,
            depth,
        }
    }

    /// The three modes of the L3210 as `scanimage -T` reports them: grey 8, RGB 8,
    /// and a lineart frame that is one bit of grey.
    #[test]
    fn a_backend_frame_becomes_the_geometry_the_encoders_want() {
        let g = geometry(&params(SANE_FRAME_GRAY, 8), "stub:flat").unwrap();
        assert_eq!((g.width, g.height, g.format), (1700, Some(2200), Format::Gray8));
        // Lineart is 213 bytes across 1700 pixels, which the geometry keeps as the
        // stride while the row width stays 1700.
        let mono = params(SANE_FRAME_GRAY, 1);
        let g = geometry(&mono, "stub:flat").unwrap();
        assert_eq!(g.format, Format::Mono1);
        assert_eq!(g.stride, 213);
        let g = geometry(&params(SANE_FRAME_RGB, 8), "stub:flat").unwrap();
        assert_eq!((g.format, g.row_bytes()), (Format::Rgb8, 5100));
    }

    /// A height of `-1` is a backend that will not say: the encoders buffer, and a
    /// stride that lies is widened rather than trusted.
    #[test]
    fn an_unsaid_height_and_a_short_stride_survive_the_conversion() {
        let mut p = params(SANE_FRAME_GRAY, 16);
        p.lines = -1;
        p.bytes_per_line = 100;
        let g = geometry(&p, "stub:flat").unwrap();
        assert_eq!(g.height, None, "a negative line count is not a height");
        assert_eq!(g.format, Format::Gray16);
        assert_eq!(g.stride, 3400, "1700 px at 16 bits cannot fit in 100 bytes");
    }

    #[test]
    fn a_frame_with_no_encoder_is_refused_by_name() {
        // Planar red: one channel, but not grey, and nothing interleaves it here.
        let e = geometry(&params(2, 8), "stub:flat").unwrap_err();
        assert!(e.to_string().contains("red frame"), "{e}");
        assert!(e.to_string().contains("stub:flat"), "{e}");
    }

    /// A frame as the backend announces it: pixels across, rows down, no padding.
    fn frame(width: u32, rows: i32) -> Geometry {
        Geometry::new(width, rows, Format::Gray8, width as i32)
    }

    /// The 80 × 40 mm box at 10 / 5 mm that the L3210 was given at 300 dpi.
    fn box_at_corner() -> job::Area {
        job::Area { left: 10.0, top: 5.0, width: 80.0, height: 40.0 }
    }

    /// The measurement #71 is about: 1063 × 532 px is 90 × 45 mm, so the far corners arrived
    /// and the near edge came from the glass. The margin goes back off in pixels.
    #[test]
    fn a_frame_measured_from_the_glass_origin_is_cut_back_to_the_offset() {
        let got = window(Some(&box_at_corner()), 300.0, &frame(1063, 532));
        let Window::Cut((left, top, width, height), note) = &got else {
            panic!("the offset is the whole point of the ticket, not {got:?}");
        };
        assert_eq!((*left, *top, *width, *height), (118, 59, 945, 472));
        assert!(note.contains("glass origin"), "{note}");
        assert!(note.contains("1063x532 cut to 945x472"), "{note}");
    }

    /// A device that keeps its promise needs no crop, and the tell is the size: 945 × 472 px
    /// is 80 × 40 mm at the same dpi, not 90 × 45.
    #[test]
    fn a_device_that_honoured_the_offset_is_left_alone() {
        let got = window(Some(&box_at_corner()), 300.0, &frame(945, 472));
        assert!(matches!(got, Window::Whole), "{got:?}");
    }

    /// Neither reading is a page nobody has evidence about. Saying so beats guessing, because
    /// the wrong crop loses picture and the log line is what makes it a filed bug.
    #[test]
    fn a_frame_that_is_neither_reading_is_said_rather_than_cut() {
        let got = window(Some(&box_at_corner()), 300.0, &frame(1700, 2200));
        let Window::Off(note) = &got else {
            panic!("1700 px across is neither 945 nor 1063, not {got:?}");
        };
        assert!(note.contains("asked 80x40 mm at 10+5 mm"), "{note}");
        assert!(note.contains("drew 1700 px across"), "{note}");
        assert!(note.contains("scanned as it came"), "{note}");
    }

    /// The two readings of one ticket overlap while the offset is under a millimetre, and then
    /// the frame's own size decides which one arrived: eating wanted picture to trim a margin
    /// nobody can see is the worse of the two mistakes.
    #[test]
    fn a_frame_that_could_be_either_reading_is_the_nearer_one() {
        let sliver = job::Area { left: 0.7, top: 0.0, width: 80.0, height: 40.0 };
        // 0.7 mm is 8 px at 300 dpi, which is inside the band on both sides of it.
        assert!(
            matches!(window(Some(&sliver), 300.0, &frame(945, 472)), Window::Whole),
            "945 px is the width the ticket asked for, so the offset was kept"
        );
        let got = window(Some(&sliver), 300.0, &frame(953, 472));
        let Window::Cut((left, ..), _) = &got else {
            panic!("953 px is 945 of page plus the 8 px of margin, not {got:?}");
        };
        assert_eq!(*left, 8);
    }

    /// One axis is enough: a frame that was measured across from the glass but told honestly
    /// down keeps every row and loses the leading margin.
    #[test]
    fn a_frame_that_moved_only_across_loses_only_columns() {
        let got = window(Some(&box_at_corner()), 300.0, &frame(1063, 472));
        let Window::Cut((left, top, width, height), note) = &got else {
            panic!("the columns still came from the corner, not {got:?}");
        };
        assert_eq!((*left, *top, *width, *height), (118, 0, 945, 472));
        assert!(note.contains("1063x472 cut to 945x472"), "{note}");
    }

    /// A backend that will not say its height until the frame ends is read at the ticket's
    /// word, and the logged row count is the one the crop asks for.
    #[test]
    fn an_unsaid_height_is_cut_at_the_ticket() {
        let got = window(Some(&box_at_corner()), 300.0, &frame(1063, -1));
        let Window::Cut((left, top, width, height), note) = &got else {
            panic!("a frame that will not say is not a frame to trust, not {got:?}");
        };
        assert_eq!((*left, *top, *width, *height), (118, 59, 945, 472));
        assert!(note.contains("1063x531 cut to 945x472"), "{note}");
    }

    /// No box, or a box that starts at the corner: there is nothing to take off either way.
    #[test]
    fn a_ticket_that_asked_for_no_offset_is_the_whole_frame() {
        assert!(matches!(window(None, 300.0, &frame(1063, 532)), Window::Whole));
        let at_the_corner = job::Area { left: 0.0, top: 0.0, width: 80.0, height: 40.0 };
        assert!(matches!(window(Some(&at_the_corner), 300.0, &frame(1063, 532)), Window::Whole));
    }

    #[test]
    fn the_format_a_client_gets_is_the_format_it_asked_for() {
        let settings = |f: Option<&str>| Settings {
            format: f.map(str::to_string),
            ..Default::default()
        };
        assert_eq!(Doc::wanted(&settings(None), None).unwrap(), Doc::Jpeg);
        assert_eq!(Doc::wanted(&settings(Some("JPEG")), None).unwrap(), Doc::Jpeg);
        assert_eq!(
            Doc::wanted(&settings(Some("application/pdf")), None).unwrap(),
            Doc::Pdf
        );
        // The Mopria spelling of the same field, and the header when the ticket
        // says nothing.
        assert_eq!(
            Doc::wanted(&settings(Some("image/png")), None).unwrap(),
            Doc::Png
        );
        assert_eq!(
            Doc::wanted(&settings(None), Some("image/png;q=1, image/jpeg")).unwrap(),
            Doc::Png
        );
        assert_eq!(
            Doc::wanted(&settings(None), Some("*/*")).unwrap(),
            Doc::Jpeg,
            "a client with no opinion still gets the default"
        );
        assert_eq!(
            Doc::wanted(&settings(Some("image/tiff")), None).unwrap(),
            Doc::Tiff,
            "#55: the format a person asks for when a JPEG pass is one too many"
        );
        assert_eq!(
            Doc::wanted(&settings(None), Some("image/tiff")).unwrap(),
            Doc::Tiff
        );
        assert!(Doc::wanted(&settings(Some("image/heif")), None).is_err());
        assert!(Doc::wanted(&settings(None), Some("image/heif")).is_err());
    }

    #[test]
    fn a_mime_type_and_a_short_name_encode_the_same_way() {
        assert_eq!(Doc::Jpeg.mime(), "image/jpeg");
        assert_eq!(Doc::Png.mime(), "image/png");
        assert_eq!(Doc::Pdf.mime(), "application/pdf");
        assert_eq!(Doc::Tiff.mime(), "image/tiff");
    }

    /// The status codes are the ones the C++ daemon answers with, because that is
    /// what the clients in the field were written against.
    #[test]
    fn the_answers_match_upstream() {
        assert_eq!(Start::Locked.status(), 423);
        assert_eq!(Start::Unsupported("heif".into()).status(), 400);
        assert_eq!(Refused::Gone.status(), 404);
        assert_eq!(Refused::Conflict.status(), 409);
        assert_eq!(Refused::Unavailable.status(), 503);
        assert_eq!(Refused::Fault.status(), 503);
        assert!(matches!(refused(SANE_STATUS_NO_DOCS), Refused::Gone));
        assert!(matches!(refused(SANE_STATUS_JAMMED), Refused::Conflict));
        // An I/O error at the start is the device refusing, not a page still coming.
        assert!(matches!(refused(SANE_STATUS_IO_ERROR), Refused::Fault));
        // Once the job is over, the lost device is not a reason to keep asking.
        assert!(matches!(ended(SANE_STATUS_IO_ERROR), Refused::Gone));
        assert!(matches!(ended(SANE_STATUS_CANCELLED), Refused::Gone));
        assert!(matches!(ended(SANE_STATUS_JAMMED), Refused::Conflict));
        assert!(matches!(ended(SANE_STATUS_COVER_OPEN), Refused::Conflict));
    }

    #[test]
    fn a_failure_is_reported_in_upstream_words() {
        let taken = SaneError::from_status(SANE_STATUS_DEVICE_BUSY);
        assert!(busy(&taken));
        assert_eq!(reason(&taken), "ResourcesAreNotReady");
        let empty = SaneError::from_status(SANE_STATUS_NO_DOCS);
        assert_eq!(reason(&empty), "DocumentPermissionError");
        // A child that died is not a busy device: it is a scanner that went away,
        // and the answer has to be the one that makes the client retry.
        assert!(!busy(&SaneError::Gone(String::new())));
        assert_eq!(reason(&SaneError::Gone(String::new())), "ErrorsDetected");
        // The reason travels with the failure and changes nothing about how it is
        // classified: a child that died of a signal is as gone as one that vanished.
        let crashed = SaneError::Gone("pid 26831 died of signal 11".into());
        assert!(!busy(&crashed));
        assert_eq!(reason(&crashed), "ErrorsDetected");
        assert!(vanished(&crashed));
    }

    /// The shipped `options.conf` runs both gammas at 0.555555 to undo the curve the
    /// client applies on its own side, so the table has to be the one C++ builds:
    /// ends fixed, monotonic, and no table at all for the identity.
    #[test]
    fn the_gamma_table_is_upstream_s() {
        assert!(Gamma::of(1.0, 8).is_none(), "1.0 is no curve");
        assert!(Gamma::of(0.555555, 1).is_none(), "a lineart frame has no samples to bend");

        let g = Gamma::of(0.555555, 8).expect("a curve at 0.55");
        assert_eq!(g.table.len(), 256);
        assert_eq!(g.table[0], 0);
        assert_eq!(g.table[255], 255);
        // pow(x, 0.55) lifts the midtones, and it lifts them by the numbers the
        // C++ daemon writes into the same table.
        assert_eq!(g.table[128], 174);
        assert_eq!(g.table[64], 118);
        assert!(g.table.windows(2).all(|w| w[0] <= w[1]), "not monotonic");

        let g = Gamma::of(0.5, 16).expect("a 16-bit curve");
        assert_eq!(g.table.len(), 1 << 16);
        assert_eq!(g.table[0], 0);
        assert_eq!(g.table[65535], 65535);
        assert_eq!(g.table[16384], 32768, "sqrt of a quarter is a half");
    }
}
