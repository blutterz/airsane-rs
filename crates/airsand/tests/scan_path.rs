//! The whole eSCL path — ticket, child, raster, encoder — against the stub
//! backend: no scanner, no root, and no port, but the same code a client drives.
//!
//! This is the test that hardware was standing in for. What a client asks for as
//! `application/pdf` has to come back as a PDF, and the only way to know that
//! without a lamp burning is to run the bytes through something that reads PDF.
//!
//! The spool tests at the end are the same argument about the front end's routes:
//! a scan that lands in a directory, and comes back out of it as the same bytes,
//! has never seen a lamp either.

#![cfg(all(unix, feature = "stub"))]

use airsane_escl::http::Method;
use airsane_escl::{Config, Model, Request, Response, Server};
use airsane_sane::{DeviceInfo, Proxy};
use std::path::{Path, PathBuf};

const AIRSAND: &str = env!("CARGO_BIN_EXE_airsand");
const FLAT: &str = "stub:flat";
const ADF: &str = "stub:adf";

/// The model the daemon reads from the device at startup, through the same child
/// that answers for it in service.
fn model(device: &str) -> Model {
    let proxy = Proxy::with_program(Path::new(AIRSAND), device).expect("the stub child starts");
    let options = proxy.options().expect("the stub answers");
    let info = DeviceInfo {
        name: device.to_string(),
        vendor: "STUB".into(),
        model: device.to_ascii_uppercase(),
        stype: "flatbed scanner".into(),
    };
    let model = Model::new(info, options);
    proxy.shutdown();
    model
}

fn server() -> Server {
    server_at(FLAT, "")
}

/// A daemon holding one stub device, with `options.conf` written as the test needs it.
fn server_at(device: &str, options: &str) -> Server {
    let config = Config {
        port: 0,
        base_path: String::new(),
        hostname: "stub".into(),
        webinterface: false,
        icon: None,
        options: airsane_config::OptionsFile::parse(options, Path::new(".")),
        job_timeout: std::time::Duration::from_secs(120),
        mdns_secure: false,
        gate: None,
        client_dir: None,
        spool: None,
        keep: Default::default(),
        ocr: None,
    };
    let (server, skipped) =
        Server::with_program(&config, vec![model(device)], Some(PathBuf::from(AIRSAND)));
    assert!(skipped.is_empty(), "{skipped:?}");
    server
}

/// As [`server_at`], with a spool: the front end's routes are only interesting with one.
fn spool_server(device: &str, root: &Path) -> Server {
    spool_server_at(device, root, "")
}

/// As [`spool_server`], with the `options.conf` the batch modes need.
fn spool_server_at(device: &str, root: &Path, options: &str) -> Server {
    let config = Config {
        port: 0,
        base_path: String::new(),
        hostname: "stub".into(),
        webinterface: false,
        icon: None,
        options: airsane_config::OptionsFile::parse(options, Path::new(".")),
        job_timeout: std::time::Duration::from_secs(120),
        mdns_secure: false,
        gate: None,
        client_dir: None,
        spool: Some(root.to_path_buf()),
        keep: Default::default(),
        ocr: None,
    };
    let (server, skipped) =
        Server::with_program(&config, vec![model(device)], Some(PathBuf::from(AIRSAND)));
    assert!(skipped.is_empty(), "{skipped:?}");
    server
}

/// A directory per test, so one scan is not another's history.
fn temp_dir(tag: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "airsand-scan-{}-{}-{tag}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos()
    ));
    std::fs::create_dir_all(&path).unwrap();
    path
}

/// `GET`/`POST`/`DELETE /api/v1/...`, through the same router a socket feeds.
fn api(server: &Server, method: Method, tail: &str, body: &str) -> Response {
    server.handle(&Request::new(
        method,
        format!("/api/v1/{tail}"),
        body.as_bytes().to_vec(),
    ))
}

/// A ticket in the shape AirSane's own page writes: three-hundredths of an inch,
/// a corner of the glass, and the format under test.
fn ticket(format: &str) -> String {
    ticket_at(format, "")
}

/// As [`ticket`], naming the tray. Empty leaves the choice to the device, which is
/// what a ticket that does not say does.
fn ticket_at(format: &str, slot: &str) -> String {
    let slot = if slot.is_empty() {
        String::new()
    } else {
        format!("<pwg:InputSlot>{slot}</pwg:InputSlot>")
    };
    format!(
        "<ScanSettings><pwg:ScanResolution>150</pwg:ScanResolution>\
         <pwg:PageSize>Letter</pwg:PageSize>\
         <x:DocumentFormat>{format}</x:DocumentFormat>\
         <x:ColorMode>Gray</x:ColorMode>{slot}\
         <x:ContentRegionUnits>escl:ThreeHundredthsOfInches</x:ContentRegionUnits>\
         <x:XOffset>0</x:XOffset><x:YOffset>0</x:YOffset>\
         <x:Width>100</x:Width><x:Height>100</x:Height></ScanSettings>"
    )
}

/// The first page of a job, as the client sees it.
fn first_page(server: &Server, format: &str) -> Response {
    let created = server.handle(&Request::new(
        Method::Post,
        "/eSCL/ScanJobs",
        ticket(format).into_bytes(),
    ));
    assert_eq!(created.status, 201, "{format} was not accepted");
    let location = created.location.clone().expect("a job URI");
    server.handle(&Request::new(
        Method::Get,
        format!("{location}/NextDocument"),
        Vec::new(),
    ))
}

/// A PDF is its header, its trailer, and nothing in between that contradicts them.
/// The box validates the same bytes with `pdfinfo` and ghostscript; this is the
/// part that has to hold on every machine, including a build one.
#[test]
fn a_page_asked_for_as_pdf_is_a_pdf() {
    let mut response = first_page(&server(), "application/pdf");
    assert_eq!(response.status, 200);
    assert_eq!(response.content_type.as_deref(), Some("application/pdf"));
    let body = response.drain().expect("the page was encodable");
    assert!(
        body.starts_with(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n"),
        "opens with {}",
        String::from_utf8_lossy(&body[..body.len().min(40)])
    );
    assert!(
        body.ends_with(b"%%EOF\n"),
        "a PDF that does not finish is a repair job"
    );
    let text = String::from_utf8_lossy(&body);
    assert_eq!(
        text.matches("/Type /Page ").count(),
        1,
        "one page asked, one page given"
    );
    assert!(
        text.contains("/Filter /DCTDecode"),
        "the JPEG goes in as itself"
    );
    assert!(
        text.contains("/ColorSpace /DeviceGray"),
        "the ticket asked for Gray"
    );
    assert!(
        text.contains("startxref\n"),
        "the table is where it says it is"
    );
    // The stub gives a one-inch square at the resolution it was given, and a page
    // is the frame the backend reports rather than the region the ticket named.
    assert!(
        text.contains("/MediaBox [0 0 72.00 72.00]"),
        "an inch of paper is 72 points"
    );
}

#[test]
fn the_other_two_formats_arrive_as_themselves() {
    let server = server();

    let mut jpeg = first_page(&server, "image/jpeg");
    assert_eq!(jpeg.status, 200);
    assert_eq!(jpeg.content_type.as_deref(), Some("image/jpeg"));
    let jpeg = jpeg.drain().unwrap();
    assert!(
        jpeg.starts_with(&[0xff, 0xd8, 0xff]),
        "a JPEG starts with its marker"
    );
    assert!(
        jpeg.ends_with(&[0xff, 0xd9]),
        "and ends with its terminator"
    );

    let mut png = first_page(&server, "image/png");
    assert_eq!(png.status, 200);
    assert_eq!(png.content_type.as_deref(), Some("image/png"));
    let png = png.drain().unwrap();
    assert!(png.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]));
    assert!(&png[12..16] == b"IHDR", "the header chunk comes first");
}

