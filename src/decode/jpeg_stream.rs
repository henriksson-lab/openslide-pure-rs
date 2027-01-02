/*
 * `assemble_split_jpeg` and `collect_tables` are from our changes to zune-jpeg
 * (https://github.com/etemesi254/zune-image), Copyright (c) zune-image
 * developers, available under the MIT, Apache or Zlib license. The text of the
 * MIT license is in `jpeg_crop.rs`.
 */

//! Make complete JPEG streams of the parts that slides store.

use std::borrow::Cow;

use crate::error::{OpenSlideError, Result};

const SOI: [u8; 2] = [0xff, 0xd8];
const EOI: [u8; 2] = [0xff, 0xd9];
const MARKER_SOS: u8 = 0xda;
const MARKER_APP0: u8 = 0xe0;
const MARKER_APP14: u8 = 0xee;

/// The meaning of the three samples of a pixel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SampleColorSpace {
    Rgb,
    YCbCr,
}

/// Assemble a JPEG stream from a reusable header and separate image data.
///
/// The header has a SOF marker at `sof_offset`, in which the size is replaced.
/// As in OpenSlide, a marker at the end of the data, which is a restart marker
/// if more data follows in the file, becomes the end of the image.
pub(crate) fn assemble_split_jpeg(
    header: &[u8],
    data: &[u8],
    sof_offset: usize,
    width: u16,
    height: u16,
) -> Result<Vec<u8>> {
    let error = |message: &str| OpenSlideError::Decode(format!("JPEG range assembly: {message}"));
    if width == 0 || height == 0 {
        return Err(error("dimensions must be non-zero"));
    }
    let sof = sof_offset
        .checked_add(9)
        .and_then(|end| header.get(sof_offset..end))
        .ok_or_else(|| error("SOF offset cannot address the dimensions"))?;
    if !matches!(sof, [0xff, 0xc0..=0xc2, ..]) {
        return Err(error("SOF offset does not point to a supported SOF marker"));
    }

    let mut out = Vec::with_capacity(header.len() + data.len() + EOI.len());
    out.extend_from_slice(header);
    out[sof_offset + 5..sof_offset + 7].copy_from_slice(&height.to_be_bytes());
    out[sof_offset + 7..sof_offset + 9].copy_from_slice(&width.to_be_bytes());
    out.extend_from_slice(match data {
        [data @ .., 0xff, 0xd0..=0xd7 | 0xd9] => data,
        data => data,
    });
    out.extend_from_slice(&EOI);
    Ok(out)
}

/// Prepare a JPEG stream from a TIFF file for decoding.
///
/// The tables of the `JPEGTables` tag are inserted before the ones that the
/// stream has itself, which replace them. If a color space is given, it is used
/// for a stream with three components whatever its markers say.
pub(crate) fn prepare_jpeg<'a>(
    data: &'a [u8],
    tables: Option<&[u8]>,
    color_space: Option<SampleColorSpace>,
) -> Result<Cow<'a, [u8]>> {
    let tables = tables.filter(|tables| !tables.is_empty());
    if tables.is_none() && color_space.is_none() {
        return Ok(Cow::Borrowed(data));
    }
    let body = data
        .strip_prefix(&SOI)
        .ok_or_else(|| OpenSlideError::Decode("JPEG stream has no SOI marker".into()))?;
    let mut out = Vec::with_capacity(data.len() + tables.map_or(0, <[u8]>::len) + 16);
    out.extend_from_slice(&SOI);
    if let Some(tables) = tables {
        collect_tables(tables, &mut out)?;
    }
    let body = match color_space {
        Some(color_space) => set_color_space(body, color_space, &mut out),
        None => body,
    };
    out.extend_from_slice(body);
    Ok(Cow::Owned(out))
}

