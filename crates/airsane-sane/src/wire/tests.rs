use super::*;
use crate::device::{Constraint, Kind, OptionDescriptor, Unit, Value};
use crate::worker::SaneError;
use crate::DeviceInfo;
use airsane_sys::{
    SANE_Parameters, SANE_STATUS_GOOD, SANE_STATUS_NO_DOCS, SANE_TYPE_STRING,
};
use std::io::{self, Cursor, Read, Write};

/// Yields one byte per call, so a reader that assumes a whole header arrives at
/// once fails here instead of only on a socket that happens to be slow.
struct Trickle<'a> {
    bytes: &'a [u8],
}

impl Read for Trickle<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.bytes.is_empty() {
            return Ok(0);
        }
        buf[0] = self.bytes[0];
        self.bytes = &self.bytes[1..];
        Ok(1)
    }
}

fn request(req: &Req) -> Req {
    let mut bytes = Vec::new();
    req.send(&mut bytes).unwrap();
    // The prefix counts the body and not itself; a reader that assumes otherwise
    // desynchronises on the very first frame.
    assert_eq!(
        u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize + 4,
        bytes.len()
    );
    Req::recv(&mut Cursor::new(&bytes)).unwrap().unwrap()
}

fn reply(rep: &Rep) -> Rep {
    let mut bytes = Vec::new();
    rep.send(&mut bytes).unwrap();
    Rep::recv(&mut Cursor::new(&bytes)).unwrap().unwrap()
}

fn option(index: i32, name: &str, kind: Kind, unit: Unit, constraint: Constraint) -> OptionDescriptor {
    OptionDescriptor {
        index,
        name: name.into(),
        title: format!("{name} title"),
        desc: format!("{name} description"),
        kind,
        unit,
        size: 4,
        cap: 0x103,
        constraint,
    }
}

#[test]
fn every_request_survives_the_round_trip() {
    let cases = [
        Req::Options,
        Req::Get { name: "resolution".into() },
        Req::Get { name: String::new() },
        Req::Set {
            name: "mode".into(),
            value: Value::Str("Gray".into()),
        },
        Req::Set {
            name: "br-x".into(),
            value: Value::Fixed(210.5),
        },
        Req::Button { name: "scan".into() },
        Req::Parameters,
        Req::Start,
        Req::Read { want: 65536 },
        Req::Read { want: 0 },
        Req::Cancel,
        Req::Close,
    ];
    for case in &cases {
        assert_eq!(&request(case), case);
    }
}