/// The job's whole life, in the order a client drives it: take the ticket, pull
/// the page, pull it again, close the job.
#[test]
fn a_job_that_has_been_read_reports_itself_and_then_leaves() {
    let server = server();
    let created = server.handle(&Request::new(
        Method::Post,
        "/eSCL/ScanJobs",
        ticket("image/jpeg").into_bytes(),
    ));
    let location = created.location.clone().unwrap();

    let mut status = server.handle(&Request::new(
        Method::Get,
        "/eSCL/ScannerStatus",
        Vec::new(),
    ));
    let text = String::from_utf8_lossy(&status.drain().unwrap()).into_owned();
    assert!(text.contains("<pwg:State>Processing</pwg:State>"), "{text}");

    let mut page = server.handle(&Request::new(
        Method::Get,
        format!("{location}/NextDocument"),
        Vec::new(),
    ));
    assert_eq!(page.status, 200);
    assert!(
        page.drain().unwrap().len() > 1024,
        "an inch at 150dpi is not a thumbnail"
    );

    let after = server.handle(&Request::new(
        Method::Get,
        format!("{location}/NextDocument"),
        Vec::new(),
    ));
    assert_eq!(after.status, 404, "one page was all the glass had");

    let mut status = server.handle(&Request::new(
        Method::Get,
        "/eSCL/ScannerStatus",
        Vec::new(),
    ));
    let text = String::from_utf8_lossy(&status.drain().unwrap()).into_owned();
    assert!(text.contains("<pwg:State>Idle</pwg:State>"), "{text}");

    let closed = server.handle(&Request::new(Method::Delete, &location, Vec::new()));
    assert_eq!(closed.status, 200);
}

/// The feeder, end to end: three sheets in the tray, one document per request, and the
/// device given back when the tray says it is empty.
///
/// That the count stops at three is what proves the session survived the pages. The
/// stub's sheet counter lives in the open session, so a child closed and reopened
/// between requests would answer with sheet one forever and never reach the fourth
/// request with a 404.
#[test]
fn a_feeder_job_answers_one_document_per_request() {
    let server = server_at(ADF, "device stub:adf\nbatch-scan 1\n");
    let created = server.handle(&Request::new(
        Method::Post,
        "/eSCL/ScanJobs",
        ticket_at("image/jpeg", "Feeder").into_bytes(),
    ));
    assert_eq!(created.status, 201, "the feeder ticket was not accepted");
    let location = created.location.clone().unwrap();

    let mut sheets = 0;
    let mut sizes = Vec::new();
    for _ in 0..6 {
        let mut page = server.handle(&Request::new(
            Method::Get,
            format!("{location}/NextDocument"),
            Vec::new(),
        ));
        if page.status == 404 {
            break;
        }
        assert_eq!(page.status, 200, "sheet {sheets} did not come out");
        let body = page.drain().expect("the sheet was encodable");
        assert!(
            body.starts_with(&[0xff, 0xd8, 0xff]),
            "sheet {sheets} is not a jpeg"
        );
        sizes.push(body.len());
        sheets += 1;
    }
    assert_eq!(sheets, 3, "three sheets were in the tray: {sizes:?}");

    let mut status = server.handle(&Request::new(
        Method::Get,
        "/eSCL/ScannerStatus",
        Vec::new(),
    ));
    let text = String::from_utf8_lossy(&status.drain().unwrap()).into_owned();
    assert!(
        text.contains("<pwg:ImagesCompleted>3</pwg:ImagesCompleted>"),
        "{text}"
    );
    assert!(text.contains("<pwg:State>Idle</pwg:State>"), "{text}");

    // An empty tray is the end of a job, not a scanner that is still spoken for.
    let again = server.handle(&Request::new(
        Method::Post,
        "/eSCL/ScanJobs",
        ticket_at("image/jpeg", "Feeder").into_bytes(),
    ));
    assert_eq!(again.status, 201, "the empty tray kept the device");
}

/// The glass keeps the answer it has always given: one page, and the device back.
/// Without this, every change that makes the feeder work would be allowed to make the
/// common case hold a scanner open for a timeout nobody is waiting on.
#[test]
fn a_platen_ticket_still_ends_at_its_one_page() {
    let server = server_at(ADF, "");
    let created = server.handle(&Request::new(
        Method::Post,
        "/eSCL/ScanJobs",
        ticket_at("image/jpeg", "Platen").into_bytes(),
    ));
    let location = created.location.clone().unwrap();
    let mut page = server.handle(&Request::new(
        Method::Get,
        format!("{location}/NextDocument"),
        Vec::new(),
    ));
    assert_eq!(page.status, 200);
    assert!(!page.drain().unwrap().is_empty());
    let after = server.handle(&Request::new(
        Method::Get,
        format!("{location}/NextDocument"),
        Vec::new(),
    ));
    assert_eq!(after.status, 404, "the glass has no second sheet");
}

/// The body the built-in page posts: its five selects in the order they are drawn,
/// then the button that was pressed. A format is urlencoded because that is what a
/// browser writes, and the whole point of the pair is that the parser and the page
/// agree on it without a script in between.
fn page_post(format: &str, button: &str) -> Vec<u8> {
    format!(
        "DocumentFormat={format}&ColorMode=Gray&InputSource=Platen&PaperSize=A6+Portrait\
         &Resolution=150+dpi&{button}"
    )
    .into_bytes()
}

fn header(response: &Response, name: &str) -> Option<String> {
    response
        .extra
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
}

fn state(server: &Server) -> String {
    let mut status = server.handle(&Request::new(
        Method::Get,
        "/eSCL/ScannerStatus",
        Vec::new(),
    ));
    let text = String::from_utf8_lossy(&status.drain().unwrap()).into_owned();
    text.split("<pwg:State>")
        .nth(1)
        .and_then(|rest| rest.split("</pwg:State>").next())
        .unwrap_or("nothing")
        .to_string()
}

/// What the page promises is that pressing a button gives you a file with a name. The
/// extension is the only part of an eSCL scan a person keeps, so it is checked here
/// rather than left to the browser's mercy.
#[test]
fn a_post_from_the_page_returns_the_file_it_names() {
    let server = server();
    let mut response = server.handle(&Request::new(
        Method::Post,
        "/eSCL",
        page_post("image%2Fjpeg", "download=Scan+and+download"),
    ));
    assert_eq!(response.status, 200);
    assert_eq!(response.content_type.as_deref(), Some("image/jpeg"));
    assert_eq!(
        header(&response, "content-disposition").as_deref(),
        Some("attachment;filename=\"Scan.jpg\""),
        "a downloaded scan is named for its format"
    );
    let scan = response.drain().expect("the page posted a scan");
    assert!(
        scan.starts_with(&[0xff, 0xd8, 0xff]),
        "not a jpeg: {scan:?}"
    );
    assert!(scan.ends_with(&[0xff, 0xd9]));

    // A6 at 150 dpi is the region asked for, not the whole glass and not a thumbnail.
    assert!(scan.len() > 1024, "{} bytes is not a page", scan.len());
    assert_eq!(state(&server), "Idle", "the glass was kept after the page");

    let mut again = server.handle(&Request::new(
        Method::Post,
        "/eSCL",
        page_post("application%2Fpdf", "download=Scan+and+download"),
    ));
    assert_eq!(again.status, 200);
    assert_eq!(again.content_type.as_deref(), Some("application/pdf"));
    assert_eq!(
        header(&again, "content-disposition").as_deref(),
        Some("attachment;filename=\"Scan.pdf\"")
    );
    assert!(again.drain().unwrap().starts_with(b"%PDF-"));
}

