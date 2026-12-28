//! The scans the daemon keeps, and the names it keeps them under.
//!
//! eSCL has no history: a job dies with its ticket, and the document goes with it.
//! The front end's Files page, and the retirement of scanservjs that came with it,
//! both need the file to still be there tomorrow — so the spool is deliberately
//! *not* part of the job. A job holds a device; a spool entry holds a path. Nothing
//! here knows which job made it.
//!
//! Two rules come from that separation.
//!
//! Naming is the front end's, not ours: `scan_2026-12-27 00.51.30.jpg`, the local
//! time the scan finished, because a person looking for yesterday's letter looks for
//! it by the clock they were standing next to. The time in the JSON answer is UTC
//! with a `Z`, which is also upstream's, and the browser turns that one back into
//! local — so the two are the same moment written twice, and only the first needs
//! the box's zone file.
//!
//! Writing is ours. A file is written to `.<name>.part` and renamed onto its name,
//! so a scan that died halfway — unplugged, cancelled, out of space — leaves nothing
//! for the Files page to offer as a zero-byte picture. What survives in that shape is
//! the crash this daemon is supposed to survive, and the next `sweep` takes it away.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use airsane_encode::raster::Geometry;
use airsane_log::logln;
use serde_json::{Map, Value as Json};

/// What the kept preview page starts with, and how long that header is: the magic, then the
/// width, the height, the format tag and the dpi, all little-endian. Read by nothing but this
/// daemon, which is why it is nineteen bytes rather than a TIFF.
const RAW_MAGIC: &[u8; 8] = b"AIRSRAW1";
const RAW_HEADER: usize = 19;

/// What a spool holds before it runs out of room. `0` is no limit.
#[derive(Debug, Clone, Copy)]
pub struct Keep {
    pub max_bytes: u64,
    pub max_age: Duration,
}

impl Default for Keep {
    fn default() -> Keep {
        // Half a gigabyte, on a box with 6.6 GB of root and 931 MB of RAM, and a
        // month: enough that nothing a house scans is gone before somebody comes back
        // for it, small enough that the daemon is never the reason a print job cannot
        // spool.
        Keep {
            max_bytes: 512 * 1024 * 1024,
            max_age: Duration::from_secs(30 * 24 * 3600),
        }
    }
}

/// How long a half-written scan sits before a sweep takes it. A `.part` has no writer the moment
/// its `Staged` goes, so an hour is only how long the disk waits for a rule the memory already
/// applied.
const STALE_WRITE: Duration = Duration::from_secs(3600);
/// The same for the pages of a batch nobody finished — the shape a dialog closed with 取消 leaves
/// behind, and the shape a restart leaves behind for a batch the daemon no longer remembers.
/// Three times the 600 s the job list gives a run (`scan::BATCH_TIMEOUT`), so the disk is never
/// stricter than the owner that is supposed to release it first: a person who spends half an hour
/// between two sheets of a collate run has a directory to come back to.
const STALE_BATCH: Duration = Duration::from_secs(1800);

/// The directory, with the two that hang off it.
///
/// `out` holds what a person keeps, `thumbs` the small picture the Files page asks
/// for per row, and `preview` the one picture the crop box draws. The last two are
/// caches, which is why deleting a file deletes its thumbnail and why neither is
/// ever listed.
pub struct Spool {
    out: PathBuf,
    thumbs: PathBuf,
    preview: PathBuf,
    keep: Keep,
}

impl Spool {
    /// Create the tree if it is not there.
    pub fn open(root: impl Into<PathBuf>, keep: Keep) -> io::Result<Spool> {
        let out = root.into();
        let spool = Spool {
            thumbs: out.join("thumbnails"),
            preview: out.join("preview"),
            out,
            keep,
        };
        for dir in [&spool.out, &spool.thumbs, &spool.preview] {
            fs::create_dir_all(dir)?;
        }
        Ok(spool)
    }

    pub fn out(&self) -> &Path {
        &self.out
    }

    /// The listed files, newest first — the order the front end's table expects and
    /// the order a person reads it in.
    pub fn list(&self) -> Vec<Entry> {
        let mut entries = self.files();
        entries.sort_by(|a, b| b.modified.cmp(&a.modified));
        entries
    }

    /// How much is kept: files and bytes. One `read_dir` and one `stat` per file, which is the
    /// walk `list` and the sweep already make — the status page asks for the total, not for the
    /// rows, so it should not have to pay for a sorted list to get one.
    pub fn usage(&self) -> (usize, u64) {
        let entries = self.files();
        let bytes = entries.iter().map(|entry| entry.size).sum();
        (entries.len(), bytes)
    }

    /// What this spool was told to hold, so the page can print the number the sweep works to.
    /// Not `keep`, which is the verb.
    pub fn retention(&self) -> Keep {
        self.keep
    }

    /// One file, by the name the front end puts in the path.
    pub fn find(&self, name: &str) -> Option<Entry> {
        if !safe(name) {
            return None;
        }
        Entry::at(self.out.join(name))
    }

    pub fn thumb(&self, name: &str) -> Option<PathBuf> {
        if !safe(name) {
            return None;
        }
        let path = self.thumbs.join(name);
        path.is_file().then_some(path)
    }

    /// Where the thumbnail for `name` is written. Separate from `thumb` because the
    /// caller needs the path before the bytes exist.
    pub fn thumb_for(&self, name: &str) -> Option<PathBuf> {
        safe(name).then(|| self.thumbs.join(name))
    }

