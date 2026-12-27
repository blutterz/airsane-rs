//! Reading back what the encoder wrote, with a decoder written from the spec's other
//! half.
//!
//! The point is not to check the writer against itself: these are transcriptions of the
//! TIFF 6.0 algorithm for *decoding* strips, so a mistake in the coder shows up as a
//! page that comes back wrong rather than as a passing test. Interoperability with a
//! third-party decoder is a separate question and is measured on the box, against the
//! `convert` that is already installed there.

use super::*;

/// Rows of samples out, file bytes back.
fn encode_rows(rows: &[&[u8]], width: u32, format: Format, dpi: u16, compression: Compression) -> Vec<u8> {
    let joined: Vec<u8> = rows.iter().flat_map(|r| r.iter().copied()).collect();
    let geom = Geometry::new(
        width,
        rows.len() as i32,
        format,
        (joined.len() / rows.len()) as i32,
    );
    let mut raster = Raster::new(Cursor::new(joined), geom);
    let mut out = Vec::new();
    let written = encode(&mut out, &mut raster, dpi, compression).unwrap();
    assert_eq!(written as usize, rows.len());
    out
}

/// Rows of the first page, as the page went in.
fn samples(bytes: &[u8], format: Format, width: u32) -> Vec<u8> {
    let tags = ifd(bytes);
    rows(bytes, &tags, format, width)
}

/// Rows of any page of a chain, from the entries that describe it. A merge has to satisfy
/// this decoder for every page and not only the first, so the caller supplies the IFD.
fn rows(
    bytes: &[u8],
    tags: &HashMap<u16, (u16, u32, u32)>,
    format: Format,
    width: u32,
) -> Vec<u8> {
    let compression = value(tags, T_COMPRESSION);
    let rows_per_strip = value(tags, T_ROWS_PER_STRIP);
    let row_bytes = format.row_bytes(width);
    let mut out = Vec::new();
    for (offset, count) in array(tags, bytes, T_STRIP_OFFSETS)
        .into_iter()
        .zip(array(tags, bytes, T_STRIP_BYTE_COUNTS))
    {
        let strip = &bytes[offset as usize..(offset + count) as usize];
        let raw = match compression {
            1 => strip.to_vec(),
            5 => unfold_lzw(strip, usize::try_from(rows_per_strip).unwrap_or(0) * row_bytes),
            32773 => unfold_packbits(strip),
            other => panic!("compression {other} was not written"),
        };
        out.extend_from_slice(&raw);
    }
    out
}

/// Every IFD of a file, in the order its own next pointers give them — which is the whole
/// of what makes a TIFF more than one page.
fn chain(bytes: &[u8]) -> Vec<HashMap<u16, (u16, u32, u32)>> {
    assert_eq!(&bytes[0..2], b"II", "little endian, as written");
    assert_eq!(u16(bytes, 2), 42, "the classic magic");
    let mut at = usize::try_from(u32(bytes, 4)).expect("ifd offset");
    let mut out = Vec::new();
    while at != 0 {
        assert!(out.len() < 16, "the chain never ends");
        let entries = usize::from(u16(bytes, at));
        let mut here = at + 2;
        let mut map = HashMap::new();
        for _ in 0..entries {
            map.insert(
                u16(bytes, here),
                (
                    u16(bytes, here + 2),
                    u32(bytes, here + 4),
                    u32(bytes, here + 8),
                ),
            );
            here += 12;
        }
        at = usize::try_from(u32(bytes, here)).expect("next offset");
        out.push(map);
    }
    out
}

/// The tag of the entry at `n` of the first IFD replaced, which is the cheapest way to ask
/// the merge about a tag it has no rule for.
fn renumber(bytes: &mut [u8], n: usize, tag: u16) {
    let at = 8 + 2 + 12 * n;
    bytes[at..at + 2].copy_from_slice(&tag.to_le_bytes());
}

/// Several files as one, which is what a batch asks for.
fn merge_all(files: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    let pages = merge_into(&mut out, files).unwrap();
    assert_eq!(usize::try_from(pages).unwrap(), files.len());
    out
}