/// Append a header to `out` that says what the color space is, and return the
/// rest of the stream.
///
/// The decoder follows libjpeg: a JFIF marker means YCbCr, then the transform in
/// an Adobe marker counts, and then the component names. So an Adobe marker is
/// enough if all earlier JFIF and Adobe markers are removed.
fn set_color_space<'a>(
    body: &'a [u8],
    color_space: SampleColorSpace,
    out: &mut Vec<u8>,
) -> &'a [u8] {
    let transform = match color_space {
        SampleColorSpace::Rgb => 0,
        SampleColorSpace::YCbCr => 1,
    };
    let start = out.len();
    out.extend_from_slice(&[0xff, MARKER_APP14, 0, 14]);
    out.extend_from_slice(b"Adobe\0\x64\0\0\0\0");
    out.push(transform);

    let mut rest = body;
    while let Some((marker, segment, after)) = next_segment(rest) {
        match marker {
            MARKER_SOS => return rest,
            0xc0..=0xcf if !matches!(marker, 0xc4 | 0xc8 | 0xcc) => {
                if segment.get(9) != Some(&3) {
                    // gray or CMYK, to which the color space does not apply
                    out.truncate(start);
                    return body;
                }
                out.extend_from_slice(segment);
            }
            MARKER_APP0 if segment[4..].starts_with(b"JFIF\0") => {}
            MARKER_APP14 if segment[4..].starts_with(b"Adobe") => {}
            _ => out.extend_from_slice(segment),
        }
        rest = after;
    }
    // The decoder reports what is wrong with the rest.
    rest
}

/// Split a marker segment off: the marker, the segment with the marker in two
/// bytes, and the data after it.
fn next_segment(data: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    // there can be fill bytes before the marker
    let start = data.iter().position(|&byte| byte != 0xff)?.checked_sub(1)?;
    let data = &data[start..];
    let &[_, marker, high, low, ..] = data else {
        return None;
    };
    let length = usize::from(u16::from_be_bytes([high, low]));
    if length < 2 || matches!(marker, 0 | 1 | 0xd0..=0xd9) {
        return None;
    }
    let (segment, rest) = data.split_at_checked(2 + length)?;
    Some((marker, segment, rest))
}

