//! The JSON API the vendored front end (`ui/`) talks to.
//!
//! The field names are the other program's, not ours, and they have to stay that
//! way: `ui/` reads `devices[].features['-x'].limits`, so the key is the
//! *scanimage* flag rather than the SANE option name, and geometry numbers are
//! floored to a tenth because that is what the thing it replaced did while it was
//! parsing `scanimage -A` text. Reading `ui/src/components/Scan.vue` is the only
//! way to know which of them matter; it turns out `text`, `parameters` and
//! `string` do not — those are the command's own words, which we never had, and no
//! code in `ui/` asks for them. So they are absent rather than invented.
//!
//! What is *not* here either is a lie waiting to be found: `settings.pipeline`
//! lists the outputs this daemon can actually produce, in the same shape as the
//! other implementation's list — `PDF (JPG | @:pipeline.high-quality)` names the
//! container and the page inside it, because that string arrives back verbatim as
//! `params.pipeline`. OCR is absent until #59 makes it mean something, and a name
//! this daemon cannot honour is answered with a 400 rather than with a scan the
//! person did not ask for. `settings.filters` follows the same rule from the other
//! side: it is the encoder's own list, so publishing one means running it.

use airsane_encode::filters::Filter;
use airsane_encode::raster::{Format, Geometry, Raster};
use airsane_encode::{jpeg, pdf, png, tiff, zip};
use airsane_sane::{Constraint, Kind, OptionDescriptor, Value};
use serde_json::{json, Map, Value as Json};

use crate::http::{Method, Request, Response};
use crate::job::{Doc, Settings};
use crate::scanner::Scanner;
use crate::scan::{Batch, Job, Sheet};
use crate::spool::{Entry, Spool};
use crate::Server;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

/// What a preview costs the lamp. Upstream's `config.previewResolution`, kept at the
/// same number because the crop box is only asking where the edges are, and because a
/// preview at the scan's own 1200 dpi takes longer than the scan it is preparing.
const PREVIEW_DPI: f64 = 100.0;

/// The four geometry options, under the names `scanimage` prints and the front
/// end looks them up. A backend that does not expose them gets no entry, exactly
/// as upstream's parser produces none.
fn flag(name: &str) -> String {
    match name {
        "tl-x" => "-l".into(),
        "tl-y" => "-t".into(),
        "br-x" => "-x".into(),
        "br-y" => "-y".into(),
        other => format!("--{other}"),
    }
}

fn is_geometry(sane_name: &str) -> bool {
    matches!(sane_name, "tl-x" | "tl-y" | "br-x" | "br-y")
}

/// `Math.floor(n * 10) / 10`, on the number as it is *said* rather than as the
/// fixed-point word decodes: the backend's 215.9 mm reaches us as 215.899658, and
/// flooring that straight away takes a tenth of a millimetre off the glass that the
/// device has. `scanimage` prints three decimals, so that is the point where the
/// value becomes a claim worth keeping.
fn tenth(v: f64) -> f64 {
    let said = (v * 1000.0).round() / 1000.0;
    (said * 10.0).floor() / 10.0
}

/// Whole numbers as integers: `216` rather than `216.0`, which is what JavaScript
/// emits and what a comparison against a captured response is going to look for.
///
/// Three decimals first, for the same reason `tenth` rounds before it floors: a
/// SANE fixed-point word is an integer over 65536, so the backend's `2.2` arrives as
/// 2.1999969482421875 and `0.1` as 0.0999908447265625. `scanimage` prints three
/// decimals, which is the precision the device is actually being asked for; past it
/// the digits are the decoder's, and a slider that shows them is lying about the
/// scanner.
fn num(v: f64) -> Json {
    let v = (v * 1000.0).round() / 1000.0;
    if v.fract() == 0.0 && v.abs() < (i64::MAX as f64) {
        json!(v as i64)
    } else {
        json!(v)
    }
}

/// One SANE option as one `features` entry.
fn feature(model: &crate::scanner::Model, option: &OptionDescriptor) -> Option<(String, Json)> {
    if option.kind == Kind::Group || !option.active() || option.read_only() {
        return None;
    }
    let name = flag(&option.name);
    let geometry = is_geometry(&option.name);
    let current = model
        .values
        .iter()
        .find(|(n, _)| n == &option.name)
        .map(|(_, v)| v);

    let mut entry = Map::new();
    entry.insert("name".into(), json!(name));

    let mut options = None;
    let mut limits = None;
    let mut interval = None;

    let default = match &option.constraint {
        Constraint::Strings(values) => {
            options = Some(values.iter().map(|v| json!(v)).collect::<Vec<_>>());
            current
                .and_then(|v| match v {
                    Value::Str(s) => Some(s.clone()),
                    other => Some(other.display()),
                })
                .or_else(|| values.first().cloned())
                .map(Json::String)
                .unwrap_or(Json::Null)
        }
        Constraint::Values(values) => {
            options = Some(values.iter().map(|v| number_or(v)).collect::<Vec<_>>());
            current.map(|v| number_or(v)).unwrap_or(Json::Null)
        }
        Constraint::Range { min, max, quant } => {
            let (lo, hi) = (min.as_f64()?, max.as_f64()?);
            let (lo, hi) = if geometry { (tenth(lo), tenth(hi)) } else { (lo, hi) };
            limits = Some(vec![num(lo), num(hi)]);
            interval = Some(num(quant.as_ref().and_then(Value::as_f64).unwrap_or(1.0)));
            // Upstream is reading a range out of text that says `50..1200dpi`, and
            // the resolutions it then offers are that range halved from the top.
            // Nobody picks 787 dpi, which is why the list exists.
            if name == "--resolution" {
                let mut steps = Vec::new();
                let mut v = hi;
                while v > lo {
                    steps.push(num(v));
                    v /= 2.0;
                }
                steps.push(num(lo));
                steps.sort_by(|a, b| a.as_f64().partial_cmp(&b.as_f64()).unwrap_or(std::cmp::Ordering::Equal));
                options = Some(steps);
            }
            current
                .and_then(Value::as_f64)
                .or(Some(lo))
                .map(|v| num(if geometry { tenth(v) } else { v }))
                .unwrap_or(Json::Null)
        }
        Constraint::None => current
            .map(|v| match v {
                Value::Str(s) => Json::String(s.clone()),
                other => number_or(other),
            })
            .unwrap_or(Json::Null),
    };

    entry.insert("default".into(), default);
    entry.insert("enabled".into(), json!(true));
    if let Some(limits) = limits {
        entry.insert("limits".into(), json!(limits));
    }
    if let Some(interval) = interval {
        entry.insert("interval".into(), json!(interval));
    }
    if let Some(options) = options {
        entry.insert("options".into(), json!(options));
    }
    Some((name, Json::Object(entry)))
}

fn number_or(value: &Value) -> Json {
    match value {
        Value::Str(s) => Json::String(s.clone()),
        other => other.as_f64().map(num).unwrap_or_else(|| Json::String(other.display())),
    }
}

fn device(server: &Server, scanner: &Scanner) -> Json {
    let ocr = server.ocr().is_some();
    let model = scanner.model();
    let mut features = Map::new();
    for option in &model.options {
        if let Some((name, entry)) = feature(model, option) {
            features.insert(name, entry);
        }
    }
    let id = scanner.device_name();
    json!({
        "id": id,
        "name": id,
        "features": Json::Object(features),
        "settings": settings(model, ocr),
    })
}

/// The three dropdowns the scan form adds to the device's own options. Only the
/// pipeline list is a claim about this daemon: the resolutions, modes and geometry
/// come from the device and are in `features`.
fn settings(model: &crate::scanner::Model, ocr: bool) -> Json {
    let mut pipeline = vec![
        "JPG | @:pipeline.high-quality",
        "JPG | @:pipeline.medium-quality",
        "JPG | @:pipeline.low-quality",
    ];
    if model.option("mode").is_some() {
        pipeline.push("PNG");
    }
    // Both codings of TIFF, because they are two different promises rather than two
    // qualities of one: the uncompressed page leaves a row at a time, the compressed one is
    // held until every strip has been measured.
    pipeline.push("TIF | @:pipeline.uncompressed");
    pipeline.push("TIF | @:pipeline.lzw-compressed");
    // The container names, which are upstream's shape and the reason the dropdown reads as
    // two choices rather than one: the document first, the page inside it second. A PDF
    // holds either a JPEG at one of the three tiers or the lossless rows, and those are the
    // only answers that differ. `PDF (TIF | LZW)` is on the other list and not here because
    // PDF carries no TIFF and no LZW — it would be the same bytes under a second name, which
    // is a dropdown that lies about what changed.
    pipeline.push("PDF (TIF | @:pipeline.uncompressed)");
    pipeline.push("PDF (JPG | @:pipeline.high-quality)");
    pipeline.push("PDF (JPG | @:pipeline.medium-quality)");
    pipeline.push("PDF (JPG | @:pipeline.low-quality)");
    // The one name in this list that is a claim about another process. Offered only when the
    // daemon has the worker to run it, because the step is a child reading the page JPEGs
    // minutes after the file was delivered: without it the name would be a scan that quietly
    // forgot the half the person asked for. `PDF (JPG | 高画质)` only, not the lossless
    // container — the text layer goes onto the same pages, and a child reads a JPEG.
    if ocr {
        pipeline.push("@:pipeline.ocr | PDF (JPG | @:pipeline.high-quality)");
    }
    json!({
        "batchMode": {
            "options": ["none", "manual", "auto", "auto-collate-standard"],
            "default": "none",
        },
        "filters": {
            // The list the encoder has rather than a copy of it, because a name published here
            // is one `filters::resolve` answers to. All five whatever the device is: a filter
            // runs over the rows this daemon already has, so none is a question the backend has
            // to answer. A lineart page is the one that ignores them, and it has no tone scale
            // to work on rather than no filter.
            "options": Filter::ALL.iter().map(|f| f.name()).collect::<Vec<_>>(),
            "default": [],
        },
        "pipeline": {
            "options": pipeline,
            "default": pipeline[0],
        },
    })
}

/// `/api/v1/context`.
pub fn context(server: &Server) -> Json {
    let devices: Vec<Json> = server
        .scanners()
        .iter()
        .map(|s| device(server, s))
        .collect();
    json!({
        "devices": devices,
        "version": format!("airsand {}", env!("CARGO_PKG_VERSION")),
        "diagnostics": diagnostics(server),
        "paperSizes": paper_sizes(),
        "actions": [],
    })
}

/// Upstream says here whether the two programs it shells out to are installed, and
/// the About page shows the answer. Ours are the two things this build needs: its
/// own executable, because a scan's child is `--sane-child` on this very binary,
/// and the front end's directory, because that is what a missing install looks like
/// from a browser.
fn diagnostics(server: &Server) -> Json {
    let mut out = Vec::new();
    match std::env::current_exe() {
        Ok(path) => out.push(probe(&path)),
        Err(e) => out.push(json!({
            "success": false,
            "message": format!("Could not name this executable: {e}"),
        })),
    }
    match server.client_dir() {
        Some(dir) => out.push(probe(dir)),
        None => out.push(json!({
            "success": true,
            "message": "Built-in scan page (no --client-dir given)",
        })),
    }
    // Whether the scan button has somewhere to put the file. A spool that could not be
    // opened is the one thing on this list that makes a scan fail rather than a page look
    // different, so it is said even when the answer is the boring one.
    match server.spool() {
        Some(spool) => out.push(probe(spool.out())),
        None => out.push(json!({
            "success": false,
            "message": "No spool: --spool=PATH, and finished scans are not kept",
        })),
    }
    // The engine a text layer is read with. Upstream lists `convert` and `tesseract` here, and
    // this daemon has no use for the first — it feeds the child the JPEG it already made — but
    // the second belongs on the list the About page shows, because a box that has no tesseract
    // and offers the ocr pipeline is the one a person cannot debug from the browser.
    match server.ocr() {
        Some(queue) => {
            let shown = queue.program().display().to_string();
            let found = queue.found();
            out.push(json!({
                "success": found,
                "message": if found {
                    format!(
                        "Found {shown} (-l {}, {}={})",
                        queue.language(),
                        crate::ocr::THREADS,
                        crate::ocr::THREAD_LIMIT
                    )
                } else {
                    format!("Unable to find {shown}; a scan that asks for OCR will say so")
                },
            }))
        }
        None => out.push(json!({
            "success": true,
            "message": "OCR is not offered (--ocr=false, or no spool for a child to read from)",
        })),
    }
    Json::Array(out)
}

fn probe(path: &std::path::Path) -> Json {
    let shown = path.display().to_string();
    let found = std::fs::metadata(path).is_ok();
    json!({
        "success": found,
        "message": if found { format!("Found {shown}") } else { format!("Unable to find {shown}") },
    })
}

/// The sizes the area presets offer, in mm, as upstream lists them. The names are
/// keys the front end translates (`@:paper-size.portrait` is resolved in the
/// browser), so they travel verbatim.
fn paper_sizes() -> Json {
    const SIZES: &[(&str, f64, f64)] = &[
        ("A3 (@:paper-size.portrait)", 297.0, 420.0),
        ("A4 (@:paper-size.portrait)", 210.0, 297.0),
        ("A5 (@:paper-size.portrait)", 148.0, 210.0),
        ("A5 (@:paper-size.landscape)", 210.0, 148.0),
        ("A6 (@:paper-size.portrait)", 105.0, 148.0),
        ("A6 (@:paper-size.landscape)", 148.0, 105.0),
        ("B3 (@:paper-size.portrait)", 353.0, 500.0),
        ("B4 (@:paper-size.portrait)", 250.0, 353.0),
        ("B5 (@:paper-size.portrait)", 176.0, 250.0),
        ("B5 (@:paper-size.landscape)", 250.0, 176.0),
        ("B6 (@:paper-size.portrait)", 125.0, 176.0),
        ("B6 (@:paper-size.landscape)", 176.0, 125.0),
        ("DIN D3 (@:paper-size.portrait)", 272.0, 385.0),
        ("DIN D4 (@:paper-size.portrait)", 192.0, 272.0),
        ("DIN D5 (@:paper-size.portrait)", 136.0, 192.0),
        ("DIN D5 (@:paper-size.landscape)", 192.0, 136.0),
        ("DIN D6 (@:paper-size.portrait)", 96.0, 136.0),
        ("DIN D6 (@:paper-size.landscape)", 136.0, 96.0),
        ("@:paper-size.letter (@:paper-size.portrait)", 216.0, 279.0),
        ("@:paper-size.legal (@:paper-size.portrait)", 216.0, 356.0),
        ("@:paper-size.tabloid (@:paper-size.portrait)", 279.0, 432.0),
        ("@:paper-size.ledger (@:paper-size.portrait)", 432.0, 279.0),
        ("@:paper-size.junior-legal (@:paper-size.portrait)", 127.0, 203.0),
        ("@:paper-size.half-letter (@:paper-size.portrait)", 140.0, 216.0),
    ];
    Json::Array(
        SIZES
            .iter()
            .map(|(name, x, y)| json!({ "name": name, "dimensions": { "x": num(*x), "y": num(*y) } }))
            .collect(),
    )
}

/// `/api/v1/system`. Upstream's is `os`/`node`/`containerType`, and the About page
/// prints the whole object into a `<pre>` — so the keys are ours to choose, as long
/// as `node` is not claimed by a build that has no node in it.
pub fn system(server: &Server) -> Json {
    json!({
        "os": {
            "platform": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "freemem": freemem_kib(),
        },
        "server": format!("airsand {}", env!("CARGO_PKG_VERSION")),
        "scanners": server.scanners().len(),
        "containerType": "none",
    })
}

/// `MemAvailable` from `/proc/meminfo`, in kB, the unit the file gives it in.
/// Somewhere without that file, the field is absent rather than zero.
fn freemem_kib() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    text.lines()
        .find(|line| line.starts_with("MemAvailable:"))
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|v| v.parse().ok())
}