/// The same call, for the files that must not merge: it hands back the error and whatever
/// bytes came before it, because a refusal must not leave half a document on the wire.
fn merge_into(out: &mut Vec<u8>, files: &[Vec<u8>]) -> io::Result<u32> {
    let mut cursors: Vec<Cursor<Vec<u8>>> = files.iter().map(|f| Cursor::new(f.clone())).collect();
    let mut sheets: Vec<Sheet> = cursors
        .iter_mut()
        .map(|cursor| Sheet { tiff: cursor })
        .collect();
    merge(out, &mut sheets)
}

/// The first IFD as `tag -> (type, count, value field)`.
fn ifd(bytes: &[u8]) -> HashMap<u16, (u16, u32, u32)> {
    assert_eq!(&bytes[0..2], b"II", "little endian, as written");
    assert_eq!(u16(bytes, 2), 42, "the classic magic");
    let mut at = usize::try_from(u32(bytes, 4)).expect("ifd offset");
    let entries = u16(bytes, at) as usize;
    at += 2;
    let mut out = HashMap::new();
    for _ in 0..entries {
        out.insert(
            u16(bytes, at),
            (u16(bytes, at + 2), u32(bytes, at + 4), u32(bytes, at + 8)),
        );
        at += 12;
    }
    assert_eq!(u32(bytes, at), 0, "one page per file");
    out
}

/// A tag that holds one value, read out of the entry's four bytes.
fn value(tags: &HashMap<u16, (u16, u32, u32)>, tag: u16) -> u32 {
    let (kind, count, raw) = *tags.get(&tag).unwrap_or_else(|| panic!("no tag {tag}"));
    assert_eq!(count, 1, "{tag} is a list");
    match kind {
        TYPE_SHORT => raw & 0xffff,
        TYPE_LONG => raw,
        // A rational never fits in the four-byte field, so the field is its address.
        TYPE_RATIONAL => raw,
        other => panic!("tag {tag} is type {other}"),
    }
}

/// A tag that holds a list, whether it fits in the entry or lives at the offset the
/// entry gives.
fn array(tags: &HashMap<u16, (u16, u32, u32)>, bytes: &[u8], tag: u16) -> Vec<u32> {
    let (kind, count, raw) = *tags.get(&tag).unwrap_or_else(|| panic!("no tag {tag}"));
    let width = match kind {
        TYPE_SHORT => 2,
        TYPE_LONG => 4,
        other => panic!("tag {tag} is type {other}"),
    };
    // Four bytes is the whole field, so a list that fits there sits in the entry itself,
    // little endian: the first SHORT is the low half of the field, not the file's byte 0.
    if usize::try_from(count).unwrap() * width <= 4 {
        return (0..count)
            .map(|i| match kind {
                TYPE_SHORT => (raw >> (16 * i)) & 0xffff,
                _ => raw,
            })
            .collect();
    }
    let at = usize::try_from(raw).expect("offset");
    (0..count)
        .map(|i| match kind {
            TYPE_SHORT => u16(bytes, at + usize::try_from(i).unwrap() * 2) as u32,
            _ => u32(bytes, at + usize::try_from(i).unwrap() * 4),
        })
        .collect()
}

/// The rational of a resolution tag: numerator over denominator.
fn rational(bytes: &[u8], tags: &HashMap<u16, (u16, u32, u32)>, tag: u16) -> (u32, u32) {
    let at = usize::try_from(value(tags, tag)).expect("rational offset");
    (u32(bytes, at), u32(bytes, at + 4))
}

fn u16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap())
}

fn u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