    /// File the small copy of a scan under the name the scan got. Written to a `.part`
    /// and renamed, like every file here: a thumbnail that died halfway would otherwise
    /// be the broken image the Files page shows, and no sweep clears it — retention only
    /// drops a thumbnail whose scan has gone.
    pub fn save_thumb(&self, name: &str, jpeg: &[u8]) -> io::Result<()> {
        let dest = self.thumb_for(name).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{name} is not a name this spool takes"),
            )
        })?;
        let temp = self.thumbs.join(format!(".{name}.part"));
        let written = fs::write(&temp, jpeg).and_then(|()| fs::rename(&temp, &dest));
        if written.is_err() {
            let _ = fs::remove_file(&temp);
        }
        written
    }

    /// The picture the crop box draws. One per daemon, not one per scan: the front
    /// end reads `api/v1/preview` with no argument, so there is nothing to key on.
    pub fn preview(&self) -> PathBuf {
        self.preview.join("preview.jpg")
    }

    /// The picture shown when nothing has been previewed. Upstream keeps it in the same
    /// directory for the same reason (`api.js:112`), and nothing here writes it: retention
    /// sweeps the listed files, not the caches, so an installed placeholder survives.
    pub fn default_preview(&self) -> PathBuf {
        self.preview.join("default.jpg")
    }

    pub fn has_preview(&self) -> bool {
        self.preview().is_file()
    }

    /// Whether there was a preview to remove.
    pub fn drop_preview(&self) -> bool {
        let gone = match fs::remove_file(self.preview()) {
            Ok(_) => true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => {
                logln!("preview: {e}");
                false
            }
        };
        // Both caches of it go with it: a kept page with no picture would be re-rendered onto
        // the next preview's name, and a key for a page that is gone says nothing.
        let _ = fs::remove_file(self.preview_raw());
        let _ = fs::remove_file(self.preview_key());
        gone
    }

    /// The preview, deleted, as the `FileInfo` `DELETE /api/v1/preview` answers with.
    /// `None` is the honest answer to a delete of a file that was never scanned.
    pub fn take_preview(&self) -> Option<Entry> {
        let entry = Entry::at(self.preview())?.with_deleted(true);
        if let Err(e) = fs::remove_file(&entry.path) {
            logln!("preview: {e}");
            return None;
        }
        let _ = fs::remove_file(self.preview_raw());
        let _ = fs::remove_file(self.preview_key());
        Some(entry)
    }

    pub fn preview_dir(&self) -> &Path {
        &self.preview
    }

    /// The preview's page as it arrived, every sample, ahead of any filter. Kept beside the
    /// picture rather than instead of it because the picture is what the crop box asks for and
    /// this is what makes a filter change cheap: nothing here can read a JPEG back, so the
    /// pixels have to be held while they are here or the lamp has to be lit again.
    pub fn preview_raw(&self) -> PathBuf {
        self.preview.join("preview.raw")
    }

    /// Which filter list the picture on disk was rendered with. The page polls the preview
    /// once a second while a scan runs, so the render has to be skipped when nothing changed,
    /// and a name written next to the file is the only way to know across a restart.
    pub fn preview_key(&self) -> PathBuf {
        self.preview.join("preview.key")
    }

    /// The kept page, or `None` for a file that is not one this daemon wrote. Called for every
    /// `GET /api/v1/preview`, so a truncated or foreign file says nothing further: the picture
    /// already on disk is a better answer than an error the page turns into a notification.
    pub fn load_preview_raw(&self) -> Option<crate::scan::Raw> {
        let bytes = fs::read(self.preview_raw()).ok()?;
        if bytes.len() < RAW_HEADER || bytes[..RAW_MAGIC.len()] != *RAW_MAGIC {
            return None;
        }
        let word = |at: usize| -> Option<u32> {
            let four: [u8; 4] = bytes[at..at + 4].try_into().ok()?;
            Some(u32::from_le_bytes(four))
        };
        let wide = word(8)?;
        let tall = word(12)?;
        let format = crate::scan::raw_format(bytes[16])?;
        let dpi = u16::from_le_bytes(bytes[17..19].try_into().ok()?);
        let samples = &bytes[RAW_HEADER..];
        let row = format.row_bytes(wide);
        let whole = (tall as usize).saturating_mul(row);
        if wide == 0 || row == 0 || tall == 0 || samples.len() < whole {
            return None;
        }
        Some(crate::scan::Raw {
            geom: Geometry {
                width: wide,
                height: Some(tall),
                format,
                stride: row,
            },
            dpi,
            // Whole rows only: a file that ended mid-row is a disk that filled, and the rows
            // that are complete still describe a picture.
            samples: samples[..whole].to_vec(),
        })
    }

    /// The list the picture on disk was made with, or `""` when nothing says. A preview left by
    /// an older build has no key, and the first read renders it and writes one.
    pub fn read_preview_key(&self) -> String {
        fs::read_to_string(self.preview_key())
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    }

    /// The unfiltered page, in this daemon's own container: the magic, the geometry, and the
    /// samples. No TIFF to parse and no standard to keep, because the only reader is the route
    /// that wrote it.
    pub fn save_preview_raw(&self, raw: &crate::scan::Raw) -> io::Result<()> {
        let temp = self.preview.join(".preview.raw.part");
        let dest = self.preview_raw();
        let tall = raw.geom.height.unwrap_or(0);
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temp)?;
        let mut header = [0u8; RAW_HEADER];
        header[..RAW_MAGIC.len()].copy_from_slice(RAW_MAGIC);
        header[8..12].copy_from_slice(&raw.geom.width.to_le_bytes());
        header[12..16].copy_from_slice(&tall.to_le_bytes());
        header[16] = crate::scan::raw_tag(raw.geom.format);
        header[17..19].copy_from_slice(&raw.dpi.to_le_bytes());
        let written = (&mut file)
            .write_all(&header)
            .and_then(|()| file.write_all(&raw.samples))
            .and_then(|()| file.flush())
            .and_then(|()| file.sync_all());
        drop(file);
        if let Err(e) = written {
            let _ = fs::remove_file(&temp);
            return Err(e);
        }
        fs::rename(&temp, &dest)?;
        // The page that was rendered from the older page is no longer an answer for this one.
        let _ = fs::remove_file(self.preview_key());
        Ok(())
    }

    /// Say which list a picture was rendered with, staged like everything else here.
    pub fn save_preview_key(&self, signature: &str) -> io::Result<()> {
        let temp = self.preview.join(".preview.key.part");
        let dest = self.preview_key();
        let written = fs::write(&temp, signature).and_then(|()| fs::rename(&temp, &dest));
        if written.is_err() {
            let _ = fs::remove_file(&temp);
        }
        written
    }

    /// Put a re-rendered picture where the crop box reads it. Same staging as the scan's own
    /// answer, because the case this has to survive is the disk filling mid-write: a preview
    /// that died halfway would otherwise be the base64 the page draws a broken image from.
    pub fn save_preview_bytes(&self, jpeg: &[u8]) -> io::Result<()> {
        let temp = self.preview.join(".preview.jpg.part");
        let dest = self.preview();
        let written = fs::write(&temp, jpeg).and_then(|()| fs::rename(&temp, &dest));
        if written.is_err() {
            let _ = fs::remove_file(&temp);
        }
        written
    }

    /// Put the crop box's picture where the crop box reads it. Staged in a `.part`
    /// and renamed, like every file here — a preview that died halfway would otherwise
    /// be the base64 the page draws a broken image from, and it would stay there.
    ///
    /// One picture per daemon, overwritten, which is why the name is fixed: the front
    /// end reads `api/v1/preview` with no argument, so there is nothing to key on.
    pub fn save_preview(&self, response: &mut crate::http::Response) -> io::Result<()> {
        let temp = self.preview.join(".preview.jpg.part");
        let dest = self.preview();
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temp)?;
        let written = {
            let mut buffered = io::BufWriter::with_capacity(64 * 1024, &mut file);
            response.write_to(&mut buffered).and_then(|_| buffered.flush())
        };
        drop(file);
        if let Err(e) = written {
            let _ = fs::remove_file(&temp);
            return Err(e);
        }
        fs::rename(&temp, dest)
    }

    /// Somewhere to write a scan. The name is chosen at the moment the scan is asked
    /// for, so two scans in one second still get two files.
    ///
    /// Retention is enforced here rather than on a timer: this daemon has no timer thread,
    /// and a scan is the only moment the budget can actually be exceeded. One directory
    /// walk before a scan that takes seconds is not a cost worth a background thread, and
    /// it is also what clears a `.part` a dead scan left behind.
    pub fn stage(&self, extension: &str) -> io::Result<Staged> {
        if self.sweep() > 0 {
            logln!("spool {}: retention made room", self.out.display());
        }
        let extension = extension.trim_start_matches('.');
        let base = stamp();
        let mut name = format!("{base}.{extension}");
        for try_in in 2..=99u32 {
            if !self.out.join(&name).exists() {
                break;
            }
            name = format!("{base}-{try_in}.{extension}");
        }
        staged(&self.out, &name)
    }

    /// A batch's pages, kept where the Files page cannot see them until the last pass turns
    /// them into a document.
    ///
    /// Keyed by the job that made them, because a batch belongs to the session still holding
    /// the glass and to nothing else. The name starts with a dot, so it is neither listed nor
    /// counted by retention, and a batch nobody finished is taken away by [`Spool::sweep`] on
    /// `STALE_BATCH` — the shorter clock a batch needs, because unlike a `.part` it is a
    /// directory of whole pages that nothing will read unless the dialog comes back for them.
    /// The dialog's 取消 is the way it says so at once (`POST /api/v1/scan` with
    /// `batch: "cancel"`); this is what a daemon killed between two passes looks like from the
    /// inside of its own directory.
    pub fn batch(&self, tag: &str) -> io::Result<PathBuf> {
        let dir = self.out.join(format!(".batch-{tag}"));
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    /// One pass of a batch, named for the `index` the front end asked for. A feeder's second
    /// sheet of one pass gets a second number because the press that fed them is one page of
    /// the dialog.
    pub fn stage_pass(
        &self,
        dir: &Path,
        index: i32,
        sheet: u32,
        extension: &str,
    ) -> io::Result<Staged> {
        let extension = extension.trim_start_matches('.');
        let name = if sheet <= 1 {
            format!("{index}.{extension}")
        } else {
            format!("{index}-{sheet}.{extension}")
        };
        staged(dir, &name)
    }

    /// Move a page the spool was holding for a batch onto the name a scan gets. This is the end of
    /// a run that never got past one sheet: a page of its own, rather than one member of the
    /// archive several of them become ([`Spool::stage`] with `zip`).
    pub fn keep(&self, from: &Path, extension: &str) -> io::Result<Entry> {
        let mut staged = self.stage(extension)?;
        fs::rename(from, &staged.temp)?;
        staged.finish()
    }

    /// Remove a file, and its thumbnail with it. `None` is "there was no such file":
    /// said rather than answered with success, because the front end deletes rows it
    /// has selected and a row that was already gone by somebody else is worth knowing.
    pub fn delete(&self, name: &str) -> Option<Entry> {
        let entry = self.find(name)?;
        if let Err(e) = fs::remove_file(&entry.path) {
            logln!("delete {}: {e}", entry.path.display());
            return None;
        }
        if let Some(thumb) = self.thumb(name) {
            let _ = fs::remove_file(thumb);
        }
        Some(entry.with_deleted(true))
    }

    /// Give a file another name. The extension is not inferred from the new name:
    /// a `scan.jpg` renamed to `letter` is still a JPEG, and the Files page opens
    /// whatever the bytes are.
    pub fn rename(&self, name: &str, new: &str) -> Result<Entry, String> {
        if !safe(new) {
            return Err(format!("name cannot be used: {new}"));
        }
        let from = self.find(name).ok_or_else(|| format!("File '{name}' does not exist"))?;
        let to = self.out.join(new);
        if to.exists() {
            return Err(format!("{new} already exists"));
        }
        fs::rename(&from.path, &to).map_err(|e| e.to_string())?;
        if let (Some(thumb), Some(dest)) = (self.thumb(name), self.thumb_for(new)) {
            let _ = fs::rename(thumb, dest);
        }
        Entry::at(to).ok_or_else(|| format!("{new} is not there after the rename"))
    }

    /// Drop what the retention says the box cannot hold, and what a dead scan left
    /// behind. Returns how many files went.
    ///
    /// Age goes first because it is the rule a person can predict; the byte limit is
    /// the one that surprises them, so it only fires once something has to give.
    pub fn sweep(&self) -> usize {
        let now = SystemTime::now();
        let mut removed = 0;
        let mut live: Vec<Entry> = self
            .files()
            .into_iter()
            .filter(|entry| {
                let aged = self.keep.max_age != Duration::ZERO
                    && now.duration_since(entry.modified).unwrap_or(Duration::ZERO)
                        > self.keep.max_age;
                if aged {
                    removed += self.remove(entry);
                }
                !aged
            })
            .collect();
        // Oldest first, until the total fits. A file larger than the whole budget is
        // kept and complained about: deleting the scan somebody just made, because it
        // did not fit, is worse than being over the limit until the next sweep.
        live.sort_by_key(|entry| entry.modified);
        let mut total: u64 = live.iter().map(|entry| entry.size).sum();
        for entry in &live {
            if self.keep.max_bytes == 0 || total <= self.keep.max_bytes {
                break;
            }
            if entry.size >= total {
                logln!(
                    "spool {} is {} bytes, over a {} byte budget on its own",
                    entry.name,
                    entry.size,
                    self.keep.max_bytes
                );
                break;
            }
            total -= entry.size;
            removed += self.remove(entry);
        }
        for stale in self
            .stale_writes(now, STALE_WRITE, |n| {
                n.starts_with('.') && n.ends_with(".part")
            })
            .into_iter()
            .chain(self.stale_writes(now, STALE_BATCH, |n| n.starts_with(".batch-")))
        {
            let gone = if stale.is_dir() {
                fs::remove_dir_all(&stale)
            } else {
                fs::remove_file(&stale)
            };
            if gone.is_ok() {
                // The same line a retained file gets, because this is the deletion a person is
                // most likely to ask about — the batch directory they thought they had cancelled.
                // A `.part` going is the same event one level down, and says the same thing.
                logln!(
                    "spool dropped {}",
                    stale.file_name().and_then(|n| n.to_str()).unwrap_or("?")
                );
                removed += 1;
            }
        }
        removed
    }

    fn remove(&self, entry: &Entry) -> usize {
        match fs::remove_file(&entry.path) {
            Ok(_) => {
                if let Some(thumb) = self.thumb(&entry.name) {
                    let _ = fs::remove_file(thumb);
                }
                logln!("spool dropped {}", entry.name);
                1
            }
            Err(_) => 0,
        }
    }

    fn files(&self) -> Vec<Entry> {
        let Ok(names) = fs::read_dir(&self.out) else {
            return Vec::new();
        };
        names
            .flatten()
            .filter_map(|name| {
                let path = name.path();
                // A leading dot is this directory's own work — a `.name.part` a scan is
                // being written into, or one a killed daemon left. The Files page must
                // never be offered a half picture, so it is not a file here.
                let hidden = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with('.'));
                (!hidden).then(|| Entry::at(path)).flatten()
            })
            .collect()
    }

    /// `.name.part` files and `.batch-*` directories named by `belongs` and older than
    /// `older_than`: a scan whose writer went away without reaching `finish`, and a batch whose
    /// last pass never arrived — which is what a killed daemon looks like from the inside of its
    /// own directory.
    fn stale_writes(
        &self,
        now: SystemTime,
        older_than: Duration,
        belongs: impl Fn(&str) -> bool,
    ) -> Vec<PathBuf> {
        let Ok(names) = fs::read_dir(&self.out) else {
            return Vec::new();
        };
        names
            .flatten()
            .map(|name| name.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(&belongs)
                    && path
                        .metadata()
                        .and_then(|m| m.modified())
                        .map(|when| now.duration_since(when).unwrap_or(Duration::ZERO) > older_than)
                        .unwrap_or(false)
            })
            .collect()
    }
}