/// A preview is the same ticket at the coarsest setting, and the page that shows it has
/// to point the browser at the document it just made. Nothing is fetched by the daemon
/// here: the `<img>` is what pulls the pixels, which is also what hands the device back.
#[test]
fn a_preview_post_leaves_a_picture_for_the_browser_to_fetch() {
    let server = server();
    let mut response = server.handle(&Request::new(
        Method::Post,
        "/eSCL",
        page_post("image%2Fjpeg", "preview=Update+preview"),
    ));
    assert_eq!(response.status, 200);
    assert_eq!(response.content_type.as_deref(), Some("text/html"));
    let html = String::from_utf8(response.drain().expect("the page is a body")).unwrap();
    assert!(html.contains("<img src=\""), "{html}");
    assert!(html.contains("<p id=\"note\"></p>"), "{html}");

    let uri = html
        .split("<img src=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("the preview URI")
        .to_string();
    let mut picture = server.handle(&Request::new(Method::Get, &uri, Vec::new()));
    assert_eq!(picture.status, 200, "{uri} was not fetchable");
    assert_eq!(picture.content_type.as_deref(), Some("image/jpeg"));
    assert!(picture.drain().unwrap().starts_with(&[0xff, 0xd8, 0xff]));
    assert_eq!(state(&server), "Idle", "the preview kept the device open");
}

/// A device already spoken for is a line a person reads, not a status page and not a
/// second job that collides with the first. Then the job that held it is cancelled, and
/// the very same post works.
#[test]
fn a_post_while_another_client_holds_the_device_says_so_and_recovers() {
    let server = server();
    let created = server.handle(&Request::new(
        Method::Post,
        "/eSCL/ScanJobs",
        ticket("image/jpeg").into_bytes(),
    ));
    assert_eq!(created.status, 201);
    let location = created.location.clone().unwrap();

    let mut response = server.handle(&Request::new(
        Method::Post,
        "/eSCL",
        page_post("image%2Fjpeg", "download=Scan+and+download"),
    ));
    assert_eq!(response.status, 200, "the refusal arrives as a page");
    assert_eq!(response.content_type.as_deref(), Some("text/html"));
    let html = String::from_utf8(response.drain().expect("the page is a body")).unwrap();
    assert!(html.contains("busy with another job"), "{html}");
    // The choices survive the trip, so the next press is the one intended. `PaperSize` is
    // asked for as a name and comes back as the region it means — the page has had number
    // boxes instead of a paper select since #52, and a refusal that lost the geometry would
    // send the person back to the whole glass without telling them.
    assert!(html.contains("name=\"Width\" value=\"105.0\""), "{html}");
    assert!(html.contains("name=\"Height\" value=\"148.0\""), "{html}");
    assert!(
        html.contains("<option value=\"150 dpi\" selected>"),
        "{html}"
    );

    let closed = server.handle(&Request::new(Method::Delete, &location, Vec::new()));
    assert_eq!(closed.status, 200);
    let mut scan = server.handle(&Request::new(
        Method::Post,
        "/eSCL",
        page_post("image%2Fjpeg", "download=Scan+and+download"),
    ));
    assert_eq!(scan.status, 200);
    assert_eq!(scan.content_type.as_deref(), Some("image/jpeg"));
    assert!(!scan.drain().unwrap().is_empty());
}

/// Percent-encoding a name into a path, which is what a browser does to the space every
/// scan's name has had since the first install.
fn enc(name: &str) -> String {
    let mut out = String::new();
    for byte in name.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-' => out.push(*byte as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// The same table the route's own encoder is, written independently so that a mistake in
/// one of them shows up as a failing comparison instead of a passing pair.
fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let word = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(T[(word >> 18 & 63) as usize] as char);
        out.push(T[(word >> 12 & 63) as usize] as char);
        out.push(if chunk.len() > 1 { T[(word >> 6 & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[(word & 63) as usize] as char } else { '=' });
    }
    out
}

/// Only as much of the string as the caller is looking for is decoded, because the reason to read
/// it is a magic number or a start-of-frame segment and both are near the front. `atob` ignores
/// everything after padding, so `+/` never reach a short head.
fn base64_decode_head(text: &str, chars: usize) -> Vec<u8> {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0u32;
    for &byte in text.as_bytes().iter().take(chars) {
        let Some(six) = T.iter().position(|&c| c == byte).map(|p| p as u32) else {
            break;
        };
        acc = (acc << 6) | six;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

/// The JSON the routes answer with, read the way the page reads it.
fn json(response: &mut Response) -> serde_json::Value {
    let body = response.drain().expect("a body");
    serde_json::from_slice(&body).expect("a JSON body")
}

/// The front end's scan button, end to end. What the page posts becomes a file in the
/// spool, the Files list names it, and the download route gives back the same bytes the
/// encoder made — which is the only way to know that the page's file and the protocol's
/// stream are the same scan rather than something next to it.
#[test]
fn a_scan_from_the_page_is_kept_and_comes_back_as_itself() {
    let root = temp_dir("kept");
    let server = spool_server(FLAT, &root);
    let mut made = api(
        &server,
        Method::Post,
        "scan",
        r#"{"version":1,"params":{"deviceId":"stub:flat","resolution":150,
            "mode":"Gray","width":25.4,"height":25.4},
           "pipeline":"JPG | @:pipeline.high-quality","filters":[],
           "batch":"none","index":0}"#,
    );
    let body = json(&mut made);
    assert_eq!(made.status, 200, "{body}");
    let file = &body["file"];
    let name = file["name"].as_str().expect("a name").to_string();
    assert!(name.starts_with("scan_"), "{name}");
    assert!(name.ends_with(".jpg"), "{name} is the pipeline's format");
    assert!(file["size"].as_u64().unwrap_or(0) > 0, "an empty file is not a scan: {file}");
    assert_eq!(state(&server), "Idle", "the page's scan kept the glass");

    let mut listed = api(&server, Method::Get, "files", "");
    let listed = json(&mut listed);
    assert_eq!(
        listed.as_array().map(Vec::len),
        Some(1),
        "the list is the directory: {listed}"
    );
    assert_eq!(listed[0]["name"].as_str(), Some(name.as_str()));

    let on_disk = std::fs::read(root.join(&name)).expect("the file is where it said");
    let mut download = api(&server, Method::Get, &format!("files/{}", enc(&name)), "");
    assert_eq!(download.status, 200);
    assert_eq!(download.content_type.as_deref(), Some("image/jpeg"));
    let bytes = download.drain().unwrap();
    assert_eq!(bytes, on_disk, "the route serves the file, not a re-encode");
    assert!(bytes.starts_with(&[0xff, 0xd8, 0xff]) && bytes.ends_with(&[0xff, 0xd9]));

    let mut gone = api(&server, Method::Delete, &format!("files/{}", enc(&name)), "");
    assert_eq!(gone.status, 200);
    assert_eq!(json(&mut gone)["deleted"].as_bool(), Some(true));
    assert!(!root.join(&name).exists(), "the delete deleted");
    let mut empty = api(&server, Method::Get, "files", "");
    assert_eq!(empty.drain().unwrap(), b"[]");
    std::fs::remove_dir_all(root).unwrap();
}

/// The format dropdown's `PDF (JPG | 高画质)` entry, end to end: the name comes back as it
/// went out, the scan is kept under `.pdf`, and what the download route serves is one page
/// whose image is the JPEG the raster became — the same document #57 merges, made from a
/// single press.
#[test]
fn a_page_asked_for_as_pdf_is_kept_as_one() {
    let root = temp_dir("kept-pdf");
    let server = spool_server(FLAT, &root);
    let mut made = api(
        &server,
        Method::Post,
        "scan",
        r#"{"version":1,"params":{"deviceId":"stub:flat","resolution":150,
            "mode":"Gray","width":25.4,"height":25.4},
            "pipeline":"PDF (JPG | @:pipeline.high-quality)"}"#,
    );
    let body = json(&mut made);
    assert_eq!(made.status, 200, "{body}");
    let name = body["file"]["name"].as_str().expect("a name").to_string();
    assert!(name.ends_with(".pdf"), "{name} is the pipeline's format");
    assert!(body["file"]["size"].as_u64().unwrap_or(0) > 0, "an empty file is not a scan: {body}");
    assert_eq!(state(&server), "Idle", "a PDF page released the glass");

    let mut download = api(&server, Method::Get, &format!("files/{}", enc(&name)), "");
    assert_eq!(download.content_type.as_deref(), Some("application/pdf"));
    let bytes = download.drain().unwrap();
    assert_eq!(bytes, std::fs::read(root.join(&name)).unwrap());
    let text = String::from_utf8_lossy(&bytes).into_owned();
    assert!(bytes.starts_with(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n"), "{text}");
    assert!(bytes.ends_with(b"%%EOF\n"), "a page that never finished is a repair job");
    assert!(text.contains("/Count 1 "), "{text}");
    assert_eq!(text.matches("/Filter /DCTDecode").count(), 1, "one JPEG inside");
    std::fs::remove_dir_all(root).unwrap();
}

/// The other half of the container's name: `PDF (TIF | 无压缩)` puts the scan's own rows in
/// the document rather than a JPEG of them, which is the only difference the parentheses can
/// carry and the reason the byte count says so. The dictionary is the whole claim — the
/// predictor *is* the PNG row filter, and `/Colors`, `/BitsPerComponent` and `/Columns` are
/// the geometry the zlib stream does not carry — so a file that says `/DCTDecode` here is a
/// scan that threw its samples away on the way past the format dropdown.
#[test]
fn a_page_asked_for_as_lossless_pdf_keeps_its_rows() {
    let root = temp_dir("kept-pdf-rows");
    let server = spool_server(FLAT, &root);
    let mut made = api(
        &server,
        Method::Post,
        "scan",
        r#"{"version":1,"params":{"deviceId":"stub:flat","resolution":150,
            "mode":"Gray","width":25.4,"height":25.4},
            "pipeline":"PDF (TIF | @:pipeline.uncompressed)"}"#,
    );
    let body = json(&mut made);
    assert_eq!(made.status, 200, "{body}");
    let name = body["file"]["name"].as_str().expect("a name").to_string();
    assert!(name.ends_with(".pdf"), "{name} is the container the name promised");
    assert_eq!(state(&server), "Idle", "a PDF page released the glass");
    let mut download = api(&server, Method::Get, &format!("files/{}", enc(&name)), "");
    assert_eq!(download.content_type.as_deref(), Some("application/pdf"));
    let bytes = download.drain().unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    assert!(bytes.starts_with(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n"), "{text}");
    assert!(bytes.ends_with(b"%%EOF\n"), "a page that never finished is a repair job");
    // 150 dpi over an inch is a 150 pixel row, and one grey sample per pixel.
    assert_eq!(
        text.matches(
            "/ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode \
             /DecodeParms << /Predictor 15 /Colors 1 /BitsPerComponent 8 /Columns 150 >>"
        ).count(),
        1,
        "one lossless page, described: {text}"
    );
    assert_eq!(text.matches("/Filter /DCTDecode").count(), 0, "no JPEG was made to be dropped");
    std::fs::remove_dir_all(root).unwrap();
}

/// The page's filters, through the route the front end posts to and into the pixels the file
/// is made of. An uncompressed TIFF keeps its rows, so `threshold` is readable as exactly what
/// it claims: the stub's grey ramp, cut at four fifths of the tone scale. A name this build has
/// no filter behind it is said in the log and changes nothing, which is the other half of the
/// same request — the scan must not come back different from what was asked, in either
/// direction.
#[test]
fn a_filter_the_page_names_reaches_the_file_it_leaves() {
    let root = temp_dir("filter-route");
    let server = spool_server(FLAT, &root);
    let scanned = |filters: &str| {
        let mut made = api(
            &server,
            Method::Post,
            "scan",
            &format!(
                r#"{{"version":1,"params":{{"deviceId":"{FLAT}","resolution":250,"mode":"Gray",
                    "width":25.4,"height":25.4}},"pipeline":"TIF | @:pipeline.uncompressed",
                    "filters":{filters},"batch":"none","index":0}}"#
            ),
        );
        let body = json(&mut made);
        assert_eq!(made.status, 200, "{body}");
        let name = body["file"]["name"].as_str().expect("a name").to_string();
        std::fs::read(root.join(&name)).expect("the file is where it said")
    };
    let has = |bytes: &[u8], row: &[u8]| bytes.windows(row.len()).any(|w| w == row);
    // The stub's frame is `resolution` samples wide whatever the requested geometry says, so
    // 250 dpi is a 250 px row and the stub's first row is the count of it — which is what puts
    // the 205 cut inside the ramp rather than under all of it.
    let ramp: Vec<u8> = (0..250u32).map(|c| c as u8).collect();
    let mut cut = vec![0u8; 205];
    cut.resize(250, 255);

    let plain = scanned("[]");
    assert!(has(&plain, &ramp), "the row is the ramp the stub sent");
    assert!(!has(&plain, &cut), "and nothing was done to it");
    let kept = scanned(r#"["threshold"]"#);
    assert!(has(&kept, &cut), "cut at four fifths, every sample of it");
    assert!(!has(&kept, &ramp), "no shade of the ramp survived");
    assert_eq!(kept.len(), plain.len(), "the same page rather than a shorter one");
    // The head holds this whole page, and its samples are `(line + col) mod 256` — 244 of each
    // value from 0 to 242, then 245…250 climbing to 249 and falling back, so 2 % of the 62,500
    // samples is five bins off the bottom and six off the top. The stretch therefore runs over
    // 5..=250, which is the same arithmetic written out here so that a change of clip or of curve
    // fails a row rather than a picture somebody has to look at.
    let (lo, hi) = (5usize, 250usize);
    let stretched: Vec<u8> = (0..250u32)
        .map(|c| {
            let c = c as usize;
            let over = c - c.min(lo);
            u8::try_from((over * 255 + (hi - lo) / 2) / (hi - lo)).unwrap_or(u8::MAX)
        })
        .collect();
    let contrast = scanned(r#"["more-contrast"]"#);
    assert!(
        has(&contrast, &stretched),
        "高对比度 spreads the page's own 2%..98% span to full black and white"
    );
    assert_eq!(contrast.len(), plain.len(), "and the same page length");
    let unknown = scanned(r#"["descreen"]"#);
    assert_eq!(
        unknown, plain,
        "a name with no filter behind it leaves the scan it was given"
    );
    std::fs::remove_dir_all(&root).unwrap();
}

/// What a JPEG says its own size is, read out of the start-of-frame segment. The only
/// way to check a thumbnail without a decoder, which is the thing this build does not have.
fn jpeg_size(bytes: &[u8]) -> Option<(u16, u16)> {
    let mut at = 2;
    while at + 8 < bytes.len() {
        if bytes[at] != 0xff {
            return None;
        }
        let marker = bytes[at + 1];
        let len = u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]);
        if matches!(marker, 0xc0..=0xc3) {
            return Some((
                u16::from_be_bytes([bytes[at + 7], bytes[at + 8]]),
                u16::from_be_bytes([bytes[at + 5], bytes[at + 6]]),
            ));
        }
        at += 2 + usize::from(len.max(2));
    }
    None
}