/// TIFF's LZW decoder: codes MSB-first, 256 rebuilds the dictionary, 257 ends the
/// strip, and every code after the first extends the previous one with its own first
/// byte — the case an encoder must tolerate because the decoder cannot know the byte.
fn unfold_lzw(input: &[u8], expect: usize) -> Vec<u8> {
    let mut table: Vec<Vec<u8>> = (0..256).map(|b| vec![b as u8]).collect();
    table.push(Vec::new());
    table.push(Vec::new());
    let mut out = Vec::with_capacity(expect);
    let mut width = 9u32;
    let mut held = 0u32;
    let mut waiting = 0u32;
    let mut at = 0;
    let mut previous: Option<u32> = None;
    'strip: while at < input.len() && out.len() < expect {
        held = (held << 8) | u32::from(input[at]);
        waiting += 8;
        at += 1;
        while waiting >= width {
            waiting -= width;
            let code = (held >> waiting) & ((1 << width) - 1);
            held &= (1 << waiting) - 1;
            if code == CLEAR {
                table = (0..256).map(|b| vec![b as u8]).collect();
                table.push(Vec::new());
                table.push(Vec::new());
                width = 9;
                previous = None;
                continue;
            }
            if code == END_OF_INFO {
                break 'strip;
            }
            let entry = match table.get(code as usize) {
                Some(found) => found.clone(),
                // The code the encoder has not finished adding yet: the previous entry
                // plus its own first byte.
                None => match &previous {
                    Some(prev) => {
                        let mut grown = table[usize::try_from(*prev).unwrap()].clone();
                        grown.push(grown[0]);
                        grown
                    }
                    None => panic!("a strip that starts with an unassigned code"),
                },
            };
            out.extend_from_slice(&entry);
            if let Some(prev) = previous {
                let mut grown = table[usize::try_from(prev).unwrap()].clone();
                grown.push(entry[0]);
                table.push(grown);
            }
            previous = Some(code);
            // The decoder is one entry behind the writer, so it widens at 2**w - 1:
            // the point where the writer has already put the code in its own table.
            if table.len() as u32 == (1 << width) - 1 && width < WIDEST {
                width += 1;
            }
        }
    }
    out.truncate(expect);
    out
}

/// PackBits, read the other way.
fn unfold_packbits(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < input.len() {
        let head = input[at] as i8;
        at += 1;
        match head {
            0..=127 => {
                let take = head as usize + 1;
                out.extend_from_slice(&input[at..at + take]);
                at += take;
            }
            -127..=-1 => {
                let take = (1 - i32::from(head)) as usize;
                out.extend(std::iter::repeat(input[at]).take(take));
                at += 1;
            }
            // 128 is a no-op, which no writer needs and readers must still skip.
            _ => {}
        }
    }
    out
}

#[test]
fn a_grey_page_is_a_tiff_of_what_it_claims() {
    let rows: Vec<Vec<u8>> = (0..4u8)
        .map(|y| (0..10u8).map(|x| x + y).collect())
        .collect();
    let refs: Vec<&[u8]> = rows.iter().map(Vec::as_slice).collect();
    let bytes = encode_rows(&refs, 10, Format::Gray8, 300, Compression::None);
    let tags = ifd(&bytes);
    assert_eq!(value(&tags, T_IMAGE_WIDTH), 10);
    assert_eq!(value(&tags, T_IMAGE_LENGTH), 4);
    assert_eq!(value(&tags, T_BITS_PER_SAMPLE), 8);
    assert_eq!(value(&tags, T_SAMPLES_PER_PIXEL), 1);
    assert_eq!(value(&tags, T_PHOTOMETRIC), 1, "0 is black, full scale is paper");
    assert_eq!(value(&tags, T_COMPRESSION), 1);
    assert_eq!(value(&tags, T_RESOLUTION_UNIT), 2, "inches");
    assert_eq!(rational(&bytes, &tags, T_X_RESOLUTION), (300, 1));
    assert_eq!(rational(&bytes, &tags, T_Y_RESOLUTION), (300, 1));
    assert_eq!(samples(&bytes, Format::Gray8, 10), rows.concat());
}

#[test]
fn colour_states_three_samples_where_four_bytes_will_not_hold_them() {
    let red = [255u8, 0, 0, 12, 13, 14];
    let blue = [0u8, 0, 255, 250, 251, 252];
    let bytes = encode_rows(&[&red, &blue], 2, Format::Rgb8, 0, Compression::None);
    let tags = ifd(&bytes);
    assert_eq!(value(&tags, T_SAMPLES_PER_PIXEL), 3);
    assert_eq!(value(&tags, T_PHOTOMETRIC), 2, "RGB");
    assert_eq!(array(&tags, &bytes, T_BITS_PER_SAMPLE), vec![8, 8, 8]);
    // No dpi, so no claim about size — and no resolution tags to be wrong.
    assert!(!tags.contains_key(&T_X_RESOLUTION), "{tags:?}");
    assert!(!tags.contains_key(&T_RESOLUTION_UNIT));
    assert_eq!(samples(&bytes, Format::Rgb8, 2), [red, blue].concat());
}