/// `/api/v1/files`, newest first, in the shape `FileInfo` produces.
fn files(server: &Server) -> Json {
    let Some(spool) = server.spool() else {
        return Json::Array(Vec::new());
    };
    Json::Array(
        spool.list()
            .iter()
            .map(|entry| with_ocr(server, entry))
            .collect(),
    )
}

/// The address a spool action is credited to, for the journal line it leaves (`#88`: a
/// deletion that names nobody cannot be explained afterwards). Every real client arrives on
/// a socket, so the only requests without an address are the in-process ones — a test, or a
/// caller driving the server directly — and they are said as such rather than left blank.
fn who(request: &Request) -> String {
    request
        .peer
        .map_or_else(|| "no socket".to_string(), |peer| peer.to_string())
}

/// `/api/v1/files/<name>[/<verb>]`. `rest` is what followed `files/` in the path,
/// still percent-encoded, because that is how a name with a space in it arrives.
fn file(server: &Server, request: &Request, rest: &str) -> Response {
    let (name, verb) = match rest.split_once('/') {
        Some((name, verb)) => (unescape(name), Some(unescape(verb))),
        None => (unescape(rest), None),
    };
    let Some(spool) = server.spool() else {
        return failed(501, "this daemon has nowhere to keep scans (--spool)");
    };
    match verb.as_deref() {
        // Only a thumbnail the daemon made while it still had the pixels: `ui/` asks
        // for one per row, and this build has no JPEG decoder to make one later with. So
        // the scan route samples one out of the rows (`Wanted::thumb`) and files it under
        // the name the scan got. A file that came from anywhere else has no picture, and
        // the 404 breaks nothing — the row shows no image.
        Some("thumbnail") => {
            return match spool.thumb(&name).and_then(|path| std::fs::read(path).ok()) {
                Some(bytes) => Response::ok("image/jpeg", bytes),
                None => failed(404, format!("no thumbnail for {name}")),
            }
        }
        Some("actions") => return failed(501, "no action is configured yet"),
        Some(other) => {
            return failed(501, format!("files/{name}/{other} is not served by this build yet"))
        }
        None => {}
    }
    match request.method {
        Method::Get => match spool.find(&name) {
            Some(entry) => download(&entry),
            None => failed(404, format!("File '{name}' does not exist")),
        },
        Method::Delete => match spool.delete(&name) {
            Some(entry) => {
                eprintln!(
                    "airsand: {}: deleted {} ({} B) from the spool",
                    who(request),
                    entry.name,
                    entry.size
                );
                ok(entry.json())
            }
            None => failed(404, format!("File '{name}' does not exist")),
        },
        Method::Put => {
            let new = new_name(&request.body);
            match new {
                Some(new) => match spool.rename(&name, &new) {
                    Ok(_) => {
                        eprintln!("airsand: {}: renamed {name} to {new}", who(request));
                        Response::ok("text/plain; charset=utf-8", "200")
                    }
                    Err(e) => failed(500, e),
                },
                None => failed(400, "a rename needs a newName"),
            }
        }
        _ => Response::status_only(405),
    }
}

fn download(entry: &Entry) -> Response {
    let Ok(bytes) = std::fs::read(&entry.path) else {
        return failed(404, format!("File '{}' does not exist", entry.name));
    };
    // `res.download` names the file for the browser and types it by its extension,
    // which is what makes the Files page's download icon produce `letter.pdf` rather
    // than `a1b2c3`.
    Response::ok(served(entry), bytes)
        .with_header(
            "Content-Disposition",
            format!("attachment; filename=\"{}\"", entry.name.replace('"', "")),
        )
        .with_header("Cache-Control", "no-store")
}

/// The type a kept page is served as. `Doc` is where the formats this daemon makes are
/// named, so a `.tif` and a `.pdf` are typed from it rather than from the extension list
/// written for the static client — which had no reason to know what a TIFF is, and answered
/// `application/octet-stream` until a filed PDF proved a browser needs the real one. A name
/// from outside these formats (a rename to `letter.txt`) keeps that list's guess.
fn served(entry: &Entry) -> &'static str {
    Doc::parse(entry.extension.trim_start_matches('.'))
        .map_or_else(|_| crate::client::content_type(&entry.path), |doc| doc.mime())
}

/// The `newName` of a rename, from either body shape the front end can produce:
/// `application/json` from `fetch`, and `x-www-form-urlencoded` from anything else.
fn new_name(body: &[u8]) -> Option<String> {
    if let Ok(Json::Object(map)) = serde_json::from_slice::<Json>(body) {
        if let Some(text) = map.get("newName").and_then(Json::as_str) {
            return Some(text.to_string());
        }
    }
    crate::form::Form::parse(body)
        .value("newName")
        .map(str::to_string)
}

/// `/api/v1/preview` — the crop box's picture, as base64, which is the one shape the
/// front end can put in an `<img>` without another request.
///
/// The `?filter=` arguments are read, and they are what the picture is made of: a preview
/// scan leaves the page it came off the wire with kept beside the JPEG, so changing the filter
/// list runs the rows through the new one instead of lighting the lamp again — which is how the
/// other implementation does it (`api.js:95`, over its `preview.tif`). The render is cached
/// under the list that produced it, because the page polls this route once a second.
///
/// Three answers in order, none of them a refusal: the picture the kept page was last rendered
/// to, the placeholder installed beside it, and a grey field encoded on the spot.
fn preview(server: &Server, request: &Request) -> Response {
    let Some(spool) = server.spool() else {
        return failed(501, "this daemon has nowhere to keep a preview (--spool)");
    };
    let asked = query_filters(request);
    let signature = signature(&asked);
    if spool.preview_raw().is_file() && signature != spool.read_preview_key() {
        if let Some(raw) = spool.load_preview_raw() {
            match render(raw, &asked) {
                Ok(jpeg) => {
                    if let Err(e) = spool
                        .save_preview_bytes(&jpeg)
                        .and_then(|()| spool.save_preview_key(&signature))
                    {
                        eprintln!("airsand: preview: {e}");
                    }
                }
                Err(e) => eprintln!("airsand: preview: the kept page did not re-encode: {e}"),
            }
        }
    }
    for path in [spool.preview(), spool.default_preview()] {
        if let Ok(bytes) = std::fs::read(path) {
            return ok(json!({ "content": base64(&bytes) }));
        }
    }
    ok(json!({ "content": base64(&blank_preview(server)) }))
}

/// The filters a `GET` names, as many times as it names them, resolved by the same table the
/// `POST`'s body is and deduplicated the same way. `ui/src/components/Scan.vue:555` sends the
/// whole list on every poll, so an order the page changed and an order the daemon runs are
/// different things: [`signature`] is the second.
fn query_filters(request: &Request) -> Vec<Filter> {
    let Some(query) = request.uri.split_once('?').map(|(_, rest)| rest) else {
        return Vec::new();
    };
    let names: Vec<String> = query
        .split(['&', '#'])
        .filter_map(|pair| pair.split_once('='))
        .filter(|(key, _)| key.eq_ignore_ascii_case("filter"))
        .map(|(_, value)| unescape(value))
        .collect();
    let asked: Vec<&str> = names.iter().map(String::as_str).collect();
    let (asked, unknown) = airsane_encode::filters::resolve(&asked);
    if !unknown.is_empty() {
        eprintln!("airsand: no filter named {}", unknown.join(", "));
    }
    asked
}

/// The list a rendered picture has to be compared against. The filters arrive in the order the
/// encoder runs them, so a page that moves one entry up the dropdown gets the same string.
fn signature(asked: &[Filter]) -> String {
    asked
        .iter()
        .copied()
        .map(Filter::name)
        .collect::<Vec<_>>()
        .join(",")
}

/// The kept page with a filter list run over it, at the resolution it was scanned at and with
/// the same compressibility the scan itself used — a picture that changed tone because somebody
/// re-read it would be worse than one that stayed behind by a second.
fn render(raw: crate::scan::Raw, asked: &[Filter]) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut raster =
        Raster::new(std::io::Cursor::new(raw.samples), raw.geom).with_filters(asked);
    jpeg::encode(
        &mut out,
        &mut raster,
        crate::scan::JPEG_QUALITY,
        raw.dpi,
    )?;
    Ok(out)
}

/// The crop box's picture when the spool has neither a preview nor the installed
/// `preview/default.jpg` — which is every test directory and every install that never
/// copied the file. It cannot be a refusal: `Scan.vue:364` polls `GET /api/v1/preview`
/// **once a second while the preview scan is still running**, and `Common.fetch` turns
/// every non-2xx body into a red notification — so a `404` here is one notification per
/// second of lamp, which is what the page showed.
///
/// Flat grey, no marks: a placeholder that looks like a scan is worse than one that looks
/// like a placeholder. Encoded rather than stored, because there is no JPEG decoder in
/// this project and no ImageMagick on the box, so a stored file could not be resized for
/// a second glass — which is the one thing the installed `default.jpg` cannot do.
fn blank_preview(server: &Server) -> Vec<u8> {
    // Half upstream's 868. The encode is not the reason — 868 x 1195 grey costs about 30 ms on
    // the box either way — it is that the page reads only the ratio out of this picture
    // (`_resizePreview` sizes the box from the device, `Scan.vue:329-343`) and 434 says the same
    // thing in 4.7 KB instead of 12.7. A flat colour stretched by the browser is still flat.
    const WIDTH: u32 = 434;
    let (wide, tall) = server
        .scanners()
        .first()
        .map(|s| s.glass_px300())
        .unwrap_or((210.0, 297.0));
    let height = if wide > 0.0 && tall > 0.0 {
        (f64::from(WIDTH) * tall / wide).round() as u32
    } else {
        1157
    }
    .clamp(1, u32::from(u16::MAX));
    let geom = Geometry {
        width: WIDTH,
        height: Some(height),
        format: Format::Gray8,
        stride: WIDTH as usize,
    };
    let mut out = Vec::new();
    let mut raster = Raster::new(
        Flat {
            left: WIDTH as usize * height as usize,
        },
        geom,
    );
    // No density claimed: the number would be a lie about a picture that is only a ratio.
    if let Err(e) = airsane_encode::jpeg::encode(&mut out, &mut raster, 70, 0) {
        eprintln!("airsand: preview: the placeholder did not encode: {e}");
        return Vec::new();
    }
    out
}

/// Endless grey, without holding the rows. A `Cursor` over `width * height` bytes would
/// allocate a megabyte to say one colour.
struct Flat {
    left: usize,
}

impl std::io::Read for Flat {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = buf.len().min(self.left);
        buf[..n].fill(0xee);
        self.left -= n;
        Ok(n)
    }
}

/// `POST /api/v1/preview`: scan the asked-for area at the preview resolution and leave
/// it for the crop box. Same request body as a scan, and the answer is `{}` — the page
/// follows it with the `GET`, which is where the picture actually travels.
///
/// The resolution is the daemon's, not the page's: upstream's `config.previewResolution`
/// is 100 dpi and the front end sends the *scan* resolution in this body, so taking the
/// number from the request would preview at 1200 and light the lamp for a second.
fn create_preview(server: &Server, request: &Request) -> Response {
    let Ok(body) = serde_json::from_slice::<Json>(&request.body) else {
        return failed(400, "the preview body is not JSON");
    };
    let Some(spool) = server.spool() else {
        return failed(501, "this daemon has nowhere to keep a preview (--spool)");
    };
    let Some(scanner) = pick(server, &body) else {
        return failed(503, "no scanner to preview with");
    };
    let mut settings = ticket(body.get("params"), Doc::Jpeg, PREVIEW_DPI);
    // No filters on this ticket, and the page kept whole: the picture the crop box draws is
    // rendered from it whenever the list changes, so a preview scanned *with* a filter baked in
    // could never be shown without it. What the sliders and the device's own tone options say
    // still applies here, because those are the scan rather than the pixels after it.
    settings.raw = true;
    let job = match server.jobs().take(&scanner, settings, None) {
        Ok(job) => job,
        Err(e) => return failed(e.status(), server.refused(&scanner, &e)),
    };
    let mut response = match job.next_document() {
        Ok(response) => response,
        Err(e) => {
            let why = job.detail();
            server.jobs().remove(job.id());
            return failed(e.status(), why);
        }
    };
    if let Err(e) = spool.save_preview(&mut response) {
        eprintln!("airsand: preview: {e}");
        server.jobs().remove(job.id());
        return failed(500, format!("the preview could not be kept: {e}"));
    }
    // The rows went past once, and this is the only moment all of them exist. Without the kept
    // page the picture is still the one above — it just costs the lamp to change.
    match job.take_raw() {
        Some(raw) => {
            if let Err(e) = spool
                .save_preview_raw(&raw)
                .and_then(|()| spool.save_preview_key(""))
            {
                eprintln!("airsand: preview: {e}");
            }
        }
        None => eprintln!(
            "airsand: preview: the page was not kept, so a filter change costs a scan"
        ),
    }
    server.jobs().remove(job.id());
    ok(json!({}))
}

/// `DELETE /api/v1/preview`, answered as the `FileInfo` of the file that went, which is
/// what upstream returns. `{}` is the answer when there was no preview to delete: the
/// front end only checks that the request did not fail.
fn preview_deleted(spool: Option<&crate::spool::Spool>, request: &Request) -> Response {
    match spool.and_then(crate::spool::Spool::take_preview) {
        Some(entry) => {
            eprintln!(
                "airsand: {}: deleted {} ({} B) from the spool",
                who(request),
                entry.name,
                entry.size
            );
            ok(entry.json())
        }
        None => ok(json!({})),
    }
}

/// Which press of the batch a body is asking for, in the words the front end uses:
/// `data.index || 1` (`request.js:51-52`). A client that names no press, or names press 0, is
/// asking for the first page; `-1` is the dialog's 完成 and stays negative.
fn index_of(body: &Json) -> i32 {
    match body.get("index").and_then(Json::as_i64) {
        None | Some(0) => 1,
        Some(press) => press as i32,
    }
}

/// The filters a scan body names, in the order they run, with a word in the log for any that has
/// no filter behind it.
///
/// Only the scan route reads this. A preview is not filtered at all: the page it scans is kept
/// whole and every list the crop box asks for is run over it at read time, by `query_filters`,
/// which is why a filter can change without the lamp — and why the stored preview is the
/// unfiltered sheet rather than the tone-corrected one the sheet will become.
fn filters_of(device: &str, body: &Json) -> Vec<Filter> {
    let names: Vec<&str> = body
        .get("filters")
        .and_then(Json::as_array)
        .map(|list| list.iter().filter_map(Json::as_str).collect())
        .unwrap_or_default();
    let (asked, unknown) = airsane_encode::filters::resolve(&names);
    if !unknown.is_empty() {
        eprintln!(
            "airsand: {}: no filter named {}",
            device,
            unknown.join(", ")
        );
    }
    asked
}