/// Append the tables (DQT, DHT and DAC) of a stream without image data to `out`.
fn collect_tables(tables: &[u8], out: &mut Vec<u8>) -> Result<()> {
    let error = |message: &str| OpenSlideError::Decode(format!("TIFF JPEG tables {message}"));
    let mut rest = tables
        .strip_prefix(&SOI)
        .ok_or_else(|| error("have no SOI marker"))?;
    let start = out.len();
    while !rest.is_empty() && !rest.starts_with(&EOI) {
        // further SOI markers and standalone markers have no length
        if let [0xff, 1 | 0xd0..=0xd8, after @ ..] = rest {
            rest = after;
            continue;
        }
        if rest.starts_with(&[0xff, 0xff]) {
            rest = &rest[1..];
            continue;
        }
        let (marker, segment, after) =
            next_segment(rest).ok_or_else(|| error("are damaged or truncated"))?;
        match marker {
            MARKER_SOS => return Err(error("have image data")),
            0xdb | 0xc4 | 0xcc => out.extend_from_slice(segment),
            _ => {}
        }
        rest = after;
    }
    if out.len() == start {
        return Err(error("have no DQT, DHT or DAC segments"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::jpeg::{decode_jpeg_rgb, tests::ONE_PIXEL_JPEG};

    const JFIF: &[u8] = b"\xff\xe0\0\x10JFIF\0\x01\x01\0\0\x01\0\x01\0\0";

    fn adobe(transform: u8) -> Vec<u8> {
        [b"\xff\xee\0\x0eAdobe\0\x64\0\0\0\0", &[transform][..]].concat()
    }

    /// Put segments after the SOI marker.
    fn with_segments(jpeg: &[u8], segments: &[u8]) -> Vec<u8> {
        [&jpeg[..2], segments, &jpeg[2..]].concat()
    }

    /// The same image with component names that do not mean RGB.
    fn with_numbered_components() -> Vec<u8> {
        let mut jpeg = ONE_PIXEL_JPEG.to_vec();
        let sof = jpeg.windows(2).position(|p| p == [0xff, 0xc0]).unwrap();
        let sos = jpeg.windows(2).position(|p| p == [0xff, 0xda]).unwrap();
        for i in 0..3 {
            jpeg[sof + 10 + 3 * i] = i as u8 + 1;
            jpeg[sos + 5 + 2 * i] = i as u8 + 1;
        }
        jpeg
    }

    fn decode(data: &[u8], color_space: Option<SampleColorSpace>) -> Vec<u8> {
        let data = prepare_jpeg(data, None, color_space).unwrap();
        decode_jpeg_rgb(&data).unwrap().0
    }

    /// The color space given wins over all combinations of what a stream can say.
    #[test]
    fn color_space_wins_over_the_markers() {
        let numbered = with_numbered_components();
        let rgb = decode(ONE_PIXEL_JPEG, None);
        let ycbcr = decode(&numbered, None);
        assert_ne!(rgb, ycbcr);
        for jpeg in [ONE_PIXEL_JPEG, &numbered] {
            for jfif in [&[], JFIF] {
                for adobe in [vec![], adobe(0), adobe(1), adobe(2)] {
                    for segments in [[jfif, &adobe].concat(), [&adobe, jfif].concat()] {
                        let jpeg = with_segments(jpeg, &segments);
                        assert_eq!(decode(&jpeg, Some(SampleColorSpace::Rgb)), rgb);
                        assert_eq!(decode(&jpeg, Some(SampleColorSpace::YCbCr)), ycbcr);
                    }
                }
            }
        }
    }

    #[test]
    fn color_space_leaves_other_streams_alone() {
        use crate::decode::jpeg_crop::tests::synthetic_jpeg;
        let gray = synthetic_jpeg(8, 8, &[(1, 1)]);
        for data in [&gray, &with_segments(&gray, JFIF)] {
            let prepared = prepare_jpeg(data, None, Some(SampleColorSpace::Rgb)).unwrap();
            assert_eq!(&*prepared, &data[..]);
        }
        let prepared = prepare_jpeg(&gray, None, None).unwrap();
        assert!(matches!(prepared, Cow::Borrowed(_)));
    }

    #[test]
    fn tables_come_before_those_of_the_stream() {
        let sof = ONE_PIXEL_JPEG
            .windows(2)
            .position(|p| p == [0xff, 0xc0])
            .unwrap();
        // the quantization table moves to the tables, with markers to skip
        let quantization = &ONE_PIXEL_JPEG[2..sof];
        let tables = [&SOI, JFIF, &SOI, quantization, &EOI].concat();
        let data = [&SOI, &ONE_PIXEL_JPEG[sof..]].concat();
        assert_eq!(
            prepare_jpeg(&data, Some(&tables), None).unwrap(),
            ONE_PIXEL_JPEG
        );
        for (tables, message) in [
            (&b"\xff\xdb"[..], "no SOI"),
            (&[SOI, EOI].concat(), "no DQT"),
            (&tables[..tables.len() - 10], "damaged or truncated"),
            (ONE_PIXEL_JPEG, "image data"),
        ] {
            let error = prepare_jpeg(&data, Some(tables), None).unwrap_err();
            assert!(error.to_string().contains(message), "{error}");
        }
        assert!(prepare_jpeg(&data[1..], Some(&tables), None).is_err());
    }

    #[test]
    fn split_jpeg_gets_its_size_and_end() {
        let sof = ONE_PIXEL_JPEG
            .windows(2)
            .position(|p| p == [0xff, 0xc0])
            .unwrap();
        let start = ONE_PIXEL_JPEG.len() - 6;
        let (header, data) = ONE_PIXEL_JPEG.split_at(start);
        let samples = &data[..4];
        for end in [&[][..], &EOI, &[0xff, 0xd0], &[0xff, 0xd7]] {
            let data = [samples, end].concat();
            let jpeg = assemble_split_jpeg(header, &data, sof, 1, 1).unwrap();
            assert_eq!(jpeg, ONE_PIXEL_JPEG);
        }
        let jpeg = assemble_split_jpeg(header, data, sof, 0x102, 0x304).unwrap();
        assert_eq!(jpeg[sof + 5..sof + 9], [3, 4, 1, 2]);
        for (sof, width) in [(sof, 0), (sof + 1, 1), (start - 1, 1), (usize::MAX, 1)] {
            assert!(assemble_split_jpeg(header, data, sof, width, 1).is_err());
        }
    }
}