#[test]
fn sixteen_bit_samples_stay_sixteen_bits() {
    let row = [0x12u8, 0x34, 0xff, 0x00];
    let bytes = encode_rows(&[&row], 2, Format::Gray16, 0, Compression::None);
    let tags = ifd(&bytes);
    assert_eq!(value(&tags, T_BITS_PER_SAMPLE), 16);
    assert_eq!(array(&tags, &bytes, T_BITS_PER_SAMPLE), vec![16]);
    assert_eq!(samples(&bytes, Format::Gray16, 2), row);
}

#[test]
fn lineart_is_one_bit_with_ink_as_a_set_bit() {
    // 12 pixels: the row is two bytes and the last four bits are padding that is not
    // image, exactly as the raster hands it over.
    let bytes = encode_rows(&[&[0b1111_0000, 0b1010_0000]], 12, Format::Mono1, 0, Compression::None);
    let tags = ifd(&bytes);
    assert_eq!(value(&tags, T_BITS_PER_SAMPLE), 1);
    assert_eq!(value(&tags, T_SAMPLES_PER_PIXEL), 1);
    assert_eq!(
        value(&tags, T_PHOTOMETRIC),
        0,
        "WhiteIsZero: 0 bits are paper, set bits are ink"
    );
    assert_eq!(samples(&bytes, Format::Mono1, 12), vec![0b1111_0000, 0b1010_0000]);
}

#[test]
fn a_page_is_cut_into_strips_of_the_size_the_header_promises() {
    // 300 rows of 1700 grey pixels: the strip holds 65536/1700 = 38 rows, so eight
    // strips with 34 rows in the last one.
    let row = vec![200u8; 1700];
    let refs: Vec<&[u8]> = std::iter::repeat(row.as_slice()).take(300).collect();
    for compression in [Compression::None, Compression::Lzw, Compression::PackBits] {
        let bytes = encode_rows(&refs, 1700, Format::Gray8, 300, compression);
        let tags = ifd(&bytes);
        assert_eq!(value(&tags, T_ROWS_PER_STRIP), 38, "{compression:?}");
        let offsets = array(&tags, &bytes, T_STRIP_OFFSETS);
        let counts = array(&tags, &bytes, T_STRIP_BYTE_COUNTS);
        assert_eq!(offsets.len(), 8, "{compression:?}");
        assert_eq!(counts.len(), 8);
        if compression == Compression::None {
            assert_eq!(&counts[..7], &[38 * 1700; 7], "{compression:?}");
        } else {
            // A page of one grey value must cost less than the page: a count that still
            // equals the raw strip says the coder wrote the samples twice.
            assert!(
                counts[..7].iter().all(|c| *c < 38 * 1700 / 10),
                "{compression:?}: {counts:?}"
            );
        }
        assert_eq!(samples(&bytes, Format::Gray8, 1700), vec![200u8; 300 * 1700], "{compression:?}");
        // Every strip starts where the last one ended, and the first starts after the
        // tables — a hole in that chain is a page a reader cannot follow.
        assert!(offsets[0] > 100, "{offsets:?}");
        for i in 0..offsets.len() - 1 {
            assert_eq!(offsets[i] + counts[i], offsets[i + 1], "{compression:?}");
        }
        assert_eq!(
            offsets.last().unwrap() + counts.last().unwrap(),
            bytes.len() as u32,
            "{compression:?}: the file ends somewhere else"
        );
    }
}

#[test]
fn a_page_of_paper_gets_smaller_and_a_page_of_noise_does_not() {
    let flat = vec![255u8; 2480];
    let flat_rows: Vec<&[u8]> = std::iter::repeat(flat.as_slice()).take(400).collect();
    let flat = encode_rows(&flat_rows, 2480, Format::Gray8, 300, Compression::Lzw);
    assert!(flat.len() < 400 * 2480 / 50, "{} bytes for a blank page", flat.len());

    // LZW cannot do better than the dictionary allows: an alternating page is the worst
    // case the coder has, and a writer that grew it past a copy of the samples would be
    // the wrong answer for every photographic scan.
    let noisy: Vec<u8> = (0..400u32).flat_map(|_| [0u8, 255, 7, 199]).collect();
    let noisy_rows: Vec<&[u8]> = noisy.chunks(4).collect();
    let worst = encode_rows(&noisy_rows, 4, Format::Gray8, 0, Compression::Lzw);
    assert!(
        worst.len() < noisy.len() * 12 / 10,
        "{} bytes from {} samples",
        worst.len(),
        noisy.len()
    );
    assert_eq!(samples(&worst, Format::Gray8, 4), noisy);
}