#[test]
fn every_reply_survives_the_round_trip() {
    // One descriptor per constraint shape, so a lost field shows up as a diff
    // rather than as a scanner that quietly advertises nothing.
    let options = vec![
        option(0, "group0", Kind::Group, Unit::None, Constraint::None),
        option(
            1,
            "mode",
            Kind::Str,
            Unit::None,
            Constraint::Strings(vec!["Lineart".into(), "Gray".into(), "Color".into()]),
        ),
        option(
            2,
            "resolution",
            Kind::Int,
            Unit::Dpi,
            Constraint::Values(vec![Value::Int(75), Value::Int(300), Value::Int(1200)]),
        ),
        option(
            3,
            "brightness",
            Kind::Fixed,
            Unit::Percent,
            Constraint::Range {
                min: Value::Fixed(-100.0),
                max: Value::Fixed(100.0),
                quant: Some(Value::Fixed(0.5)),
            },
        ),
        option(
            4,
            "tl-x",
            Kind::Fixed,
            Unit::Mm,
            Constraint::Range {
                min: Value::Fixed(0.0),
                max: Value::Fixed(215.9),
                quant: None,
            },
        ),
        option(5, "scan", Kind::Button, Unit::Unknown, Constraint::None),
        option(6, "odd", Kind::Unknown, Unit::Microsecond, Constraint::None),
        option(7, "source", Kind::Bool, Unit::Bit, Constraint::None),
    ];
    assert_eq!(reply(&Rep::Options(options.clone())), Rep::Options(options));

    let params = SANE_Parameters {
        format: SANE_TYPE_STRING,
        last_frame: 1,
        bytes_per_line: 296,
        pixels_per_line: 2448,
        lines: 3508,
        depth: 8,
    };
    assert_eq!(
        reply(&Rep::Parameters(params)),
        Rep::Parameters(params),
        "geometry must not drift across the boundary"
    );

    for value in [
        Value::Bool(true),
        Value::Bool(false),
        Value::Int(i32::MIN),
        Value::Int(i32::MAX),
        Value::Fixed(1.5),
        Value::Str(String::new()),
        Value::Str("Lineart".into()),
        Value::Button,
        Value::Group,
        Value::Raw(vec![0, 0xff, 0x80, b'\n', 0x7f]),
    ] {
        assert_eq!(reply(&Rep::Value(value.clone())), Rep::Value(value));
    }

    assert_eq!(reply(&Rep::Done), Rep::Done);
    assert_eq!(reply(&Rep::Set { info: 0x12 }), Rep::Set { info: 0x12 });
    assert_eq!(
        reply(&Rep::Set { info: -1 }),
        Rep::Set { info: -1 },
        "the info word is a bitmask, not a small unsigned count"
    );
    for status in [SANE_STATUS_GOOD, SANE_STATUS_NO_DOCS, -7] {
        assert_eq!(
            reply(&Rep::Read { len: 4096, status }),
            Rep::Read { len: 4096, status },
        );
        assert_eq!(reply(&Rep::Read { len: 0, status }), Rep::Read { len: 0, status });
    }

    for error in [
        SaneError::NoBackend,
        SaneError::Gone(String::new()),
        // Both shapes of the same failure, because the daemon tells them apart and a
        // wire that flattens them would put the crash back where it started.
        SaneError::Gone("pid 26831 died of signal 11".into()),
        SaneError::Gone("pid 26831 exited with status 0".into()),
        SaneError::UnknownOption("nope".into()),
        SaneError::BadValue("not a mode".into()),
        SaneError::Io("pipe closed".into()),
        // Worth its own entry: the daemon reads this one as "do not stop the child",
        // so losing it across the wire would silently reinstate the kill.
        SaneError::Stuck("no answer from the backend 30s after it was asked".into()),
        SaneError::Sane {
            status: SANE_STATUS_NO_DOCS,
            message: "No documents found".into(),
        },
    ] {
        assert_eq!(reply(&Rep::Error(error.clone())), Rep::Error(error));
    }
}

/// The probe reply is the only one that carries a backend name, so its two
/// optional strings are worth pinning: a child that found no library answers
/// `version: None` with a reason, and a child that found one but could not list
/// answers a version with `reason: None`. Confusing the two tells the daemon
/// there is no backend when there is one that will not speak.
#[test]
fn a_probe_reply_keeps_which_part_failed() {
    let device = DeviceInfo {
        name: "epsonds:e00b0a4f:0F:XP-2100 系列".into(),
        vendor: "EPSON".into(),
        model: "XP-2100 Series".into(),
        stype: "flatbed scanner".into(),
    };
    for (version, reason, devices) in [
        (Some("1.4.0".into()), None, vec![device.clone()]),
        (Some("1.4.0".into()), Some("Device busy".into()), Vec::new()),
        (None, Some("libsane not found".into()), Vec::new()),
        (Some(String::new()), None, vec![device.clone(); 3]),
    ] {
        let rep = Rep::Probe {
            version: version.clone(),
            reason: reason.clone(),
            devices: devices.clone(),
        };
        match reply(&rep) {
            Rep::Probe { version: v, reason: r, devices: d } => {
                assert_eq!(v, version);
                assert_eq!(r, reason);
                assert_eq!(d, devices);
            }
            other => panic!("decoded as {other:?}"),
        }
    }
}

