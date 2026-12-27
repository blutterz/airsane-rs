//! The translation from what a client asks for to what a backend is told.
//!
//! The models here are the ones M1 read off the real devices, because the whole
//! risk of this module is a unit that is off by 25.4 or a step that is rounded the
//! wrong way — a scan of the wrong size, which no test against a synthetic device
//! would notice.

use super::*;
use crate::scanner::fixture::{l3210, mm_range, model, option, range, stub};
use airsane_sane::{Constraint, Kind, Unit};

/// A `ScanSettings` as `sane-airscan` writes one: its own namespace prefixes, a
/// unit stuck onto the resolution, and geometry in hundredths of a millimetre.
const WINDOWS: &str = "\
<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<escl:ScanSettings xmlns:escl=\"http://schemas.hp.com/imaging/escl/2011-02-11\" \
xmlns:pwg=\"http://www.pwg.org/schemas/2010/12/sm\">
  <pwg:Version>2.6</pwg:Version>
  <pwg:ScanResolution>300dpi</pwg:ScanResolution>
  <pwg:ColorMode>Gray</pwg:ColorMode>
  <pwg:PageSize>A4</pwg:PageSize>
  <escl:Left>0</escl:Left>
  <escl:Top>0</escl:Top>
  <escl:Width>21000</escl:Width>
  <escl:Height>29700</escl:Height>
  <pwg:DocumentFormat>image/jpeg</pwg:DocumentFormat>
</escl:ScanSettings>";

fn asked(body: &str) -> Settings {
    settings(body.as_bytes())
}

/// The pair the box actually runs: the L3210 measures its glass in millimetres,
/// so a millimetre request has to arrive as millimetres.
#[test]
fn a_windows_request_becomes_the_options_the_backend_takes() {
    let model = l3210();
    let w = want(&model, &asked(WINDOWS));
    assert_eq!(w.mode.as_deref(), Some("Grayscale"));
    assert_eq!(w.dpi, Some(300));
    let area = w.area.expect("A4 is a window");
    assert_eq!((area.left, area.top), (0.0, 0.0));
    assert!((area.width - 210.0).abs() < 0.01, "{area:?}");
    assert!((area.height - 297.0).abs() < 0.01, "{area:?}");

    let mut writes = setup_writes(&model, &w, &[]);
    writes.extend(geometry_writes(&model, &w, 300.0));
    let got: Vec<(String, f64)> = writes
        .iter()
        .filter_map(|(n, v)| v.as_f64().map(|f| (n.clone(), f)))
        .collect();
    assert_eq!(
        got,
        vec![
            ("resolution".into(), 300.0),
            ("tl-x".into(), 0.0),
            ("tl-y".into(), 0.0),
            ("br-x".into(), 210.0),
            ("br-y".into(), 297.0),
        ],
        "{writes:?}"
    );
    let mode = writes
        .iter()
        .find(|(n, _)| n == "mode")
        .map(|(_, v)| v.display());
    assert_eq!(mode.as_deref(), Some("Grayscale"));
}

/// An `epsonds`-style device measures the same window in pixels, and 210 mm at
/// 300 dpi is 2480 dots. Off by the resolution and every scan is cropped.
#[test]
fn a_pixel_unit_backend_gets_pixels_not_millimetres() {
    let model = model(
        "stub:pixels",
        vec![
            option(
                "resolution",
                Kind::Int,
                Unit::Dpi,
                range(75.0, 2400.0, 25.0),
            ),
            option(
                "mode",
                Kind::Str,
                Unit::None,
                Constraint::Strings(vec!["Gray".into()]),
            ),
            option("tl-x", Kind::Int, Unit::Pixel, range(0.0, 2480.0, 1.0)),
            option("tl-y", Kind::Int, Unit::Pixel, range(0.0, 3508.0, 1.0)),
            option("br-x", Kind::Int, Unit::Pixel, range(0.0, 2480.0, 1.0)),
            option("br-y", Kind::Int, Unit::Pixel, range(0.0, 3508.0, 1.0)),
        ],
    );
    let w = want(&model, &asked(WINDOWS));
    let got: Vec<(String, i32)> = geometry_writes(&model, &w, 300.0)
        .iter()
        .map(|(n, v)| (n.clone(), v.as_f64().unwrap() as i32))
        .collect();
    assert_eq!(
        got,
        vec![
            ("tl-x".into(), 0),
            ("tl-y".into(), 0),
            ("br-x".into(), 2480),
            ("br-y".into(), 3508),
        ],
        "210x297 mm at 300 dpi"
    );
}