#[test]
fn a_packbits_run_costs_two_bytes() {
    let run = vec![37u8; 500];
    let mixed: Vec<u8> = (0..500u32).map(|i| if i % 3 == 0 { 37 } else { i as u8 }).collect();
    let refs: Vec<&[u8]> = vec![run.as_slice(), mixed.as_slice()];
    let bytes = encode_rows(&refs, 500, Format::Gray8, 0, Compression::PackBits);
    assert!(
        bytes.len() < 500 + 500 / 2,
        "{} bytes for two unlike rows",
        bytes.len()
    );
    assert_eq!(value(&ifd(&bytes), T_COMPRESSION), 32773);
    let mut want = run;
    want.extend_from_slice(&mixed);
    assert_eq!(samples(&bytes, Format::Gray8, 500), want);
}

#[test]
fn each_strip_is_its_own_stream() {
    // Enough rows to be several strips, with the repeated pattern that makes the
    // dictionary grow: if a strip inherited the table of the one before it, decoding a
    // strip on its own would come back wrong.
    let row: Vec<u8> = (0..600u32).map(|i| (i % 9) as u8).collect();
    let refs: Vec<&[u8]> = std::iter::repeat(row.as_slice()).take(200).collect();
    let bytes = encode_rows(&refs, 600, Format::Gray8, 0, Compression::Lzw);
    assert!(array(&ifd(&bytes), &bytes, T_STRIP_OFFSETS).len() > 1);
    assert_eq!(samples(&bytes, Format::Gray8, 600), row.repeat(200));
}

#[test]
fn a_height_that_was_never_said_is_counted_and_written() {
    let geom = Geometry::new(4, -1, Format::Gray8, 4);
    let mut raster = Raster::new(Cursor::new(vec![1u8, 2, 3, 4, 5, 6, 7, 8]), geom);
    let mut out = Vec::new();
    assert_eq!(encode(&mut out, &mut raster, 0, Compression::Lzw).unwrap(), 2);
    let tags = ifd(&out);
    assert_eq!((value(&tags, T_IMAGE_WIDTH), value(&tags, T_IMAGE_LENGTH)), (4, 2));
    assert_eq!(samples(&out, Format::Gray8, 4), vec![1, 2, 3, 4, 5, 6, 7, 8]);
}

#[test]
fn a_strip_that_fills_the_dictionary_still_comes_back() {
    // 200 rows of a shifting pattern: every strip grows the table past its 4096 codes and
    // forces the writer's Clear-code reset, which is where a decoder that raises its code
    // width a code late desyncs and reads nonsense out of the middle of a strip.
    let raw: Vec<u8> = (0..200 * 1000usize).map(|i| ((i * 31 + i / 97) % 256) as u8).collect();
    let refs: Vec<&[u8]> = raw.chunks(1000).collect();
    let bytes = encode_rows(&refs, 1000, Format::Gray8, 0, Compression::Lzw);
    assert!(array(&ifd(&bytes), &bytes, T_STRIP_OFFSETS).len() > 1);
    assert_eq!(samples(&bytes, Format::Gray8, 1000), raw);
}

#[test]
fn a_page_that_never_arrived_is_an_error_not_an_empty_image() {
    for compression in [Compression::None, Compression::Lzw, Compression::PackBits] {
        let geom = Geometry::new(4, -1, Format::Gray8, 4);
        let mut raster = Raster::new(Cursor::new(Vec::<u8>::new()), geom);
        let mut out = Vec::new();
        let e = encode(&mut out, &mut raster, 0, compression).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof, "{compression:?}: {e}");
        assert!(out.is_empty(), "{compression:?} wrote a header for nothing");
    }
}

#[test]
fn a_page_shorter_than_the_header_promised_says_so() {
    for compression in [Compression::None, Compression::Lzw] {
        let geom = Geometry::new(4, 3, Format::Gray8, 4);
        let mut raster = Raster::new(Cursor::new(vec![9u8; 8]), geom);
        let mut out = Vec::new();
        let e = encode(&mut out, &mut raster, 0, compression).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof, "{compression:?}: {e}");
        assert!(e.to_string().contains("2 rows of the 3"), "{e}");
    }
}

