use std::io::{BufRead, BufReader, Cursor, Seek, SeekFrom};
#[cfg(all(test, feature = "native-jpeg"))]
use std::os::raw::{c_char, c_int, c_uchar, c_uint, c_ulong};
use std::path::Path;

use crate::error::{OpenSlideError, Result};
use crate::pixel::{GrayImage, RgbaImage};
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::{DecoderOptions, JpegScale};
use zune_jpeg::{JpegDecoder, ScanlineReadStatus};

use super::jpeg_stream::{assemble_split_jpeg, prepare_jpeg, SampleColorSpace};

/// What to do with a damaged image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Damage {
    /// Fail. OpenSlide turns all warnings of libjpeg into errors.
    Reject,
    /// Decode what is possible. OpenSlide reads some images through libtiff,
    /// which only reports the warnings of libjpeg.
    Accept,
}

impl Damage {
    /// For a tile of a TIFF file with the color space of its photometric tag.
    /// OpenSlide decodes only RGB and YCbCr with libjpeg itself.
    pub(crate) fn in_tiff_tile(color_space: Option<SampleColorSpace>) -> Self {
        match color_space {
            Some(_) => Self::Reject,
            None => Self::Accept,
        }
    }
}

/// Options for RGB output.
fn rgb_options(damage: Damage) -> DecoderOptions {
    DecoderOptions::new_fast()
        .set_strict_mode(damage == Damage::Reject)
        .jpeg_set_out_colorspace(ColorSpace::RGB)
}