/// Somewhere to write one file of one directory, under the discipline the whole spool keeps:
/// `.name.part` while it is being written, renamed onto `name` when it is whole. `create_new`
/// rather than `truncate` because two writers of one name is a page interleaved with a page.
fn staged(dir: &Path, name: &str) -> io::Result<Staged> {
    let final_path = dir.join(name);
    let temp = dir.join(format!(".{name}.part"));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    Ok(Staged {
        file,
        temp,
        final_path,
    })
}

/// A half-written scan. Dropping it without `finish` takes the `.part` with it, so a
/// scan the client hung up on leaves nothing between the listed files.
pub struct Staged {
    file: File,
    temp: PathBuf,
    final_path: PathBuf,
}

impl Staged {
    pub fn name(&self) -> &str {
        self.final_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
    }

    pub fn path(&self) -> &Path {
        &self.final_path
    }

    /// Pump a page's body into the file, and say how many bytes arrived.
    ///
    /// The body runs the same read loop a socket would: the same `Pixels`, the same
    /// encoder, the same release of the device when the write stops working. Nothing
    /// is buffered whole in memory, because a 1200 dpi sheet of A4 as a PNG is bigger
    /// than this box has room for.
    pub fn write(&mut self, response: &mut crate::http::Response) -> io::Result<u64> {
        let before = self.file.stream_position()?;
        let mut buffered = io::BufWriter::with_capacity(64 * 1024, &mut self.file);
        response.write_to(&mut buffered)?;
        buffered.flush()?;
        // The borrow of `self.file` has to end before the position is read again, and
        // `into_inner` is the only way to end it without waiting for a drop.
        drop(buffered.into_inner());
        Ok(self.file.stream_position()?.saturating_sub(before))
    }