/// Samples with no run long enough for the dictionary to lean on, so every code adds an
/// entry and the table crosses each width boundary one after another.
fn spread(n: usize) -> Vec<u8> {
    (0..n)
        .map(|i| {
            let mut x = (i as u32).wrapping_mul(2654435761) ^ 0x9e37_79b9;
            x ^= x >> 13;
            x = x.wrapping_mul(0xc2b2_ae35);
            (x >> 16) as u8
        })
        .collect()
}

/// PackBits read the way libtiff reads it: one row's worth of samples at a time, with no
/// room for a block that crosses the row end.
fn unfold_packbits_rows(input: &[u8], rows: usize, row_bytes: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut at = 0;
    for row in 0..rows {
        let start = out.len();
        while out.len() - start < row_bytes {
            let head = input[at] as i8;
            at += 1;
            match head {
                0..=127 => {
                    let take = head as usize + 1;
                    out.extend_from_slice(&input[at..at + take]);
                    at += take;
                }
                -127..=-1 => {
                    let take = (1 - i32::from(head)) as usize;
                    out.extend(std::iter::repeat(input[at]).take(take));
                    at += 1;
                }
                // 128 is a no-op the spec allows a reader to skip.
                _ => {}
            }
            assert!(
                out.len() - start <= row_bytes,
                "row {row} overflowed by {} bytes",
                out.len() - start - row_bytes
            );
        }
    }
    out
}

#[test]
fn packbits_blocks_stop_at_the_row_end() {
    // libtiff decodes PackBits a row at a time and drops whatever runs past the row, so a
    // block that spans two rows costs a sample — `pack.tif` lost byte 101 that way.
    let data = spread(101 * 40);
    let rows: Vec<&[u8]> = data.chunks(101).collect();
    let bytes = encode_rows(&rows, 101, Format::Gray8, 0, Compression::PackBits);
    let tags = ifd(&bytes);
    let strip = array(&tags, &bytes, T_STRIP_OFFSETS)[0] as usize;
    let count = array(&tags, &bytes, T_STRIP_BYTE_COUNTS)[0] as usize;
    assert_eq!(unfold_packbits_rows(&bytes[strip..strip + count], 40, 101), data);
}

#[test]
fn the_width_change_lands_where_a_decoder_looks_for_it() {
    // Nine-bit codes run out at table entry 511. The writer has that entry one code
    // before the decoder does, so the writer raises its width on reaching 512 and the
    // reader on reaching 511 — and a page of ~256 varied samples is the first one to
    // cross it. libtiff 4.1.0 reads every size here as pixels; widening on the writer's
    // own 511 made it answer `Wrong length of decoded string` from 256 samples on.
    for n in [200usize, 252, 254, 255, 256, 257, 260, 300, 512, 1024, 2048, 4096, 5000] {
        let data = spread(n);
        let rows: Vec<&[u8]> = vec![data.as_slice()];
        let bytes = encode_rows(&rows, n as u32, Format::Gray8, 0, Compression::Lzw);
        assert_eq!(samples(&bytes, Format::Gray8, n as u32), data, "{n} samples");
    }
}

#[test]
fn two_pages_become_one_chain_that_reads_back_as_both() {
    let first: Vec<Vec<u8>> = (0..4u8).map(|y| (0..10u8).map(|x| x + y).collect()).collect();
    let refs: Vec<&[u8]> = first.iter().map(Vec::as_slice).collect();
    let grey = encode_rows(&refs, 10, Format::Gray8, 300, Compression::None);
    let second: Vec<Vec<u8>> = (0..3u8)
        .map(|y| (0..6u8).map(|x| u8::try_from(x * y + 40).unwrap()).collect())
        .collect();
    let more: Vec<&[u8]> = second.iter().map(Vec::as_slice).collect();
    let lzw = encode_rows(&more, 6, Format::Gray8, 300, Compression::Lzw);

    let file = merge_all(&[grey, lzw]);
    let pages = chain(&file);
    assert_eq!(pages.len(), 2, "the chain is the only thing that says so");
    // Each page keeps its own size, its own coder, and its own claim about dpi.
    assert_eq!(value(&pages[0], T_IMAGE_WIDTH), 10);
    assert_eq!(value(&pages[0], T_IMAGE_LENGTH), 4);
    assert_eq!(value(&pages[0], T_COMPRESSION), 1);
    assert_eq!(value(&pages[1], T_IMAGE_WIDTH), 6);
    assert_eq!(value(&pages[1], T_IMAGE_LENGTH), 3);
    assert_eq!(value(&pages[1], T_COMPRESSION), 5);
    assert_eq!(rational(&file, &pages[1], T_X_RESOLUTION), (300, 1));
    assert_eq!(rows(&file, &pages[0], Format::Gray8, 10), first.concat());
    assert_eq!(rows(&file, &pages[1], Format::Gray8, 6), second.concat());
}