/// A rectangle to decode, in pixels of the output.
#[derive(Clone, Copy)]
struct Region {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

#[cfg(all(test, feature = "native-jpeg"))]
extern "C" {
    #[cfg(test)]
    fn osr_jpeg_lossless_crop(
        data: *const c_uchar,
        len: usize,
        x: c_uint,
        y: c_uint,
        w: c_uint,
        h: c_uint,
        out: *mut *mut c_uchar,
        out_len: *mut c_ulong,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
    #[cfg(test)]
    fn osr_jpeg_encode_rgb_for_test(
        rgb: *const c_uchar,
        width: c_uint,
        height: c_uint,
        quality: c_uint,
        out: *mut *mut c_uchar,
        out_len: *mut c_ulong,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
    #[cfg(test)]
    fn osr_jpeg_free_buffer(buffer: *mut c_uchar);
}

/// Decode JPEG data into an RGBA image.
///
/// OpenSlide decodes JPEG associated images through libjpeg into opaque RGB.
pub fn decode_jpeg_rgba(data: &[u8]) -> Result<RgbaImage> {
    let (rgb, w, h) = decode_jpeg_rgb_libjpeg(data)?;
    let rgba = rgb_to_rgba(&rgb, w, h);
    RgbaImage::from_rgba(w, h, rgba)
}

/// Read JPEG dimensions from headers without decoding pixel data.
pub fn decode_jpeg_dimensions(data: &[u8]) -> Result<(u32, u32)> {
    let mut decoder = JpegDecoder::new_with_options(Cursor::new(data), rgb_options(Damage::Reject));
    decoder
        .decode_headers()
        .map_err(|e| OpenSlideError::Decode(format!("JPEG dimensions decode failed: {e}")))?;
    let (width, height) = decoder
        .dimensions()
        .ok_or_else(|| OpenSlideError::Decode("No JPEG image dimensions".into()))?;
    Ok((width as u32, height as u32))
}

/// Decode JPEG data, returning raw RGB bytes and dimensions.
/// For 3-component JPEGs only. Does not handle alpha.
pub fn decode_jpeg_rgb(data: &[u8]) -> Result<(Vec<u8>, u32, u32)> {
    decode_jpeg_rgb_with_options(data, rgb_options(Damage::Reject), "JPEG decode failed")
}

pub fn decode_jpeg_rgb_libjpeg(data: &[u8]) -> Result<(Vec<u8>, u32, u32)> {
    decode_jpeg_rgb(data)
}

pub fn decode_jpeg_tiff_ycbcr_rgb_libjpeg(data: &[u8]) -> Result<(Vec<u8>, u32, u32)> {
    decode_jpeg_tiff(data, None, Some(SampleColorSpace::YCbCr), Damage::Reject)
}

/// Decode a JPEG stream of a TIFF file, with the tables and the color space that
/// the tags give.
pub(crate) fn decode_jpeg_tiff(
    data: &[u8],
    tables: Option<&[u8]>,
    color_space: Option<SampleColorSpace>,
    damage: Damage,
) -> Result<(Vec<u8>, u32, u32)> {
    decode_jpeg_rgb_with_options(
        &prepare_jpeg(data, tables, color_space)?,
        rgb_options(damage),
        "TIFF JPEG decode failed",
    )
}

fn decode_jpeg_rgb_with_options(
    data: &[u8],
    options: DecoderOptions,
    context: &str,
) -> Result<(Vec<u8>, u32, u32)> {
    let mut decoder = JpegDecoder::new_with_options(Cursor::new(data), options);
    let pixels = decoder
        .decode()
        .map_err(|e| OpenSlideError::Decode(format!("{context}: {e}")))?;
    let (width, height) = decoder
        .output_dimensions()
        .ok_or_else(|| OpenSlideError::Decode("No JPEG image info".into()))?;
    Ok((pixels, width as u32, height as u32))
}

fn color_space_override(jpeg_color_space: i32) -> Result<Option<SampleColorSpace>> {
    match jpeg_color_space {
        0 => Ok(None),
        1 => Ok(Some(SampleColorSpace::Rgb)),
        2 => Ok(Some(SampleColorSpace::YCbCr)),
        other => Err(OpenSlideError::InvalidArgument(format!(
            "unsupported JPEG color space override {other}"
        ))),
    }
}

pub fn decode_jpeg_rgb_region(
    data: &[u8],
    x: u32,
    y: u32,
    w: u32,
    h: u32,
) -> Result<(Vec<u8>, u32, u32)> {
    if w == 0 || h == 0 {
        return Ok((Vec::new(), w, h));
    }
    let rgb = decode_jpeg_region_with_options(
        data,
        x,
        y,
        w,
        h,
        rgb_options(Damage::Reject),
        "JPEG RGB crop decode failed",
    )?;
    Ok((rgb, w, h))
}

fn decode_jpeg_region_with_options(
    data: &[u8],
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    options: DecoderOptions,
    context: &str,
) -> Result<Vec<u8>> {
    decode_region(Cursor::new(data), Region { x, y, w, h }, options)
        .map_err(|e| OpenSlideError::Decode(format!("{context}: {e}")))
}

/// Decode a rectangle, tightly packed.
///
/// The rows below the rectangle are usually not decoded, so damage in them is not
/// seen.
fn decode_region<R: BufRead + Seek>(
    reader: R,
    region: Region,
    options: DecoderOptions,
) -> std::result::Result<Vec<u8>, String> {
    // libjpeg upsamples up to four MCU rows of 9 samples at a time
    const ROWS: usize = 36;
    const COMPONENTS: usize = 3;
    // Reading by rows stops at missing data, which is to be accepted if not strict.
    let whole = options.jpeg_get_scale().is_some() || !options.strict_mode();
    let mut decoder = JpegDecoder::new_with_options(reader, options);
    decoder.decode_headers().map_err(|e| e.to_string())?;
    let (width, height) = decoder.output_dimensions().ok_or("no image size")?;
    let [x, y, w, h] = [region.x, region.y, region.w, region.h].map(|value| value as usize);
    let inside = |start: usize, size: usize, limit: usize| {
        size > 0 && start.checked_add(size).is_some_and(|end| end <= limit)
    };
    if !inside(x, w, width) || !inside(y, h, height) {
        return Err("region is empty or outside the image".into());
    }
    let stride = width * COMPONENTS;
    let columns = x * COMPONENTS..(x + w) * COMPONENTS;

    if whole || (w, h) == (width, height) {
        let pixels = decoder.decode().map_err(|e| e.to_string())?;
        if (w, h) == (width, height) {
            return Ok(pixels);
        }
        let rows = pixels.chunks_exact(stride).skip(y).take(h);
        return Ok(rows
            .flat_map(|row| &row[columns.clone()])
            .copied()
            .collect());
    }

    let mut rows = decoder.scanline_output();
    rows.start().map_err(|e| e.to_string())?;
    let mut skipped = 0;
    while skipped < y {
        match rows.skip_scanlines(y - skipped) {
            Ok(ScanlineReadStatus::RowsProcessed { rows: 1.. }) => {}
            Ok(_) => return Err("image data is truncated".into()),
            Err(e) => return Err(e.to_string()),
        }
        skipped = rows.output_scanline();
    }
    let mut out = Vec::with_capacity(columns.len() * h);
    let mut buffer = vec![0; stride * ROWS.min(h)];
    while rows.output_scanline() < y + h {
        let wanted = (y + h - rows.output_scanline()).min(ROWS);
        let count = match rows.read_scanlines(&mut buffer[..wanted * stride], stride) {
            Ok(ScanlineReadStatus::RowsProcessed { rows: rows @ 1.. }) => rows,
            Ok(_) => return Err("image data is truncated".into()),
            Err(e) => return Err(e.to_string()),
        };
        for row in buffer.chunks_exact(stride).take(count) {
            out.extend_from_slice(&row[columns.clone()]);
        }
    }
    Ok(out)
}

fn decode_split_jpeg_rgb(
    header: &[u8],
    data: &[u8],
    sof_offset: u64,
    tile_w: u32,
    tile_h: u32,
    scale_denom: u32,
) -> Result<(Vec<u8>, u32, u32)> {
    let width = u16::try_from(tile_w)
        .map_err(|_| OpenSlideError::Decode("JPEG range width does not fit u16".into()))?;
    let height = u16::try_from(tile_h)
        .map_err(|_| OpenSlideError::Decode("JPEG range height does not fit u16".into()))?;
    let sof_offset = usize::try_from(sof_offset)
        .map_err(|_| OpenSlideError::Decode("JPEG SOF offset does not fit usize".into()))?;

    let assembled = assemble_split_jpeg(header, data, sof_offset, width, height)?;
    let options = rgb_options(Damage::Reject).jpeg_set_scale(jpeg_scale_from_denom(scale_denom)?);
    decode_jpeg_rgb_with_options(&assembled, options, "JPEG range RGB decode failed")
}

fn jpeg_scale_from_denom(scale_denom: u32) -> Result<Option<JpegScale>> {
    match scale_denom {
        0 | 1 => Ok(None),
        2 => Ok(Some(JpegScale::Half)),
        4 => Ok(Some(JpegScale::Quarter)),
        8 => Ok(Some(JpegScale::Eighth)),
        other => Err(OpenSlideError::InvalidArgument(format!(
            "unsupported JPEG scale denominator {other}"
        ))),
    }
}

fn jpeg_sample_scale_from_step(sample_step: f64) -> Option<JpegScale> {
    const EPS: f64 = 1e-9;
    if (sample_step - 2.0).abs() < EPS {
        Some(JpegScale::Half)
    } else if (sample_step - 4.0).abs() < EPS {
        Some(JpegScale::Quarter)
    } else if (sample_step - 8.0).abs() < EPS {
        Some(JpegScale::Eighth)
    } else {
        None
    }
}

fn floor_to_i64(value: f64) -> i64 {
    let truncated = value as i64;
    if value < truncated as f64 {
        truncated - 1
    } else {
        truncated
    }
}

fn rgb_region_to_gray(rgb: Vec<u8>, width: u32, height: u32, channel: u32) -> GrayImage {
    let mut data = Vec::with_capacity(width as usize * height as usize);
    for pixel in rgb.as_chunks::<3>().0.iter() {
        data.push(pixel[channel as usize]);
    }
    GrayImage {
        width,
        height,
        data,
    }
}

fn read_file_to_end_from_offset(path: &Path, offset: u64) -> Result<Vec<u8>> {
    let mut file = crate::util::_openslide_fopen(path)?;
    let file_len = u64::try_from(crate::util::_openslide_fsize(&mut file)?).map_err(|_| {
        crate::error::OpenSlideError::Format(format!("Negative file size for {}", path.display()))
    })?;
    let len = file_len.checked_sub(offset).ok_or_else(|| {
        crate::error::OpenSlideError::Format(format!(
            "Decode offset extends outside file: offset={}, file_len={}",
            offset, file_len
        ))
    })?;
    crate::util::read_file_range(path, offset, len)
}

fn decode_jpeg_region_from_seeked_file(
    path: &Path,
    offset: u64,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    options: DecoderOptions,
    context: &str,
) -> Result<Vec<u8>> {
    let mut file = crate::util::_openslide_fopen(path)?;
    file.seek(SeekFrom::Start(offset))?;
    decode_region(BufReader::new(file), Region { x, y, w, h }, options)
        .map_err(|e| OpenSlideError::Decode(format!("{context}: {e}")))
}

pub fn decode_jpeg_bgra_rgb_region(
    data: &[u8],
    x: u32,
    y: u32,
    w: u32,
    h: u32,
) -> Result<(Vec<u8>, u32, u32)> {
    decode_jpeg_bgra_rgb_region_with_color_space(data, x, y, w, h, 0)
}

pub fn decode_jpeg_bgra_rgb_region_with_color_space(
    data: &[u8],
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    jpeg_color_space: i32,
) -> Result<(Vec<u8>, u32, u32)> {
    if w == 0 || h == 0 {
        return Ok((Vec::new(), w, h));
    }

    decode_jpeg_tiff_bgra_rgb_region(data, None, x, y, w, h, jpeg_color_space)
}

pub fn decode_jpeg_tiff_bgra_rgb_region(
    data: &[u8],
    tables: Option<&[u8]>,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    jpeg_color_space: i32,
) -> Result<(Vec<u8>, u32, u32)> {
    if w == 0 || h == 0 {
        return Ok((Vec::new(), w, h));
    }

    let color_space = color_space_override(jpeg_color_space)?;
    let damage = Damage::in_tiff_tile(color_space);
    let rgb = decode_jpeg_region_with_options(
        &prepare_jpeg(data, tables, color_space)?,
        x,
        y,
        w,
        h,
        rgb_options(damage),
        "TIFF JPEG crop decode failed",
    )?;
    Ok((rgb, w, h))
}

#[allow(clippy::too_many_arguments)]
pub fn decode_jpeg_file_range_rgb(
    path: &Path,
    header_start: u64,
    sof_position: u64,
    header_stop: u64,
    data_start: u64,
    data_stop: u64,
    tile_w: u32,
    tile_h: u32,
    scale_denom: u32,
) -> Result<(Vec<u8>, u32, u32)> {
    if header_start > header_stop || header_stop > data_start || data_start > data_stop {
        return Err(OpenSlideError::Decode("invalid JPEG range offsets".into()));
    }
    let header = crate::util::read_file_range(path, header_start, header_stop - header_start)?;
    let data = crate::util::read_file_range(path, data_start, data_stop - data_start)?;
    decode_split_jpeg_rgb(
        &header,
        &data,
        sof_position
            .checked_sub(header_start)
            .ok_or_else(|| OpenSlideError::Decode("JPEG SOF is outside header range".into()))?,
        tile_w,
        tile_h,
        scale_denom,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_jpeg_open_file_range_rgb(
    file: &crate::util::OpenSlideFile,
    file_len: u64,
    header_start: u64,
    sof_position: u64,
    header_stop: u64,
    data_start: u64,
    data_stop: u64,
    tile_w: u32,
    tile_h: u32,
    scale_denom: u32,
) -> Result<(Vec<u8>, u32, u32)> {
    if header_start > header_stop || header_stop > data_start || data_start > data_stop {
        return Err(OpenSlideError::Decode("invalid JPEG range offsets".into()));
    }
    let header_len = header_stop - header_start;
    let data_len = data_stop - data_start;
    let header =
        crate::util::read_file_range_from_open_file(file, file_len, header_start, header_len)?;
    let data = crate::util::read_file_range_from_open_file(file, file_len, data_start, data_len)?;

    let sof_offset = sof_position
        .checked_sub(header_start)
        .ok_or_else(|| OpenSlideError::Decode("JPEG SOF is outside header range".into()))?;
    if sof_offset >= header_len {
        return Err(OpenSlideError::Decode(
            "JPEG SOF is outside header range".into(),
        ));
    }
    decode_split_jpeg_rgb(&header, &data, sof_offset, tile_w, tile_h, scale_denom)
}

/// Decode JPEG data and extract a single RGB channel as a grayscale image.
///
/// `channel`: 0=R, 1=G, 2=B.
pub fn decode_jpeg_channel(data: &[u8], channel: u32) -> Result<crate::pixel::GrayImage> {
    if channel > 2 {
        return Err(OpenSlideError::InvalidArgument(format!(
            "Channel {} out of range (0-2)",
            channel
        )));
    }
    let (rgb, width, height) = decode_jpeg_rgb(data)?;
    let pixel_count = width as usize * height as usize;
    let mut gray = Vec::with_capacity(pixel_count);
    for pixel in rgb.as_chunks::<3>().0.iter() {
        gray.push(pixel[channel as usize]);
    }
    Ok(crate::pixel::GrayImage {
        width,
        height,
        data: gray,
    })
}

/// Decode a rectangular crop from a JPEG into one RGB channel.
///
/// This uses libjpeg's scanline/crop API so very large Hamamatsu JPEG strips
/// can be read without allocating a full decoded image.
pub fn decode_jpeg_channel_region(
    data: &[u8],
    channel: u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
) -> Result<GrayImage> {
    if channel > 2 {
        return Err(OpenSlideError::InvalidArgument(format!(
            "Channel {} out of range (0-2)",
            channel
        )));
    }
    if w == 0 || h == 0 {
        return Ok(GrayImage::new(w, h));
    }
    let rgb = decode_jpeg_region_with_options(
        data,
        x,
        y,
        w,
        h,
        rgb_options(Damage::Reject),
        "JPEG crop decode failed",
    )?;
    Ok(rgb_region_to_gray(rgb, w, h, channel))
}

pub fn decode_jpeg_channel_region_from_file(
    path: &Path,
    offset: u64,
    channel: u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
) -> Result<GrayImage> {
    if channel > 2 {
        return Err(OpenSlideError::InvalidArgument(format!(
            "Channel {} out of range (0-2)",
            channel
        )));
    }
    if w == 0 || h == 0 {
        return Ok(GrayImage::new(w, h));
    }
    let data = read_file_to_end_from_offset(path, offset)?;
    decode_jpeg_channel_region(&data, channel, x, y, w, h)
}

pub fn decode_jpeg_rgb_region_from_file(
    path: &Path,
    offset: u64,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
) -> Result<(Vec<u8>, u32, u32)> {
    if w == 0 || h == 0 {
        return Ok((Vec::new(), w, h));
    }
    let rgb = decode_jpeg_region_from_seeked_file(
        path,
        offset,
        x,
        y,
        w,
        h,
        rgb_options(Damage::Reject),
        "JPEG file RGB crop decode failed",
    )?;
    Ok((rgb, w, h))
}

pub fn decode_jpeg_sampled_rgb_region_from_file(
    path: &Path,
    offset: u64,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    sample_x0: f64,
    sample_y0: f64,
    sample_step: f64,
    out_w: u32,
    out_h: u32,
    use_libjpeg_scale: bool,
) -> Result<(Vec<u8>, u32, u32)> {
    let mut rgb = vec![0; out_w as usize * out_h as usize * 3];
    if w == 0 || h == 0 || out_w == 0 || out_h == 0 {
        return Ok((rgb, out_w, out_h));
    }
    if sample_step <= 0.0 {
        return Err(OpenSlideError::InvalidArgument(
            "invalid JPEG sampled RGB step".into(),
        ));
    }

    if use_libjpeg_scale {
        if let Some(scale) = jpeg_sample_scale_from_step(sample_step) {
            let src_x0 = i64::from(x) + floor_to_i64(sample_x0);
            let src_y0 = i64::from(y) + floor_to_i64(sample_y0);
            if src_x0 >= 0 && src_y0 >= 0 {
                let denom = scale.denominator();
                let scaled_x0 = usize::try_from(src_x0)
                    .ok()
                    .and_then(|v| v.checked_div(denom))
                    .ok_or_else(|| {
                        OpenSlideError::Decode("JPEG sampled RGB scaled x overflows".into())
                    })?;
                let scaled_y0 = usize::try_from(src_y0)
                    .ok()
                    .and_then(|v| v.checked_div(denom))
                    .ok_or_else(|| {
                        OpenSlideError::Decode("JPEG sampled RGB scaled y overflows".into())
                    })?;
                let options = rgb_options(Damage::Reject).jpeg_set_scale(scale);
                if let Ok(sampled) = decode_jpeg_region_from_seeked_file(
                    path,
                    offset,
                    scaled_x0 as u32,
                    scaled_y0 as u32,
                    out_w,
                    out_h,
                    options,
                    "JPEG scaled sampled RGB decode failed",
                ) {
                    return Ok((sampled, out_w, out_h));
                }
            }
        }
    }

    let crop = decode_jpeg_region_from_seeked_file(
        path,
        offset,
        x,
        y,
        w,
        h,
        rgb_options(Damage::Reject),
        "JPEG sampled RGB crop decode failed",
    )?;
    let crop_w = w;
    let crop_h = h;
    for out_y in 0..out_h {
        let src_y = floor_to_i64(sample_y0 + f64::from(out_y) * sample_step)
            .clamp(0, i64::from(crop_h.saturating_sub(1))) as usize;
        for out_x in 0..out_w {
            let src_x = floor_to_i64(sample_x0 + f64::from(out_x) * sample_step)
                .clamp(0, i64::from(crop_w.saturating_sub(1))) as usize;
            let src = (src_y * crop_w as usize + src_x) * 3;
            let dst = (out_y as usize * out_w as usize + out_x as usize) * 3;
            rgb[dst..dst + 3].copy_from_slice(&crop[src..src + 3]);
        }
    }
    Ok((rgb, out_w, out_h))
}

/// Produce a standalone JPEG crop using libjpeg's coefficient-domain
/// transcoding path for optional oracle tests.
#[cfg(test)]
#[cfg(feature = "native-jpeg")]
fn lossless_crop_jpeg_native(data: &[u8], x: u32, y: u32, w: u32, h: u32) -> Result<Vec<u8>> {
    let mut out = std::ptr::null_mut();
    let mut out_len = 0 as c_ulong;
    let mut err = vec![0i8; 512];
    let ok = unsafe {
        osr_jpeg_lossless_crop(
            data.as_ptr(),
            data.len(),
            x,
            y,
            w,
            h,
            &mut out,
            &mut out_len,
            err.as_mut_ptr(),
            err.len(),
        )
    };
    if ok == 0 {
        return Err(OpenSlideError::Decode(format!(
            "JPEG lossless crop failed: {}",
            jpeg_crop_error_message(&err)
        )));
    }
    if out.is_null() {
        return Err(OpenSlideError::Decode(
            "JPEG lossless crop returned a null buffer".into(),
        ));
    }
    let bytes = unsafe { std::slice::from_raw_parts(out, out_len as usize).to_vec() };
    unsafe {
        osr_jpeg_free_buffer(out);
    }
    Ok(bytes)
}

#[cfg(test)]
#[cfg(feature = "native-jpeg")]
fn encode_test_jpeg_rgb(rgb: &[u8], width: u32, height: u32, quality: u32) -> Result<Vec<u8>> {
    if rgb.len() != width as usize * height as usize * 3 {
        return Err(OpenSlideError::InvalidArgument(
            "test JPEG RGB buffer has the wrong length".into(),
        ));
    }

    let mut out = std::ptr::null_mut();
    let mut out_len = 0 as c_ulong;
    let mut err = vec![0i8; 512];
    let ok = unsafe {
        osr_jpeg_encode_rgb_for_test(
            rgb.as_ptr(),
            width,
            height,
            quality,
            &mut out,
            &mut out_len,
            err.as_mut_ptr(),
            err.len(),
        )
    };
    if ok == 0 {
        return Err(OpenSlideError::Decode(format!(
            "test JPEG encode failed: {}",
            jpeg_crop_error_message(&err)
        )));
    }
    if out.is_null() {
        return Err(OpenSlideError::Decode(
            "test JPEG encode returned a null buffer".into(),
        ));
    }
    let bytes = unsafe { std::slice::from_raw_parts(out, out_len as usize).to_vec() };
    unsafe {
        osr_jpeg_free_buffer(out);
    }
    Ok(bytes)
}

#[cfg(test)]
#[cfg(feature = "native-jpeg")]
fn jpeg_crop_error_message(err: &[i8]) -> String {
    let nul = err.iter().position(|&byte| byte == 0).unwrap_or(err.len());
    let bytes = err[..nul]
        .iter()
        .map(|&byte| byte as u8)
        .collect::<Vec<_>>();
    let message = String::from_utf8_lossy(&bytes).into_owned();
    if message.is_empty() {
        "unknown libjpeg error".into()
    } else {
        message
    }
}

/// Convert RGB pixel data to RGBA by inserting alpha=0xFF after every 3 bytes.
pub fn rgb_to_rgba(rgb: &[u8], width: u32, height: u32) -> Vec<u8> {
    let pixel_count = width as usize * height as usize;
    let mut rgba = Vec::with_capacity(pixel_count * 4);
    for pixel in rgb.as_chunks::<3>().0.iter() {
        rgba.push(pixel[0]); // R
        rgba.push(pixel[1]); // G
        rgba.push(pixel[2]); // B
        rgba.push(0xFF); // A
    }
    rgba
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::decode::jpeg_crop::lossless_crop_jpeg;
    use crate::decode::jpeg_crop::tests::synthetic_jpeg;
    use std::fs;

    // Minimal 1x1 RGB JPEG (3-component, same as used in the C code for testing)
    pub(crate) const ONE_PIXEL_JPEG: &[u8] = &[
        0xff, 0xd8, 0xff, 0xdb, 0x00, 0x43, 0x00, 0x08, 0x06, 0x06, 0x07, 0x06, 0x05, 0x08, 0x07,
        0x07, 0x07, 0x09, 0x09, 0x08, 0x0a, 0x0c, 0x14, 0x0d, 0x0c, 0x0b, 0x0b, 0x0c, 0x19, 0x12,
        0x13, 0x0f, 0x14, 0x1d, 0x1a, 0x1f, 0x1e, 0x1d, 0x1a, 0x1c, 0x1c, 0x20, 0x24, 0x2e, 0x27,
        0x20, 0x22, 0x2c, 0x23, 0x1c, 0x1c, 0x28, 0x37, 0x29, 0x2c, 0x30, 0x31, 0x34, 0x34, 0x34,
        0x1f, 0x27, 0x39, 0x3d, 0x38, 0x32, 0x3c, 0x2e, 0x33, 0x34, 0x32, 0xff, 0xc0, 0x00, 0x11,
        0x08, 0x00, 0x01, 0x00, 0x01, 0x03, 0x52, 0x11, 0x00, 0x47, 0x11, 0x00, 0x42, 0x11, 0x00,
        0xff, 0xc4, 0x00, 0x14, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x07, 0xff, 0xc4, 0x00, 0x14, 0x10, 0x01, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff,
        0xda, 0x00, 0x0c, 0x03, 0x52, 0x00, 0x47, 0x00, 0x42, 0x00, 0x00, 0x3f, 0x00, 0x7f, 0x3f,
        0x9f, 0xdf, 0xff, 0xd9,
    ];

    #[test]
    fn test_decode_jpeg_rgba_dimensions() {
        let img = decode_jpeg_rgba(ONE_PIXEL_JPEG).unwrap();
        assert_eq!(img.width, 1);
        assert_eq!(img.height, 1);
        assert_eq!(img.data.len(), 4);
        assert_eq!(decode_jpeg_dimensions(ONE_PIXEL_JPEG).unwrap(), (1, 1));
    }

    #[test]
    fn test_decode_3component_jpeg_alpha_is_opaque() {
        // A 3-component JPEG has no alpha data, so it defaults to 0xFF
        let img = decode_jpeg_rgba(ONE_PIXEL_JPEG).unwrap();
        assert_eq!(img.data[3], 0xFF);
    }

    #[test]
    fn test_rgb_to_rgba() {
        let rgb = vec![255, 0, 0, 0, 255, 0]; // 2 pixels: red, green
        let rgba = rgb_to_rgba(&rgb, 2, 1);
        assert_eq!(rgba, vec![255, 0, 0, 255, 0, 255, 0, 255]);
    }

    #[test]
    fn test_decode_jpeg_rgb() {
        let (rgb, w, h) = decode_jpeg_rgb(ONE_PIXEL_JPEG).unwrap();
        assert_eq!(w, 1);
        assert_eq!(h, 1);
        assert_eq!(rgb.len(), 3);
    }

    const SAMPLED: [&[(u8, u8)]; 4] = [
        &[(1, 1)],
        &[(1, 1), (1, 1), (1, 1)],
        &[(2, 1), (1, 1), (1, 1)],
        &[(2, 2), (1, 1), (1, 1)],
    ];

    fn crop_rgb(rgb: &[u8], width: u32, [x, y, w, h]: [u32; 4]) -> Vec<u8> {
        (y..y + h)
            .flat_map(|row| {
                let start = (row * width + x) as usize * 3;
                &rgb[start..start + w as usize * 3]
            })
            .copied()
            .collect()
    }

    #[test]
    fn region_matches_the_whole_image() {
        for sampling in SAMPLED {
            let jpeg = synthetic_jpeg(77, 69, sampling);
            let (full, width, _) = decode_jpeg_rgb(&jpeg).unwrap();
            for damage in [Damage::Reject, Damage::Accept] {
                for [x, y, w, h] in [
                    [0, 0, 77, 69],
                    [0, 0, 1, 1],
                    [76, 68, 1, 1],
                    [0, 5, 77, 60],
                    [13, 17, 40, 45],
                ] {
                    let region = Region { x, y, w, h };
                    let rgb = decode_region(Cursor::new(&jpeg), region, rgb_options(damage));
                    assert!(
                        rgb.unwrap() == crop_rgb(&full, width, [x, y, w, h]),
                        "{sampling:?} {x},{y} {w}x{h}"
                    );
                }
            }
            for [x, y, w, h] in [[77, 0, 1, 1], [0, 1, 1, 69], [u32::MAX, 0, 2, 1]] {
                assert!(decode_jpeg_rgb_region(&jpeg, x, y, w, h).is_err());
            }
        }
    }

    #[test]
    fn region_of_a_smaller_image_is_inside_its_rounded_up_size() {
        let jpeg = synthetic_jpeg(77, 69, &[(2, 2), (1, 1), (1, 1)]);
        for denominator in [2, 4, 8] {
            let scale = jpeg_scale_from_denom(denominator).unwrap();
            let options = || rgb_options(Damage::Reject).jpeg_set_scale(scale);
            let (full, width, height) =
                decode_jpeg_rgb_with_options(&jpeg, options(), "test").unwrap();
            assert_eq!(width, 77u32.div_ceil(denominator));
            assert_eq!(height, 69u32.div_ceil(denominator));
            let decode =
                |x, y, w, h| decode_region(Cursor::new(&jpeg), Region { x, y, w, h }, options());
            let (w, h) = (width - 3, height - 2);
            assert!(decode(3, 2, w, h).unwrap() == crop_rgb(&full, width, [3, 2, w, h]));
            assert!(decode(3, 2, w + 1, h).is_err());
        }
    }

    /// OpenSlide fails on a warning of libjpeg, but libtiff does not.
    #[test]
    fn truncated_data_is_accepted_only_like_libtiff() {
        let jpeg = synthetic_jpeg(64, 64, &[(1, 1), (1, 1), (1, 1)]);
        let (full, ..) = decode_jpeg_rgb(&jpeg).unwrap();
        let jpeg = &jpeg[..jpeg.len() * 3 / 4];
        assert!(decode_jpeg_rgb(jpeg).is_err());
        assert!(decode_jpeg_rgb_region(jpeg, 0, 0, 60, 64).is_err());
        assert!(decode_jpeg_tiff_bgra_rgb_region(jpeg, None, 0, 0, 60, 64, 2).is_err());
        let (rgb, ..) = decode_jpeg_tiff_bgra_rgb_region(jpeg, None, 0, 0, 64, 64, 0).unwrap();
        assert_eq!(rgb.len(), full.len());
        assert!(rgb[..64 * 3 * 16] == full[..64 * 3 * 16]);
    }

    #[test]
    fn open_file_range_decode_matches_path_range_decode() {
        let path = std::env::temp_dir().join(format!(
            "openslide-rs-jpeg-range-{}-{}.jpg",
            std::process::id(),
            "one-pixel"
        ));
        fs::write(&path, ONE_PIXEL_JPEG).unwrap();
        let (sof_position, header_stop) = jpeg_range_positions(ONE_PIXEL_JPEG);
        let file_len = ONE_PIXEL_JPEG.len() as u64;
        let path_decoded = decode_jpeg_file_range_rgb(
            &path,
            0,
            sof_position,
            header_stop,
            header_stop,
            file_len,
            1,
            1,
            1,
        )
        .unwrap();
        let file = crate::util::_openslide_fopen(&path).unwrap();
        let open_file_decoded = decode_jpeg_open_file_range_rgb(
            &file,
            file_len,
            0,
            sof_position,
            header_stop,
            header_stop,
            file_len,
            1,
            1,
            1,
        )
        .unwrap();
        assert_eq!(open_file_decoded, path_decoded);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn sampled_file_region_uses_scaled_zune_decode() {
        let path = std::env::temp_dir().join(format!(
            "openslide-rs-jpeg-sampled-{}-{}.jpg",
            std::process::id(),
            "one-pixel"
        ));
        fs::write(&path, ONE_PIXEL_JPEG).unwrap();

        let (sampled, sampled_w, sampled_h) = decode_jpeg_sampled_rgb_region_from_file(
            &path, 0, 0, 0, 1, 1, 0.0, 0.0, 2.0, 1, 1, true,
        )
        .unwrap();
        let (full, full_w, full_h) = decode_jpeg_rgb_libjpeg(ONE_PIXEL_JPEG).unwrap();

        assert_eq!((sampled_w, sampled_h), (1, 1));
        assert_eq!((full_w, full_h), (1, 1));
        assert_eq!(sampled, full);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn test_decode_invalid_data() {
        let result = decode_jpeg_rgba(&[0x00, 0x01, 0x02]);
        assert!(result.is_err());
    }

    #[test]
    fn test_decode_jpeg_dimensions_rejects_invalid_data() {
        let err = decode_jpeg_dimensions(&[0x00, 0x01, 0x02]).unwrap_err();
        assert!(format!("{err}").contains("JPEG dimensions decode failed"));
    }

    #[cfg(feature = "native-jpeg")]
    #[test]
    fn native_lossless_crop_jpeg_transcodes_full_image() {
        let cropped = lossless_crop_jpeg_native(ONE_PIXEL_JPEG, 0, 0, 1, 1).unwrap();
        assert_eq!(decode_jpeg_dimensions(&cropped).unwrap(), (1, 1));
        let (src, src_w, src_h) = decode_jpeg_rgb_libjpeg(ONE_PIXEL_JPEG).unwrap();
        let (dst, dst_w, dst_h) = decode_jpeg_rgb_libjpeg(&cropped).unwrap();
        assert_eq!((dst_w, dst_h), (src_w, src_h));
        assert_eq!(dst, src);
    }

    #[test]
    fn lossless_crop_jpeg_transcodes_full_image() {
        let cropped = lossless_crop_jpeg(ONE_PIXEL_JPEG, 0, 0, 1, 1).unwrap();
        assert_eq!(decode_jpeg_dimensions(&cropped).unwrap(), (1, 1));
        let (src, src_w, src_h) = decode_jpeg_rgb_libjpeg(ONE_PIXEL_JPEG).unwrap();
        let (dst, dst_w, dst_h) = decode_jpeg_rgb_libjpeg(&cropped).unwrap();
        assert_eq!((dst_w, dst_h), (src_w, src_h));
        assert_eq!(dst, src);
    }

    #[cfg(feature = "native-jpeg")]
    #[test]
    fn lossless_crop_jpeg_extracts_mcu_aligned_region() {
        let (jpeg, _) = generated_multimcu_jpeg();
        let native = lossless_crop_jpeg_native(&jpeg, 16, 0, 16, 16).unwrap();
        let (native, ..) = decode_jpeg_rgb_libjpeg(&native).unwrap();
        let cropped = lossless_crop_jpeg(&jpeg, 16, 0, 16, 16).unwrap();
        let (cropped, width, height) = decode_jpeg_rgb_libjpeg(&cropped).unwrap();
        assert_eq!((width, height), (16, 16));
        assert_eq!(cropped, native);

        // The chroma at the edges is enlarged without the samples outside.
        let (full, full_w, _) = decode_jpeg_rgb_libjpeg(&jpeg).unwrap();
        let inner = crop_rgb(&cropped, width, [1, 0, 14, 16]);
        assert_eq!(inner, crop_rgb(&full, full_w, [17, 0, 14, 16]));
    }

    #[cfg(feature = "native-jpeg")]
    #[test]
    fn lossless_crop_jpeg_rejects_non_mcu_aligned_origin() {
        let (jpeg, _) = generated_multimcu_jpeg();
        let err = lossless_crop_jpeg(&jpeg, 1, 0, 16, 16).unwrap_err();
        assert!(format!("{err}").contains("MCU-aligned"));
    }

    #[test]
    fn tiff_jpeg_tables_decode_embedded_jpeg_without_native_feature() {
        let (tables, tile) = split_jpeg_tables_for_test(ONE_PIXEL_JPEG);
        let expected = decode_jpeg_rgb_libjpeg(ONE_PIXEL_JPEG).unwrap();
        let actual = decode_jpeg_tiff_bgra_rgb_region(&tile, Some(&tables), 0, 0, 1, 1, 0).unwrap();

        assert_eq!(actual, expected);
    }

    #[cfg(feature = "native-jpeg")]
    #[test]
    fn tiff_jpeg_tables_region_decode_matches_regular_jpeg_crop() {
        let (jpeg, _) = generated_multimcu_jpeg();
        let (tables, tile) = split_jpeg_tables_for_test(&jpeg);
        let (full, full_w, _) = decode_jpeg_rgb_libjpeg(&jpeg).unwrap();
        let expected = crop_rgb(&full, full_w, [3, 2, 11, 7]);

        let (actual, actual_w, actual_h) =
            decode_jpeg_tiff_bgra_rgb_region(&tile, Some(&tables), 3, 2, 11, 7, 0).unwrap();

        assert_eq!((actual_w, actual_h), (11, 7));
        assert_eq!(actual, expected);
    }

    #[cfg(feature = "native-jpeg")]
    #[test]
    fn tiff_jpeg_tables_region_decode_preserves_input_colorspace_override() {
        let (jpeg, _) = generated_multimcu_jpeg();
        let (tables, tile) = split_jpeg_tables_for_test(&jpeg);
        let (full, full_w, _) = decode_jpeg_tiff_ycbcr_rgb_libjpeg(&jpeg).unwrap();
        let expected = crop_rgb(&full, full_w, [4, 1, 9, 6]);

        let (actual, actual_w, actual_h) =
            decode_jpeg_tiff_bgra_rgb_region(&tile, Some(&tables), 4, 1, 9, 6, 2).unwrap();

        assert_eq!((actual_w, actual_h), (9, 6));
        assert_eq!(actual, expected);
    }

    fn jpeg_range_positions(data: &[u8]) -> (u64, u64) {
        let mut pos = 2usize;
        let mut sof_position = None;
        while pos + 4 <= data.len() {
            assert_eq!(data[pos], 0xff);
            while pos < data.len() && data[pos] == 0xff {
                pos += 1;
            }
            let marker_pos = pos - 1;
            let marker = data[pos];
            pos += 1;
            if marker == 0xda {
                let len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
                return (sof_position.unwrap(), (pos + len) as u64);
            }
            let len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
            if marker == 0xc0 {
                sof_position = Some(marker_pos as u64);
            }
            pos += len;
        }
        panic!("test JPEG has no SOF/SOS range");
    }

    fn split_jpeg_tables_for_test(jpeg: &[u8]) -> (Vec<u8>, Vec<u8>) {
        assert!(jpeg.starts_with(&[0xff, 0xd8]));
        let mut tables = vec![0xff, 0xd8];
        let mut tile = vec![0xff, 0xd8];
        let mut pos = 2usize;

        while pos + 4 <= jpeg.len() {
            assert_eq!(jpeg[pos], 0xff);
            while pos < jpeg.len() && jpeg[pos] == 0xff {
                pos += 1;
            }
            let marker_pos = pos - 1;
            let marker = jpeg[pos];
            pos += 1;

            if marker == 0xd9 {
                tile.extend_from_slice(&jpeg[marker_pos..pos]);
                break;
            }

            let len = u16::from_be_bytes([jpeg[pos], jpeg[pos + 1]]) as usize;
            let end = pos + len;
            let segment = &jpeg[marker_pos..end];
            if matches!(marker, 0xdb | 0xc4) {
                tables.extend_from_slice(segment);
            } else {
                tile.extend_from_slice(segment);
            }
            pos = end;

            if marker == 0xda {
                tile.extend_from_slice(&jpeg[pos..]);
                break;
            }
        }

        tables.extend_from_slice(&[0xff, 0xd9]);
        assert!(tables.len() > 4);
        assert!(!has_test_marker(&tile, 0xdb));
        assert!(!has_test_marker(&tile, 0xc4));
        (tables, tile)
    }

    fn has_test_marker(data: &[u8], marker: u8) -> bool {
        data.windows(2)
            .any(|window| window[0] == 0xff && window[1] == marker)
    }

    #[cfg(feature = "native-jpeg")]
    fn generated_multimcu_jpeg() -> (Vec<u8>, Vec<u8>) {
        let width = 32u32;
        let height = 16u32;
        let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
        for y in 0..height {
            for x in 0..width {
                rgb.push((x * 7 + y * 3) as u8);
                rgb.push((x * 5 + 31) as u8);
                rgb.push((y * 11 + 17) as u8);
            }
        }
        let jpeg = encode_test_jpeg_rgb(&rgb, width, height, 90).unwrap();
        (jpeg, rgb)
    }

    #[test]
    fn lossless_crop_jpeg_rejects_out_of_bounds_crop() {
        let err = lossless_crop_jpeg(ONE_PIXEL_JPEG, 1, 0, 1, 1).unwrap_err();
        assert!(format!("{err}").contains("lossless crop"));
    }
}