/// The two shapes that are easiest to drop and hardest to notice. `Raw` is the
/// only value that is not text, and a range with no quantum is a different
/// answer from one with a quantum of zero: the first is a continuous slider, the
/// second is the stepped resolution list a client offers, and losing the field
/// leaves that list empty.
#[test]
fn raw_bytes_and_an_absent_quantum_keep_their_meaning() {
    let continuous = Constraint::Range {
        min: Value::Fixed(0.0),
        max: Value::Fixed(215.9),
        quant: None,
    };
    let stepped = Constraint::Range {
        min: Value::Int(50),
        max: Value::Int(600),
        quant: Some(Value::Int(25)),
    };
    let zeroed = Constraint::Range {
        min: Value::Int(50),
        max: Value::Int(600),
        quant: Some(Value::Int(0)),
    };
    assert_ne!(continuous, stepped);
    assert_ne!(stepped, zeroed);
    for constraint in [&continuous, &stepped, &zeroed] {
        let descriptor = option(9, "geom", Kind::Fixed, Unit::Mm, constraint.clone());
        match reply(&Rep::Options(vec![descriptor.clone()])) {
            Rep::Options(back) => assert_eq!(back, vec![descriptor]),
            other => panic!("decoded as {other:?}"),
        }
    }

    // An empty list of allowed strings is a distinct answer from no constraint.
    for constraint in [Constraint::Strings(Vec::new()), Constraint::Values(Vec::new())] {
        let descriptor = option(10, "empty", Kind::Str, Unit::None, constraint);
        assert_eq!(reply(&Rep::Options(vec![descriptor.clone()])), Rep::Options(vec![descriptor]));
    }

    for bytes in [vec![], vec![0u8], vec![0xff; 33], (0..256).map(|i| i as u8).collect()] {
        assert_eq!(reply(&Rep::Value(Value::Raw(bytes.clone()))), Rep::Value(Value::Raw(bytes)));
    }
}

/// A geometry value that drifts by a thousandth of a millimetre is a visible
/// seam in the page, so fixed point has to come back as the same bits.
#[test]
fn fixed_point_values_are_bit_for_bit() {
    for v in [0.1f64, 1.0 / 3.0, -2.5, 215.9, 1e-9, 1e300, f64::MIN, f64::MAX] {
        match reply(&Rep::Value(Value::Fixed(v))) {
            Rep::Value(Value::Fixed(back)) => assert_eq!(back.to_bits(), v.to_bits(), "{v}"),
            other => panic!("decoded as {other:?}"),
        }
    }
}

#[test]
fn awkward_names_and_descriptions_travel_intact() {
    for name in ["", " ", "epsonscan2:L3210 Series:003:002", "\u{76f8}\u{6837}", "\n\t\\\"\u{1}"] {
        assert_eq!(
            &request(&Req::Get { name: name.into() }),
            &Req::Get { name: name.to_string() },
        );
    }
}

#[test]
fn a_frame_reassembles_when_it_arrives_one_byte_at_a_time() {
    let mut bytes = Vec::new();
    let descriptor = option(
        1,
        "mode",
        Kind::Str,
        Unit::None,
        Constraint::Strings(vec!["a description long enough to be worth splitting".into(); 40]),
    );
    Rep::Options(vec![descriptor.clone()]).send(&mut bytes).unwrap();
    assert!(bytes.len() > 1024, "the frame should be worth splitting");
    let rep = Rep::recv(&mut Trickle { bytes: &bytes }).unwrap().unwrap();
    assert_eq!(rep, Rep::Options(vec![descriptor]));
}

/// One request only reaches its reply through the queue it shares with the next,
/// so the stream has to keep frames apart on its own.
#[test]
fn several_frames_stay_in_order_on_one_stream() {
    let mut bytes = Vec::new();
    Req::Start.send(&mut bytes).unwrap();
    Req::Read { want: 1024 }.send(&mut bytes).unwrap();
    Req::Cancel.send(&mut bytes).unwrap();
    let mut got = Vec::new();
    let mut stream = Cursor::new(&bytes);
    while let Some(req) = Req::recv(&mut stream).unwrap() {
        got.push(req);
    }
    assert_eq!(got, vec![Req::Start, Req::Read { want: 1024 }, Req::Cancel]);
}

