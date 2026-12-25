//! M1 hardware-free round trip against the fake backend: enumerate, open, read
//! the option model, scan a frame.
//!
//! One device per test: the stub, like real hardware, answers a second
//! `sane_open` with DEVICE_BUSY.
#![cfg(feature = "stub")]

use airsane_sane::sys::{SANE_STATUS_EOF, SANE_STATUS_GOOD};
use airsane_sane::{Constraint, Kind, SaneWorker, Value};

#[test]
fn lists_the_stub_devices() {
    let devices = airsane_sane::enumerate(true).unwrap();
    let names: Vec<&str> = devices.iter().map(|d| d.name.as_str()).collect();
    assert!(names.contains(&"stub:flat"), "got {names:?}");
    assert!(names.contains(&"stub:adf"), "got {names:?}");

    // SANE_Device has no numeric type field; the descriptive string is what
    // `scanimage -L' prints, so it has to survive the conversion.
    let flat = devices.iter().find(|d| d.name == "stub:flat").unwrap();
    assert_eq!(flat.vendor, "AirSane");
    assert_eq!(flat.stype, "flatbed scanner");
}

#[test]
fn flatbed_option_model_scan_and_errors() {
    let worker = SaneWorker::start("stub:flat").unwrap();
    let options = worker.options().unwrap();

    let resolution = options.iter().find(|o| o.name == "resolution").unwrap();
    assert_eq!(resolution.kind, Kind::Int);
    assert!(resolution.settable());
    assert!(!resolution.read_only());
    match &resolution.constraint {
        Constraint::Range { min, max, quant } => {
            assert_eq!(min.as_f64(), Some(50.0));
            assert_eq!(max.as_f64(), Some(1200.0));
            assert_eq!(quant.as_ref().and_then(|q| q.as_f64()), Some(50.0));
        }
        other => panic!("expected a range for resolution, got {other:?}"),
    }

    let mode = options.iter().find(|o| o.name == "mode").unwrap();
    match &mode.constraint {
        Constraint::Strings(values) => {
            assert!(values.iter().any(|v| v == "Color"), "got {values:?}")
        }
        other => panic!("expected a string list for mode, got {other:?}"),
    }

    // Geometry options are SANE_TYPE_FIXED millimetres, unscaled by the wrapper.
    let tl_x = options.iter().find(|o| o.name == "tl-x").unwrap();
    assert_eq!(tl_x.kind, Kind::Fixed);
    assert!(matches!(worker.get("tl-x").unwrap(), Value::Fixed(_)));

    // A flatbed exposes no document feeder.
    assert!(!options.iter().any(|o| o.name == "source"));

    // Bad input is an error, and the session stays usable.
    let before = worker.get("resolution").unwrap();
    assert!(worker.get("no-such-option").is_err());
    assert!(worker.set("resolution", Value::Str("wide".into())).is_err());
    assert_eq!(worker.get("resolution").unwrap(), before);

    worker.set("resolution", Value::Int(150)).unwrap();
    worker.set("mode", Value::Str("Gray".into())).unwrap();
    assert_eq!(worker.get("resolution").unwrap(), Value::Int(150));
    assert_eq!(worker.get("mode").unwrap(), Value::Str("Gray".into()));

    let params = worker.start_scan().unwrap();
    assert_eq!(params.pixels_per_line, 150);
    assert_eq!(params.lines, 150);
    assert_eq!(params.bytes_per_line, 150);

    let mut total = 0usize;
    let mut reads = 0;
    loop {
        let (data, status) = worker.read(4096).unwrap();
        total += data.len();
        reads += 1;
        assert!(reads < 10_000, "read loop never finished");
        if status == SANE_STATUS_EOF {
            break;
        }
        assert_eq!(status, SANE_STATUS_GOOD);
    }
    // The stub generates a 1-inch square, so 150 dpi grey is 22500 bytes.
    assert_eq!(total, 150 * 150, "after {reads} reads");

    let help = worker.help().unwrap();
    assert!(
        help.contains("resolution"),
        "option dump should list options"
    );

    assert!(worker.is_alive());
    worker.shutdown();
    assert!(!worker.is_alive());
}

#[test]
fn adf_device_has_a_source_option() {
    let worker = SaneWorker::start("stub:adf").unwrap();
    let source = worker
        .options()
        .unwrap()
        .into_iter()
        .find(|o| o.name == "source")
        .expect("ADF device must offer a source");
    match &source.constraint {
        Constraint::Strings(values) => assert!(!values.is_empty()),
        other => panic!("expected a string list for source, got {other:?}"),
    }
    worker.shutdown();
}