#[test]
fn a_merged_page_is_the_same_bytes_rather_than_a_repeated_encode() {
    // The whole point of the design: nothing is decoded and squeezed a second time, so the
    // strip of a merged page is byte for byte the strip its own file already held.
    // 1700 wide: the strip holds 65536/1700 = 38 rows, so forty rows are two strips and
    // twenty are one — the table case and the inline case in the same run.
    let line = vec![77u8; 1700];
    let plain: Vec<&[u8]> = std::iter::repeat(line.as_slice()).take(40).collect();
    let half: Vec<&[u8]> = plain[..20].to_vec();
    let one = encode_rows(&plain, 1700, Format::Gray8, 0, Compression::PackBits);
    let two = encode_rows(&half, 1700, Format::Gray8, 0, Compression::PackBits);
    let file = merge_all(&[one.clone(), two.clone()]);
    for (n, page) in chain(&file).iter().enumerate() {
        let src = if n == 0 { &one } else { &two };
        let src_page = ifd(src);
        let from = array(page, &file, T_STRIP_OFFSETS);
        let len = array(page, &file, T_STRIP_BYTE_COUNTS);
        let was_from = array(&src_page, src, T_STRIP_OFFSETS);
        let was_len = array(&src_page, src, T_STRIP_BYTE_COUNTS);
        assert_eq!(from.len(), if n == 0 { 2 } else { 1 }, "page {n}");
        assert_eq!(len, was_len, "page {n}: the strip lengths were counted out again");
        for i in 0..from.len() {
            let (got, want) = (
                &file[from[i] as usize..(from[i] + len[i]) as usize],
                &src[was_from[i] as usize..(was_from[i] + was_len[i]) as usize],
            );
            assert_eq!(got, want, "page {n} strip {i} was rewritten");
        }
    }
}

#[test]
fn three_unlike_pages_keep_their_own_samples() {
    // A batch is one ticket per page, so a merge may not assume two of them look alike:
    // here they differ in width, colour, coder, and in whether the strips are a table.
    let wide = vec![200u8; 1700];
    let grey: Vec<&[u8]> = std::iter::repeat(wide.as_slice()).take(40).collect();
    let first = encode_rows(&grey, 1700, Format::Gray8, 300, Compression::None);
    let red = [220u8, 10, 10, 5, 200, 5];
    let colour: Vec<&[u8]> = vec![&red, &red, &red];
    let second = encode_rows(&colour, 2, Format::Rgb8, 300, Compression::Lzw);
    let ink = [0b1111_0000, 0b1010_0000];
    let lineart: Vec<&[u8]> = vec![&ink, &ink];
    let third = encode_rows(&lineart, 12, Format::Mono1, 0, Compression::PackBits);

    let file = merge_all(&[first.clone(), second.clone(), third.clone()]);
    let pages = chain(&file);
    assert_eq!(pages.len(), 3);
    assert_eq!(value(&pages[0], T_IMAGE_WIDTH), 1700);
    assert_eq!(value(&pages[1], T_SAMPLES_PER_PIXEL), 3);
    assert_eq!(value(&pages[2], T_PHOTOMETRIC), 0, "WhiteIsZero stayed WhiteIsZero");
    assert_eq!(array(&pages[1], &file, T_BITS_PER_SAMPLE), vec![8, 8, 8]);
    assert_eq!(rows(&file, &pages[0], Format::Gray8, 1700), wide.repeat(40));
    assert_eq!(rows(&file, &pages[1], Format::Rgb8, 2), red.repeat(3));
    assert_eq!(rows(&file, &pages[2], Format::Mono1, 12), ink.repeat(2));
    // The one-strip pages state their offset inside the entry, the many-strip page in a
    // table, and both answers came out of the same placement pass.
    assert_eq!(array(&pages[0], &file, T_STRIP_OFFSETS).len(), 2);
    assert_eq!(array(&pages[1], &file, T_STRIP_OFFSETS).len(), 1);
}