/// `POST /api/v1/scan`. The body names a device, an area, a pipeline, the batch mode the
/// settings page offers, and which press of that batch the request is.
///
/// What comes back is either the file the scan became or, for a batch still collecting sheets,
/// the press number and a picture of the page. That distinction is the whole protocol:
/// `ui/src/components/Scan.vue:565` opens the batch dialog on a response containing `index` and
/// goes to the Files page on one that does not, and `BatchDialog.vue:14` draws `image` as
/// `data:image/jpeg;base64,`.
fn scan(server: &Server, request: &Request) -> Response {
    let Ok(body) = serde_json::from_slice::<Json>(&request.body) else {
        return failed(400, "the scan body is not JSON");
    };
    let Some(spool) = server.spool() else {
        return failed(501, "this daemon has nowhere to keep a scan (--spool)");
    };
    let Some(scanner) = pick(server, &body) else {
        return failed(503, "no scanner is attached");
    };
    let asked = body
        .get("pipeline")
        .and_then(Json::as_str)
        .unwrap_or("JPG | @:pipeline.high-quality");
    let Some(made) = pipeline(asked) else {
        return failed(400, format!("no matching pipeline: {asked}"));
    };
    if made.ocr && server.ocr().is_none() {
        // The name is on the list only when a worker exists to answer it, so getting here means a
        // client remembered a pipeline this daemon was built without. Said as a refusal rather
        // than run as a plain scan: the person asked for a text layer.
        return failed(
            501,
            "this daemon has no OCR worker (--ocr=false, or no spool to hand a child its pages)",
        );
    }
    let batch = body.get("batch").and_then(Json::as_str).unwrap_or("none");
    let index = index_of(&body);
    let step = Step::read(batch, index);
    // An OCR scan is a batch of one: the child reads page files, and the only route that writes
    // page files is the batch's. `Step::Last` is that route for a single sheet — one press, the
    // tray emptied if the source is the tray, then the document of what came — so a plain press
    // of 扫描 with the ocr pipeline named costs one extra rename and nothing else.
    let step = if made.ocr && matches!(step, Step::One) {
        Step::Last
    } else {
        step
    };
    let params = body.get("params");
    let dpi = params
        .and_then(|p| p.get("resolution"))
        .and_then(Json::as_f64)
        .unwrap_or_else(|| scanner.default_resolution());
    let device = scanner.device_name().to_string();
    if matches!(step, Step::Stop) {
        // Dropping the last handle is what deletes the directory (`Batch::drop`), so the answer is
        // the count rather than a promise. No device is opened, no page is asked for, and a batch
        // already gone is answered the same as one that was never started: the dialog is closing,
        // and failing it for that would be a notification about nothing.
        let dropped = server.jobs().drop_batches(&device);
        eprintln!("airsand: {device}: batch cancelled, {dropped} run(s) released");
        return ok(json!({ "dropped": dropped }));
    }
    // A batch is a directory of pages, not a running scan: this box's backend answers only the
    // first `sane_start` of a `sane_open` on the glass, so the press after the first cannot be the
    // same session. What survives a press is what it wrote, keyed by the device that wrote it.
    let open = match step {
        // A plain scan is its own business, and the first press starts a batch over. Neither
        // continues a run, so the block below is what decides their batch directory.
        Step::One => None,
        _ if index == 1 => None,
        _ => server.jobs().take_batch(&device),
    };
    if matches!(step, Step::Done) {
        // 完成 asks the lamp for nothing: it makes the document of the pages the run already
        // holds, and holds no device while it does.
        let Some(run) = open else {
            // A dialog left over from a batch that has since timed out. Refused before it costs a
            // child process, and it does not touch the device.
            return failed(400, format!("{device} has no batch to finish"));
        };
        return finish(server, spool, &run, made.ocr, dpi as u32);
    }
    if open.is_none() {
        // A press that starts a scan lets go of the batch this device was collecting. That is the
        // wipe of the other implementation's temp directory on `firstPass`: pages of a document
        // nobody came back for are not pages of this one.
        let released = server.jobs().drop_batches(&device);
        if released > 0 {
            eprintln!("airsand: {device}: {released} unfinished batch released");
        }
    }
    // Every press is an open of its own, the first included, and #49's patience on that open is
    // what covers the goodbye of the press before it.
    let mut settings = ticket(params, step.doc(&made), dpi);
    settings.quality = Some(made.quality);
    settings.compression = made.compression;
    settings.lossless = made.lossless;
    settings.filters = filters_of(&device, &body);
    // The Files page shows one picture per row and this daemon cannot read a JPEG back,
    // so the row's picture has to come out of the rows this scan is made of.
    settings.thumb = true;
    // A manual batch's press answers with a picture of the sheet for the dialog to draw at the
    // width of its card, and the row's 256 px is not that: the same rows go through a second tee
    // aimed at the page's own width. Nothing else asks for it — a plain scan is filed and shown on
    // the Files page, and a collate press answers with a press number and nothing else.
    settings.press = batch == "manual" && index > 0;
    let job = match server.jobs().take(&scanner, settings, None) {
        Ok(job) => job,
        Err(e) => {
            if let Some(run) = open {
                server.jobs().put_batch(&device, run);
            }
            return failed(e.status(), server.refused(&scanner, &e));
        }
    };
    if matches!(step, Step::One) {
        return single(server, spool, &device, &job, &made);
    }
    let run = match open {
        Some(run) => run,
        None => {
            let dir = match spool.batch(job.id()) {
                Ok(dir) => dir,
                Err(e) => {
                    server.jobs().remove(job.id());
                    return failed(500, format!("the batch could not be kept: {e}"));
                }
            };
            Arc::new(Mutex::new(Batch::new(
                dir,
                page_doc(&made),
                made.doc,
                collate(batch),
            )))
        }
    };
    // What one press writes is the batch's answer, not the request's, because the pages already on
    // disk are that format. The dropdown is behind a modal dialog, so a difference here is another
    // tab or an older page.
    let page = held(&run).page();
    if page != page_doc(&made) {
        eprintln!(
            "airsand: {device}: the batch keeps its {} pages, not the {asked} asked for now",
            page.mime()
        );
    }
    if index > 0 {
        held(&run).retake(index);
        match press(&job, spool, &run, index, page, &device) {
            Ok(shown) => {
                // The press is over and its child with it: unlike the other implementation's
                // dialog, this one has nothing to keep open between sheets.
                server.jobs().remove(job.id());
                if matches!(step, Step::Pass) {
                    // The dialog's next press. The pages go back to the registry, where the press
                    // after this one will look for them, and the picture goes back only for a
                    // manual batch because that is all upstream sends
                    // (`scan-controller.js:96-101`) — a collate press is the person turning a stack
                    // over rather than checking a page.
                    server.jobs().put_batch(&device, Arc::clone(&run));
                    let mut answer = json!({ "index": index });
                    if batch == "manual" {
                        if let Some(jpeg) = shown {
                            answer["image"] = Json::String(base64(&jpeg));
                        }
                    }
                    return ok(answer);
                }
            }
            Err((status, why)) => {
                // The sheets that came are the person's pages: the run keeps them, and the press
                // that failed can be made again.
                server.jobs().put_batch(&device, Arc::clone(&run));
                server.jobs().remove(job.id());
                return failed(status, why);
            }
        }
    }
    // A negative press never gets here: the guard above has already answered the one that would
    // have no batch, and every press past that has put its sheets down.
    finish(server, spool, &run, made.ocr, dpi as u32)
}

/// The pages of a run, which the route borrows one operation at a time: a press holds this lock
/// for the length of a sheet, and `sweep` reads the clock of every run on every `ScannerStatus` a
/// waiting browser polls.
fn held(run: &Arc<Mutex<Batch>>) -> MutexGuard<'_, Batch> {
    run.lock().unwrap_or_else(|e| e.into_inner())
}

/// What one press of the scan button asks for, read off the same two fields upstream's
/// `scan-controller.js:38-43` reads: `performScan` is a press number above zero, and `finishUp`
/// says this is the last sheet.
#[derive(Clone, Copy)]
enum Step {
    /// One page, filed as one scan. The press that never opens the dialog, and the answer a
    /// client that says nothing about batches gets.
    One,
    /// A page of a batch that is not finished: answer with the press number, which is what keeps
    /// the dialog open for the next sheet.
    Pass,
    /// The last sheet, then the document of the whole batch. The two collate modes end at their
    /// second press and an automatic run ends at its first, because the tray is what makes the
    /// pages.
    Last,
    /// Nothing more to scan: make the document of what the batch already holds. The dialog's
    /// 完成 on a manual batch.
    Done,
    /// Nothing more to scan and nothing to make of it: let go of the batch this device was
    /// collecting, which is the dialog's 取消. Upstream's cancel closes the dialog and tells the
    /// server nothing — it can, because its `data/temp` is wiped by the next `firstPass` — while
    /// this daemon's pages sit in a `.batch-…` directory that only the batch's own owner deletes.
    /// Without this the abandoned pages waited for `Jobs::sweep` to be reached by some later scan,
    /// and for `Spool::sweep` an hour after that.
    Stop,
}

impl Step {
    /// The three booleans of the other implementation, in the shape a route can branch on.
    /// `index` has already had `data.index || 1` applied.
    fn read(batch: &str, index: i32) -> Step {
        if batch == "cancel" {
            // Said before the press number, because a cancel carries whatever `index` the run had
            // reached and it means the same thing at any of them.
            return Step::Stop;
        }
        if index < 0 {
            // Whatever the mode, a negative press is the dialog saying it is done.
            return Step::Done;
        }
        match batch {
            "manual" => Step::Pass,
            "auto-collate-standard" | "auto-collate-reverse" => Step::collate(index),
            // Every sheet the tray holds, in one request, ending in one document.
            "auto" => Step::Last,
            _ => Step::One,
        }
    }

    /// Upstream finishes a collate run at its second pass: the person has turned the stack over
    /// by then and there is nothing left to ask about. A press past that is answered as the
    /// finish it is standing for.
    fn collate(index: i32) -> Step {
        if index > 1 {
            Step::Last
        } else {
            Step::Pass
        }
    }

    /// The format the ticket is written for: what was asked for, except in a batch, where a
    /// press makes one page of the document rather than a document of its own.
    fn doc(self, made: &Pipeline) -> Doc {
        match self {
            Step::One => made.doc,
            _ => page_doc(made),
        }
    }
}

/// The page a press of a batch writes, out of the document the batch will become.
///
/// PDF carries no TIFF, so the lossless page a person means when they pick
/// `PDF (TIF | 无压缩)` is a PNG: its IDAT payloads are already the one zlib stream of
/// PNG-filtered rows that `/FlateDecode` with `/Predictor 15` asks a decoder to undo, which is
/// what lets the document be built around the bytes the encoder just made (`#72`).
fn page_doc(made: &Pipeline) -> Doc {
    match made.doc {
        Doc::Pdf if made.lossless => Doc::Png,
        Doc::Pdf => Doc::Jpeg,
        other => other,
    }
}

/// The collate rule a batch mode names, if it names one: `Some(true)` is the standard rule,
/// which lays the second pass down reversed.
fn collate(batch: &str) -> Option<bool> {
    match batch {
        "auto-collate-standard" => Some(true),
        "auto-collate-reverse" => Some(false),
        _ => None,
    }
}

/// One page, filed as one scan: the route this daemon had before there were presses, kept as
/// the code it was because a plain scan should not write a file twice to do what it always did.
fn single(
    server: &Server,
    spool: &Spool,
    device: &str,
    job: &Arc<Job>,
    made: &Pipeline,
) -> Response {
    let mut response = match job.next_document() {
        Ok(response) => response,
        Err(e) => {
            // The backend's own words, which is the only thing that separates an empty
            // tray from a wedged one.
            let why = why_not(job, device);
            server.jobs().remove(job.id());
            return failed(e.status(), why);
        }
    };
    let mut staged = match spool.stage(made.doc.extension()) {
        Ok(staged) => staged,
        Err(e) => {
            server.jobs().remove(job.id());
            return failed(500, format!("the scan could not be kept: {e}"));
        }
    };
    if let Err(e) = staged.write(&mut response) {
        // The page stopped mid-write — unplugged, cancelled, out of space. `Staged`'s
        // drop takes the partial file with it, and the job's own write guard has already
        // given the device back, which is the whole reason this is not a `unwrap_or`.
        eprintln!("airsand: {device} stopped mid-page: {e}");
        server.jobs().remove(job.id());
        return failed(500, format!("the scan stopped: {e}"));
    }
    let entry = match staged.finish() {
        Ok(entry) => entry,
        Err(e) => {
            server.jobs().remove(job.id());
            return failed(500, format!("the scan could not be filed: {e}"));
        }
    };
    // The row's picture, from the rows this scan was made of. Said and walked past on
    // failure: a Files row without a picture is what this build did until today, and it
    // is better than a scan that reports an error after it was kept.
    if let Some(jpeg) = job.take_thumb() {
        if let Err(e) = spool.save_thumb(&entry.name, &jpeg) {
            eprintln!("airsand: {}: thumbnail {e}", entry.name);
        }
    }
    server.jobs().remove(job.id());
    ok(json!({ "file": entry.json() }))
}

/// The pages of one press, written into the batch directory.
///
/// The sheet on the glass is one page; everything the tray holds is one page each, which is what
/// the other implementation's `--batch <stem>-{index}-%04d.tif` means for one pass of an
/// automatic run. Each page is staged, written and renamed before the next is asked for, so the
/// box holds one page at a time rather than a document's worth of them.
///
/// Returns the picture of the first page of the press, which is the dialog's preview of the
/// sheet that just came off the glass.
fn press(
    job: &Arc<Job>,
    spool: &Spool,
    run: &Arc<Mutex<Batch>>,
    index: i32,
    page: Doc,
    device: &str,
) -> Result<Option<Vec<u8>>, (u16, String)> {
    let dir = held(run).dir().to_path_buf();
    let mut sheets = 0u32;
    let mut shown = None;
    loop {
        let mut response = match job.next_document() {
            Ok(response) => response,
            Err(e) if sheets == 0 => return Err((e.status(), why_not(job, device))),
            Err(_) => {
                // The tray went empty, or the device went away, in the middle of a stack. The
                // sheets that came are the person's pages, so the press ends here rather than
                // undoing itself.
                eprintln!(
                    "airsand: {device}: pass {index} stopped after {sheets} page(s): {}",
                    job.detail()
                );
                break;
            }
        };
        let mut staged = match spool.stage_pass(&dir, index, sheets + 1, page.extension()) {
            Ok(staged) => staged,
            Err(e) => return Err((500, format!("the page could not be kept: {e}"))),
        };
        if let Err(e) = staged.write(&mut response) {
            eprintln!("airsand: {device} stopped mid-page: {e}");
            return Err((500, format!("the scan stopped: {e}")));
        }
        let Ok(entry) = staged.finish() else {
            // The page encoded and could not be renamed onto its name. Nothing is accounted
            // for, so the batch still has no page at this number and the press can be made again.
            return Err((500, "the page could not be kept".to_string()));
        };
        let thumb = job.take_thumb();
        let press = job.take_press();
        if sheets == 0 {
            // The dialog draws one picture per press, that of the sheet on the glass, and it
            // draws it at the width of its card: the wide copy is for it, the row's stays with
            // the page. A press that was ticketed without one — a feeder's, where the person is
            // not checking a sheet — falls back to the row's rather than answering with nothing.
            shown = press.or_else(|| thumb.clone());
        }
        held(run).add(
            index,
            Sheet {
                path: entry.path,
                thumb,
            },
        );
        sheets += 1;
        if !job.feeder() {
            break;
        }
    }
    Ok(shown)
}

/// What an archive of a batch's pages is filed as and answered as. `zip` is not a format anyone
/// asks for — it is what several one-page images become ([`packed`]) — so it is named here rather
/// than made another member of [`Doc`], which is the list of things a client can request.
const EXT_ARCHIVE: &str = "zip";
const MIME_ARCHIVE: &str = "application/zip";

/// The end of a batch: turn its pages into one document, or into one archive of the pages, or into
/// one scan of its own when the run never got past a sheet.
///
/// The pages are the ones the presses put on disk, in the order the run says they go; dropping the
/// run at the end of this takes the directory with them, which is why a batch that was finished,
/// stopped, or swept leaves nothing behind.
fn finish(
    server: &Server,
    spool: &Spool,
    run: &Arc<Mutex<Batch>>,
    ocr: bool,
    dpi: u32,
) -> Response {
    let batch = held(run);
    let pages = batch.ordered();
    if pages.is_empty() {
        return failed(400, "the batch has no pages");
    }
    let doc = batch.document();
    match doc {
        // A batch of JPEGs or PNGs is the sheets it was made of, and the one thing several whole
        // pictures can become together is an archive — which is what the other implementation
        // makes of them (`scan-controller.js:99-104`, `archive.zip` as soon as the pipeline leaves
        // two files behind). One page needs no container: it is the file a scan already was.
        Doc::Jpeg | Doc::Png if pages.len() == 1 => filed(spool, pages[0], doc),
        Doc::Jpeg | Doc::Png => packed(spool, &pages),
        _ => merged(server, spool, &pages, doc, ocr, dpi),
    }
}