    /// Put it on its name. Takes `&mut`, not `self`, because `Staged` is a guard and a
    /// guard's fields cannot be moved out; the rename leaves the `.part` nameless, which
    /// is what its `Drop` then fails to remove, harmlessly.
    pub fn finish(&mut self) -> io::Result<Entry> {
        self.file.flush()?;
        fs::rename(&self.temp, &self.final_path)?;
        Entry::at(self.final_path.clone())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "renamed file is gone"))
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.temp);
    }
}

/// One file, in the shape the front end's table reads.
#[derive(Debug, Clone)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub extension: String,
    pub size: u64,
    pub modified: SystemTime,
    deleted: bool,
}

impl Entry {
    fn at(path: PathBuf) -> Option<Entry> {
        let meta = fs::symlink_metadata(&path).ok()?;
        if !meta.is_file() {
            return None;
        }
        let name = path.file_name()?.to_str()?.to_string();
        let extension = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{e}"))
            .unwrap_or_default();
        Some(Entry {
            modified: meta.modified().unwrap_or(UNIX_EPOCH),
            size: meta.len(),
            deleted: false,
            path,
            name,
            extension,
        })
    }

    fn with_deleted(mut self, deleted: bool) -> Entry {
        self.deleted = deleted;
        self
    }

    /// The answer, keys in the order the other implementation emits them.
    ///
    /// `fullname` and `path` are absolute where upstream's are relative to its
    /// install directory, because ours are the real answer and nothing in the front
    /// end reads either — it reads `name`, `lastModified`, `size`. `deleted` appears
    /// only on the reply to a delete, as it does there.
    pub fn json(&self) -> Json {
        let mut out = Map::new();
        out.insert("fullname".into(), Json::String(self.path.display().to_string()));
        out.insert("extension".into(), Json::String(self.extension.clone()));
        out.insert("lastModified".into(), Json::String(iso(&self.modified)));
        out.insert("size".into(), Json::from(self.size));
        out.insert("sizeString".into(), Json::String(size_string(self.size)));
        out.insert("isDirectory".into(), Json::Bool(false));
        out.insert("name".into(), Json::String(self.name.clone()));
        out.insert(
            "path".into(),
            Json::String(
                self.path
                    .parent()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default(),
            ),
        );
        if self.deleted {
            out.insert("deleted".into(), Json::Bool(true));
        }
        Json::Object(out)
    }
}