/// The Files row's picture. Upstream shrinks the stored file with
/// `convert '<file>'[0] -resize 256 -quality 75` (`api.js:138`); nothing here can read a
/// JPEG back, so the same-sized picture comes out of the rows the scan was made of, filed
/// under the name the scan got and taken away with it.
#[test]
fn a_kept_scan_leaves_a_picture_for_its_row() {
    let root = temp_dir("row");
    let server = spool_server(FLAT, &root);
    // 600 dpi over an inch is a 600x600 frame — more than twice the budget, so this also
    // says the step was applied rather than the page copied.
    let mut made = api(
        &server,
        Method::Post,
        "scan",
        r#"{"version":1,"params":{"deviceId":"stub:flat","resolution":600,"mode":"Gray",
            "width":25.4,"height":25.4},"pipeline":"JPG | @:pipeline.medium-quality"}"#,
    );
    let body = json(&mut made);
    let name = body["file"]["name"].as_str().expect("a name").to_string();
    let mut asked = api(&server, Method::Get, &format!("files/{}/thumbnail", enc(&name)), "");
    assert_eq!(asked.status, 200, "{name} has the picture its row asks for");
    assert_eq!(asked.content_type.as_deref(), Some("image/jpeg"));
    let thumb = asked.drain().unwrap();
    assert!(thumb.starts_with(&[0xff, 0xd8, 0xff]) && thumb.ends_with(&[0xff, 0xd9]));
    assert_eq!(
        jpeg_size(&thumb),
        Some((200, 200)),
        "600 px against a 256 px budget is every third pixel, both ways"
    );
    let kept = std::fs::read(root.join(&name)).expect("the scan itself");
    assert!(thumb.len() < kept.len(), "{} against {}", thumb.len(), kept.len());

    let gone = api(&server, Method::Delete, &format!("files/{}", enc(&name)), "");
    assert_eq!(gone.status, 200);
    let mut again = api(&server, Method::Get, &format!("files/{}/thumbnail", enc(&name)), "");
    assert_eq!(again.status, 404, "the row loses its picture with its file");
    assert!(String::from_utf8(again.drain().unwrap()).unwrap().contains("thumbnail"));
    std::fs::remove_dir_all(root).unwrap();
}