/// One page of a batch, filed as the scan it already is.
///
/// This is where a manual run of one sheet ends, and it is deliberately the same answer a plain
/// scan gives: an archive of one member is a file inside a file, and the person wanted a picture.
fn filed(spool: &Spool, page: &Sheet, doc: Doc) -> Response {
    let Ok(entry) = spool.keep(&page.path, doc.extension()) else {
        return failed(500, "the page could not be filed");
    };
    if let Some(jpeg) = &page.thumb {
        if let Err(e) = spool.save_thumb(&entry.name, jpeg) {
            eprintln!("airsand: {}: thumbnail {e}", entry.name);
        }
    }
    ok(json!({ "file": entry.json() }))
}

/// The batch's pages as one archive, filed like any other scan.
///
/// Nothing is decoded and nothing is re-squeezed: a member is the page's own bytes, stored, with
/// the length and the CRC-32 the header states in front of them. Both are taken by walking each
/// file once before the archive is opened — cheaper than the alternative of a placeholder header
/// and a trailing descriptor, and on a box with 931 MB a page is never in memory to begin with.
///
/// The pages are copied rather than moved: they belong to the batch's directory, which the release
/// of the run at the end of [`finish`] takes with it, and the archive is what has to outlive that.
fn packed(spool: &Spool, pages: &[&Sheet]) -> Response {
    let mut held = Vec::with_capacity(pages.len());
    for sheet in pages {
        let name = sheet
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        let Ok(mut file) = std::fs::File::open(&sheet.path) else {
            // The pages of a batch are the ones this daemon wrote, so a page that cannot be read is
            // a disk that went, not a request that was wrong.
            return failed(500, format!("'{name}' could not be opened"));
        };
        let Ok(crc) = zip::digest(&mut file) else {
            return failed(500, format!("'{name}' could not be read"));
        };
        let Ok(len) = file.metadata().map(|m| m.len()) else {
            return failed(500, format!("'{name}' could not be measured"));
        };
        if file.seek(SeekFrom::Start(0)).is_err() {
            return failed(500, format!("'{name}' could not be rewound"));
        }
        held.push(Page { name, len, crc, file });
    }
    let mut staged = match spool.stage(EXT_ARCHIVE) {
        Ok(staged) => staged,
        Err(e) => return failed(500, format!("the archive could not be kept: {e}")),
    };
    let count = held.len();
    let mut archive = Response::stream(200, MIME_ARCHIVE, move |w| {
        let mut members = held
            .iter_mut()
            .map(|page| zip::Member {
                name: page.name.as_str(),
                len: page.len,
                crc: page.crc,
                body: &mut page.file,
            })
            .collect::<Vec<_>>();
        zip::merge(w, &mut members)?;
        eprintln!("airsand: {count} pages as one archive");
        Ok(())
    });
    if let Err(e) = staged.write(&mut archive) {
        eprintln!("airsand: the batch archive stopped: {e}");
        return failed(500, format!("the archive could not be written: {e}"));
    }
    let Ok(entry) = staged.finish() else {
        return failed(500, "the archive could not be filed");
    };
    // The row's picture is the first page's, as it is for a merged document. The other
    // implementation answers no thumbnail for a `.zip` (`api.js:133`) because it has to make one
    // out of the archive with ImageMagick; this daemon has the page's already in hand.
    if let Some(jpeg) = pages[0].thumb.as_ref() {
        if let Err(e) = spool.save_thumb(&entry.name, jpeg) {
            eprintln!("airsand: {}: thumbnail {e}", entry.name);
        }
    }
    ok(json!({ "file": entry.json() }))
}

/// One filed page on its way into an archive: the reader, what [`zip::digest`] counted over it, and
/// the name it is stored under — which is the batch's own (`1.jpg`, `2-1.png`), never a person's.
struct Page {
    name: String,
    len: u64,
    crc: u32,
    file: std::fs::File,
}

/// The batch's pages as one document, filed like any other scan.
fn merged(
    server: &Server,
    spool: &Spool,
    pages: &[&Sheet],
    doc: Doc,
    ocr: bool,
    dpi: u32,
) -> Response {
    let mut held = Vec::with_capacity(pages.len());
    for sheet in pages {
        match carried(&sheet.path, doc) {
            Ok(page) => held.push(page),
            // The pages of a batch are the ones this daemon wrote, so a page that cannot be
            // read is a disk that went, not a request that was wrong.
            Err(e) => return failed(500, e),
        }
    }
    let mut staged = match spool.stage(doc.extension()) {
        Ok(staged) => staged,
        Err(e) => return failed(500, format!("the document could not be kept: {e}")),
    };
    let mut document = document(held, doc);
    if let Err(e) = staged.write(&mut document) {
        eprintln!("airsand: the batch document stopped: {e}");
        return failed(500, format!("the document could not be written: {e}"));
    }
    let Ok(entry) = staged.finish() else {
        return failed(500, "the document could not be filed");
    };
    // The row's picture is the first page's, which is what a person sees of a document in the
    // Files list.
    if let Some(jpeg) = pages[0].thumb.as_ref() {
        if let Err(e) = spool.save_thumb(&entry.name, jpeg) {
            eprintln!("airsand: {}: thumbnail {e}", entry.name);
        }
    }
    // The child is asked last, once the document is filed under its name: the pages it reads are
    // these sheets, and they go out of existence with the batch directory. Copied aside rather
    // than moved, because a copy that fails leaves the person their scan while a moved page that
    // half-copied leaves them nothing.
    if ocr {
        let held = pages.iter().map(|sheet| sheet.path.clone()).collect::<Vec<_>>();
        match server.ocr() {
            Some(queue) => {
                if let Err(e) = queue.offer(&entry.name, &entry.path, &held, dpi) {
                    // Said in the row as well as the journal: the file arrived, the thing asked
                    // for on top of it did not, and the difference is not visible in the bytes.
                    queue.note(&entry.name, crate::ocr::State::Failed(e.clone()));
                    eprintln!("airsand: {}: ocr {e}", entry.name);
                }
            }
            None => eprintln!("airsand: {}: no ocr worker to ask", entry.name),
        }
    }
    ok(json!({ "file": with_ocr(server, &entry) }))
}

/// A filed scan's JSON with the OCR state on it, when this daemon has one to report. The key is
/// ours rather than upstream's: its OCR happens inside the scan request, so by the time a file is
/// listed there is nothing left to say about it. Ours arrives minutes later, which is a thing the
/// Files row has to be able to show.
fn with_ocr(server: &Server, entry: &Entry) -> Json {
    let mut json = entry.json();
    if let Some(state) = server
        .ocr()
        .and_then(|queue| queue.state(&entry.name))
    {
        json["ocr"] = crate::ocr::json(&state);
    }
    json
}

/// What the backend's refusal actually said, naming the device when it said nothing.
fn why_not(job: &Job, device: &str) -> String {
    let why = job.detail();
    if why.is_empty() {
        format!("{device} produced no page")
    } else {
        why
    }
}

/// A filed page on its way into a document: the reader, how long its bytes are, and the facts
/// a PDF has to state around them without opening them.
struct Carried {
    name: String,
    body: Body,
    /// Bytes of `body`, which becomes the stream's `/Length`. A length that lies produces a
    /// broken cross-reference table, so it comes from the file rather than from a guess.
    len: u64,
    /// What the page's own header says it is. A TIFF page keeps all of that in its IFD, which
    /// [`tiff::merge`] reads again, so a TIFF leaves this empty.
    image: Option<Image>,
}

/// One page of a PDF: the geometry its dictionary states, and the packing the bytes are in.
struct Image {
    width: u32,
    height: u32,
    components: u8,
    dpi: u16,
    filter: pdf::Filter,
}

/// Where a page's bytes come from: the whole file, or the compressed rows inside a PNG.
enum Body {
    File(std::fs::File),
    Rows(png::Idat<std::fs::File>),
}

impl Read for Body {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Body::File(file) => file.read(buf),
            Body::Rows(rows) => rows.read(buf),
        }
    }
}

impl Seek for Body {
    fn seek(&mut self, from: SeekFrom) -> std::io::Result<u64> {
        match self {
            Body::File(file) => file.seek(from),
            // A PNG's rows are its IDAT payloads walked once, forwards. The only reader here
            // that asks to seek is a TIFF's, and a PNG page never reaches it.
            Body::Rows(_) => Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "a PNG page's rows are walked once, not sought",
            )),
        }
    }
}

/// Open one filed page and read what a document has to know about it, without reading the page.
///
/// The head of the file is enough for every header written in front of a page's data — a JPEG's
/// start-of-frame, a PNG's `IHDR` and its chunk table, a TIFF's first IFD — and everything past
/// it is copied by the writer unseen. Reading a page into memory to check it is what this exists
/// to avoid.
fn carried(path: &Path, doc: Doc) -> Result<Carried, String> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string();
    let mut file = std::fs::File::open(path)
        .map_err(|e| format!("'{name}' could not be opened: {e}"))?;
    let len = file
        .metadata()
        .map(|m| m.len())
        .map_err(|e| format!("'{name}' could not be measured: {e}"))?;
    let mut head = Vec::new();
    if let Err(e) = file.by_ref().take(512).read_to_end(&mut head) {
        return Err(format!("'{name}' could not be read: {e}"));
    }
    // The check left the reader wherever its header ended; the writer wants the page from its
    // first byte.
    if let Err(e) = file.seek(SeekFrom::Start(0)) {
        return Err(format!("'{name}' could not be rewound: {e}"));
    }
    Ok(match doc {
        Doc::Pdf => {
            if head.starts_with(&[137, b'P', b'N', b'G']) {
                // The lossless page the scan route writes. Its IDAT payloads are one zlib stream
                // of filtered rows, which is what `/FlateDecode` with `/Predictor 15` asks for,
                // so the rows are what the document copies — and what it has to state as the
                // `/Length`, which a file size is not.
                let rows = png::Idat::open(file)
                    .map_err(|e| format!("'{name}' is a PNG this daemon cannot carry: {e}"))?;
                let (width, height, components, dpi, bit_depth, len) = (
                    rows.width,
                    rows.height,
                    rows.colors,
                    rows.dpi,
                    rows.bit_depth,
                    rows.len,
                );
                Carried {
                    name,
                    len,
                    image: Some(Image {
                        width,
                        height,
                        components,
                        dpi,
                        filter: pdf::Filter::Png { bit_depth },
                    }),
                    body: Body::Rows(rows),
                }
            } else {
                let Some(frame) = jpeg::header(&head) else {
                    return Err(format!(
                        "'{name}' is neither a JPEG nor a PNG, and a PDF is built from those"
                    ));
                };
                if !matches!(frame.components, 1 | 3) {
                    return Err(format!(
                        "'{name}' has {} samples per pixel; a PDF image is grey or RGB",
                        frame.components
                    ));
                }
                Carried {
                    name,
                    len,
                    image: Some(Image {
                        width: frame.width,
                        height: frame.height,
                        components: frame.components,
                        dpi: frame.dpi,
                        filter: pdf::Filter::Jpeg,
                    }),
                    body: Body::File(file),
                }
            }
        }
        _ => {
            if let Err(e) = tiff::pages(&mut tiff::Sheet { tiff: &mut file }) {
                return Err(format!("'{name}' {e}"));
            }
            Carried {
                name,
                len,
                image: None,
                body: Body::File(file),
            }
        }
    })
}

/// The document a set of filed pages makes, one page in memory at a time.
///
/// Answered as a stream, which is what lets `POST /api/v1/merge` hand it to a socket and a
/// batch's last press hand it to the spool with the same code. Nothing is decoded and nothing is
/// re-encoded, because a scan that went through a JPEG decoder on this box would cost memory the
/// box does not have and would come out of the encoder a little softer than it went in: a PDF
/// takes a JPEG page verbatim as a `/DCTDecode` image and a PNG page as its own `/FlateDecode`
/// stream, and a TIFF takes whole strips and re-points the table at them.
fn document(mut pages: Vec<Carried>, doc: Doc) -> Response {
    let count = pages.len();
    // The resolution a page is printed at when its own header states none, taken from the page
    // the document starts with. A page that does name one keeps it: the same 300 pixels are an
    // inch of paper at 300 dpi and two at 150, and one dpi for the whole document is a size a
    // viewer cannot undo.
    let dpi = pages
        .first()
        .and_then(|page| page.image.as_ref())
        .map_or(0, |image| image.dpi);
    let mime = doc.mime();
    let extension = doc.extension();
    Response::stream(200, mime, move |w| {
        let written = match doc {
            Doc::Pdf => {
                let mut sources = Vec::with_capacity(count);
                for page in pages.iter_mut() {
                    let Some(image) = &page.image else {
                        // Only a page that was checked as a TIFF can get here, and a page of one
                        // document cannot be the other kind. A `/Width` of nothing would put a
                        // hole in the object table, so the document stops rather than describing
                        // a page it cannot see.
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            format!("'{}' is not an image page", page.name),
                        ));
                    };
                    let (width, height, components, page_dpi, filter) = (
                        image.width,
                        image.height,
                        image.components,
                        image.dpi,
                        image.filter,
                    );
                    sources.push(pdf::Source {
                        width,
                        height,
                        components,
                        dpi: page_dpi,
                        len: page.len,
                        // Whichever of the two codings the page arrived in, said by the page
                        // rather than assumed: the scan route files a JPEG, a PNG, or the rows a
                        // person asked to keep lossless.
                        filter,
                        body: &mut page.body,
                    });
                }
                pdf::merge(w, &mut sources, dpi)?
            }
            _ => {
                let mut sheets = pages
                    .iter_mut()
                    .map(|page| tiff::Sheet { tiff: &mut page.body })
                    .collect::<Vec<_>>();
                tiff::merge(w, &mut sheets)?
            }
        };
        eprintln!("airsand: {count} pages as {extension} of {written} page(s)");
        Ok(())
    })
}

/// `POST /api/v1/merge` — `{files: [...], format: "pdf"}`, the selected Files rows turned
/// into one document.
///
/// This is #57's promise, and it is a narrow one: the answer is built out of the bytes already
/// on disk. See [`document`] for what that means for each page, and [`carried`] for the checks.
///
/// Every refusal happens before the status line. The document is streamed, and a page that turns
/// out to be something else once three hundred kilobytes are on the socket cannot be called back
/// into a 400 — hence each file is opened, and each header checked, first.
fn merge(server: &Server, request: &Request) -> Response {
    let Some(spool) = server.spool() else {
        return failed(501, "this daemon merges the scans it kept (--spool)");
    };
    let Ok(body) = serde_json::from_slice::<Json>(&request.body) else {
        return failed(400, "the merge body is not JSON");
    };
    let Some(names) = body.get("files").and_then(Json::as_array) else {
        return failed(400, "a merge needs a files list");
    };
    if names.is_empty() {
        return failed(400, "a merge of nothing is not a document");
    }
    let format = body.get("format").and_then(Json::as_str).unwrap_or("pdf");
    // A merged JPEG or PNG is one page, which is the file the scan route already made.
    let doc = match Doc::parse(format) {
        Ok(doc @ (Doc::Pdf | Doc::Tiff)) => doc,
        Ok(other) => return failed(400, format!(
            "{} holds one page; a merged document is a PDF or a TIFF",
            other.mime()
        )),
        Err(other) => return failed(400, format!("no document is made of {other}")),
    };
    let mut pages = Vec::with_capacity(names.len());
    for name in names {
        let Some(name) = name.as_str() else {
            return failed(400, format!("{name} is not a file name"));
        };
        let Some(entry) = spool.find(name) else {
            return failed(404, format!("File '{name}' does not exist"));
        };
        // A file that was listed a moment ago and then could not be read went in between: the
        // person whose page it was, or retention, deleted it while this request was being built.
        match carried(&entry.path, doc) {
            Ok(page) => pages.push(page),
            Err(e) => return failed(400, e),
        }
    }
    let extension = doc.extension();
    let mut response = document(pages, doc);
    // The name a browser saves under. Upstream has no merge, so there is no convention to
    // copy; `merged.tif` says what it is without pretending to be a scan.
    response = response.with_header(
        "Content-Disposition",
        format!("attachment; filename=\"merged.{extension}\""),
    );
    response.with_header("Cache-Control", "no-store")
}