/// A corner the client names belongs in the answer: a crop taken from a preview has
/// to land where the preview showed it.
#[test]
fn hundredths_of_a_millimetre_are_read_as_the_spec_says() {
    let model = l3210();
    let s = asked(
        "<a><psk:Left>1000</psk:Left><psk:Top>2000</psk:Top>\
         <psk:Width>10000</psk:Width><psk:Height>5000</psk:Height></a>",
    );
    let w = want(&model, &s);
    let area = w.area.expect("a named window");
    assert_eq!((area.left, area.top), (10.0, 20.0));
    assert_eq!((area.width, area.height), (100.0, 50.0));

    let writes = geometry_writes(&model, &w, 150.0);
    let edge = |name: &str| {
        writes
            .iter()
            .find(|(n, _)| n == name)
            .and_then(|(_, v)| v.as_f64())
    };
    assert_eq!(edge("br-x"), Some(110.0));
    assert_eq!(edge("br-y"), Some(70.0));
}

/// The geometry a client that came from IPP writes: `XOffset` rather than `Left`,
/// `XResolution` rather than `ScanResolution`, and `ContentRegionUnits` saying the
/// numbers are dots on a 300 dpi grid. 600 of those is two inches whatever the
/// resolution, which is the difference between a 50 mm crop and a 5 mm one.
#[test]
fn a_ticket_that_names_its_units_is_read_in_them() {
    let model = l3210();
    let s = asked(
        "<a><pwg:XResolution>300</pwg:XResolution>\
         <pwg:XOffset>0</pwg:XOffset><pwg:YOffset>0</pwg:YOffset>\
         <pwg:Width>600</pwg:Width><pwg:Height>600</pwg:Height>\
         <psk:ContentRegionUnits>escl:ThreeHundredthsOfInches</psk:ContentRegionUnits></a>",
    );
    assert_eq!(s.dpi, Some(300.0));
    let w = want(&model, &s);
    let area = w.area.expect("a named window");
    assert_eq!(area.left, 0.0);
    assert!((area.width - 50.8).abs() < 0.01, "{area:?}");
    assert!((area.height - 50.8).abs() < 0.01, "{area:?}");

    // The unit name is what decides, so a millimetre ticket says millimetres.
    let mm = want(
        &model,
        &asked(
            "<a><pwg:Width>60</pwg:Width>\
             <psk:ContentRegionUnits>escl:Millimeters</psk:ContentRegionUnits></a>",
        ),
    );
    assert_eq!(mm.area.map(|a| a.width), Some(60.0));

    // Both spellings in one ticket is a client that hedged; the Apple name answers.
    let both = asked(
        "<a><pwg:ScanResolution>600</pwg:ScanResolution><pwg:XResolution>300</pwg:XResolution></a>",
    );
    assert_eq!(both.dpi, Some(600.0));
}

/// The standard's own nested spelling, which the Windows driver and sane-airscan send
/// and the flat `pwg:ScanResolution` is the shortcut for: `<scan:Resolution>` holds an
/// `XY` pair because a scanner with separate x and y resolution can be asked for 300×600.
/// These backends have one `resolution` option, so the pair is read as one number and
/// the axis that cannot be written is dropped with the request rather than losing it too.
#[test]
fn a_nested_resolution_is_read_as_the_single_option_it_maps_to() {
    let model = l3210();
    let s = asked("<a><scan:Resolution><pwg:XY>300 300</pwg:XY></scan:Resolution></a>");
    assert_eq!(s.dpi, Some(300.0));
    assert!(s.ignored.is_empty(), "{:?}", s.ignored);
    assert_eq!(want(&model, &s).dpi, Some(300));

    // A unit on each axis is the same number, and a differing pair is still one ask.
    assert_eq!(
        asked("<a><pwg:XY>600dpi 1200dpi</pwg:XY></a>").dpi,
        Some(600.0)
    );
    // The flat spelling answers when a ticket hedges with both.
    assert_eq!(
        asked("<a><pwg:ScanResolution>200</pwg:ScanResolution><pwg:XY>600 600</pwg:XY></a>").dpi,
        Some(200.0)
    );
}
/// A4 fits the L3210; A3 does not. The scan that results is the largest one that
/// does, and the job's log says the page was cut.
#[test]
fn a_page_bigger_than_the_glass_is_clamped_and_said() {
    let model = l3210();
    let w = want(&model, &asked("<a><pwg:PageSize>A3</pwg:PageSize></a>"));
    let area = w.area.expect("A3 still means a window");
    assert!(area.width <= 215.9 + f64::EPSILON, "{area:?}");
    assert!(area.height <= 297.18 + f64::EPSILON, "{area:?}");
    assert!(
        w.notes.iter().any(|n| n.contains("does not fit")),
        "{:?}",
        w.notes
    );
}