/// The Files list as the page reads it.
fn rows(server: &Server) -> Vec<serde_json::Value> {
    let mut listed = api(server, Method::Get, "files", "");
    json(&mut listed).as_array().cloned().unwrap_or_default()
}

/// What the batch directories of the spool hold, by name. A batch's pages are nobody's Files rows,
/// so this is the only way to see them — and the only way to see that they went away.
fn batch_pages(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(root).expect("the spool is there") {
        let dir = entry.expect("an entry").path();
        if !dir.is_dir() || !dir.file_name().unwrap().to_string_lossy().starts_with(".batch-") {
            continue;
        }
        for page in std::fs::read_dir(&dir).expect("the batch made its directory") {
            out.push(
                page.expect("a page")
                    .path()
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    out.sort();
    out
}

/// The ticket of a press of the glass, in the shape `ui/src/api/request.js` writes one.
fn pressed(index: i32, pipeline: &str, batch: &str) -> String {
    pressed_at(FLAT, "", index, pipeline, batch)
}

/// As [`pressed`], on another device and out of another tray. The page's `source` is the device's
/// own word for the tray, which is what `job::pick_source` reads.
fn pressed_at(device: &str, slot: &str, index: i32, pipeline: &str, batch: &str) -> String {
    let source = if slot.is_empty() {
        String::new()
    } else {
        format!(r#""source":"{slot}","#)
    };
    format!(
        r#"{{"version":1,"params":{{"deviceId":"{device}",{source}"resolution":150,"mode":"Gray",
            "width":25.4,"height":25.4}},"pipeline":"{pipeline}","filters":[],
            "batch":"{batch}","index":{index}}}"#
    )
}

/// The batch directories of the spool, by name — the thing that is either there or not, whatever
/// it holds. An empty directory is still the litter a person counts in `/var/lib/airsand/scans`.
fn batch_dirs(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(root).expect("the spool is there") {
        let dir = entry.expect("an entry").path();
        if dir.is_dir() && dir.file_name().unwrap().to_string_lossy().starts_with(".batch-") {
            out.push(dir.file_name().unwrap().to_string_lossy().into_owned());
        }
    }
    out.sort();
    out
}

/// The batch dialog's protocol, pressed the way `Scan.vue` presses it: each sheet answers with its
/// own number and a picture of itself and files nothing, and only 完成 turns the pages into one
/// document. What stays between the presses is the pages and nothing else — this box's backend
/// answers only the first `sane_start` of a `sane_open` on the glass, measured with
/// `scanimage --batch-count=2`, so every press is an open of its own and the device is honestly
/// free while a person turns the sheet over.
#[test]
fn a_manual_batch_ends_as_one_document_of_its_presses() {
    let root = temp_dir("batch-manual");
    let server = spool_server(FLAT, &root);
    let pdf = "PDF (JPG | @:pipeline.high-quality)";

    let mut first = api(&server, Method::Post, "scan", &pressed(1, pdf, "manual"));
    let body = json(&mut first);
    assert_eq!(first.status, 200, "{body}");
    assert_eq!(body["index"], 1, "the dialog stays open on a press number: {body}");
    assert!(body.get("file").is_none(), "a sheet is not a scan yet: {body}");
    let shown = base64_decode_head(body["image"].as_str().expect("the dialog's preview"), 8);
    assert_eq!(&shown[..3], &[0xff, 0xd8, 0xff], "a JPEG, in the base64 `image` is drawn as");
    assert_eq!(state(&server), "Idle", "the press ended with its child, so the glass is free");
    assert!(rows(&server).is_empty(), "nothing is a Files row until the batch ends");
    assert_eq!(batch_pages(&root), ["1.jpg"], "the page is named for its press");

    let mut second = api(&server, Method::Post, "scan", &pressed(2, pdf, "manual"));
    let body = json(&mut second);
    assert_eq!(body["index"], 2, "{body}");
    assert_eq!(batch_pages(&root), ["1.jpg", "2.jpg"], "one directory, both passes");

    // 完成: the sheets the dialog collected become one document, the pages go with it, and the
    // device comes back. This is the only press that answers with a file, and the only reason the
    // front end leaves the page.
    let mut done = api(&server, Method::Post, "scan", &pressed(-1, pdf, "manual"));
    let body = json(&mut done);
    assert_eq!(done.status, 200, "{body}");
    assert!(body.get("index").is_none(), "a response without a press closes the dialog: {body}");
    let name = body["file"]["name"].as_str().expect("a name").to_string();
    assert!(name.ends_with(".pdf"), "{name} is the container the dropdown named");
    assert_eq!(state(&server), "Idle", "the finished batch gave the device back");
    let kept = std::fs::read(root.join(&name)).expect("the document is in the spool");
    let text = String::from_utf8_lossy(&kept).into_owned();
    assert!(text.contains("/Count 2 "), "two sheets, one document: {text}");
    assert_eq!(text.matches("/Filter /DCTDecode").count(), 2, "each page is its own JPEG");
    assert_eq!(rows(&server).len(), 1, "the document is the row, not the pages");
    assert!(batch_pages(&root).is_empty(), "the batch directory went with its pages");
    let mut picture = api(&server, Method::Get, &format!("files/{}/thumbnail", enc(&name)), "");
    let why = String::from_utf8_lossy(&picture.drain().unwrap_or_default()).into_owned();
    assert_eq!(picture.status, 200, "the row has the first sheet's picture: {why}");
    std::fs::remove_dir_all(root).unwrap();
}