/// The request's device: the one it names, or the only one there is. A front end
/// that posts a `deviceId` from an older `/api/v1/context` — a scanner renamed, or a
/// second one that came and went — gets the one it asked for or none at all, and the
/// 503 says so, rather than silently scanning a different glass.
fn pick(server: &Server, body: &Json) -> Option<Arc<Scanner>> {
    let wanted = body
        .get("params")
        .and_then(|p| p.get("deviceId"))
        .and_then(Json::as_str);
    let scanners = server.scanners();
    match wanted {
        Some(id) => scanners.into_iter().find(|s| s.device_name() == id),
        None => scanners.into_iter().next(),
    }
}

/// The ticket a `params` object describes. `dpi` is the caller's, because a preview is
/// always at the preview resolution and a scan is at the one the page selected.
fn ticket(params: Option<&Json>, doc: Doc, dpi: f64) -> Settings {
    let number = |name: &str| params.and_then(|p| p.get(name)).and_then(Json::as_f64);
    let text = |name: &str| {
        params
            .and_then(|p| p.get(name))
            .and_then(Json::as_str)
            .map(str::to_string)
    };
    Settings {
        color: text("mode"),
        dpi: Some(dpi),
        // Millimetres, said so: the page's geometry comes out of `features`, which is
        // millimetres, and `job::unit_mm` must not have to guess.
        units: Some("millimeter".into()),
        area: match (
            number("left").unwrap_or(0.0),
            number("top").unwrap_or(0.0),
            number("width").unwrap_or(0.0),
            number("height").unwrap_or(0.0),
        ) {
            (0.0, 0.0, 0.0, 0.0) => None,
            (left, top, width, height) => Some((left, top, width, height)),
        },
        slot: text("source"),
        format: Some(doc.mime().into()),
        // Neither is a colorspace question: the page says the mode in full (`Gray`, `Color`) and
        // never the depth separately, so `depth` and the standard's corner spelling of the same
        // box stay unsaid. The batch mode is read by the scan route rather than here, because it
        // decides which press this is rather than what the device is told.
        depth: None,
        region: None,
        quality: None,
        // The pipeline's half of the answer, which the caller has and this function is not
        // given: a preview is a JPEG and has no coding to name.
        compression: None,
        // Same, and the same reason: a preview has one answer and it is not a lossless one.
        lossless: false,
        // The tone sliders, on the device's own scale — `features` publishes the range the
        // page drew each slider from, so the number that comes back is already the device's
        // unit and `job::tone` only has to snap it to the option's step.
        brightness: number("brightness"),
        contrast: number("contrast"),
        // The third tone number and the one angle, both in the device's own terms: the range
        // and the word list come out of `features`, which is what the slider and the dropdown
        // were drawn from.
        threshold: number("threshold"),
        rotate: text("rotate"),
        thumb: false,
        press: false,
        raw: false,
        page: None,
        duplex: false,
        // The body's `filters` are next to `params` rather than inside it, which is the one
        // reason the caller sets them and this function leaves them empty.
        filters: Vec::new(),
        ignored: Vec::new(),
    }
}

/// A pipeline name as the format, compressibility and coding it promises. The names are
/// the front end's, including the `@:` translation keys, because that string is what
/// arrives back in `params.pipeline`.
///
/// The quality is a JPEG's: a PNG and a TIFF are lossless and ignore it. The coding is a
/// TIFF's and `None` for the rest, because "which TIFF" is a claim about how much of the
/// page this daemon has to hold before it can promise where the strips are.
/// The quality numbers are this daemon's rather than the ones the other implementation's
/// `convert -quality 92` uses: 90/75/50 are the tiers settled on against this encoder when
/// the built-in page was still the caller (`pipeline` below), and a JPEG quality is a claim
/// about one encoder's rate curve, not a unit.
fn pipeline(name: &str) -> Option<Pipeline> {
    // `@:pipeline.ocr | PDF (JPG | @:pipeline.high-quality)` is upstream's name for a scan whose
    // text layer arrives after the file does. The prefix is peeled off first because it is a step
    // in front of the container, not a third choice inside the parentheses — and because a name
    // that lost the OCR half on the way through would be exactly the quiet half-done answer this
    // function's caller cannot see.
    let (ocr, name) = match name.split_once('|') {
        Some((head, tail))
            if matches!(
                head.trim().to_ascii_lowercase().as_str(),
                "@:pipeline.ocr" | "ocr"
            ) =>
        {
            (true, tail.trim())
        }
        _ => (false, name),
    };
    // `PDF (JPG | @:pipeline.high-quality)` is a single name holding two choices: the
    // container outside the parentheses and the page inside them. It arrives verbatim
    // because the dropdown's text is the daemon's own list.
    let (outer, inner) = match name.find('(').zip(name.rfind(')')) {
        Some((open, close)) if close > open => {
            (name[..open].trim(), Some(name[open + 1..close].trim()))
        }
        _ => (name.trim(), None),
    };
    let source = inner.unwrap_or(outer);
    let (head, tail) = match source.split_once('|') {
        Some((head, tail)) => (head.trim(), tail.trim()),
        None => (source, ""),
    };
    let (doc, lossless) = match inner {
        Some(_) => {
            // Anything still in front of `PDF` is a claim about a step this daemon does not run.
            // The OCR prefix was taken off above, so what is left here is a name like
            // `TIFF (JPG | …)`: refused rather than half-done.
            if !outer.eq_ignore_ascii_case("PDF") {
                return None;
            }
            match Doc::parse(head).ok()? {
                // The page a person means when they pick the lossless container: PDF holds no
                // TIFF, so what goes into it is the PNG's own zlib stream — one squeeze, and
                // no sample thrown away on the way to it.
                Doc::Tiff => match tail {
                    "" | "@:pipeline.uncompressed" | "uncompressed" => (Doc::Pdf, true),
                    // The LZW coding is upstream's other name for this and is not a promise
                    // that can be kept: the file would be the uncompressed page's bytes
                    // called something else, which is what a dropdown must not do.
                    _ => return None,
                },
                Doc::Jpeg => (Doc::Pdf, false),
                // A PNG inside a PDF is the lossless answer by another name, and `PDF (PDF)`
                // is not a container anyone meant.
                Doc::Png | Doc::Pdf => return None,
            }
        }
        None => (Doc::parse(head).ok()?, false),
    };
    let quality = match tail {
        "@:pipeline.high-quality" | "high" => 90,
        "@:pipeline.medium-quality" | "medium" => 75,
        "@:pipeline.low-quality" | "low" => 50,
        _ => 90,
    };
    // The other half of the name, in the words the format dropdown uses. Anything else a
    // TIFF pipeline is named with is the uncompressed page: that is the coding with no
    // promise in it, and a name nobody recognised should not quietly cost a page of RAM.
    let compression = match doc {
        Doc::Tiff => Some(match tail {
            "@:pipeline.lzw-compressed" | "lzw" => tiff::Compression::Lzw,
            "@:pipeline.packbits" | "packbits" => tiff::Compression::PackBits,
            _ => tiff::Compression::None,
        }),
        _ => None,
    };
    // A text layer is written onto the pages a child can read, and the only pages it can read are
    // the JPEG ones: `OCR | PDF (TIF | …)` would be a promise to recognise a PNG through a step
    // this daemon does not run, and `OCR | JPG` has no container for the layer to live in.
    if ocr && (doc != Doc::Pdf || lossless) {
        return None;
    }
    Some(Pipeline {
        doc,
        quality,
        compression,
        lossless,
        ocr,
    })
}

/// What a pipeline name asks this daemon to make of the page.
struct Pipeline {
    doc: Doc,
    quality: u8,
    compression: Option<tiff::Compression>,
    /// The PDF's page is the scan's own rows rather than a JPEG of them, which is all the
    /// `PDF (TIF | …)` name can promise: PDF carries no TIFF.
    lossless: bool,
    /// Ask a child for the page's text after the file was delivered (#59). Only ever set
    /// together with a JPEG page inside a PDF, which is the shape that keeps the promise.
    ocr: bool,
}

/// Percent-decoding, for the one place a URL carries a name we did not choose: a
/// file the person renamed to `发票 12月.pdf` arrives as `%E5%8F%91…`, and `%20` is
/// the space every scan's name has had since the first install.
fn unescape(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' && at + 2 < bytes.len() {
            let hex = |c: u8| match c {
                b'0'..=b'9' => Some(c - b'0'),
                b'a'..=b'f' => Some(c - b'a' + 10),
                b'A'..=b'F' => Some(c - b'A' + 10),
                _ => None,
            };
            if let (Some(hi), Some(lo)) = (hex(bytes[at + 1]), hex(bytes[at + 2])) {
                out.push(hi * 16 + lo);
                at += 3;
                continue;
            }
        }
        out.push(bytes[at]);
        at += 1;
    }
    // A name that is not UTF-8 is not a file name, and saying so with a `?` rather
    // than refusing the request is what `Path::to_string_lossy` does everywhere else.
    String::from_utf8_lossy(&out).into_owned()
}

/// The page's `base64` of a JPEG, without a crate for it.
fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let word = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(TABLE[(word >> 18 & 63) as usize] as char);
        out.push(TABLE[(word >> 12 & 63) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[(word >> 6 & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(word & 63) as usize] as char } else { '=' });
    }
    out
}

fn ok(body: Json) -> Response {
    let mut response = Response::ok("application/json", body.to_string());
    response.status = 200;
    response
}

/// Upstream's error envelope: `{message, code}`, because the front end's `Common.fetch`
/// stringifies the whole body into the notification it shows.
fn failed(status: u16, message: impl Into<String>) -> Response {
    let body = json!({ "message": message.into(), "code": -1 });
    let mut response = Response::ok("application/json", body.to_string());
    response.status = status;
    response
}

/// A route this build does not answer yet, said the way the front end can show it.
fn not_built(tail: &str) -> Response {
    failed(501, format!("{tail} is not served by this build yet"))
}

