//! PNG encoding of one scanned page.
//!
//! PNG is the lossless answer a client asks for with `image/png`, and it is the
//! easy one to stream: the row length is fixed by the header, the IDAT chunks
//! append for as long as the page lasts, and 16-bit samples are native — so a
//! backend that hands over 16 bits needs no downsample on this path, unlike JPEG.
//!
//! What happens to the samples before they get here — gamma, the bit order of a
//! lineart frame — is the caller's business. This only writes what it is handed.

use crate::raster::{no_data, Format, Geometry, Raster};
use png::{
    AdaptiveFilterType, BitDepth, ColorType, Compression, EncodingError, Encoder, FilterType,
    PixelDimensions, Unit,
};
use std::io::{self, Read, Write};

/// A page as PNG, written as it is read. Returns the number of rows that went in.
///
/// `dpi` lands in the `pHYs` chunk, which is how a viewer knows that a
/// 2480-pixel-wide page is 210 mm of paper rather than 2480 inches.
pub fn encode<W: Write, R: Read>(w: W, raster: &mut Raster<R>, dpi: u16) -> io::Result<u32> {
    let geom = raster.geometry();
    let Some(height) = geom.height else {
        return buffered(w, raster, dpi);
    };
    let mut writer = header(w, geom.width, height, geom.format, dpi)?;
    let mut row = Vec::new();
    let mut rows = 0u32;
    {
        // The stream writer is what keeps this a stream: it filters and deflates
        // one scanline at a time into an IDAT chunk instead of asking for the
        // whole page up front, which `write_image_data` does.
        let mut stream = writer
            .stream_writer()
            .map_err(|e| refused(e, geom))?;
        while raster.next_row(&mut row)? {
            stream.write_all(&row)?;
            rows += 1;
        }
        // A page that stopped early has already been promised to the header, so
        // the only honest answer left is that the scan was cut short.
        stream.finish().map_err(|e| {
            if rows < height {
                io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("the scan gave {rows} rows of the {height} it promised"),
                )
            } else {
                refused(e, geom)
            }
        })?;
    }
    writer.finish().map_err(|e| refused(e, geom))?;
    Ok(rows)
}

/// The unsaid-height case: count the rows first, which means holding the page.
///
/// An `epsonscan2` flatbed does say its height, so this is the rare path — but a
/// network backend that reports `-1` is not a broken daemon and the alternative is
/// refusing the scan. On a 1 GB box a buffered A4 at 300 dpi colour is 26 MB,
/// which is why the path above is the one worth having.
fn buffered<W: Write, R: Read>(w: W, raster: &mut Raster<R>, dpi: u16) -> io::Result<u32> {
    let geom = raster.geometry();
    let (page, height) = raster.read_page()?;
    if height == 0 {
        return Err(no_data());
    }
    let counted = Geometry {
        height: Some(height),
        ..geom
    };
    encode(w, &mut Raster::new(io::Cursor::new(page), counted), dpi)
}

fn header<W: Write>(
    w: W,
    width: u32,
    height: u32,
    format: Format,
    dpi: u16,
) -> io::Result<png::Writer<W>> {
    let (color, depth) = pixel_format(format);
    let mut enc = Encoder::new(w, width, height);
    enc.set_color(color);
    enc.set_depth(depth);
    // Picking per row between sub/up/average/paeth is what makes a lossless scan
    // small enough to be worth sending: a scanned line is mostly neighbours that
    // agree, and `Up` across a blank stretch of paper costs a row of zero bytes.
    enc.set_filter(FilterType::Paeth);
    enc.set_adaptive_filter(AdaptiveFilterType::Adaptive);
    // `Fast` rather than `Best`: the page is leaving over the network while it is
    // still being scanned, and a client that times out has no use for a file
    // several percent smaller.
    enc.set_compression(Compression::Fast);
    if dpi > 0 {
        // Pixels per metre, which is the only unit `pHYs` speaks: 300 dpi is
        // 11811 px/m, and a viewer that reads it shows the page at its size.
        let ppm = (f64::from(dpi) * 39.3701).round() as u32;
        enc.set_pixel_dims(Some(PixelDimensions {
            xppu: ppm,
            yppu: ppm,
            unit: Unit::Meter,
        }));
    }
    enc.write_header().map_err(|e| refused(e, geometry(width, height, format)))
}