/// The steps are how a backend says which resolutions exist; asking for one in
/// between is a rounding problem rather than an error.
#[test]
fn an_unlisted_resolution_is_snapped_to_the_step() {
    let model = stub();
    let w = want(
        &model,
        &asked("<a><pwg:ScanResolution>90</pwg:ScanResolution></a>"),
    );
    assert_eq!(w.dpi, Some(100), "75 + 25 is the nearest step");
    assert!(
        w.notes.iter().any(|n| n.contains("is not offered")),
        "{:?}",
        w.notes
    );
}

/// Four names for one thing is the normal case: eSCL says `Mono`, the backend says
/// `Lineart`, and neither is wrong.
#[test]
fn a_mode_name_is_matched_to_whatever_the_backend_calls_it() {
    let glass = model(
        "stub:modes",
        vec![option(
            "mode",
            Kind::Str,
            Unit::None,
            Constraint::Strings(vec!["Lineart".into(), "Gray".into(), "Color".into()]),
        )],
    );
    for (wanted, got) in [
        ("Mono", "Lineart"),
        ("Monochrome", "Lineart"),
        ("sRGB", "Color"),
        ("Gray", "Gray"),
    ] {
        let w = want(
            &glass,
            &asked(&format!("<a><pwg:ColorMode>{wanted}</pwg:ColorMode></a>")),
        );
        assert_eq!(w.mode.as_deref(), Some(got), "{wanted}");
    }

    // A colour request where colour exists is not a downgrade at all.
    let w = want(&stub(), &asked("<a><pwg:ColorMode>RGB</pwg:ColorMode></a>"));
    assert_eq!(w.mode.as_deref(), Some("Color"));
    assert!(w.notes.is_empty(), "{:?}", w.notes);

    // On a grey-only device it is still worth scanning, and still has to say that
    // the page came out grey.
    let grey_only = model(
        "stub:grey",
        vec![option(
            "mode",
            Kind::Str,
            Unit::None,
            Constraint::Strings(vec!["Lineart".into(), "Gray".into()]),
        )],
    );
    let w = want(
        &grey_only,
        &asked("<a><pwg:ColorMode>RGB</pwg:ColorMode></a>"),
    );
    assert_eq!(w.mode.as_deref(), Some("Gray"));
    assert!(
        w.notes.iter().any(|n| n.contains("no RGB mode")),
        "{:?}",
        w.notes
    );
}

/// `Quality` is the page's word for an encoder setting, not a device one, and the two
/// claims a test has to pin: that it is read, and that it is not filed away as an element
/// the daemon threw away — a number nobody honoured is a size nobody can explain.
#[test]
fn a_quality_asked_for_is_used_rather_than_ignored() {
    let s = asked("<psk:ScanSettings><psk:Quality>50</psk:Quality></psk:ScanSettings>");
    assert_eq!(s.quality, Some(50), "{s:?}");
    assert!(s.ignored.is_empty(), "{s:?}");
    assert_eq!(want(&l3210(), &s).quality, Some(50));

    // Out of the encoder's range is the end of the range, and not the worst setting:
    // `0` would be a scan nobody asked for, `400` the best one available.
    assert_eq!(asked("<x><Quality>400</Quality></x>").quality, Some(100));
    assert_eq!(asked("<x><Quality>0</Quality></x>").quality, Some(1));
    assert_eq!(asked("<x><Quality>not a number</Quality></x>").quality, None);
    assert_eq!(asked("<x><Quality></Quality></x>").quality, None);
}

/// A document that asks for nothing changes nothing: the device keeps the window the
/// last job or the front panel left behind.
#[test]
fn an_empty_request_changes_nothing() {
    let model = l3210();
    let w = want(&model, &asked("<psk:ScanSettings></psk:ScanSettings>"));
    assert_eq!(
        w,
        Wanted {
            mode: None,
            dpi: None,
            source: None,
            feeder: false,
            area: None,
            quality: None,
            compression: None,
            lossless: false,
            brightness: None,
            contrast: None,
            threshold: None,
            rotate: None,
            thumb: false,
            press: false,
            raw: false,
            filters: Vec::new(),
            notes: Vec::new(),
        }
    );
    assert!(setup_writes(&model, &w, &[]).is_empty());
    assert!(geometry_writes(&model, &w, 300.0).is_empty());
}

/// Every element the client sent that could not be used is a word in the log, which
/// is how a client that asks for a tray the device has never heard of gets explained.
#[test]
fn elements_that_mean_nothing_are_reported_not_lost() {
    let s = asked(
        "<a><pwg:ColorMode>Gray</pwg:ColorMode><pwg:DocumentType>Native</pwg:DocumentType>\
         <pwg:OpticalResolution>1200</pwg:OpticalResolution></a>",
    );
    assert_eq!(s.color.as_deref(), Some("Gray"));
    assert_eq!(
        s.ignored,
        vec!["DocumentType".to_string(), "OpticalResolution".into()]
    );
}