/// `/api/v1/...`, with `tail` being the path after the prefix, query string removed.
///
/// Every answer is JSON with upstream's key names, including the errors: the front end's
/// `Common.fetch` turns a non-2xx body into `JSON.stringify(json)` and shows that to a
/// person, so a bare status code reaches them as an empty notification.
pub fn handle(server: &Server, request: &Request, tail: &str) -> Response {
    // Checked before the fixed names, because `files/<name>` is not a name.
    if let Some(rest) = tail.strip_prefix("files/") {
        return file(server, request, rest);
    }
    match (request.method, tail) {
        (Method::Get, "context") => ok(context(server)),
        // Upstream's device reset drops its `devices.json` cache and the stored preview.
        // There is no cache here to drop — but the preview is a file, the front end expects
        // the button that says "start over" to make the crop box lose the picture it is
        // showing, and the label promises a reload. This is `SIGHUP` asked from a browser,
        // and the only one a person has now that the built-in page is gone: the accept loop
        // returns on its next check, the files are read again, and the socket stays bound.
        (Method::Delete, "context") => {
            if let Some(spool) = server.spool() {
                // `drop_preview` rather than `take_preview`: a reset has to let go of the raw
                // raster too, and it gives back no size — so this says the name only.
                if spool.drop_preview() {
                    eprintln!("airsand: {}: dropped preview.jpg", who(request));
                }
            }
            server.request_reload();
            ok(json!({}))
        }
        (Method::Get, "system") => ok(system(server)),
        (Method::Get, "files") => ok(files(server)),
        (Method::Post, "scan") => scan(server, request),
        (Method::Post, "merge") => merge(server, request),
        (Method::Get, "preview") => preview(server, request),
        (Method::Post, "preview") => create_preview(server, request),
        (Method::Delete, "preview") => preview_deleted(server.spool(), request),
        _ => not_built(tail),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::fixture;
    use crate::server::Config;
    use airsane_config::OptionsFile;
    use std::time::{Duration, SystemTime};

    fn server(models: Vec<crate::scanner::Model>) -> Server {
        Server::new(&config(None), models).0
    }

    /// A daemon whose spool is a temporary directory: the files routes have answers
    /// that do not need a device, and this is where they are checked.
    fn spool_server(root: &std::path::Path) -> Server {
        Server::new(&config(Some(root.to_path_buf())), vec![fixture::l3210()]).0
    }

    /// The route's encoder undone by a second implementation, so a wrong table cannot
    /// agree with itself.
    fn base64_decode(text: &str) -> Vec<u8> {
        let value = |c: u8| -> Option<u8> {
            Some(match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return None,
            })
        };
        let mut out = Vec::new();
        let mut acc = 0u32;
        let mut bits = 0u32;
        for &byte in text.as_bytes() {
            let Some(six) = value(byte) else { continue };
            acc = (acc << 6) | u32::from(six);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((acc >> bits) as u8);
            }
        }
        out
    }

    /// The size a JPEG says it is, from its start-of-frame marker.
    fn sof_size(bytes: &[u8]) -> (u32, u32) {
        let mut i = 2;
        while i + 9 < bytes.len() {
            if bytes[i] != 0xff {
                i += 1;
                continue;
            }
            if matches!(bytes[i + 1], 0xc0..=0xcf) && !matches!(bytes[i + 1], 0xc4 | 0xc8 | 0xcc) {
                let h = u32::from(bytes[i + 5]) << 8 | u32::from(bytes[i + 6]);
                let w = u32::from(bytes[i + 7]) << 8 | u32::from(bytes[i + 8]);
                return (w, h);
            }
            let len = usize::from(bytes[i + 2]) << 8 | usize::from(bytes[i + 3]);
            i += 2 + len;
        }
        panic!("no start-of-frame in a {} byte JPEG", bytes.len());
    }

    fn config(spool: Option<std::path::PathBuf>) -> Config {
        Config {
            port: 8090,
            base_path: String::new(),
            hostname: "test".into(),
            webinterface: false,
            icon: None,
            options: OptionsFile::empty(),
            job_timeout: Duration::from_secs(60),
            mdns_secure: false,
            gate: None,
            client_dir: None,
            spool,
            keep: crate::spool::Keep::default(),
            ocr: None,
        }
    }

    /// A directory of its own per test, so one test's leftover scan is not another's
    /// expectation.
    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "airsand-api-{}-{}-{tag}",
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .subsec_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn a_range_becomes_the_flags_the_front_end_looks_up() {
        let server = server(vec![fixture::l3210()]);
        let features = context(&server)["devices"][0]["features"].clone();
        assert_eq!(
            features["--resolution"]["options"],
            json!([50, 75, 150, 300, 600, 1200]),
            "the halved list the other implementation derives from `50..1200dpi`"
        );
        assert_eq!(features["--mode"]["options"], json!(["Color", "Grayscale", "Monochrome"]));
        assert_eq!(features["--resolution"]["limits"], json!([50, 1200]));
        assert_eq!(features["--resolution"]["interval"], json!(1));
    }

    #[test]
    fn geometry_is_floored_to_a_tenth_as_mm() {
        // l3210 rather than a one-option model: a device without a resolution and a
        // mode is not a device the server keeps, and the assertion would then be
        // reading `null` instead of a feature.
        let mut model = fixture::l3210();
        model.values = vec![("br-y".into(), Value::Fixed(297.18))];
        let server = server(vec![model]);
        let y = &context(&server)["devices"][0]["features"]["-y"];
        assert_eq!(y["limits"], json!([0, 297.1]), "297.18 must not reach the browser as 297.18");
        assert_eq!(y["default"], json!(297.1));
    }

    #[test]
    fn a_fixed_point_edge_does_not_eat_a_tenth_of_the_glass() {
        assert_eq!(tenth(215.899_658), 215.9, "what the SANE word for 215.900 decodes to");
        assert_eq!(tenth(297.179_871), 297.1, "297.180 still floors to a tenth");
        assert_eq!(tenth(0.0), 0.0);
    }

    #[test]
    fn a_default_is_the_value_the_device_has_now() {
        let mut model = fixture::l3210();
        model.values = vec![
            ("br-x".into(), Value::Fixed(215.899_658)),
            ("resolution".into(), Value::Int(200)),
        ];
        let features = context(&server(vec![model]))["devices"][0]["features"].clone();
        assert_eq!(features["-x"]["default"], json!(215.9), "the whole glass, not the bottom of the range");
        assert_eq!(features["--resolution"]["default"], json!(200), "200 dpi, not the 50 the range starts at");
    }

    #[test]
    fn a_fixed_point_step_is_said_at_the_precision_the_backend_prints() {
        let mut model = fixture::l3210();
        model.options.push(fixture::option(
            "gamma-correction",
            Kind::Fixed,
            airsane_sane::Unit::None,
            Constraint::Range {
                min: Value::Fixed(0.49999237060546875),
                max: Value::Int(3),
                quant: Some(Value::Fixed(0.0999908447265625)),
            },
        ));
        model.values = vec![("gamma-correction".into(), Value::Fixed(2.1999969482421875))];
        let features = context(&server(vec![model]))["devices"][0]["features"].clone();
        assert_eq!(
            features["--gamma-correction"]["default"],
            json!(2.2),
            "the decode noise of 2.2 must not reach a slider: {features}"
        );
        assert_eq!(features["--gamma-correction"]["interval"], json!(0.1));
        assert_eq!(features["--gamma-correction"]["limits"], json!([0.5, 3]));
    }

    #[test]
    fn a_pipeline_is_only_offered_if_it_can_be_made() {
        let server = server(vec![fixture::l3210()]);
        let settings = &context(&server)["devices"][0]["settings"];
        let offered = settings["pipeline"]["options"].as_array().unwrap();
        // #57 made a PDF more than one page, and a one-page PDF was already what a ticket
        // asking for `application/pdf` got: the format is offered because the bytes exist.
        // The OCR name is the exception, because it is a claim about another process rather
        // than about this one: it appears only over a daemon that started a worker, so the
        // server here — no spool, no worker — must not list it. The shape of the list is
        // upstream's, because the front end maps these strings into the dropdown without
        // changing them.
        let names = offered
            .iter()
            .map(|o| o.as_str().unwrap_or(""))
            .collect::<Vec<_>>()
            .join(" ");
        // Both codings, since #55, and the container names since the dropdown was given
        // upstream's shape: the document first, the page inside it second.
        for want in [
            "TIF | @:pipeline.uncompressed",
            "TIF | @:pipeline.lzw-compressed",
            "PDF (TIF | @:pipeline.uncompressed)",
            "PDF (JPG | @:pipeline.high-quality)",
            "PDF (JPG | @:pipeline.medium-quality)",
            "PDF (JPG | @:pipeline.low-quality)",
        ] {
            assert!(
                offered.iter().any(|o| o.as_str() == Some(want)),
                "{want} is implemented but not offered"
            );
        }
        // A bare `PDF` would be the fourth name for one of these, and the one that says
        // nothing about the page; `PDF (TIF | LZW)` is the second name for the lossless one.
        assert!(
            !offered.iter().any(|o| o.as_str() == Some("PDF")),
            "the dropdown offers a name that says nothing about the page: {names}"
        );
        assert!(
            !names.contains("ocr"),
            "ocr is offered to a daemon with no worker to run it: {names}"
        );
        // The list and the parser have to agree, because the string comes back as it went
        // out: an option that reaches `POST /api/v1/scan` and is refused there is a button
        // that does nothing.
        for name in offered.iter().map(|o| o.as_str().unwrap_or("")) {
            assert!(pipeline(name).is_some(), "{name} is offered but does not parse");
        }
        assert_eq!(settings["pipeline"]["default"], json!("JPG | @:pipeline.high-quality"));
    }

    /// The other half of #59's rule: with a worker the name is on the list and parses, and a
    /// daemon built without one refuses it rather than quietly running the plain scan behind it.
    /// A program path that does not exist is deliberately left alone — `Queue::start` answers
    /// that when a scan asks for OCR, in the words the Files row shows, rather than by hiding
    /// the pipeline.
    #[test]
    fn a_worker_is_what_puts_the_ocr_name_on_the_list() {
        const ASKED: &str = "@:pipeline.ocr | PDF (JPG | @:pipeline.high-quality)";
        let dir = temp_dir("ocr-offered");
        let mut built = config(Some(dir.clone()));
        built.ocr = Some(crate::ocr::Settings::default());
        let with = Server::new(&built, vec![fixture::l3210()]).0;
        let settings = &context(&with)["devices"][0]["settings"];
        assert!(
            settings["pipeline"]["options"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| o.as_str() == Some(ASKED)),
            "a daemon with an OCR worker does not offer the pipeline it can run"
        );
        let made = pipeline(ASKED).unwrap();
        assert!(made.ocr, "the offered name parses without its prefix");
        assert_eq!(
            made.doc,
            Doc::Pdf,
            "the prefix is peeled off before the container is read, not instead of it"
        );
        assert_eq!(
            page_doc(&made),
            Doc::Jpeg,
            "the pages a child is handed are the JPEGs the scan already made"
        );
        // Same spool, same device, no worker: the refusal has to come before the device is
        // opened, because a scan that silently skipped the half asked for is undetectable from
        // the browser.
        let without = spool_server(&dir);
        let mut answer = post(&without, "scan", &json!({"pipeline": ASKED}).to_string());
        assert_eq!(answer.status, 501);
        assert!(
            String::from_utf8_lossy(&answer.drain().unwrap()).contains("no OCR worker"),
            "a scan that asks for a text layer is answered as something else"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_context_keeps_the_shape_the_front_end_reads() {
        let server = server(vec![fixture::l3210()]);
        let context = context(&server);
        assert_eq!(
            context.as_object().unwrap().keys().collect::<Vec<_>>(),
            vec!["devices", "version", "diagnostics", "paperSizes", "actions"]
        );
        assert_eq!(context["paperSizes"].as_array().unwrap().len(), 24);
        // One probe per thing that can make the page wrong rather than merely thin: this
        // executable, the front end it is serving, the directory a scan is filed in, and since
        // #59 the engine a text layer is read with. The last answers even when OCR is off, so
        // the About page never has a row that simply is not there.
        assert_eq!(context["diagnostics"].as_array().unwrap().len(), 4);
        let device = &context["devices"][0];
        assert!(device["id"].as_str().unwrap().starts_with("epsonscan2:"));
        assert!(
            device.get("text").is_none() && device.get("string").is_none(),
            "the parsed command's own words are not invented from SANE descriptors"
        );
    }

    #[test]
    fn a_route_that_is_not_built_answers_in_json() {
        let server = server(vec![fixture::l3210()]);
        let mut response = get(&server, "actions");
        assert_eq!(response.status, 501);
        let body = response.drain().unwrap();
        let text = String::from_utf8(body).unwrap();
        assert!(text.contains("\"message\""), "{text}");
        assert!(text.contains("not served by this build yet"), "{text}");
    }

    /// The page's scan button against a daemon that cannot keep a file: it has to be
    /// told in the body, because `Common.fetch` shows the body and a bare 501 reaches a
    /// person as an empty notification.
    #[test]
    fn a_scan_without_a_spool_names_the_option_that_is_missing() {
        let server = server(vec![fixture::l3210()]);
        let mut response = post(&server, "scan", "{}");
        assert_eq!(response.status, 501);
        let text = String::from_utf8(response.drain().unwrap()).unwrap();
        assert!(text.contains("--spool"), "{text}");
        // The same fact on the page's own diagnosis, which is where a person looks when a
        // button does nothing: there it is the third check, and it says the option's name.
        let mut listed = get(&server, "context");
        let listed = String::from_utf8(listed.drain().unwrap()).unwrap();
        assert!(
            listed.contains("No spool: --spool=PATH"),
            "the diagnosis names the missing option: {listed}"
        );
    }

    /// The front end's Reset button is the only reload a person at a browser can ask for
    /// now that the built-in page is gone, and its own label says it forces one — so it has
    /// to actually ask, rather than only clearing the preview.
    #[test]
    fn resetting_the_context_asks_the_daemon_to_look_again() {
        let server = server(vec![fixture::l3210()]);
        assert!(!server.reload_pending(), "nothing asked yet");
        assert_eq!(del(&server, "context").status, 200);
        assert!(server.reload_pending(), "the button promised a reload");
    }

    #[test]
    fn a_pipeline_name_becomes_the_format_and_the_tier_it_promises() {
        let made = pipeline("JPG | @:pipeline.high-quality").unwrap();
        assert_eq!((made.doc, made.quality), (Doc::Jpeg, 90));
        assert!(made.compression.is_none(), "a JPEG has one coding");
        assert!(!made.lossless, "a JPEG page is the lossy one, whoever asks");
        assert_eq!(pipeline("PNG | @:pipeline.medium-quality").unwrap().quality, 75);
        assert_eq!(pipeline("jpg|@:pipeline.low-quality").unwrap().quality, 50);
        let made = pipeline("PDF | img").unwrap();
        assert_eq!(made.doc, Doc::Pdf, "the pages an ADF feed");
        assert!(made.compression.is_none());
        // A name that says only the container says nothing about the page inside it, and the
        // answer is the default: the JPEG at 90. eSCL's `application/pdf` is this name, and it
        // has no word for more than that.
        let made = pipeline("PDF").unwrap();
        assert_eq!((made.doc, made.quality, made.lossless), (Doc::Pdf, 90, false));
        // The two TIFF names differ by whether the strips are measured before the header
        // is promised, which is the whole difference between streaming and holding a page.
        let made = pipeline("TIF | @:pipeline.uncompressed").unwrap();
        assert_eq!(
            (made.doc, made.compression),
            (Doc::Tiff, Some(tiff::Compression::None))
        );
        assert_eq!(
            pipeline("TIF | @:pipeline.lzw-compressed").unwrap().compression,
            Some(tiff::Compression::Lzw)
        );
        // A tier that means nothing to a lossless format still does not make it another
        // format: `TIF | @:pipeline.high-quality` is a TIFF, uncompressed, because the name
        // said nothing about the coding.
        assert_eq!(
            pipeline("TIF | @:pipeline.high-quality").unwrap().compression,
            Some(tiff::Compression::None)
        );
        assert!(pipeline("").is_none());
    }

    /// Upstream's `data.index || 1` (`request.js:51-52`), which is the whole of what the route
    /// accepts: no press and press 0 are the first page, and 完成's `-1` stays negative.
    #[test]
    fn a_body_names_its_press_or_the_first_one() {
        for (body, want) in [
            ("{}", 1),
            (r#"{"index":0}"#, 1),
            (r#"{"index":1}"#, 1),
            (r#"{"index":7}"#, 7),
            (r#"{"index":-1}"#, -1),
            (r#"{"index":null}"#, 1),
            // A press is a count, so a client that sends one as a string or a word has not named
            // one. The route reads the number and nothing else.
            (r#"{"index":"2"}"#, 1),
            (r#"{"index":true}"#, 1),
        ] {
            let asked: Json = serde_json::from_str(body).unwrap();
            assert_eq!(index_of(&asked), want, "{body}");
        }
    }

    /// `firstPass`, `performScan` and `finishUp` of `scan-controller.js:38-43`, in the one shape a
    /// route can branch on. What each of the four answers — `{file}`, `{index}`, `{index}` then
    /// `{file}`, `{file}` — is the subject of the scan-path suite against a real device.
    #[test]
    fn a_press_number_and_a_batch_mode_become_one_instruction() {
        for (batch, index, want) in [
            // No mode, or one the settings page does not offer: the plain scan that never opens
            // the dialog.
            ("none", 1, "one"),
            ("", 4, "one"),
            // A manual batch asks for the next sheet until 完成 says it has enough.
            ("manual", 1, "pass"),
            ("manual", 7, "pass"),
            ("manual", -1, "done"),
            // The tray makes its own pages, so one press is the whole run.
            ("auto", 1, "last"),
            ("auto", -1, "done"),
            // Collate ends at its second pass, whichever way round the two sides go, and a press
            // past the second is the finish it is standing for.
            ("auto-collate-standard", 1, "pass"),
            ("auto-collate-standard", 2, "last"),
            ("auto-collate-standard", 5, "last"),
            ("auto-collate-reverse", 1, "pass"),
            ("auto-collate-reverse", 3, "last"),
            // 取消 says so in the mode and carries whatever press the run had reached.
            ("cancel", 1, "stop"),
            ("cancel", 4, "stop"),
            ("cancel", -1, "stop"),
        ] {
            let got = match Step::read(batch, index) {
                Step::One => "one",
                Step::Pass => "pass",
                Step::Last => "last",
                Step::Done => "done",
                Step::Stop => "stop",
            };
            assert_eq!(got, want, "batch={batch} index={index}");
        }
    }

    /// The format decides what one press writes, because the document it is collected into is the
    /// thing that has to hold it. A PDF cannot carry a TIFF, a JPEG cannot carry two pages, and a
    /// batch of one-page formats keeps its pages and becomes an archive of them ([`packed`]).
    #[test]
    fn a_format_names_the_page_a_press_writes_and_the_document_a_batch_becomes() {
        let plain = pipeline("JPG | @:pipeline.high-quality").unwrap();
        assert_eq!(page_doc(&plain), Doc::Jpeg);
        assert_eq!(Step::One.doc(&plain), Doc::Jpeg, "a plain scan is the page itself");
        let tiled = pipeline("PDF (JPG | @:pipeline.medium-quality)").unwrap();
        assert_eq!(page_doc(&tiled), Doc::Jpeg, "the page the container holds");
        assert_eq!(Step::One.doc(&tiled), Doc::Pdf, "outside a batch the container is asked for");
        assert_eq!(Step::Last.doc(&tiled), Doc::Jpeg);
        let lossless = pipeline("PDF (TIF | @:pipeline.uncompressed)").unwrap();
        assert_eq!(
            page_doc(&lossless),
            Doc::Png,
            "the rows a person meant when they said 无压缩"
        );
        assert_eq!(Step::Pass.doc(&lossless), Doc::Png);
        let sheet = pipeline("TIF | @:pipeline.uncompressed").unwrap();
        assert_eq!(page_doc(&sheet), Doc::Tiff, "one-page TIFFs until they are merged");
        assert_eq!(Step::One.doc(&sheet), Doc::Tiff);
        // The collate rule is carried by the mode name and by nothing else.
        assert_eq!(collate("manual"), None);
        assert_eq!(collate("auto"), None);
        assert_eq!(collate("none"), None);
        assert_eq!(collate("auto-collate-standard"), Some(true));
        assert_eq!(collate("auto-collate-reverse"), Some(false));
    }

    /// The container names, which are the dropdown's shape: the document outside the
    /// parentheses, the page inside them, and the tier belonging to whichever of the two has
    /// one to give.
    #[test]
    fn a_container_name_says_what_holds_the_page_and_what_the_page_is() {
        let made = pipeline("PDF (JPG | @:pipeline.medium-quality)").unwrap();
        assert_eq!(
            (made.doc, made.quality, made.lossless),
            (Doc::Pdf, 75, false),
            "the tier belongs to the JPEG inside the container, not to the PDF around it"
        );
        let made = pipeline("PDF (TIF | @:pipeline.uncompressed)").unwrap();
        assert_eq!(
            (made.doc, made.compression, made.lossless),
            (Doc::Pdf, None, true),
            "the lossless page is the rows themselves, so no TIFF coding is at stake"
        );
        // Three names that cannot be honoured without two of them being one answer: an LZW or
        // a PNG page inside a PDF is the uncompressed page's bytes under a second name, and a
        // container that is not a PDF, or a page that is, is not a thing this daemon builds.
        for refused in [
            "PDF (TIF | @:pipeline.lzw-compressed)",
            "PDF (PNG | @:pipeline.uncompressed)",
            "PDF (PDF)",
            "TIF (JPG)",
        ] {
            assert!(
                pipeline(refused).is_none(),
                "{refused} is a promise this daemon cannot keep"
            );
        }
        // #59's prefix is a step in front of the container rather than a third choice inside the
        // parentheses, so it is peeled off first and the container under it is read unchanged. A
        // name that lost the OCR half on the way through is the quiet, half-done answer this
        // function exists to refuse, and so is a lossless page under it: the child is handed the
        // JPEG the scan already made, and there is no JPEG in that one.
        let asked = pipeline("@:pipeline.ocr | PDF (JPG | @:pipeline.high-quality)").unwrap();
        assert!(
            asked.ocr,
            "the prefix survives the split instead of becoming a plain PDF"
        );
        assert_eq!((asked.doc, asked.quality), (Doc::Pdf, 90));
        for refused in [
            "OCR | PDF (TIF | @:pipeline.uncompressed)",
            "@:pipeline.ocr | JPG",
            "@:pipeline.ocr | PDF (TIF | @:pipeline.lzw-compressed)",
        ] {
            assert!(
                pipeline(refused).is_none(),
                "{refused} asks for a text layer over bytes this daemon does not have as a JPEG"
            );
        }
    }

    /// The tone sliders and the angle, read out of the same `params` object the geometry comes
    /// from. No conversion: `features` published the range the slider was drawn from and the
    /// words the dropdown was filled with, so what comes back is already in the device's terms,
    /// and `job::tone` only snaps a number to the option's step.
    #[test]
    fn the_page_sliders_reach_the_ticket() {
        let body: Json = serde_json::from_str(
            r#"{"mode":"Gray","brightness":-12,"contrast":40,"threshold":200,"rotate":"90 degrees"}"#,
        )
        .unwrap();
        let settings = ticket(Some(&body), Doc::Tiff, 300.0);
        assert_eq!(
            (settings.brightness, settings.contrast, settings.threshold),
            (Some(-12.0), Some(40.0), Some(200.0))
        );
        assert_eq!(settings.rotate.as_deref(), Some("90 degrees"));
        assert_eq!(settings.format.as_deref(), Some("image/tiff"));
        let quiet = ticket(None, Doc::Jpeg, 300.0);
        assert_eq!((quiet.brightness, quiet.contrast), (None, None));
        assert_eq!((quiet.threshold, quiet.rotate.as_deref()), (None, None));
    }

    #[test]
    fn a_name_arrives_percent_encoded_and_is_a_name_afterwards() {
        assert_eq!(unescape("scan_2026-12-27%2000.51.30.jpg"), "scan_2026-12-27 00.51.30.jpg");
        assert_eq!(unescape("%E8%BA%AB%E4%BB%BD%E8%AF%81.pdf"), "身份证.pdf");
        assert_eq!(unescape("two++spaces"), "two++spaces", "a path is not a form body");
        assert_eq!(unescape("100%"), "100%", "a stray percent is the character");
    }

    #[test]
    fn base64_pads_the_way_the_browser_unpads_it() {
        // RFC 4648's own vectors, so the alphabet and both paddings are checked against
        // something that is not this function.
        for (raw, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(raw.as_bytes()), encoded, "{raw}");
        }
    }

    /// The extension a row shows has to be the type the download is served as, or a
    /// browser is handed a scan it cannot name: the spool holds `tif` and `pdf`, and the
    /// list this route borrowed was written for `ui/dist`, which has neither.
    #[test]
    fn a_kept_page_is_served_as_the_format_its_name_promises() {
        let root = temp_dir("served");
        let server = spool_server(&root);
        for (name, want) in [
            ("scan_a.jpg", "image/jpeg"),
            ("scan_b.png", "image/png"),
            ("scan_c.tif", "image/tiff"),
            ("scan_d.pdf", "application/pdf"),
            // Out of the formats this daemon makes, the answer is the client's own guess:
            // nothing, rather than a claim about a file this daemon did not write.
            ("letter.txt", "application/octet-stream"),
        ] {
            std::fs::write(root.join(name), b"whatever the file holds").unwrap();
            let tail = format!("files/{name}");
            let mut served = get(&server, &tail);
            assert_eq!(served.content_type.as_deref(), Some(want), "{name}");
            assert!(served.drain().is_ok(), "{name}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The Files page's four requests, with nothing but a directory behind them: no
    /// device, no scan, and no `scanimage` between the daemon and the answer.
    #[test]
    fn the_files_page_reads_a_directory_through_these_routes() {
        let root = temp_dir("files");
        let server = spool_server(&root);
        std::fs::write(root.join("scan_2026-12-27 00.51.30.jpg"), vec![7u8; 4096]).unwrap();

        let mut listed = get(&server, "files");
        let text = String::from_utf8(listed.drain().unwrap()).unwrap();
        let parsed: Json = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed.as_array().unwrap().len(), 1, "{text}");
        let entry = &parsed[0];
        assert_eq!(entry["name"], json!("scan_2026-12-27 00.51.30.jpg"));
        assert_eq!(entry["size"], json!(4096));
        assert_eq!(entry["sizeString"], json!("4 KB"));
        assert_eq!(entry["extension"], json!(".jpg"));
        assert_eq!(entry["isDirectory"], json!(false));
        assert!(
            entry["lastModified"].as_str().unwrap().ends_with('Z'),
            "{entry}"
        );
        // The keys, in the order the other implementation writes them: a diff against a
        // captured response is what tells the next person that nothing drifted.
        let keys: Vec<&str> = entry.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            keys,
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

        // The download the row's icon triggers. The browser percent-encodes the space,
        // and the name it saves under has to be the one it read.
        let mut response = get(&server, "files/scan_2026-12-27%2000.51.30.jpg");
        assert_eq!(response.status, 200);
        assert_eq!(response.content_type.as_deref(), Some("image/jpeg"));
        let head = String::from_utf8(
            response
                .extra
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("content-disposition"))
                .map(|(_, value)| value.clone())
                .unwrap_or_default()
                .into_bytes(),
        )
        .unwrap();
        assert!(
            head.contains("scan_2026-12-27 00.51.30.jpg"),
            "the name the page asked for, not a temporary one: {head}"
        );
        assert_eq!(response.drain().unwrap().len(), 4096);

        // A rename, then the delete of the name it got.
        let mut renamed = put(
            &server,
            "files/scan_2026-12-27%2000.51.30.jpg",
            r#"{"newName":"letter.jpg"}"#,
        );
        assert_eq!(renamed.status, 200);
        assert_eq!(String::from_utf8(renamed.drain().unwrap()).unwrap(), "200");
        assert!(root.join("letter.jpg").is_file(), "{:?}", root);

        let mut deleted = del(&server, "files/letter.jpg");
        let text = String::from_utf8(deleted.drain().unwrap()).unwrap();
        assert_eq!(deleted.status, 200, "{text}");
        assert!(
            serde_json::from_str::<Json>(&text).unwrap()["deleted"] == json!(true),
            "{text}"
        );
        let mut empty = get(&server, "files");
        assert_eq!(String::from_utf8(empty.drain().unwrap()).unwrap(), "[]");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The address a spool action is credited to. A socket fills it in; the caller inside
    /// the process has none, and saying so is better than printing an empty field — a
    /// journal line a person cannot read is the same absence as no line (`#88`).
    #[test]
    fn a_spool_action_names_the_address_it_came_from() {
        let mut request = Request::new(Method::Delete, "/api/v1/files/a.jpg", Vec::new());
        assert_eq!(who(&request), "no socket");
        request.peer = Some("fd00:26::5".parse().unwrap());
        assert_eq!(who(&request), "fd00:26::5");
    }

    /// A name that climbs out of the spool, a name that is this directory's own
    /// half-written work, and a name that is simply not there: none of them opens a
    /// file, and all of them say so in the body the page can show.
    #[test]
    fn a_file_route_never_leaves_the_spool() {
        let root = temp_dir("escape");
        let server = spool_server(&root);
        std::fs::write(root.join(".scan_2026-12-27 00.51.30.jpg.part"), b"half").unwrap();
        for tail in [
            "files/..%2Fsecret",
            "files/%2E%2E%2Fsecret",
            "files/.scan_2026-12-27%2000.51.30.jpg.part",
            "files/a%00b",
            "files/nothing.jpg",
        ] {
            let mut response = get(&server, tail);
            assert_eq!(response.status, 404, "{tail}");
            assert!(String::from_utf8(response.drain().unwrap()).unwrap().contains("message"));
        }
        // And the half-scan is not in the list the page builds its table from.
        let listed = String::from_utf8(get(&server, "files").drain().unwrap()).unwrap();
        assert_eq!(listed, "[]", "{listed}");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A thumbnail the daemon did not make does not exist: this build has no JPEG
    /// decoder and no `convert` to borrow, so the row shows no picture and the page
    /// still offers the file.
    #[test]
    fn a_missing_thumbnail_is_a_404_and_not_a_broken_page() {
        let root = temp_dir("thumb");
        let server = spool_server(&root);
        std::fs::write(root.join("a.jpg"), vec![7u8; 4096]).unwrap();
        let mut response = get(&server, "files/a.jpg/thumbnail");
        assert_eq!(response.status, 404);
        assert!(String::from_utf8(response.drain().unwrap()).unwrap().contains("thumbnail"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_preview_routes_answer_json_before_there_is_a_preview() {
        let root = temp_dir("preview");
        let server = spool_server(&root);
        let mut response = get(&server, "preview");
        // Not a refusal: the page polls this route every second while a preview scan runs,
        // and a non-2xx body arrives on screen as a red notification per poll.
        assert_eq!(response.status, 200, "an empty preview is a picture, not an error");
        let content = serde_json::from_slice::<Json>(&response.drain().unwrap()).unwrap()["content"]
            .as_str()
            .unwrap()
            .to_string();
        let bytes = base64_decode(&content);
        assert_eq!(&bytes[..2], b"\xff\xd8", "a JPEG, because the page says image/jpeg");
        assert_eq!(&bytes[bytes.len() - 2..], b"\xff\xd9", "and a whole one");
        // The ratio is the point of the file: the cropper sizes itself from the image, which
        // is why upstream stretches its default.jpg to the device's `-y`/`-x` limits.
        let (w, h) = sof_size(&bytes);
        let glass = server.scanners().first().unwrap().glass_px300();
        assert!(
            (f64::from(h) / f64::from(w) - glass.1 / glass.0).abs() < 0.02,
            "{w} x {h} against a glass of {glass:?} px"
        );
        // Deleting what is not there is still a success: the page's Clear button runs it
        // on every reload, and a notification per reload is not an error worth showing.
        let mut response = del(&server, "preview");
        assert_eq!(response.status, 200);
        assert_eq!(String::from_utf8(response.drain().unwrap()).unwrap(), "{}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_preview_that_exists_travels_as_base64() {
        let root = temp_dir("previewed");
        let server = spool_server(&root);
        std::fs::create_dir_all(root.join("preview")).unwrap();
        std::fs::write(root.join("preview").join("preview.jpg"), b"jpeg").unwrap();
        let mut response = get(&server, "preview");
        assert_eq!(response.status, 200);
        let text = String::from_utf8(response.drain().unwrap()).unwrap();
        assert_eq!(
            serde_json::from_str::<Json>(&text).unwrap()["content"],
            json!("anBlZw=="),
            "the front end puts this straight into a data: URL"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The point of keeping a preview's page: a filter that changes costs an encode rather
    /// than a scan, which is what the other implementation gets out of its `preview.tif`
    /// (`api.js:95`) and what this route could not do while the JPEG was all it had.
    #[test]
    fn a_changed_filter_renders_from_the_kept_page() {
        let root = temp_dir("refilter");
        let server = spool_server(&root);
        let spool = server.spool().unwrap();
        // One bright pixel in a mid-grey field, so the blur has something to smear and the
        // render cannot agree with the placeholder by accident.
        let (wide, tall) = (64u32, 64u32);
        let mut samples = vec![40u8; (wide * tall) as usize];
        samples[(32 * wide + 32) as usize] = 250;
        spool
            .save_preview_raw(&crate::scan::Raw {
                geom: Geometry {
                    width: wide,
                    height: Some(tall),
                    format: Format::Gray8,
                    stride: wide as usize,
                },
                dpi: 100,
                samples,
            })
            .unwrap();
        spool.save_preview_bytes(b"jpeg").unwrap();
        spool.save_preview_key("").unwrap();
        let served = |tail: &str| -> Vec<u8> {
            let mut response = get(&server, tail);
            assert_eq!(response.status, 200, "{tail}");
            let text = String::from_utf8(response.drain().unwrap()).unwrap();
            let content = serde_json::from_str::<Json>(&text).unwrap()["content"]
                .as_str()
                .unwrap()
                .to_string();
            base64_decode(&content)
        };

        // Nothing asked for: the picture the scan itself left, byte for byte.
        assert_eq!(served("preview"), b"jpeg".to_vec());

        let blurred = served("preview?filter=blur");
        assert_eq!(&blurred[..2], b"\xff\xd8", "a re-render is a whole JPEG");
        assert_eq!(&blurred[blurred.len() - 2..], b"\xff\xd9");
        assert_eq!(
            sof_size(&blurred),
            (wide, tall),
            "of the page that was kept, at the size it was kept at"
        );
        assert_eq!(spool.read_preview_key(), "blur");
        // The page asks the same question every second while a scan runs, so the answer has to
        // be the file rather than another encode. Written over with a sentinel that no encoder
        // would produce: if the route renders again, it does not return this.
        spool.save_preview_bytes(b"cached").unwrap();
        assert_eq!(served("preview?filter=blur"), b"cached".to_vec());
        assert_eq!(spool.read_preview_key(), "blur", "and it says so still");
        // A different list is a different picture, and the order the page sends it in is not
        // part of the question: these two are the same render.
        let both = served("preview?filter=blur&filter=auto-level");
        assert_eq!(&both[..2], b"\xff\xd8");
        assert_eq!(spool.read_preview_key(), "auto-level,blur");
        spool.save_preview_bytes(b"cached").unwrap();
        assert_eq!(served("preview?filter=auto-level&filter=blur"), b"cached".to_vec());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A preview left by an older build — a picture and no kept page — is still served, and a
    /// filter named against it costs nothing it cannot do: the route falls through to the file.
    #[test]
    fn a_preview_with_no_kept_page_is_the_picture_that_exists() {
        let root = temp_dir("nostored");
        let server = spool_server(&root);
        std::fs::create_dir_all(root.join("preview")).unwrap();
        std::fs::write(root.join("preview").join("preview.jpg"), b"jpeg").unwrap();
        let mut response = get(&server, "preview?filter=blur");
        assert_eq!(response.status, 200);
        let text = String::from_utf8(response.drain().unwrap()).unwrap();
        assert_eq!(serde_json::from_str::<Json>(&text).unwrap()["content"], json!("anBlZw=="));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The installed placeholder is sent as-is — every byte of it, not a re-encode — because
    /// the page draws whatever ratio arrives and this daemon has no JPEG decoder to give it
    /// another one. A preview that exists still wins, which is the difference between the
    /// two files.
    #[test]
    fn an_installed_default_is_sent_without_touching_it() {
        let root = temp_dir("defaulted");
        let server = spool_server(&root);
        std::fs::create_dir_all(root.join("preview")).unwrap();
        let photo = [0xffu8, 0xd8, 0x4a, 0x46, 0x49, 0xff, 0xd9];
        std::fs::write(root.join("preview").join("default.jpg"), photo).unwrap();
        let served = |server: &Server| {
            let mut response = get(server, "preview");
            assert_eq!(response.status, 200);
            let text = String::from_utf8(response.drain().unwrap()).unwrap();
            let content = serde_json::from_str::<Json>(&text).unwrap()["content"]
                .as_str()
                .unwrap()
                .to_string();
            base64_decode(&content)
        };
        assert_eq!(served(&server), photo, "the file the page asked for, byte for byte");
        std::fs::write(root.join("preview").join("preview.jpg"), b"jpeg").unwrap();
        assert_eq!(
            served(&server),
            b"jpeg",
            "a real preview is not replaced by a placeholder"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A filed page, as the scan route leaves one: a real JPEG, so its start-of-frame and
    /// its JFIF density are the ones the merge route has to read back.
    fn filed_jpeg(width: u32, height: u32, dpi: u16) -> Vec<u8> {
        let geom = Geometry::new(width, height as i32, Format::Gray8, width as i32);
        let mut raster = Raster::new(
            std::io::Cursor::new(vec![0x80u8; (width * height) as usize]),
            geom,
        );
        let mut out = Vec::new();
        assert_eq!(jpeg::encode(&mut out, &mut raster, 85, dpi).unwrap(), height);
        out
    }

    /// The same for a TIFF page, which states its size in an IFD rather than a JPEG header.
    fn filed_tiff(width: u32, height: u32, compression: tiff::Compression) -> Vec<u8> {
        let geom = Geometry::new(width, height as i32, Format::Gray8, width as i32);
        let mut raster = Raster::new(
            std::io::Cursor::new(vec![0x80u8; (width * height) as usize]),
            geom,
        );
        let mut out = Vec::new();
        assert_eq!(
            tiff::encode(&mut out, &mut raster, 300, compression).unwrap(),
            height
        );
        out
    }

    /// The pages on disk go into the document as the bytes they are — no decode, no
    /// re-encode, which is the whole difference between this route and scanning again. The
    /// sizes and the dpi come out of each file's own header, and the strip payload of the
    /// TIFF page is still in there byte for byte.
    #[test]
    fn two_filed_pages_become_one_pdf_that_holds_both_of_them() {
        let root = temp_dir("merge-pdf");
        let server = spool_server(&root);
        let first = filed_jpeg(120, 90, 300);
        let second = filed_jpeg(60, 40, 300);
        std::fs::write(root.join("a.jpg"), &first).unwrap();
        std::fs::write(root.join("b.jpg"), &second).unwrap();

        let mut response = post(&server, "merge", r#"{"files":["a.jpg","b.jpg"],"format":"pdf"}"#);
        assert_eq!(response.status, 200);
        assert_eq!(response.content_type.as_deref(), Some("application/pdf"));
        let named = response
            .extra
            .iter()
            .find(|(name, _)| name == "content-disposition")
            .map(|(_, value)| value.clone())
            .unwrap_or_default();
        assert!(named.contains("merged.pdf"), "{named}");
        let file = response.drain().unwrap();
        let text = String::from_utf8_lossy(&file).into_owned();
        assert!(file.starts_with(b"%PDF-1.7"), "{text}");
        assert!(file.ends_with(b"%%EOF\n"), "{text}");
        assert!(text.contains("/Count 2 /Kids [4 0 R 7 0 R]"), "{text}");
        assert_eq!(text.matches("/Filter /DCTDecode").count(), 2, "{text}");
        // The frame each page states for itself, and the paper it prints at: 120 px at
        // 300 dpi is 28.8 pt.
        assert!(text.contains("/Width 120 /Height 90"), "{text}");
        assert!(text.contains("/Width 60 /Height 40"), "{text}");
        assert!(text.contains("/MediaBox [0 0 28.80 21.60]"), "{text}");
        assert_eq!(text.matches("/ColorSpace /DeviceGray").count(), 2, "{text}");
        assert!(file.windows(first.len()).any(|w| w == &first[..]), "the first page is its own bytes");
        assert!(file.windows(second.len()).any(|w| w == &second[..]), "the second page is its own bytes");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The same as a PNG page, which is what a press of a lossless batch leaves on disk: an
    /// `IHDR`, one IDAT of filtered rows, and an `IEND`.
    fn filed_png(width: u32, height: u32, dpi: u16) -> Vec<u8> {
        let geom = Geometry::new(width, height as i32, Format::Gray8, width as i32);
        let mut raster = Raster::new(
            std::io::Cursor::new(vec![0x80u8; (width * height) as usize]),
            geom,
        );
        let mut out = Vec::new();
        assert_eq!(png::encode(&mut out, &mut raster, dpi).unwrap(), height);
        out
    }

    /// The lossless half of `PDF (TIF | 无压缩)`: the batch's pages are PNGs, and a document made
    /// of them is the same page's own zlib stream under another name. Not one row is decoded, and
    /// the `/Length` is the IDAT payload rather than the file size, which is why this route reads a
    /// PNG's chunk table at all.
    #[test]
    fn png_pages_merge_as_the_rows_they_are() {
        let root = temp_dir("merge-png");
        let server = spool_server(&root);
        let first = filed_png(120, 90, 300);
        let second = filed_png(60, 40, 300);
        std::fs::write(root.join("a.png"), &first).unwrap();
        std::fs::write(root.join("b.png"), &second).unwrap();

        let mut response = post(&server, "merge", r#"{"files":["a.png","b.png"],"format":"pdf"}"#);
        assert_eq!(response.status, 200);
        let file = response.drain().unwrap();
        let text = String::from_utf8_lossy(&file).into_owned();
        assert!(text.contains("/Count 2 /Kids [4 0 R 7 0 R]"), "{text}");
        assert_eq!(text.matches("/Filter /FlateDecode").count(), 2, "{text}");
        // The predictor is what turns the rows back into pixels, so it is the one promise a PNG
        // page cannot leave to the decoder: 15 is the PNG adaptive filter, one sample per pixel
        // grey, and the width is the row.
        assert_eq!(
            text.matches("/DecodeParms << /Predictor 15 /Colors 1 /BitsPerComponent 8").count(),
            2,
            "{text}"
        );
        assert!(text.contains("/Width 120 /Height 90"), "{text}");
        assert!(text.contains("/Width 60 /Height 40"), "{text}");
        assert!(text.contains("/MediaBox [0 0 28.80 21.60]"), "the pHYs the encoder wrote: {text}");
        // The rows are copied rather than re-deflated, and the `/Length` the document states is
        // the IDAT payload rather than the file size: the framing belongs to the PNG, not to the
        // image the PDF carries.
        let mut reader = png::Idat::open(std::io::Cursor::new(&first)).unwrap();
        let promised = reader.len as usize;
        let mut rows = Vec::new();
        assert_eq!(
            reader.read_to_end(&mut rows).unwrap() as usize,
            promised,
            "what the chunk table says is what the reader hands out"
        );
        assert!(rows.len() < first.len(), "a PNG is more than its rows");
        assert!(
            file.windows(rows.len()).any(|w| w == &rows[..]),
            "the page's rows are in the document byte for byte"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    /// What the box showed on the first hardware merge: a 300 dpi page and a 150 dpi one
    /// in the same batch. Each keeps its own paper, so the 150 dpi page is not printed at
    /// half the size it was scanned at.
    #[test]
    fn a_batch_of_two_resolutions_prints_every_page_at_its_own() {
        let root = temp_dir("merge-mixed-dpi");
        let server = spool_server(&root);
        let sharp = filed_jpeg(300, 100, 300);
        let coarse = filed_jpeg(300, 100, 150);
        std::fs::write(root.join("sharp.jpg"), &sharp).unwrap();
        std::fs::write(root.join("coarse.jpg"), &coarse).unwrap();

        let mut response =
            post(&server, "merge", r#"{"files":["sharp.jpg","coarse.jpg"],"format":"pdf"}"#);
        assert_eq!(response.status, 200);
        let text = String::from_utf8_lossy(&response.drain().unwrap()).into_owned();
        assert_eq!(text.matches("/Width 300 /Height 100").count(), 2, "{text}");
        assert!(text.contains("/MediaBox [0 0 72.00 24.00]"), "300 px at 300 dpi is an inch: {text}");
        assert!(text.contains("/MediaBox [0 0 144.00 48.00]"), "the same 300 at 150 is two: {text}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn two_tiff_pages_become_one_chain_of_two() {
        let root = temp_dir("merge-tiff");
        let server = spool_server(&root);
        // Unlike pages, and differently coded: a merge carries each one's own tags rather
        // than averaging them into one.
        let first = filed_tiff(120, 40, tiff::Compression::Lzw);
        let second = filed_tiff(60, 8, tiff::Compression::None);
        std::fs::write(root.join("a.tif"), &first).unwrap();
        std::fs::write(root.join("b.tif"), &second).unwrap();

        let mut response = post(&server, "merge", r#"{"files":["a.tif","b.tif"],"format":"tiff"}"#);
        assert_eq!(response.status, 200);
        assert_eq!(response.content_type.as_deref(), Some("image/tiff"));
        let file = response.drain().unwrap();
        assert!(file.starts_with(b"II"), "a little-endian classic TIFF");
        // Read back by the encoder's own walk, which is the only TIFF reader here and is
        // separate code from the writer's layout pass.
        let mut cursor = std::io::Cursor::new(&file[..]);
        assert_eq!(tiff::pages(&mut tiff::Sheet { tiff: &mut cursor }).unwrap(), 2);
        // The payload is carried rather than re-coded. The second page is one uncoded strip
        // of 480 grey samples and that run appears in the merged file whole; the first page's
        // LZW stream cannot produce it, so the run is evidence rather than decoration. The
        // file as a whole cannot appear, because a merge gives a page a new IFD at a new
        // address — which is the two things `tiff::merge` exists to rewrite.
        let run = vec![0x80u8; 60 * 8];
        assert!(
            file.windows(run.len()).any(|w| w == run),
            "the uncoded page's pixels are the bytes that were filed"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A person who selected one row and clicked merge wants the file, and nothing about
    /// the route depends on there being more than one page in it.
    #[test]
    fn one_page_makes_a_document_too() {
        let root = temp_dir("merge-one");
        let server = spool_server(&root);
        std::fs::write(root.join("only.jpg"), filed_jpeg(50, 30, 0)).unwrap();
        // No dpi claim on the page: the document is still written, at one point per pixel,
        // rather than at a resolution this route invented.
        let mut response = post(&server, "merge", r#"{"files":["only.jpg"]}"#);
        assert_eq!(response.status, 200);
        let text = String::from_utf8_lossy(&response.drain().unwrap()).into_owned();
        assert!(text.contains("/Count 1 "), "{text}");
        assert!(text.contains("/MediaBox [0 0 50.00 30.00]"), "{text}");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Every refusal has to be a status code with the JSON body the page can show, which
    /// means it has to happen while a status code is still possible: a document half
    /// written onto a socket cannot be called back into a 400.
    #[test]
    fn a_merge_refuses_before_it_streams_a_document() {
        let root = temp_dir("merge-refused");
        let server = spool_server(&root);
        std::fs::write(root.join("a.jpg"), filed_jpeg(60, 40, 300)).unwrap();
        std::fs::write(root.join("b.tif"), filed_tiff(60, 8, tiff::Compression::None)).unwrap();
        std::fs::write(root.join("c.jpg"), b"\x89PNG\r\n\x1a\nand not much of one").unwrap();

        for (body, status) in [
            (r#"{"files":["nope.jpg"],"format":"pdf"}"#, 404),
            (r#"{"files":["a.jpg","nope.jpg"],"format":"pdf"}"#, 404),
            // The merge body is JSON, so a name is a name: it still cannot climb out.
            (r#"{"files":["../secret"],"format":"pdf"}"#, 404),
            (r#"{"files":[7],"format":"pdf"}"#, 400),
            (r#"{"format":"pdf"}"#, 400),
            (r#"{"files":[],"format":"pdf"}"#, 400),
            // A merged JPEG or PNG is one page, which is the file a scan already made.
            (r#"{"files":["a.jpg"],"format":"png"}"#, 400),
            (r#"{"files":["a.jpg"],"format":"扫描件"}"#, 400),
            (r#"merge me please"#, 400),
        ] {
            let mut response = post(&server, "merge", body);
            assert_eq!(response.status, status, "{body}");
            let text = String::from_utf8(response.drain().unwrap()).unwrap();
            assert!(text.contains("\"message\""), "{body} -> {text}");
        }

        // The wrong file for the document, both ways round, and neither one streamed. The
        // truncated PNG is named as the PNG it is rather than as a JPEG that failed, because the
        // magic says so and a person can act on that.
        let mut response = post(&server, "merge", r#"{"files":["c.jpg"],"format":"pdf"}"#);
        assert_eq!(response.status, 400);
        let text = String::from_utf8(response.drain().unwrap()).unwrap();
        assert!(text.contains("is a PNG this daemon cannot carry"), "{text}");
        let mut response = post(&server, "merge", r#"{"files":["b.tif"],"format":"pdf"}"#);
        assert_eq!(response.status, 400);
        assert!(
            String::from_utf8(response.drain().unwrap())
                .unwrap()
                .contains("neither a JPEG nor a PNG")
        );
        let mut response = post(&server, "merge", r#"{"files":["a.jpg"],"format":"tiff"}"#);
        assert_eq!(response.status, 400);
        let text = String::from_utf8(response.drain().unwrap()).unwrap();
        assert!(text.contains("little-endian"), "{text}");

        // A merge of files that are all there is still refused when one page in the middle
        // is not, and the name in the message is the one that was not.
        let mut response = post(&server, "merge", r#"{"files":["a.jpg","c.jpg","b.tif"],"format":"pdf"}"#);
        assert_eq!(response.status, 400);
        let text = String::from_utf8(response.drain().unwrap()).unwrap();
        assert!(text.contains("'c.jpg'"), "{text}");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The route is made of kept scans, so without a spool there is nothing to name.
    #[test]
    fn a_merge_without_a_spool_names_the_option_that_is_missing() {
        let server = server(vec![fixture::l3210()]);
        let mut response = post(&server, "merge", r#"{"files":["a.jpg"],"format":"pdf"}"#);
        assert_eq!(response.status, 501);
        let text = String::from_utf8(response.drain().unwrap()).unwrap();
        assert!(text.contains("--spool"), "{text}");
    }

    /// A batch is scanned into separate files and merged into one document, which is what
    /// a feeder without this route leaves a person to do by hand in another program.
    #[test]
    fn a_merged_document_is_not_a_new_scan_in_the_spool() {
        let root = temp_dir("merge-kept");
        let server = spool_server(&root);
        for (name, page) in [
            ("a.jpg", filed_jpeg(80, 60, 300)),
            ("b.jpg", filed_jpeg(80, 60, 300)),
        ] {
            std::fs::write(root.join(name), page).unwrap();
        }
        let mut response = post(&server, "merge", r#"{"files":["a.jpg","b.jpg"]}"#);
        assert_eq!(response.status, 200);
        assert!(response.drain().unwrap().starts_with(b"%PDF"));
        let listed = String::from_utf8(get(&server, "files").drain().unwrap()).unwrap();
        let parsed: Json = serde_json::from_str(&listed).unwrap();
        let names: Vec<&str> = parsed
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(names.len(), 2, "the merge filed nothing: {listed}");
        assert!(names.contains(&"a.jpg") && names.contains(&"b.jpg"), "{listed}");
        std::fs::remove_dir_all(root).unwrap();
    }

    fn get(server: &Server, tail: &str) -> Response {
        call(Method::Get, server, tail, "")
    }

    fn del(server: &Server, tail: &str) -> Response {
        call(Method::Delete, server, tail, "")
    }

    fn put(server: &Server, tail: &str, body: &str) -> Response {
        call(Method::Put, server, tail, body)
    }

    fn post(server: &Server, tail: &str, body: &str) -> Response {
        call(Method::Post, server, tail, body)
    }

    fn call(method: Method, server: &Server, tail: &str, body: &str) -> Response {
        let request = Request::new(method, format!("/api/v1/{tail}"), body.as_bytes().to_vec());
        // The same split the socket's router makes (`server.rs:918`): a route is matched on the
        // path and reads its query off the request, so a test that names `preview?filter=blur`
        // has to hand `handle` the tail a client would.
        let path = tail.split(['?', '#']).next().unwrap_or(tail);
        handle(server, &request, path)
    }
}