/// The dialog's card and the Files row's cell want two different pictures of one sheet, and a
/// flatbed hands over its rows once: `BatchDialog.vue` draws `image` at the width of a
/// `max-width: 620` card, where upstream sends a whole page
/// (`ScanController.imageAsBuffer()` → `convert - -quality 75 jpg:-`, no resize), while a row's
/// picture is upstream's 256 px (`api.js:138`). This daemon has no decoder, so both have to come
/// off the same pass — which is what the second tee on a `Raster` is for.
///
/// 1200 dpi is the resolution that tells them apart, and it is the one the L3210 has: the stub
/// draws a one-inch square, so it is 1200 px wide, the dialog's copy steps 1 and is the page, and
/// the row's steps 5 and is 240 px. At 150 dpi both tees step 1 and the comparison says nothing.
#[test]
fn the_dialog_gets_the_page_and_the_row_gets_a_thumbnail() {
    let root = temp_dir("batch-two-sizes");
    let server = spool_server(FLAT, &root);
    let pdf = "PDF (JPG | @:pipeline.high-quality)";
    let mut press = api(
        &server,
        Method::Post,
        "scan",
        &format!(
            r#"{{"version":1,"params":{{"deviceId":"{FLAT}","resolution":1200,"mode":"Gray",
                "width":25.4,"height":25.4}},"pipeline":"{pdf}",
                "filters":[],"batch":"manual","index":1}}"#
        ),
    );
    let body = json(&mut press);
    assert_eq!(press.status, 200, "{body}");
    // A hundred and twenty eight characters is ninety six bytes, and every encoder here
    // writes its start-of-frame inside the first hundred.
    let shown = base64_decode_head(body["image"].as_str().expect("the dialog's picture"), 128);
    assert_eq!(
        jpeg_size(&shown),
        Some((1200, 1200)),
        "the card is drawn from the page rather than from a fifth of it"
    );

    // 完成 files the document and gives the row the first sheet's picture — the other tee of the
    // same press. One sheet, two sizes, and the lamp burned once.
    let mut done = api(&server, Method::Post, "scan", &pressed_at(FLAT, "", -1, pdf, "manual"));
    let body = json(&mut done);
    assert_eq!(done.status, 200, "{body}");
    let name = body["file"]["name"].as_str().expect("a name").to_string();
    let mut row = api(&server, Method::Get, &format!("files/{}/thumbnail", enc(&name)), "");
    let bytes = row.drain().unwrap_or_default();
    assert_eq!(
        jpeg_size(&bytes),
        Some((240, 240)),
        "the row keeps upstream's 256 px aim, which a 1200 px page steps 5 to reach"
    );
    std::fs::remove_dir_all(root).unwrap();
}

/// A run of one-page formats has no container to be poured into, and the other implementation's
/// answer is an archive: `scan-controller.js:99-104` names the output `archive.zip` the moment the
/// pipeline leaves more than one file behind. Filing each sheet as its own row instead — which is
/// what this daemon did — turns a twelve-page run into twelve rows where upstream has one.
///
/// One sheet is the exception the same code makes: a file inside a file says nothing the file
/// itself does not, so a run that never got past a page is filed as the scan it already was.
#[test]
fn a_batch_of_pages_ends_as_one_archive_of_them() {
    let root = temp_dir("batch-zip");
    let server = spool_server(FLAT, &root);
    let jpg = "JPG | @:pipeline.high-quality";

    let mut first = api(&server, Method::Post, "scan", &pressed(1, jpg, "manual"));
    let body = json(&mut first);
    assert_eq!(body["index"], 1, "a press is a sheet, not a scan: {body}");
    let mut second = api(&server, Method::Post, "scan", &pressed(2, jpg, "manual"));
    let body = json(&mut second);
    assert_eq!(body["index"], 2, "{body}");
    assert_eq!(batch_pages(&root), ["1.jpg", "2.jpg"]);
    assert!(rows(&server).is_empty(), "no page is a row while the run is open");

    let mut done = api(&server, Method::Post, "scan", &pressed(-1, jpg, "manual"));
    let body = json(&mut done);
    assert_eq!(done.status, 200, "{body}");
    assert!(body.get("index").is_none(), "no press number closes the dialog: {body}");
    let name = body["file"]["name"].as_str().expect("a name").to_string();
    assert!(name.ends_with(".zip"), "{name} is the archive, not a page");
    assert_eq!(body["file"]["extension"], ".zip", "the row says what it holds");
    assert_eq!(rows(&server).len(), 1, "one row for the run, as upstream has one");
    assert!(batch_pages(&root).is_empty(), "the batch went with its pages");

    let kept = std::fs::read(root.join(&name)).expect("the archive is in the spool");
    assert!(
        kept.starts_with(&[0x50, 0x4b, 0x03, 0x04]),
        "a zip opens with its first member's header"
    );
    assert_eq!(
        kept.windows(4).filter(|w| *w == [0x50, 0x4b, 0x03, 0x04]).count(),
        2,
        "both sheets are in it"
    );
    assert_eq!(
        kept.windows(4).filter(|w| *w == [0x50, 0x4b, 0x01, 0x02]).count(),
        2,
        "and both are in the table at the end"
    );
    for page in ["1.jpg", "2.jpg"] {
        assert!(
            kept.windows(page.len()).any(|w| w == page.as_bytes()),
            "{page} is named in the archive"
        );
    }

    let mut download = api(&server, Method::Get, &format!("files/{}", enc(&name)), "");
    assert_eq!(download.status, 200);
    assert_eq!(
        download.content_type.as_deref(),
        Some("application/zip"),
        "the row is served as what it is"
    );
    assert_eq!(
        download.drain().unwrap(),
        kept,
        "the route serves the archive, not a re-write of it"
    );
    let mut picture = api(&server, Method::Get, &format!("files/{}/thumbnail", enc(&name)), "");
    let why = String::from_utf8_lossy(&picture.drain().unwrap_or_default()).into_owned();
    assert_eq!(
        picture.status,
        200,
        "the row shows the first sheet rather than nothing: {why}"
    );
    std::fs::remove_dir_all(root).unwrap();
}

/// The single sheet upstream leaves as a file: `filenames.length > 1` is the whole test, so a run
/// that stopped at one press is the page, under a name a person can open without a second click.
#[test]
fn one_page_of_a_batch_is_the_page_rather_than_an_archive_of_it() {
    let root = temp_dir("batch-one");
    let server = spool_server(FLAT, &root);
    let jpg = "JPG | @:pipeline.high-quality";

    let mut only = api(&server, Method::Post, "scan", &pressed(1, jpg, "manual"));
    let body = json(&mut only);
    assert_eq!(body["index"], 1, "{body}");
    let mut done = api(&server, Method::Post, "scan", &pressed(-1, jpg, "manual"));
    let body = json(&mut done);
    assert_eq!(done.status, 200, "{body}");
    let name = body["file"]["name"].as_str().expect("a name").to_string();
    assert!(name.ends_with(".jpg"), "{name} is a sheet, not a container");
    assert_eq!(rows(&server).len(), 1, "one page, one row");
    assert!(batch_pages(&root).is_empty(), "the page left with the run");
    std::fs::remove_dir_all(root).unwrap();
}