/// The other half of the same report: the names reach the job's log line, which is how a
/// client that asked for something nobody reads is seen without a packet capture.
#[test]
fn an_element_nobody_read_is_said_out_loud() {
    let model = l3210();
    let w = want(
        &model,
        &asked(
            "<scan:ScanSettings><pwg:Version>2.0</pwg:Version>\
             <scan:Resolution><pwg:XY>300 300</pwg:XY></scan:Resolution>\
             </scan:ScanSettings>",
        ),
    );
    assert_eq!(w.dpi, Some(300));
    assert_eq!(w.notes, vec!["not read from the ticket: Version".to_string()]);
}

/// `pwg:InputSlot` names a tray in eSCL's words; `source` is what the backend calls
/// the same piece of plastic.
#[test]
fn a_tray_request_finds_the_option_value_that_means_it() {
    let adf = model(
        "stub:adf",
        vec![option(
            "source",
            Kind::Str,
            Unit::None,
            Constraint::Strings(vec!["Glass".into(), "ADF Front".into()]),
        )],
    );
    let w = want(
        &adf,
        &asked("<a><pwg:InputSlot>ADF Top Tray</pwg:InputSlot></a>"),
    );
    assert_eq!(w.source.as_deref(), Some("ADF Front"));
    assert!(w.feeder, "{w:?}: a tray that feeds sheets has a next page");
    assert_eq!(
        setup_writes(&adf, &w, &[]),
        vec![("source".to_string(), Value::Str("ADF Front".into()))]
    );
}

/// How many pages a ticket can buy is the tray it names, and the answer decides
/// whether a job gives the device back after a page or holds it for the next sheet.
#[test]
fn only_a_feeder_ticket_has_a_next_page() {
    let both = model(
        "stub:adf",
        vec![option(
            "source",
            Kind::Str,
            Unit::None,
            Constraint::Strings(vec!["Flatbed".into(), "ADF".into(), "ADF Duplex".into()]),
        )],
    );
    assert!(
        !want(&both, &asked("<a><pwg:InputSlot>Platen</pwg:InputSlot></a>")).feeder,
        "the glass is one page"
    );
    assert!(want(&both, &asked("<a><pwg:InputSlot>Feeder</pwg:InputSlot></a>")).feeder);
    // Nothing named means the device decides, as upstream has it (`scanjob.cpp:303-308`):
    // a scanner with a glass is asked for the glass, and one with nothing else is a
    // feeder whether anybody said so or not.
    assert!(!want(&both, &asked("<a></a>")).feeder, "{both:?}");
    let feeder_only = model(
        "stub:adf",
        vec![option(
            "source",
            Kind::Str,
            Unit::None,
            Constraint::Strings(vec!["ADF Front".into(), "ADF Rear".into()]),
        )],
    );
    assert!(want(&feeder_only, &asked("<a></a>")).feeder);
}

/// A body that is not a document is not a reason to refuse a scan; the client that
/// sent it has the bug, and the user has a job to do.
#[test]
fn a_body_that_is_not_xml_asks_for_nothing() {
    for junk in [
        b"".as_slice(),
        b"not xml at all".as_slice(),
        b"<a><b>",
        b"<a><b>1</b>",
        b"<>",
        b"<a><pwg:ScanResolution>wide</pwg:ScanResolution></a>",
    ] {
        let s = settings(junk);
        assert!(
            s.color.is_none() && s.dpi.is_none() && s.area.is_none(),
            "{junk:?} -> {s:?}"
        );
    }
}

/// Bytes that are not text arrive from a client that is confused, not malicious:
/// they must not invent a value, and must not hide the one next to them.
#[test]
fn a_body_that_is_not_utf8_still_gives_up_its_number() {
    let s = settings(b"<a><pwg:ScanResolution>\xff\xfe300</pwg:ScanResolution></a>");
    assert_eq!(s.dpi, Some(300.0));
    let model = l3210();
    assert_eq!(want(&model, &s).mode, None);
}