/// The characters a file may be named with, which is upstream's set: letters,
/// numbers, space, dot, underscore, hyphen. An allowlist rather than a denylist,
/// because this name becomes a path and `<` `%` are what a broken client sends.
///
/// A name may not *begin* with a dot, which is not upstream's rule but ours: that is
/// how a `.part` is told from a file, and a route that could open `.scan.jpg.part`
/// could download the half of a scan that is still coming off the glass.
pub fn safe(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || c == ' ' || c == '.' || c == '_' || c == '-')
}

/// The other implementation's `sizeString`, including the thresholds it rounds at and
/// the bare `0` it says for an empty file.
pub(crate) fn size_string(size: u64) -> String {
    const KB: u64 = 1 << 10;
    const MB: u64 = KB << 10;
    if size < KB * 2 {
        match size {
            0 => "0".to_string(),
            1 => "1 Byte".to_string(),
            n => format!("{n} Bytes"),
        }
    } else if size < MB * 2 {
        format!("{} KB", (size as f64 / KB as f64).round())
    } else {
        format!("{} MB", (size as f64 / MB as f64 * 100.0).round() / 100.0)
    }
}

/// `Date.prototype.toISOString`, to the millisecond, because the front end hands the
/// string straight to `new Date`.
fn iso(when: &SystemTime) -> String {
    let since = when.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO);
    let secs = since.as_secs() as i64;
    let (y, m, d) = civil(secs.div_euclid(86_400));
    let clock = secs.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        clock / 3600,
        clock / 60 % 60,
        clock % 60,
        since.subsec_millis(),
    )
}

/// The name the other implementation's `config.filename()` produces: the box's own
/// wall clock, to the second, with dots rather than colons because a name with a
/// colon is a name Windows refuses.
fn stamp() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs() as i64;
    let local = now + offset();
    let (y, m, d) = civil(local.div_euclid(86_400));
    let clock = local.rem_euclid(86_400);
    format!(
        "scan_{y:04}-{m:02}-{d:02} {:02}.{:02}.{:02}",
        clock / 3600,
        clock / 60 % 60,
        clock % 60,
    )
}

/// The box's wall clock at one instant, `HH:MM:SS`, for the log lines that arrived then.
///
/// `offset` is a parameter rather than a call because it reads `/etc/localtime`, and a page
/// that stamps 512 lines would otherwise read that file 512 times to get the same answer.
pub(crate) fn clock(when: &SystemTime, offset: i64) -> String {
    let local = since(when) + offset;
    let clock = local.rem_euclid(86_400);
    format!(
        "{:02}:{:02}:{:02}",
        clock / 3600,
        clock / 60 % 60,
        clock % 60,
    )
}

/// ... to the second, with the date in front of it — the shape `stamp` writes into a file
/// name, with the colons a Windows path cannot hold put back.
pub(crate) fn wall(when: &SystemTime, offset: i64) -> String {
    let local = since(when) + offset;
    let (y, m, d) = civil(local.div_euclid(86_400));
    let clock = local.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        clock / 3600,
        clock / 60 % 60,
        clock % 60,
    )
}

fn since(when: &SystemTime) -> i64 {
    when.duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs() as i64
}