/// The geometry as the raster would report it, for the errors raised before one
/// exists.
fn geometry(width: u32, height: u32, format: Format) -> Geometry {
    Geometry {
        width,
        height: Some(height),
        format,
        stride: format.row_bytes(width),
    }
}

fn pixel_format(format: Format) -> (ColorType, BitDepth) {
    match format {
        Format::Mono1 => (ColorType::Grayscale, BitDepth::One),
        Format::Gray8 => (ColorType::Grayscale, BitDepth::Eight),
        Format::Gray16 => (ColorType::Grayscale, BitDepth::Sixteen),
        Format::Rgb8 => (ColorType::Rgb, BitDepth::Eight),
        Format::Rgb16 => (ColorType::Rgb, BitDepth::Sixteen),
    }
}

/// A refusal from the PNG layer is about the picture, so it says which picture it
/// was given rather than leaving a bare library message. A refusal that is really
/// the socket closing stays what it is: the client went away, not the scan.
fn refused(e: EncodingError, geom: Geometry) -> io::Error {
    match e {
        EncodingError::IoError(e) => e,
        e => io::Error::other(format!(
            "cannot write the {}x{} {:#?} page: {e}",
            geom.width,
            geom.height.unwrap_or(0),
            geom.format
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::Geometry;
    use std::io::Cursor;

    /// Read a page back with the same library: the only honest check that what
    /// went out is a PNG of the picture that was claimed.
    fn decode(bytes: &[u8]) -> (u32, u32, ColorType, BitDepth, PixelDimensions, Vec<u8>) {
        let mut reader = png::Decoder::new(Cursor::new(bytes))
            .read_info()
            .expect("not a PNG");
        let info = reader.info();
        let (width, height, color, depth, dims) = (
            info.width,
            info.height,
            info.color_type,
            info.bit_depth,
            info.pixel_dims.expect("no pHYs chunk"),
        );
        let mut out = vec![0; info.raw_bytes()];
        let written = reader.next_frame(&mut out).expect("bad image data");
        out.truncate(written.buffer_size());
        (width, height, color, depth, dims, out)
    }

    fn encode_rows(rows: &[&[u8]], width: u32, format: Format, dpi: u16) -> Vec<u8> {
        let joined: Vec<u8> = rows.iter().flat_map(|r| r.iter().copied()).collect();
        let geom = Geometry::new(
            width,
            rows.len() as i32,
            format,
            (joined.len() / rows.len()) as i32,
        );
        let mut raster = Raster::new(Cursor::new(joined), geom);
        let mut out = Vec::new();
        let written = encode(&mut out, &mut raster, dpi).unwrap();
        assert_eq!(written as usize, rows.len());
        out
    }

    #[test]
    fn a_greyscale_page_round_trips() {
        let bytes = encode_rows(&[&[0, 128, 255, 7], &[1, 2, 3, 4]], 4, Format::Gray8, 300);
        let (w, h, color, depth, dims, pixels) = decode(&bytes);
        assert_eq!((w, h), (4, 2));
        assert_eq!((color, depth), (ColorType::Grayscale, BitDepth::Eight));
        assert_eq!(pixels, vec![0, 128, 255, 7, 1, 2, 3, 4]);
        // 300 dpi is 11811 pixels per metre, which is what makes the page A4.
        assert_eq!((dims.xppu, dims.yppu), (11811, 11811));
        assert_eq!(dims.unit, Unit::Meter);
    }

    #[test]
    fn no_dpi_says_nothing_about_size() {
        let bytes = encode_rows(&[&[1, 2, 3, 4]], 4, Format::Gray8, 0);
        let reader = png::Decoder::new(Cursor::new(&bytes)).read_info().unwrap();
        assert!(reader.info().pixel_dims.is_none(), "no pHYs chunk was asked for");
    }

    #[test]
    fn lineart_keeps_its_eight_pixels_per_byte() {
        // 12 pixels wide, two bytes per row: the last four bits are padding that
        // must not become image.
        let bytes = encode_rows(&[&[0b1111_0000, 0b1010_0000], &[0x0F, 0x0F]], 12, Format::Mono1, 0);
        let mut reader = png::Decoder::new(Cursor::new(&bytes)).read_info().unwrap();
        let info = reader.info();
        assert_eq!((info.width, info.height), (12, 2));
        assert_eq!(info.color_type, ColorType::Grayscale);
        assert_eq!(info.bit_depth, BitDepth::One);
        let mut out = vec![0; 4];
        reader.next_frame(&mut out).unwrap();
        assert_eq!(out, vec![0b1111_0000, 0b1010_0000, 0x0F, 0x0F]);
    }

    #[test]
    fn colour_survives_three_channels() {
        let bytes = encode_rows(
            &[&[255, 0, 0, 0, 255, 0], &[0, 0, 255, 255, 255, 255]],
            2,
            Format::Rgb8,
            150,
        );
        let mut reader = png::Decoder::new(Cursor::new(&bytes)).read_info().unwrap();
        assert_eq!(reader.info().color_type, ColorType::Rgb);
        assert_eq!(reader.info().bit_depth, BitDepth::Eight);
        let mut out = vec![0; 12];
        reader.next_frame(&mut out).unwrap();
        assert_eq!(out, vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255]);
    }

    #[test]
    fn sixteen_bit_samples_are_not_thrown_away() {
        // One grey pixel, two bytes, big end first: the pair must come back whole.
        let bytes = encode_rows(&[&[0x12, 0x34]], 1, Format::Gray16, 0);
        let mut reader = png::Decoder::new(Cursor::new(&bytes)).read_info().unwrap();
        assert_eq!(reader.info().bit_depth, BitDepth::Sixteen);
        let mut out = vec![0; 2];
        reader.next_frame(&mut out).unwrap();
        assert_eq!(out, vec![0x12, 0x34]);
    }

    #[test]
    fn a_flat_page_compresses_to_nothing_much() {
        // The claim behind adaptive filtering: 300 identical rows of a scan area
        // must not cost 300 rows of bytes.
        let row = vec![255u8; 1700];
        let rows: Vec<&[u8]> = std::iter::repeat(row.as_slice()).take(300).collect();
        let bytes = encode_rows(&rows, 1700, Format::Gray8, 300);
        assert!(bytes.len() < 300 * 1700 / 20, "{} bytes", bytes.len());
    }

    #[test]
    fn a_height_that_was_never_said_is_counted_and_written() {
        let geom = Geometry::new(4, -1, Format::Gray8, 4);
        let mut raster = Raster::new(Cursor::new(vec![1u8, 2, 3, 4, 5, 6, 7, 8]), geom);
        let mut out = Vec::new();
        assert_eq!(encode(&mut out, &mut raster, 0).unwrap(), 2);
        let reader = png::Decoder::new(Cursor::new(&out)).read_info().unwrap();
        assert_eq!((reader.info().width, reader.info().height), (4, 2));
    }

    #[test]
    fn a_page_that_never_arrived_is_an_error_not_an_empty_image() {
        let geom = Geometry::new(4, -1, Format::Gray8, 4);
        let mut raster = Raster::new(Cursor::new(Vec::<u8>::new()), geom);
        let mut out = Vec::new();
        let e = encode(&mut out, &mut raster, 0).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof, "{e}");
    }

    #[test]
    fn a_page_shorter_than_the_header_promised_says_so() {
        // Height 3 claimed, 2 rows delivered and the boundary clean: the file
        // would otherwise be a PNG whose bottom third has never been written.
        let geom = Geometry::new(4, 3, Format::Gray8, 4);
        let mut raster = Raster::new(Cursor::new(vec![9u8; 8]), geom);
        let mut out = Vec::new();
        let e = encode(&mut out, &mut raster, 0).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof, "{e}");
        assert!(e.to_string().contains("2 rows of the 3"), "{e}");
    }
}