/// A page name that is not in the table is still a size when it reads as one.
#[test]
fn a_size_written_out_loud_is_millimetres_or_inches() {
    let model = l3210();
    for (name, width) in [("8x10", 203.2), ("5x7cm", 50.0), ("8.5x11in", 215.9)] {
        let w = want(
            &model,
            &asked(&format!("<a><pwg:PageSize>{name}</pwg:PageSize></a>")),
        );
        let area = w.area.unwrap_or_else(|| panic!("{name} named no window"));
        assert!((area.width - width).abs() < 0.6, "{name} -> {area:?}");
    }
    let w = want(
        &model,
        &asked("<a><pwg:PageSize>Rambler</pwg:PageSize></a>"),
    );
    assert!(
        w.notes.iter().any(|n| n.contains("unknown page size")),
        "{:?}",
        w.notes
    );
    assert!(
        w.area.is_some(),
        "an unknown page still gets the full glass"
    );
}

/// The bounds come from the descriptors rather than from an assumption: a device
/// whose `br-x` stops at 100 mm must not be asked for 210.
#[test]
fn geometry_never_asks_outside_the_range_the_backend_gives() {
    let narrow = model(
        "stub:narrow",
        vec![
            option("tl-x", Kind::Fixed, Unit::Mm, mm_range(0.0, 100.0)),
            option("tl-y", Kind::Fixed, Unit::Mm, mm_range(0.0, 100.0)),
            option("br-x", Kind::Fixed, Unit::Mm, mm_range(0.0, 100.0)),
            option("br-y", Kind::Fixed, Unit::Mm, mm_range(0.0, 100.0)),
        ],
    );
    let w = want(&narrow, &asked(WINDOWS));
    let writes = geometry_writes(&narrow, &w, 300.0);
    assert_eq!(writes.len(), 4, "{writes:?}");
    for (name, value) in &writes {
        assert!(
            value.as_f64().unwrap() <= 100.0 + f64::EPSILON,
            "{name}={}",
            value.display()
        );
    }
}

/// A device with no geometry options at all — the `epsonscan2` flatbed has them,
/// plenty of network backends do not — answers with no writes rather than with
/// names the backend would reject.
#[test]
fn a_device_without_geometry_is_left_where_it_is() {
    let w = want(&stub(), &asked(WINDOWS));
    assert!(geometry_writes(&stub(), &w, 300.0).is_empty());
    assert_eq!(
        setup_writes(&stub(), &w, &[]),
        vec![
            ("mode".to_string(), Value::Str("Gray".into())),
            ("resolution".to_string(), Value::Int(300)),
        ]
    );
}

/// `options.conf`'s keys become writes in the option's own kind, and a key the
/// device has never heard of is said rather than dropped.
#[test]
fn the_file_s_keys_are_written_in_the_option_s_own_kind() {
    let model = l3210();
    let mut notes = Vec::new();
    let presets = preset_writes(
        &model,
        &[
            ("mode".to_string(), "Lineart".to_string()),
            ("resolution".to_string(), "600dpi".to_string()),
            ("tl-x".to_string(), "10".to_string()),
            ("nonsense".to_string(), "1".to_string()),
        ],
        &mut notes,
    );
    assert_eq!(
        presets,
        vec![
            ("mode".to_string(), Value::Str("Lineart".into())),
            ("resolution".to_string(), Value::Int(600)),
            ("tl-x".to_string(), Value::Fixed(10.0)),
        ],
        "the unit is stripped and the value takes the option's type"
    );
    assert_eq!(notes, ["nonsense=1 is not an option of this device"]);
}

/// The file is applied twice around the source and never over what the client
/// asked for: upstream's order, because a key like `page-height` only becomes
/// active once the tray is chosen.
#[test]
fn the_file_goes_around_the_source_and_the_client_wins_the_rest() {
    let model = l3210();
    let w = want(&model, &asked(WINDOWS));
    let presets = vec![
        ("mode".to_string(), Value::Str("Color".into())),
        ("brightness".to_string(), Value::Int(-4)),
    ];
    let writes = setup_writes(&model, &w, &presets);
    let names: Vec<&str> = writes
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    // No `source` in this request, so the two passes sit back to back — and the
    // client's `Grayscale` still ends up last, which is the point.
    assert_eq!(
        names,
        [
            "mode",
            "brightness",
            "mode",
            "brightness",
            "mode",
            "resolution",
        ],
        "{names:?}"
    );
    assert_eq!(writes.last().unwrap().0, "resolution");
    assert_eq!(
        writes[4].1,
        Value::Str("Grayscale".into()),
        "the file's Color loses to the request's Gray"
    );
}

