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
//! lists the outputs this daemon can actually produce. Upstream's list includes
//! TIF, PDF and OCR, and a front end that offers them will send them back as
//! `params.pipeline` and get a scan it did not ask for.

use airsane_sane::{Constraint, Kind, OptionDescriptor, Value};
use serde_json::{json, Map, Value as Json};

use crate::http::{Method, Request, Response};
use crate::scanner::Scanner;
use crate::Server;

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

fn device(scanner: &Scanner) -> Json {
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
        "settings": settings(model),
    })
}

/// The three dropdowns the scan form adds to the device's own options. Only the
/// pipeline list is a claim about this daemon: the resolutions, modes and geometry
/// come from the device and are in `features`.
fn settings(model: &crate::scanner::Model) -> Json {
    let mut pipeline = vec!["JPG | @:pipeline.high-quality", "JPG | @:pipeline.low-quality"];
    if model.option("mode").is_some() {
        pipeline.push("PNG");
    }
    json!({
        "batchMode": {
            "options": ["none", "manual", "auto", "auto-collate-standard"],
            "default": "none",
        },
        "filters": {
            "options": [],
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
    let devices: Vec<Json> = server.scanners().iter().map(|s| device(s)).collect();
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

/// `/api/v1/...`, with `tail` being the path after the prefix.
pub fn handle(server: &Server, request: &Request, tail: &str) -> Response {
    let (status, body) = match (request.method, tail) {
        (Method::Get, "context") => (200, context(server)),
        // Upstream's device reset drops its `devices.json` cache and the stored
        // preview. There is nothing cached here to drop, and the front end only
        // wants the request to succeed before it reloads.
        (Method::Delete, "context") => (200, json!({})),
        (Method::Get, "system") => (200, system(server)),
        (Method::Get, "files") => (200, Json::Array(Vec::new())),
        _ => (
            501,
            json!({
                "message": format!("{tail} is not served by this build yet"),
                "code": -1,
            }),
        ),
    };
    let mut response = Response::ok("application/json", body.to_string());
    response.status = status;
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::fixture;
    use crate::server::Config;
    use airsane_config::OptionsFile;
    use std::time::Duration;

    fn server(models: Vec<crate::scanner::Model>) -> Server {
        Server::new(
            &Config {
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
            },
            models,
        )
        .0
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
        for want in ["TIF", "PDF", "ocr"] {
            assert!(
                !offered.iter().any(|o| o.as_str().unwrap_or("").contains(want)),
                "{want} is offered but not implemented"
            );
        }
        assert_eq!(settings["pipeline"]["default"], json!("JPG | @:pipeline.high-quality"));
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
        assert_eq!(context["diagnostics"].as_array().unwrap().len(), 2);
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
        let body: Vec<u8> = b"{}".into();
        let request = Request::new(Method::Post, "/api/v1/scan", body);
        let mut response = handle(&server, &request, "scan");
        assert_eq!(response.status, 501);
        let body = response.drain().unwrap();
        let text = String::from_utf8(body).unwrap();
        assert!(text.contains("\"message\""), "{text}");
        assert!(text.contains("not served by this build yet"), "{text}");
    }
}