#[test]
fn a_page_stands_for_itself_when_it_is_the_only_one() {
    // One file in, one page out: the merged document has to be the same page, at its own
    // addresses. It is not byte-identical — the two resolution rationals get eight bytes
    // each instead of sharing sixteen — which is why the check is the decoded picture.
    let line: Vec<u8> = (0..12u8).collect();
    let refs: Vec<&[u8]> = vec![line.as_slice(), line.as_slice()];
    let one = encode_rows(&refs, 4, Format::Rgb8, 300, Compression::None);
    let file = merge_all(&[one.clone()]);
    let page = ifd(&file);
    assert_eq!(value(&page, T_IMAGE_WIDTH), 4);
    assert_eq!(value(&page, T_IMAGE_LENGTH), 2);
    assert_eq!(array(&page, &file, T_BITS_PER_SAMPLE), vec![8, 8, 8]);
    assert_eq!(rational(&file, &page, T_Y_RESOLUTION), (300, 1));
    assert_eq!(rows(&file, &page, Format::Rgb8, 4), line.repeat(2));
    assert!(file.len() >= one.len(), "{} vs {}", file.len(), one.len());
}

#[test]
fn a_tag_with_no_rule_is_refused_by_number_before_anything_is_written() {
    // 296 is the last entry of a page that knows its dpi. Renumbering it is the cheapest
    // way to get a TIFF holding a tag this merge has no rule for, and the answer must name
    // that tag instead of quietly writing a file that left it out.
    let mut page = encode_rows(&[&[3u8; 4][..]], 4, Format::Gray8, 300, Compression::None);
    renumber(&mut page, 11, 50000);
    let mut out = Vec::new();
    let e = merge_into(&mut out, &[page]).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::InvalidInput, "{e}");
    assert!(e.to_string().contains("50000"), "{e}");
    assert!(out.is_empty(), "a refusal wrote {} bytes", out.len());
}

#[test]
fn a_tiled_page_is_refused_because_there_is_no_strip_to_copy() {
    // Tags 322..=327 are the tile geometry. A merge moves strip payloads, so a tiled page
    // would come out with an entry pointing at bytes nobody copied.
    let mut page = encode_rows(&[&[3u8; 4][..]], 4, Format::Gray8, 300, Compression::None);
    renumber(&mut page, 11, 322);
    let mut out = Vec::new();
    let e = merge_into(&mut out, &[page]).unwrap_err();
    assert!(e.to_string().contains("tiled"), "{e}");
    assert!(out.is_empty());
}

#[test]
fn a_file_that_stops_inside_its_own_strip_is_not_merged() {
    let line = vec![9u8; 40];
    let refs: Vec<&[u8]> = std::iter::repeat(line.as_slice()).take(10).collect();
    let whole = encode_rows(&refs, 40, Format::Gray8, 0, Compression::None);
    let cut = whole[..whole.len() - 20].to_vec();
    let mut out = Vec::new();
    let e = merge_into(&mut out, &[whole, cut]).unwrap_err();
    assert!(e.to_string().contains("past the end of the file"), "{e}");
    assert!(out.is_empty(), "the second file failed, so the first is not on the wire either");
}

#[test]
fn a_picture_that_is_not_a_tiff_says_which_part_was_missing() {
    let mut out = Vec::new();
    let e = merge_into(&mut out, &[b"\xff\xd8\xff\xe0not a tiff at all".to_vec()]).unwrap_err();
    assert!(e.to_string().contains("little-endian"), "{e}");
    let mut out = Vec::new();
    let e = merge_into(&mut out, &[]).unwrap_err();
    assert!(e.to_string().contains("no page"), "{e}");
}

#[test]
fn a_page_that_lies_about_its_entries_is_refused_rather_than_walked_off() {
    // The entry count is two bytes the file states and the merge trusts until the file
    // contradicts it: an IFD claiming sixty entries in a hundred-byte TIFF must be an
    // error, not a read past the end.
    let mut page = encode_rows(&[&[3u8; 4][..]], 4, Format::Gray8, 0, Compression::None);
    let at = usize::try_from(u32(&page, 4)).expect("ifd offset");
    page[at..at + 2].copy_from_slice(&60u16.to_le_bytes());
    let mut out = Vec::new();
    let e = merge_into(&mut out, &[page]).unwrap_err();
    assert!(e.to_string().contains("more entries"), "{e}");
}