/// The tone sliders travel the road the resolution already travels: read from the ticket,
/// snapped to what the option takes, and written after the mode and resolution that decide
/// whether the option is even active. A backend that emulates them — which is what
/// `epsonscan2` does for this glass — recomputes the descriptor when the mode changes.
#[test]
fn a_tone_slider_is_written_after_the_options_that_move_its_range() {
    let mut model = l3210();
    for name in ["brightness", "contrast"] {
        model
            .options
            .push(option(name, Kind::Int, Unit::None, range(-100.0, 100.0, 1.0)));
    }
    let w = want(
        &model,
        &asked(
            "<a><pwg:ScanResolution>300dpi</pwg:ScanResolution>\
             <pwg:Brightness>30</pwg:Brightness>\
             <pwg:Contrast>-140</pwg:Contrast></a>",
        ),
    );
    assert_eq!(w.brightness, Some(30.0));
    // Past the end of the range is the end of the range, not a refusal and not a wrap: a
    // slider dragged to the stop should still make the page darker than one left at 0.
    assert_eq!(w.contrast, Some(-100.0));
    let writes = setup_writes(&model, &w, &[]);
    let names: Vec<&str> = writes
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(names, ["resolution", "brightness", "contrast"], "{names:?}");
}

/// The third tone number and the one angle travel the same road, with two differences worth
/// naming. The angle is written in the device's spelling rather than the client's, because
/// `sane_control_option` on a word the option has never published is an `INVAL` in the middle of
/// a job. And it goes before the geometry: the backend turns the page as it acquires it, so the
/// area belongs to the frame that is coming.
#[test]
fn a_threshold_and_an_angle_are_written_in_the_device_own_words() {
    let mut model = l3210();
    for name in ["brightness", "contrast"] {
        model
            .options
            .push(option(name, Kind::Int, Unit::None, range(-100.0, 100.0, 1.0)));
    }
    model.options.push(option(
        "threshold",
        Kind::Int,
        Unit::None,
        range(0.0, 255.0, 1.0),
    ));
    model.options.push(option(
        "rotate",
        Kind::Str,
        Unit::None,
        Constraint::Strings(vec![
            "0 degrees".into(),
            "90 degrees".into(),
            "180 degrees".into(),
            "Auto".into(),
        ]),
    ));

    let w = want(
        &model,
        &asked(
            "<a><pwg:ScanResolution>300dpi</pwg:ScanResolution>\
             <pwg:Threshold>200</pwg:Threshold><pwg:Rotate>90</pwg:Rotate></a>",
        ),
    );
    assert_eq!(w.threshold, Some(200.0));
    assert_eq!(
        w.rotate.as_deref(),
        Some("90 degrees"),
        "the published spelling, not the bare number the client sent"
    );
    let writes = setup_writes(&model, &w, &[]);
    let names: Vec<&str> = writes
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(names, ["resolution", "rotate", "threshold"], "{names:?}");

    // A word rather than a number, and the client's case is not the device's.
    let auto = want(&model, &asked("<a><pwg:Rotate>auto</pwg:Rotate></a>"));
    assert_eq!(auto.rotate.as_deref(), Some("Auto"));
}

/// 45 is not on the list and nothing stands in for it: a page turned the wrong way is a worse
/// answer than a page left as it came, and one of the two is recoverable by the person holding
/// it. The note is the only trace of the difference, so it is the test.
#[test]
fn an_angle_the_device_has_not_published_is_named_not_approximated() {
    let mut model = l3210();
    model.options.push(option(
        "rotate",
        Kind::Str,
        Unit::None,
        Constraint::Strings(vec!["0 degrees".into(), "180 degrees".into()]),
    ));
    let w = want(&model, &asked("<a><pwg:Rotate>45</pwg:Rotate></a>"));
    assert_eq!(w.rotate, None, "no 45 on a device with two angles");
    assert!(
        w.notes
            .iter()
            .any(|note| note.contains("rotate") && note.contains("45")),
        "the slider moved and the page did not: {:?}",
        w.notes
    );
    assert!(setup_writes(&model, &w, &[]).is_empty());
}

/// A device with no such option is the case that has to be said. Nothing else in the log
/// separates a scan that ignored the slider from one that never got it: the page comes back
/// either way, at the brightness the front panel left.
#[test]
fn a_tone_slider_on_a_device_without_the_option_is_named() {
    let model = l3210();
    let w = want(
        &model,
        &asked(
            "<a><pwg:Brightness>30</pwg:Brightness><pwg:Contrast>5</pwg:Contrast>\
             <pwg:Threshold>200</pwg:Threshold></a>",
        ),
    );
    assert_eq!(w.brightness, None);
    assert_eq!(w.contrast, None);
    assert_eq!(w.threshold, None);
    for name in ["brightness", "contrast", "threshold"] {
        assert!(
            w.notes.iter().any(|note| note.contains(name)),
            "{name} is not an option and the notes must say so: {:?}",
            w.notes
        );
    }
    assert!(setup_writes(&model, &w, &[]).is_empty());
}