/// Days since the epoch to a UTC date — the civil-from-days algorithm, which is the
/// arithmetic a zone table does, without a crate.
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// The box's offset from UTC, out of `/etc/localtime`, or 0 where there is no zone
/// file to read.
///
/// Not `localtime_r`: this process dlopen-loads nothing, keeps no libc symbols, and
/// `tzset` is not something to call from a request thread of a daemon that is
/// answering the LAN. A TZif block is a sorted list of transition times plus a table
/// of offsets, so "what is the offset now" is the last transition that has happened.
pub(crate) fn offset() -> i64 {
    fs::read("/etc/localtime")
        .ok()
        .and_then(|bytes| {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or(Duration::ZERO)
                .as_secs() as i64;
            tzif_offset(&bytes, now)
        })
        .unwrap_or(0)
}

fn tzif_offset(bytes: &[u8], now: i64) -> Option<i64> {
    if bytes.len() < 44 || &bytes[..4] != b"TZif" {
        return None;
    }
    let version = bytes[4];
    // A v2+ file holds a 32-bit block and then a 64-bit one. The 32-bit times run
    // out in 2038, so the second block is what the current offset has to come from.
    if version >= b'2' {
        if let Some((isut, isstd, leaps, timecnt, typecnt, charcnt)) = counts(bytes, 20) {
            let skip = 44
                + timecnt * 4
                + timecnt
                + typecnt * 6
                + leaps * 12
                + isstd
                + isut
                + charcnt;
            if bytes.len() > skip + 44 && &bytes[skip..skip + 4] == b"TZif" {
                return block(bytes, skip, now, 8);
            }
        }
    }
    block(bytes, 0, now, 4)
}

/// The six counts of a TZif header, which follow the magic, the version, and fifteen
/// reserved bytes.
fn counts(bytes: &[u8], at: usize) -> Option<(usize, usize, usize, usize, usize, usize)> {
    let get = |i: usize| {
        Some(
            u32::from_be_bytes(
                bytes
                    .get(at + i * 4..at + i * 4 + 4)?
                    .try_into()
                    .ok()?,
            ) as usize,
        )
    };
    Some((get(0)?, get(1)?, get(2)?, get(3)?, get(4)?, get(5)?))
}