/// A peer that exits cleanly is the expected end of a session, and telling that
/// apart from a crash is what decides whether the device is respawned.
#[test]
fn a_close_between_frames_reads_as_no_message() {
    assert!(Rep::recv(&mut Cursor::new(Vec::new())).unwrap().is_none());
    let mut bytes = Vec::new();
    Req::Close.send(&mut bytes).unwrap();
    let mut stream = Cursor::new(&bytes);
    assert_eq!(Req::recv(&mut stream).unwrap(), Some(Req::Close));
    assert!(Req::recv(&mut stream).unwrap().is_none());
    // Reading past the end stays quiet rather than turning into an error.
    assert!(Req::recv(&mut stream).unwrap().is_none());
}

#[test]
fn a_frame_that_ends_early_is_an_error() {
    let mut bytes = Vec::new();
    Rep::Value(Value::Str("a longer string than the truncated body holds".into()))
        .send(&mut bytes)
        .unwrap();
    bytes.truncate(bytes.len() - 10);
    let err = Rep::recv(&mut Cursor::new(&bytes)).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof, "{err}");
}

#[test]
fn a_header_that_ends_early_is_an_error() {
    let err = Rep::recv(&mut Cursor::new(vec![9, 0])).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof, "{err}");
}

/// A garbage length is refused on the number, so no memory is reserved for a
/// payload the stream will never carry.
#[test]
fn an_impossible_length_is_refused_before_the_payload_is_read() {
    for len in [u32::MAX, 0xFFFF_F000, MAX_FRAME + 1, 1 << 30] {
        let head = len.to_le_bytes();
        let err = recv(&mut Cursor::new(&head)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{len}");
    }
    let err = recv(&mut Cursor::new((-1i32).to_le_bytes())).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData, "negative length");
}

/// Lengths travel signed because SANE does; a negative one is damage, and
/// casting it would silently become a huge request.
#[test]
fn a_negative_size_is_not_a_huge_one() {
    let mut e = Enc::new();
    e.put_tag(TAG_READ);
    e.put_i32(-1);
    e.put_i32(SANE_STATUS_GOOD);
    let mut bytes = Vec::new();
    send(&mut bytes, &e.done()).unwrap();
    let err = Rep::recv(&mut Cursor::new(&bytes)).unwrap_err();
    assert!(format!("{err}").contains("negative"), "{err}");
}

#[test]
fn bytes_left_over_in_a_frame_are_refused() {
    let mut body = Rep::Done.encode();
    body.push(0);
    let mut bytes = Vec::new();
    send(&mut bytes, &body).unwrap();
    let err = Rep::recv(&mut Cursor::new(&bytes)).unwrap_err();
    assert!(format!("{err}").contains("trailing"), "{err}");
}

/// A number the other end has never heard of — including one that means
/// something in the opposite direction — is an error, not a guess.
#[test]
fn a_tag_from_another_build_is_refused_not_guessed() {
    for body in [vec![99u8], vec![0u8], vec![TAG_GET]] {
        let mut bytes = Vec::new();
        send(&mut bytes, &body).unwrap();
        let err = Rep::recv(&mut Cursor::new(&bytes)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{body:?}");
    }
    for body in [vec![99u8], vec![0u8], vec![TAG_VALUE]] {
        let mut bytes = Vec::new();
        send(&mut bytes, &body).unwrap();
        let err = Req::recv(&mut Cursor::new(&bytes)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{body:?}");
    }
}

/// A writer that accepts only part of a buffer must still produce a whole
/// frame: a half-written header desynchronises the reader for the rest of the
/// session.
#[test]
fn a_frame_is_written_through_a_writer_that_takes_three_bytes_at_a_time() {
    struct Dribble(Vec<u8>);
    impl Write for Dribble {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let n = buf.len().min(3);
            self.0.extend_from_slice(&buf[..n]);
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut sink = Dribble(Vec::new());
    Req::Get {
        name: "resolution".into(),
    }
    .send(&mut sink)
    .unwrap();
    assert_eq!(
        Req::recv(&mut Cursor::new(&sink.0)).unwrap(),
        Some(Req::Get {
            name: "resolution".into()
        })
    );
}