/// `image/tiff` is one format and several files. The parameter is how a client says which,
/// and a name this daemon has no coding for is left unsaid rather than refused: the person
/// asked for TIFF and gets the TIFF that promises nothing about the strips.
#[test]
fn a_tiff_is_the_coding_the_format_name_says() {
    for (format, compression) in [
        ("image/tiff", None),
        ("image/tiff;compress=lzw", Some(Compression::Lzw)),
        ("image/tiff;compression=5", Some(Compression::Lzw)),
        ("image/tiff;compress=32773", Some(Compression::PackBits)),
        ("image/tiff;compress=none", Some(Compression::None)),
        ("image/tiff;compress=jpeg", None),
        ("image/tiff;x=1;compress=LZW", Some(Compression::Lzw)),
    ] {
        let s = asked(&format!(
            "<a><pwg:DocumentFormat>{format}</pwg:DocumentFormat></a>"
        ));
        assert_eq!(
            s.compression, compression,
            "{format} means what its parameter says"
        );
        assert_eq!(Doc::parse(format), Ok(Doc::Tiff), "{format} is TIFF");
    }
    assert_eq!(Doc::parse("TIFF"), Ok(Doc::Tiff));
    assert_eq!(Doc::parse("tif"), Ok(Doc::Tiff));
}

/// The same ticket a client that read the standard rather than the capabilities list
/// writes: `ColorSpace` for the family, `BitsPerChannel` for the depth, and the region as
/// two opposite corners — in the wrong order, because the elements are independent and a
/// width taken before the far corner arrives is a negative number.
#[test]
fn the_standards_spellings_of_the_same_request_reach_the_same_options() {
    let body = "\
<scan:ScanSettings xmlns:scan='http://schemas.hp.com/imaging/escl/2011-05-03' \
xmlns:pwg='http://www.pwg.org/schemas/2010/12/sm'>
  <pwg:Version>2.0</pwg:Version>
  <scan:ColorSpace>Gray</scan:ColorSpace>
  <scan:BitsPerChannel>8</scan:BitsPerChannel>
  <scan:ScanResolution><pwg:XY>300</pwg:XY></scan:ScanResolution>
  <scan:ScanArea>
    <pwg:BottomRightX>9000</pwg:BottomRightX>
    <pwg:BottomRightY>4500</pwg:BottomRightY>
    <pwg:TopLeftX>1000</pwg:TopLeftX>
    <pwg:TopLeftY>500</pwg:TopLeftY>
  </scan:ScanArea>
  <pwg:ContentRegionUnits>ISO3200-1997</pwg:ContentRegionUnits>
</scan:ScanSettings>";
    let s = asked(body);
    assert_eq!(s.color.as_deref(), Some("Gray"));
    assert_eq!(s.depth, Some(8.0));
    assert_eq!(s.region, Some((1000.0, 500.0, 9000.0, 4500.0)));
    // `Version` restates what the document is; nothing else arrived unread.
    assert_eq!(s.ignored, vec!["Version".to_string()], "{:?}", s.ignored);
    assert_eq!(s.area, Some((1000.0, 500.0, 8000.0, 4000.0)));

    let w = want(&l3210(), &s);
    assert_eq!(w.mode.as_deref(), Some("Grayscale"));
    assert_eq!(w.dpi, Some(300));
    let area = w.area.expect("the corners are a window");
    assert_eq!((area.left, area.top), (10.0, 5.0));
    assert_eq!((area.width, area.height), (80.0, 40.0), "{area:?}");
    // `pwg:Version` is the only thing in it nobody had an answer for.
    assert_eq!(w.notes, vec!["not read from the ticket: Version"]);
}

/// The corner box is in 1/100 mm unless `ContentRegionUnits` says otherwise, which is the
/// same promise the flat spelling lives under — one element, two spellings of what it
/// measures.
#[test]
fn content_region_units_say_what_the_corners_are_in() {
    let corners = "<a><x:TopLeftX>0</x:TopLeftX><x:TopLeftY>0</x:TopLeftY>\
                   <x:BottomRightX>3000</x:BottomRightX><x:BottomRightY>2000</x:BottomRightY>";
    // Kept as the ticket said them: the conversion is `area`'s, next to the glass.
    let hundredths = asked(&format!("{corners}</a>"));
    assert_eq!(hundredths.area, Some((0.0, 0.0, 3000.0, 2000.0)));
    let w = want(&l3210(), &hundredths);
    assert_eq!(
        (w.area.expect("hundredths of a millimetre").width, w.area.unwrap().height),
        (30.0, 20.0),
        "{:?}",
        w.area
    );

    let mm = asked(&format!(
        "{corners}<x:ContentRegionUnits>escl:Millimeters</x:ContentRegionUnits></a>"
    ));
    let w = want(&l3210(), &mm);
    // Read as millimetres the box is larger than the L3210's glass, so what comes back is
    // the whole glass plus the note saying so. Had the element been ignored, the same
    // numbers would have been a 30x20 mm stamp.
    let area = w.area.expect("a millimetre box");
    assert_eq!(
        (area.left, area.top, area.width, area.height),
        (0.0, 0.0, 215.9, 297.18),
        "{area:?}"
    );
    assert!(
        w.notes.iter().any(|n| n.starts_with("3000x2000 mm")),
        "{:?}",
        w.notes
    );
}

