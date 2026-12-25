//! The whole eSCL path — ticket, child, raster, encoder — against the stub
//! backend: no scanner, no root, and no port, but the same code a client drives.
//!
//! This is the test that hardware was standing in for. What a client asks for as
//! `application/pdf` has to come back as a PDF, and the only way to know that
//! without a lamp burning is to run the bytes through something that reads PDF.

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
    };
    let (server, skipped) =
        Server::with_program(&config, vec![model(device)], Some(PathBuf::from(AIRSAND)));
    assert!(skipped.is_empty(), "{skipped:?}");
    server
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
    // The choices survive the trip, so the next press is the one intended.
    assert!(
        html.contains("<option value=\"A6 Portrait\" selected>"),
        "{html}"
    );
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