/// The gap between two presses is not free: this box's backend keeps the interface for
/// seconds after a page and answers an open inside that window with `SANE error 9`, the
/// status that also means an unplugged cable. Measured on the glass 2026-12-27, where the
/// second press of a manual batch came back 503 and the whole run died with it; the fake
/// says the same thing for as long as the deadline it reads has not passed.
///
/// What is pinned here is the distinction, not the wait: a refusal inside the window is
/// waited out, and a device that stays refused is still reported gone.
#[test]
fn a_press_made_while_the_device_is_being_handed_back_still_scans() {
    let root = temp_dir("batch-window");
    let server = spool_server(FLAT, &root);
    let pdf = "PDF (JPG | @:pipeline.high-quality)";
    let until = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 1200;
    std::env::set_var("STUB_REFUSE_OPEN", until.to_string());
    let mut first = api(&server, Method::Post, "scan", &pressed(1, pdf, "manual"));
    std::env::remove_var("STUB_REFUSE_OPEN");
    let body = json(&mut first);
    assert_eq!(
        first.status, 200,
        "the open was waited out rather than answered with the backend's refusal: {body}"
    );
    assert_eq!(body["index"], 1, "{body}");
    assert_eq!(batch_pages(&root), ["1.jpg"], "the page came from the retry");

    // The refused opens took the device nowhere: the scanner is still served, and the
    // run the dialog is collecting is intact.
    let mut done = api(&server, Method::Post, "scan", &pressed(-1, pdf, "manual"));
    let body = json(&mut done);
    assert_eq!(done.status, 200, "{body}");
    assert_eq!(state(&server), "Idle", "waiting on an open strands nothing");
    let name = body["file"]["name"].as_str().expect("a name").to_string();
    let kept = std::fs::read(root.join(&name)).expect("the document is in the spool");
    assert!(
        String::from_utf8_lossy(&kept).contains("/Count 1 "),
        "one sheet, waited for, one page"
    );
    std::fs::remove_dir_all(root).unwrap();
}

/// Re-making a press replaces that pass rather than adding to it, which is the dialog's 重扫: the
/// pages of one pass are named for it, so a second press 2 leaves one page called 2.
#[test]
fn a_press_made_twice_replaces_the_pages_of_its_own_number() {
    let root = temp_dir("batch-retake");
    let server = spool_server(FLAT, &root);
    let pdf = "PDF (JPG | @:pipeline.high-quality)";
    for index in [1, 2, 2] {
        let mut press = api(&server, Method::Post, "scan", &pressed(index, pdf, "manual"));
        let body = json(&mut press);
        assert_eq!(press.status, 200, "{body}");
        assert_eq!(body["index"], index, "{body}");
    }
    assert_eq!(batch_pages(&root), ["1.jpg", "2.jpg"], "not 1, 2, and a second 2");

    let mut done = api(&server, Method::Post, "scan", &pressed(-1, pdf, "manual"));
    let body = json(&mut done);
    assert_eq!(done.status, 200, "{body}");
    let name = body["file"]["name"].as_str().expect("a name").to_string();
    let kept = std::fs::read(root.join(&name)).expect("the document is in the spool");
    let text = String::from_utf8_lossy(&kept).into_owned();
    assert!(text.contains("/Count 2 "), "the document is of two sheets: {text}");
    assert_eq!(rows(&server).len(), 1, "the replaced press leaves one row");
    std::fs::remove_dir_all(root).unwrap();
}

/// A press that starts a batch lets go of the one this device was collecting — the wipe of the
/// other implementation's temp directory on its first pass, and the only way a batch nobody came
/// back for gives the glass before its timeout. 完成 with nothing open is refused while refusing is
/// possible, which is before the device is opened to find out there was nothing to scan.
#[test]
fn a_batch_nobody_came_back_for_gives_the_device_to_the_next_scan() {
    let root = temp_dir("batch-released");
    let server = spool_server(FLAT, &root);
    let pdf = "PDF (JPG | @:pipeline.high-quality)";

    let mut orphan = api(&server, Method::Post, "scan", &pressed(-1, pdf, "manual"));
    assert_eq!(orphan.status, 400, "no batch is not a document waiting to be made");
    assert!(json(&mut orphan)["message"].as_str().is_some_and(|m| m.contains("no batch")));
    assert_eq!(state(&server), "Idle", "the refusal did not take the device");

    let mut first = api(&server, Method::Post, "scan", &pressed(1, pdf, "manual"));
    assert_eq!(json(&mut first)["index"], 1, "the batch is collecting");
    assert_eq!(batch_pages(&root).len(), 1);
    assert_eq!(state(&server), "Idle", "a run of pages holds no child to keep the glass");

    // The plain scan of another tab. A batch a press after is a directory by then rather than a
    // job, so nothing stands between this scan and the device, and the pages nobody came back for
    // go the way the other implementation's temp directory does on a first pass.
    let mut plain = api(&server, Method::Post, "scan", &pressed(1, "JPG | @:pipeline.high-quality", "none"));
    let body = json(&mut plain);
    assert_eq!(plain.status, 200, "{body}");
    let name = body["file"]["name"].as_str().expect("a name").to_string();
    assert!(name.ends_with(".jpg"), "a batch-less scan is the file it always was");
    assert!(batch_pages(&root).is_empty(), "the abandoned batch left its pages behind");
    assert_eq!(rows(&server).len(), 1, "one scan, one row");
    assert_eq!(state(&server), "Idle", "and the device is nobody's");
    std::fs::remove_dir_all(root).unwrap();
}

/// 取消 says so, and the directory goes at that moment. The other implementation can afford a
/// cancel that only closes the dialog: its `data/temp` is wiped by the next `firstPass`, so an
/// abandoned run is invisible until somebody scans again. Here a run's pages sit in a
/// `.batch-…` directory that only the batch's last handle deletes, so a dialog closed without the
/// words left that directory standing until a sweep was reached by some later request — measured
/// on the box as a 6.2 MB orphan that survived a restart. `Batch::drop` is the delete; releasing
/// the handle is the whole of the work, and it opens no device.
#[test]
fn a_cancelled_batch_leaves_no_directory() {
    let root = temp_dir("batch-cancel");
    let server = spool_server(FLAT, &root);
    let pdf = "PDF (JPG | @:pipeline.high-quality)";

    let mut first = api(&server, Method::Post, "scan", &pressed(1, pdf, "manual"));
    assert_eq!(json(&mut first)["index"], 1, "the dialog is open on its first sheet");
    let mut second = api(&server, Method::Post, "scan", &pressed(2, pdf, "manual"));
    assert_eq!(json(&mut second)["index"], 2);
    assert_eq!(batch_pages(&root), ["1.jpg", "2.jpg"], "one directory, both sheets");

    // Whatever press the run had reached means the same thing, so the number it carries is not
    // read: no `open`, no page, no ticket.
    let mut stop = api(&server, Method::Post, "scan", &pressed(2, pdf, "cancel"));
    let body = json(&mut stop);
    assert_eq!(stop.status, 200, "a cancel is answered rather than refused: {body}");
    assert_eq!(body["dropped"], 1, "the run it let go of: {body}");
    assert!(body.get("index").is_none(), "without a press number the dialog does not reopen: {body}");
    assert!(batch_dirs(&root).is_empty(), "the directory went with the handle, not at a later sweep");
    assert!(rows(&server).is_empty(), "an abandoned run is not a Files row");
    assert_eq!(state(&server), "Idle", "and the cancel never took the glass");

    // 完成 after 取消 is the refusal it was before anything was scanned, which is the proof the
    // release was real rather than the pages merely out of sight.
    let mut orphan = api(&server, Method::Post, "scan", &pressed(-1, pdf, "manual"));
    assert_eq!(orphan.status, 400, "there is no batch left to finish");
    assert!(json(&mut orphan)["message"].as_str().is_some_and(|m| m.contains("no batch")));

    // Twice is the answer the first one gave in kind: the dialog is closing, and a failure about a
    // batch that was already gone would be news about nothing.
    let mut again = api(&server, Method::Post, "scan", &pressed(3, pdf, "cancel"));
    assert_eq!(json(&mut again)["dropped"], 0, "nothing remained to release");
    assert!(batch_dirs(&root).is_empty());
    std::fs::remove_dir_all(root).unwrap();
}