/// A ticket that says the box twice gets the spelling that names a size, and a corner pair
/// with no far corner is not a box at all.
#[test]
fn a_box_said_twice_is_the_one_that_names_a_size() {
    let both = asked(
        "<a><x:XOffset>0</x:XOffset><x:YOffset>0</x:YOffset><x:Width>21000</x:Width>\
         <x:Height>29700</x:Height>\
         <x:TopLeftX>100</x:TopLeftX><x:BottomRightX>500</x:BottomRightX></a>",
    );
    assert_eq!(both.area, Some((0.0, 0.0, 21000.0, 29700.0)));
    assert_eq!(both.region, Some((100.0, 0.0, 500.0, 0.0)));

    // One corner says where a box would start and not how big it is. Folding it into `area`
    // would be worse than ignoring it: a zero size there stops `area` from falling back to
    // the page, so the corner would cost the ticket its `PageSize` as well.
    let one_corner = asked("<a><x:TopLeftX>2000</x:TopLeftX></a>");
    assert_eq!(one_corner.region, Some((2000.0, 0.0, 0.0, 0.0)));
    assert_eq!(one_corner.area, None);
    assert_eq!(want(&l3210(), &one_corner).area, None);

    let page = asked(
        "<a><x:PageSize>A4</x:PageSize><x:TopLeftX>2000</x:TopLeftX></a>",
    );
    let area = want(&l3210(), &page).area.expect("the page still stands");
    assert_eq!((area.left, area.top), (0.0, 0.0));
    assert_eq!(area.width, 210.0, "{area:?}");
}

/// `ColorSpace` and `BitsPerChannel` are the two halves of one mode name, so the depth
/// moves the family: a `Gray` at one bit is a bitonal page, because a bit has no third
/// thing to be. A depth no mode carries is said rather than swallowed.
#[test]
fn the_depth_is_the_other_half_of_the_mode_name() {
    let model = l3210();
    let one = asked("<a><x:ColorSpace>RGB</x:ColorSpace><x:BitsPerChannel>1</x:BitsPerChannel></a>");
    assert_eq!(want(&model, &one).mode.as_deref(), Some("Monochrome"));

    // The depth alone is still a request: it is the only tone word the client had.
    let alone = asked("<a><x:BitsPerChannel>1</x:BitsPerChannel></a>");
    assert_eq!(want(&model, &alone).mode.as_deref(), Some("Monochrome"));

    // 8 bits is what every mode here carries, so it changes nothing and says nothing.
    let eight = asked("<a><x:ColorSpace>Gray</x:ColorSpace><x:BitsPerChannel>8</x:BitsPerChannel></a>");
    assert_eq!(want(&model, &eight).mode.as_deref(), Some("Grayscale"));
    assert!(want(&model, &eight).notes.is_empty());

    let deep = asked("<a><x:ColorSpace>Gray</x:ColorSpace><x:BitsPerChannel>16</x:BitsPerChannel></a>");
    let w = want(&model, &deep);
    assert_eq!(w.mode.as_deref(), Some("Grayscale"));
    assert!(
        w.notes.iter().any(|n| n.contains("16-bit")),
        "{:?}",
        w.notes
    );

    // A depth no mode of this device has is an element nobody read, and the log says so.
    let odd = asked("<a><x:BitsPerChannel>12</x:BitsPerChannel></a>");
    assert_eq!(odd.depth, None);
    assert_eq!(odd.ignored, vec!["BitsPerChannel".to_string()]);
}

/// The name a kept scan is filed under is what the Files row shows, what the browser downloads it
/// as, and what the merge route has to recognise four days later. `tif` rather than `tiff` because
/// that is what the C++ daemon's scans arrived as on this box.
#[test]
fn a_format_names_the_file_it_is_kept_under() {
    for (doc, name) in [
        (Doc::Jpeg, "jpg"),
        (Doc::Png, "png"),
        (Doc::Pdf, "pdf"),
        (Doc::Tiff, "tif"),
    ] {
        assert_eq!(doc.extension(), name, "{doc:?}");
        assert_eq!(Doc::parse(name), Ok(doc), "{name} comes back as the same format");
    }
}