fn block(bytes: &[u8], at: usize, now: i64, size: usize) -> Option<i64> {
    let (isut, isstd, leaps, timecnt, typecnt, charcnt) = counts(bytes, at + 20)?;
    let times = at + 44;
    let types = times + timecnt * size;
    let infos = types + timecnt;
    if infos + typecnt * 6 + leaps * 12 + isstd + isut + charcnt > bytes.len() {
        return None;
    }
    let mut chosen = 0usize;
    let mut past = false;
    for i in 0..timecnt {
        let at = times + i * size;
        let when = if size == 8 {
            i64::from_be_bytes(bytes.get(at..at + 8)?.try_into().ok()?)
        } else {
            i32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as i64
        };
        if when > now {
            break;
        }
        chosen = i;
        past = true;
    }
    // Before the first transition the file's first type is the answer, which is what
    // `localtime` says too.
    let index = *bytes.get(types + if past { chosen } else { 0 })? as usize;
    let info = infos + index * 6;
    Some(i32::from_be_bytes(bytes.get(info..info + 4)?.try_into().ok()?) as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "airsand-spool-{}-{}-{tag}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .subsec_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn set_time(path: &Path, when: SystemTime) {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(when).unwrap();
    }

    #[test]
    fn a_staged_file_is_invisible_until_it_is_finished() {
        let root = dir("stage");
        let spool = Spool::open(&root, Keep::default()).unwrap();
        let mut staged = spool.stage("jpg").unwrap();
        let mut response = crate::http::Response::ok("image/jpeg", vec![7u8; 4096]);
        assert_eq!(staged.write(&mut response).unwrap(), 4096);
        assert!(spool.list().is_empty(), "half a scan is not a file yet");
        let entry = staged.finish().unwrap();
        assert_eq!(spool.list().len(), 1);
        assert_eq!(entry.size, 4096);
        assert_eq!(entry.extension, ".jpg");
        assert!(!entry.path.to_str().unwrap().contains(".part"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_staged_file_that_never_finishes_leaves_nothing_behind() {
        let root = dir("drop");
        let spool = Spool::open(&root, Keep::default()).unwrap();
        {
            let staged = spool.stage("jpg").unwrap();
            assert!(staged.temp.exists());
        }
        assert!(
            spool
                .stale_writes(SystemTime::now(), Duration::ZERO, |n| n
                    .ends_with(".part"))
                .is_empty(),
            "the .part is gone with the Staged"
        );
        assert!(spool.list().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    /// A batch's pages are not files yet: the dialog can be closed between two passes, and the
    /// Files page must never offer the half of a document that a person may still be making.
    #[test]
    fn a_batch_page_is_the_batch_s_until_the_batch_becomes_a_file() {
        let root = dir("batch");
        let spool = Spool::open(&root, Keep::default()).unwrap();
        let batch = spool.batch("job7").unwrap();
        let mut response = crate::http::Response::ok("image/jpeg", vec![3u8; 512]);
        let mut pass = spool.stage_pass(&batch, 1, 1, "jpg").unwrap();
        assert_eq!(pass.write(&mut response).unwrap(), 512);
        assert_eq!(pass.finish().unwrap().name, "1.jpg");
        assert!(spool.list().is_empty(), "a page of a batch is not a row");
        assert!(spool.find("1.jpg").is_none(), "nor is it downloadable by that name");

        // The dialog's 重扫这张: the same `index` again replaces the page rather than leaving
        // the replaced one to be merged as well.
        let mut again = spool.stage_pass(&batch, 1, 1, "jpg").unwrap();
        let mut retaken = crate::http::Response::ok("image/jpeg", vec![4u8; 512]);
        again.write(&mut retaken).unwrap();
        again.finish().unwrap();
        assert_eq!(fs::read_dir(&batch).unwrap().count(), 1);
        assert_eq!(fs::read(batch.join("1.jpg")).unwrap(), vec![4u8; 512]);

        // A feeder's second sheet of one press is a second page of the same pass.
        let sheet = spool.stage_pass(&batch, 1, 2, "jpg").unwrap();
        assert_eq!(sheet.name(), "1-2.jpg");

        let entry = spool.keep(&batch.join("1.jpg"), "jpg").unwrap();
        assert_eq!(spool.list().len(), 1, "a kept page is a scan row");
        assert_eq!(entry.size, 512);
        assert!(!batch.join("1.jpg").exists(), "the move took it out of the batch");

        // The sweep's two clocks, injected rather than waited out. A batch is not litter while a
        // person is at the glass, and the `.part` rule no longer covers it: the batch's own is the
        // shorter one, so a directory nobody cancelled goes with the pages rather than an hour
        // after them.
        let parts = |n: &str| n.starts_with('.') && n.ends_with(".part");
        let batches = |n: &str| n.starts_with(".batch-");
        let now = SystemTime::now();
        assert!(
            spool
                .stale_writes(now, STALE_BATCH, batches)
                .iter()
                .all(|path| path != &batch),
            "a batch in progress is not litter"
        );
        let aged = now + STALE_BATCH + Duration::from_secs(1);
        assert!(
            spool
                .stale_writes(aged, STALE_BATCH, batches)
                .iter()
                .any(|path| path == &batch),
            "half an hour of nothing is the batch's own clock"
        );
        assert!(
            spool
                .stale_writes(now + Duration::from_secs(7200), STALE_WRITE, parts)
                .is_empty(),
            "the .part clock never reaches a batch, however old it is"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_name_that_climbs_or_punctuates_is_not_a_file() {
        assert!(safe("scan_2026-12-27 00.51.30.jpg"));
        assert!(safe("身份证 复印件.pdf"));
        assert!(!safe(""));
        assert!(!safe("."));
        assert!(!safe(".."));
        assert!(!safe("../etc/passwd"));
        assert!(!safe("a/b"));
        assert!(!safe("a\\b"));
        assert!(!safe("a<b"));
        assert!(!safe("a%00b"));
    }

    #[test]
    fn a_spool_never_opens_a_name_outside_itself() {
        let root = dir("escape");
        let spool = Spool::open(&root, Keep::default()).unwrap();
        fs::write(spool.out.join("a.jpg"), b"x").unwrap();
        assert!(spool.find("../secret").is_none());
        assert!(spool.delete("/etc/passwd").is_none());
        assert!(spool.rename("a.jpg", "../b").is_err());
        assert!(spool.thumb("../../etc/hosts").is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_size_is_said_the_way_the_other_implementation_says_it() {
        assert_eq!(size_string(0), "0");
        assert_eq!(size_string(1), "1 Byte");
        assert_eq!(size_string(999), "999 Bytes");
        assert_eq!(size_string(2048), "2 KB");
        // 1564 KB is what the box's scanservjs says about a 1601352 byte scan, which is
        // the line this has to match rather than one I would have chosen.
        assert_eq!(size_string(1_601_352), "1564 KB");
        assert_eq!(size_string(1_500_000), "1465 KB");
        assert_eq!(size_string(2 * 1024 * 1024), "2 MB");
    }

    #[test]
    fn the_modified_time_is_said_in_utc_to_the_millisecond() {
        // 1796906496 is the mtime of the scan the box's own files list reported as
        // 2026-12-10T12:41:36.772Z, twelve hours and forty-one minutes before a name
        // that said 20.41.36 on a box at UTC+8.
        let when = UNIX_EPOCH + Duration::new(1_796_906_496, 772_000_000);
        assert_eq!(iso(&when), "2026-12-10T12:41:36.772Z");
        assert_eq!(iso(&UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
    }

    #[test]
    fn civil_arithmetic_survives_the_month_and_leap_edges() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(-1), (1969, 12, 31));
        assert_eq!(civil(20_454), (2026, 1, 1));
        assert_eq!(civil(20_797), (2026, 12, 10));
        assert_eq!(civil(21_184), (2028, 1, 1), "two flat years later");
        assert_eq!(civil(21_244), (2028, 3, 1), "the day after 2028's leap day");
    }

    #[test]
    fn a_name_is_the_local_clock_of_the_box() {
        // The shape rather than the value: a name the Files page cannot sort, or that
        // Windows cannot hold, is the failure this guards.
        let text = stamp();
        assert!(text.starts_with("scan_"), "{text}");
        let rest = text.trim_start_matches("scan_");
        assert_eq!(rest.len(), 19, "{rest}");
        assert_eq!(&rest[4..5], "-");
        assert_eq!(&rest[7..8], "-");
        assert_eq!(&rest[10..11], " ");
        assert_eq!(&rest[13..14], ".");
        assert_eq!(&rest[16..17], ".");
        assert!(
            rest[11..].chars().filter(|c| *c == '.').count() == 2,
            "{rest}"
        );
        assert!(rest[..10].chars().all(|c| c.is_ascii_digit() || c == '-'));
    }

    #[test]
    fn a_zone_file_says_the_offset_it_says() {
        // A hand-written TZif v1: two transitions, +08:00 then +09:00, one type each.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"TZif");
        bytes.push(0);
        bytes.extend_from_slice(&[0u8; 15]);
        for count in [0u32, 0, 0, 2, 2, 0] {
            bytes.extend_from_slice(&count.to_be_bytes());
        }
        bytes.extend_from_slice(&0i32.to_be_bytes());
        bytes.extend_from_slice(&1_700_000_000i32.to_be_bytes());
        bytes.extend_from_slice(&[0u8, 1]);
        for off in [8 * 3600i32, 9 * 3600] {
            bytes.extend_from_slice(&off.to_be_bytes());
            bytes.extend_from_slice(&[0u8, 0]);
        }
        assert_eq!(tzif_offset(&bytes, 1_600_000_000), Some(8 * 3600));
        assert_eq!(tzif_offset(&bytes, 1_800_000_000), Some(9 * 3600));
        // Before every transition, the first type rather than the last.
        assert_eq!(tzif_offset(&bytes, 100), Some(8 * 3600));
        assert_eq!(tzif_offset(b"not a zone file", 0), None);
        assert_eq!(tzif_offset(&bytes[..40], 0), None, "a truncated file is no answer");
    }

    #[test]
    fn the_budget_and_the_age_both_take_the_oldest_first() {
        let root = dir("keep");
        let spool = Spool::open(
            &root,
            Keep {
                max_bytes: 100,
                max_age: Duration::ZERO,
            },
        )
        .unwrap();
        for (i, size) in [(0u64, 40usize), (1, 40), (2, 30)] {
            let path = spool.out.join(format!("f{i}.jpg"));
            fs::write(&path, vec![9u8; size]).unwrap();
            set_time(&path, UNIX_EPOCH + Duration::from_secs(1_700_000_000 + i));
        }
        assert_eq!(spool.sweep(), 1, "40+30 fits, 40+40+30 does not");
        assert_eq!(spool.list().len(), 2);

        let spool = Spool::open(
            &root,
            Keep {
                max_bytes: 0,
                max_age: Duration::from_secs(60),
            },
        )
        .unwrap();
        assert_eq!(spool.sweep(), 2, "everything from 2023 is older than a minute");
        assert!(spool.list().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    /// Retention is enforced by the write that needs it, not by a thread this daemon does
    /// not have. Sweep only at startup and a daemon that runs for a month serves a spool
    /// that grew past its budget the whole time, trimming itself on the next restart.
    #[test]
    fn a_write_makes_room_before_it_takes_any() {
        let root = dir("room");
        let spool = Spool::open(
            &root,
            Keep {
                max_bytes: 100,
                max_age: Duration::ZERO,
            },
        )
        .unwrap();
        for (i, size) in [(0u64, 60usize), (1, 60)] {
            let path = spool.out.join(format!("old{i}.jpg"));
            fs::write(&path, vec![7u8; size]).unwrap();
            set_time(&path, UNIX_EPOCH + Duration::from_secs(1_600_000_000 + i));
        }
        assert_eq!(spool.list().len(), 2, "120 bytes against a budget of 100");
        let staged = spool.stage("jpg").unwrap();
        assert_eq!(
            spool.list().len(),
            1,
            "the older of the two went before the new one was named"
        );
        drop(staged);
        assert_eq!(spool.list().len(), 1, "an abandoned write leaves no file");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_littered_part_file_is_swept_and_a_fresh_one_is_not() {
        let root = dir("litter");
        let spool = Spool::open(&root, Keep::default()).unwrap();
        let old = spool.out.join(".scan_2020-01-01 00.00.00.jpg.part");
        fs::write(&old, b"half a scan").unwrap();
        set_time(&old, UNIX_EPOCH + Duration::from_secs(1_000_000));
        let fresh = spool.out.join(".scan_2026-12-27 00.00.00.jpg.part");
        fs::write(&fresh, b"still writing").unwrap();
        assert_eq!(spool.sweep(), 1);
        assert!(!old.exists());
        assert!(fresh.exists(), "an hour of nothing is not the same as a live one");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_delete_takes_the_thumbnail_with_it_and_says_so_afterwards() {
        let root = dir("delete");
        let spool = Spool::open(&root, Keep::default()).unwrap();
        let mut staged = spool.stage("jpg").unwrap();
        let name = staged.name().to_string();
        let mut response = crate::http::Response::ok("image/jpeg", b"jpeg".to_vec());
        staged.write(&mut response).unwrap();
        staged.finish().unwrap();
        fs::write(spool.thumb_for(&name).unwrap(), b"thumb").unwrap();
        let deleted = spool.delete(&name).unwrap();
        assert_eq!(deleted.json()["deleted"], Json::Bool(true));
        assert!(spool.thumb(&name).is_none());
        assert!(spool.find(&name).is_none());
        assert!(spool.delete(&name).is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_thumbnail_is_filed_where_the_read_route_looks_and_nowhere_else() {
        let root = dir("saved");
        let spool = Spool::open(&root, Keep::default()).unwrap();
        let entry = spool.stage("jpg").unwrap().finish().unwrap();
        spool.save_thumb(&entry.name, b"small").unwrap();
        assert_eq!(
            fs::read(spool.thumb(&entry.name).unwrap()).unwrap(),
            b"small",
            "the route reads the file this wrote, under the scan's own name"
        );
        // Renamed into place, so the cache holds no half of a picture for the next
        // person to serve as one.
        let left = fs::read_dir(spool.thumb_for(&entry.name).unwrap().parent().unwrap())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with('.')
            })
            .count();
        assert_eq!(left, 0, "no .part left behind");

        // A name this spool will not take for a file it will not take for a thumbnail
        // either, and it says so rather than writing nowhere.
        assert!(spool.save_thumb("../hosts", b"x").is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_json_is_the_shape_the_files_page_reads() {
        let root = dir("json");
        let spool = Spool::open(&root, Keep::default()).unwrap();
        let entry = spool.stage("pdf").unwrap().finish().unwrap();
        let value = entry.json();
        assert_eq!(
            value.as_object().unwrap().keys().collect::<Vec<_>>(),
            vec![
                "fullname",
                "extension",
                "lastModified",
                "size",
                "sizeString",
                "isDirectory",
                "name",
                "path"
            ]
        );
        assert_eq!(value["extension"], Json::String(".pdf".into()));
        assert_eq!(value["isDirectory"], Json::Bool(false));
        assert_eq!(value["sizeString"], Json::String("0".into()));
        assert_eq!(value["name"], Json::String(entry.name.clone()));
        assert_eq!(value["fullname"], Json::String(entry.path.display().to_string()));
        fs::remove_dir_all(root).unwrap();
    }
}