/// The tray's own batch: one press, every sheet it holds, one document, and no dialog. This is
/// `batch:"auto"`, which the settings page calls 自动 — the mode where the pages are made by the
/// feeder rather than counted by a person.
#[test]
fn one_press_of_an_automatic_batch_takes_the_whole_tray() {
    let root = temp_dir("batch-auto");
    let server = spool_server_at(ADF, &root, "device stub:adf\nbatch-scan 1\n");
    let pdf = "PDF (JPG | @:pipeline.high-quality)";
    let mut press = api(
        &server,
        Method::Post,
        "scan",
        &pressed_at(ADF, "ADF", 1, pdf, "auto"),
    );
    let made = json(&mut press);
    assert_eq!(press.status, 200, "{made}");
    assert!(made.get("index").is_none(), "an automatic batch answers with a file: {made}");
    let name = made["file"]["name"].as_str().expect("a name").to_string();
    assert_eq!(rows(&server).len(), 1, "the tray's sheets are one row");
    let kept = std::fs::read(root.join(&name)).expect("the document is in the spool");
    let text = String::from_utf8_lossy(&kept).into_owned();
    assert!(text.contains("/Count 3 "), "three sheets were in the tray: {text}");
    assert_eq!(state(&server), "Idle", "the empty tray gave the device back");
    std::fs::remove_dir_all(root).unwrap();
}

/// A collate run is two presses of the same batch, and the second one is not a fresh start: the
/// person has turned the stack over and the pages of pass one have to still be there to be
/// interleaved with. This is the case where the press number, rather than the mode, decides which
/// batch a press belongs to.
#[test]
fn the_second_press_of_a_collate_run_keeps_the_first_pass() {
    let root = temp_dir("batch-collate");
    let server = spool_server(FLAT, &root);
    let pdf = "PDF (JPG | @:pipeline.high-quality)";

    let mut first = api(
        &server,
        Method::Post,
        "scan",
        &pressed(1, pdf, "auto-collate-standard"),
    );
    let body = json(&mut first);
    assert_eq!(body["index"], 1, "the first pass is a question: {body}");
    assert_eq!(batch_pages(&root), ["1.jpg"]);

    let mut second = api(
        &server,
        Method::Post,
        "scan",
        &pressed(2, pdf, "auto-collate-standard"),
    );
    let body = json(&mut second);
    assert_eq!(second.status, 200, "{body}");
    assert!(body.get("index").is_none(), "the second pass ends the run: {body}");
    let name = body["file"]["name"].as_str().expect("a name").to_string();
    let kept = std::fs::read(root.join(&name)).expect("the document is in the spool");
    let text = String::from_utf8_lossy(&kept).into_owned();
    assert!(
        text.contains("/Count 2 "),
        "both passes are in the document, so pass one survived press two: {text}"
    );
    assert!(
        batch_pages(&root).is_empty(),
        "and the batch closed behind itself"
    );
    assert_eq!(state(&server), "Idle");
    std::fs::remove_dir_all(root).unwrap();
}

/// Two presses in the same second: the name is the clock, so the second one has to call
/// itself something else rather than fail to rename onto the first one's name.
#[test]
fn two_scans_in_one_second_are_two_files() {
    let root = temp_dir("twice");
    let server = spool_server(FLAT, &root);
    let body = r#"{"params":{"deviceId":"stub:flat","resolution":150,"mode":"Gray",
                      "width":25.4,"height":25.4},"pipeline":"PNG"}"#;
    let mut first = api(&server, Method::Post, "scan", body);
    let mut second = api(&server, Method::Post, "scan", body);
    let first = json(&mut first)["file"]["name"].as_str().unwrap().to_string();
    let second = json(&mut second)["file"]["name"].as_str().unwrap().to_string();
    assert!(first.ends_with(".png"), "{first} is the pipeline it named");
    assert_ne!(first, second, "both scans are on disk, one name is not enough");
    let kept = std::fs::read_dir(&root)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some())
        .count();
    assert_eq!(kept, 2, "the thumbnails and preview directories are not scans");
    std::fs::remove_dir_all(root).unwrap();
}

/// The crop box's picture: a scan at the daemon's preview resolution, filed under one
/// name, and answered as base64 because that is the only shape an `<img>` takes without
/// a second request.
#[test]
fn a_preview_is_written_once_and_read_as_base64() {
    let root = temp_dir("preview");
    let server = spool_server(FLAT, &root);
    // 1200 dpi is what the page sends when the scan resolution is set high; taking it
    // from the body would light the lamp ten times over for a picture of the edges.
    let body = r#"{"params":{"deviceId":"stub:flat","resolution":1200,"mode":"Gray",
                      "width":25.4,"height":25.4}}"#;
    let mut made = api(&server, Method::Post, "preview", body);
    let text = String::from_utf8(made.drain().unwrap()).unwrap();
    assert_eq!(made.status, 200, "{text}");
    assert_eq!(text, "{}", "the answer upstream gives, before the picture travels");
    assert_eq!(state(&server), "Idle", "the preview held the device open");

    let path = root.join("preview").join("preview.jpg");
    let bytes = std::fs::read(&path).expect("a preview on disk");
    assert!(bytes.starts_with(&[0xff, 0xd8, 0xff]), "{} bytes", bytes.len());
    let mut got = api(&server, Method::Get, "preview", "");
    let content = json(&mut got)["content"].as_str().unwrap().to_string();
    assert_eq!(content, base64(&bytes), "what the page puts in its data: URL");

    let mut cleared = api(&server, Method::Delete, "preview", "");
    let body = json(&mut cleared);
    assert_eq!(cleared.status, 200, "{body}");
    assert_eq!(body["deleted"].as_bool(), Some(true), "{body}");
    assert!(!path.exists(), "the crop box has nothing to show now");
    let mut after = api(&server, Method::Get, "preview", "");
    let body = json(&mut after);
    assert_eq!(after.status, 200, "{body}");
    let placeholder = body["content"].as_str().unwrap().to_string();
    assert_ne!(placeholder, content, "the deleted preview is not still being served");
    assert!(
        base64_decode_head(&placeholder, 8).starts_with(&[0xff, 0xd8]),
        "a JPEG of its own, because the page polls this route a second at a time while a \
         preview scan runs and turns every refusal into a notification"
    );
    std::fs::remove_dir_all(root).unwrap();
}

/// A daemon with no spool still answers eSCL exactly as it always did. Only the page's
/// file routes are refused, and in words the page can put in a notification.
#[test]
fn no_spool_costs_the_files_routes_and_not_the_protocol() {
    let server = server();
    let mut refused = api(&server, Method::Post, "scan", r#"{"params":{}}"#);
    let body = json(&mut refused);
    assert_eq!(refused.status, 501, "{body}");
    assert!(
        body["message"].as_str().is_some_and(|m| m.contains("--spool")),
        "the answer names the option that is missing: {body}"
    );
    let mut listed = api(&server, Method::Get, "files", "");
    assert_eq!(listed.drain().unwrap(), b"[]", "an empty library, not an error");
    // The same device, through the driver's own path, with no directory anywhere.
    let page = first_page(&server, "image/jpeg");
    assert_eq!(page.status, 200);
}
