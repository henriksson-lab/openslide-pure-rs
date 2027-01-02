use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{self, File, ReadDir};
use std::io::{Read, Seek, SeekFrom};
#[cfg(unix)]
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use crate::error::{OpenSlideError, Result};
use crate::properties;

/// Maximum key-file size from upstream `openslide-util.c`.
pub const KEY_FILE_HARD_MAX_SIZE: usize = 100 << 20;

/// C `whence` values accepted by `_openslide_compute_seek()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenSlideSeekWhence {
    Set,
    Cur,
    End,
}

/// Translated `_openslide_file`, preserving path-aware diagnostics.
pub struct OpenSlideFile {
    file: File,
    path: PathBuf,
}

/// Translated `_openslide_dir`, preserving path-aware diagnostics.
pub struct OpenSlideDir {
    dir: ReadDir,
    path: PathBuf,
}

pub fn _openslide_compute_seek(
    initial: i64,
    length: i64,
    offset: i64,
    whence: OpenSlideSeekWhence,
) -> i64 {
    match whence {
        OpenSlideSeekWhence::Set => offset,
        OpenSlideSeekWhence::Cur => initial.wrapping_add(offset),
        OpenSlideSeekWhence::End => length.wrapping_add(offset),
    }
}

pub fn _openslide_fopen(path: &Path) -> Result<OpenSlideFile> {
    let file = File::open(path).map_err(|err| {
        OpenSlideError::Io(std::io::Error::new(
            err.kind(),
            format!("Couldn't open {}: {err}", path.display()),
        ))
    })?;
    Ok(OpenSlideFile {
        file,
        path: path.to_path_buf(),
    })
}

pub fn _openslide_fclone(file: &OpenSlideFile) -> Result<File> {
    file.file.try_clone().map_err(|err| {
        OpenSlideError::Io(std::io::Error::new(
            err.kind(),
            format!("Couldn't clone file {}: {err}", file.path.display()),
        ))
    })
}

pub fn _openslide_fopen_std(path: &Path) -> Result<File> {
    let file = _openslide_fopen(path)?;
    _openslide_fclone(&file)
}

impl Read for OpenSlideFile {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.file.read(buf).map_err(|err| {
            std::io::Error::new(
                err.kind(),
                format!("I/O error reading file {}: {err}", self.path.display()),
            )
        })
    }
}

impl Seek for OpenSlideFile {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.file.seek(pos).map_err(|err| {
            std::io::Error::new(
                err.kind(),
                format!("Couldn't seek file {}: {err}", self.path.display()),
            )
        })
    }
}

pub fn _openslide_fread(file: &mut OpenSlideFile, buf: &mut [u8]) -> Result<usize> {
    let mut total = 0usize;
    while total < buf.len() {
        let count = file.file.read(&mut buf[total..]).map_err(|err| {
            OpenSlideError::Io(std::io::Error::new(
                err.kind(),
                format!("I/O error reading file {}: {err}", file.path.display()),
            ))
        })?;
        if count == 0 {
            break;
        }
        total += count;
    }
    Ok(total)
}

pub fn _openslide_fread_exact(file: &mut OpenSlideFile, buf: &mut [u8]) -> Result<()> {
    let count = _openslide_fread(file, buf)?;
    if count < buf.len() {
        return Err(OpenSlideError::Format(format!(
            "Short read of file {}: {} < {}",
            file.path.display(),
            count,
            buf.len()
        )));
    }
    Ok(())
}

pub fn _openslide_fseek(
    file: &mut OpenSlideFile,
    offset: i64,
    whence: OpenSlideSeekWhence,
) -> Result<()> {
    let seek_from = match whence {
        OpenSlideSeekWhence::Set => {
            let offset = u64::try_from(offset).map_err(|_| {
                OpenSlideError::InvalidArgument(format!(
                    "Couldn't seek file {}: negative offset {}",
                    file.path.display(),
                    offset
                ))
            })?;
            SeekFrom::Start(offset)
        }
        OpenSlideSeekWhence::Cur => SeekFrom::Current(offset),
        OpenSlideSeekWhence::End => SeekFrom::End(offset),
    };
    file.file.seek(seek_from).map_err(|err| {
        OpenSlideError::Io(std::io::Error::new(
            err.kind(),
            format!("Couldn't seek file {}: {err}", file.path.display()),
        ))
    })?;
    Ok(())
}

pub fn _openslide_ftell(file: &mut OpenSlideFile) -> Result<i64> {
    let offset = file.file.stream_position().map_err(|err| {
        OpenSlideError::Io(std::io::Error::new(
            err.kind(),
            format!("Couldn't get offset of {}: {err}", file.path.display()),
        ))
    })?;
    i64::try_from(offset).map_err(|_| {
        OpenSlideError::Format(format!(
            "Couldn't get offset of {}: offset exceeds int64",
            file.path.display()
        ))
    })
}

pub fn _openslide_fsize(file: &mut OpenSlideFile) -> Result<i64> {
    let orig = _openslide_ftell(file)
        .map_err(|err| OpenSlideError::Format(format!("Couldn't get size: {err}")))?;
    _openslide_fseek(file, 0, OpenSlideSeekWhence::End)
        .map_err(|err| OpenSlideError::Format(format!("Couldn't get size: {err}")))?;
    let size = _openslide_ftell(file)
        .map_err(|err| OpenSlideError::Format(format!("Couldn't get size: {err}")))?;
    _openslide_fseek(file, orig, OpenSlideSeekWhence::Set)
        .map_err(|err| OpenSlideError::Format(format!("Couldn't get size: {err}")))?;
    Ok(size)
}

pub fn _openslide_fexists(path: &Path) -> bool {
    path.exists()
}

pub fn _openslide_dir_open(path: &Path) -> Result<OpenSlideDir> {
    let dir = fs::read_dir(path).map_err(|err| {
        OpenSlideError::Io(std::io::Error::new(
            err.kind(),
            format!("Couldn't open directory {}: {err}", path.display()),
        ))
    })?;
    Ok(OpenSlideDir {
        dir,
        path: path.to_path_buf(),
    })
}

pub fn _openslide_dir_next(dir: &mut OpenSlideDir) -> Result<Option<OsString>> {
    match dir.dir.next() {
        Some(Ok(entry)) => Ok(Some(entry.file_name())),
        Some(Err(err)) => Err(OpenSlideError::Io(std::io::Error::new(
            err.kind(),
            format!("Reading directory {}: {err}", dir.path.display()),
        ))),
        None => Ok(None),
    }
}

pub fn _openslide_read_key_file_data(path: &Path, max_size: i32) -> Result<Vec<u8>> {
    let max_size = if max_size <= 0 {
        KEY_FILE_HARD_MAX_SIZE
    } else {
        usize::try_from(max_size).unwrap_or(KEY_FILE_HARD_MAX_SIZE)
    }
    .min(KEY_FILE_HARD_MAX_SIZE);
    let mut file = _openslide_fopen(path)?;
    let size = _openslide_fsize(&mut file)?;
    if size > max_size as i64 {
        return Err(OpenSlideError::Format(format!(
            "Key file {} too large",
            path.display()
        )));
    }
    let size = usize::try_from(size).map_err(|_| {
        OpenSlideError::Format(format!("Key file {} size exceeds usize", path.display()))
    })?;
    let mut data = vec![0u8; size];
    _openslide_fread_exact(&mut file, &mut data)?;
    if data.starts_with(b"\xef\xbb\xbf") {
        data.drain(..3);
    }
    Ok(data)
}

pub fn _openslide_key_file_load_from_data(
    content: String,
) -> std::result::Result<configparser::ini::Ini, String> {
    let mut ini = configparser::ini::Ini::new_cs();
    ini.set_default_section("");
    ini.read(content)?;
    Ok(ini)
}

pub fn _openslide_inflate_buffer(src: &[u8], dst_len: usize) -> Result<Vec<u8>> {
    // Deflate expands at most 1032 times. Reading stops one byte after `dst_len`.
    let limit = (dst_len as u64).saturating_add(1);
    let mut decoder = flate2::read::ZlibDecoder::new(src).take(limit);
    let mut dst = Vec::with_capacity(dst_len.min(src.len().saturating_mul(1032)));
    decoder
        .read_to_end(&mut dst)
        .map_err(|err| OpenSlideError::Decode(format!("Decompression failure: {err}")))?;
    if dst.len() != dst_len {
        return Err(OpenSlideError::Decode(format!(
            "Short read while decompressing: {}/{dst_len}",
            dst.len()
        )));
    }
    Ok(dst)
}

pub fn _openslide_zstd_decompress_buffer(src: &[u8], dst_len: usize) -> Result<Vec<u8>> {
    use zstd_pure_rs::prelude::{ZSTD_decompress, ZSTD_getErrorName, ZSTD_isError};

    check_zstd_size(src.len(), dst_len)?;
    let mut dst = vec![0u8; dst_len];
    let rc = ZSTD_decompress(&mut dst, src);
    if ZSTD_isError(rc) {
        return Err(OpenSlideError::Decode(format!(
            "zstd decompression error: {}",
            ZSTD_getErrorName(rc)
        )));
    }
    if rc != dst_len {
        return Err(OpenSlideError::Decode(format!(
            "Short read while decompressing: {rc}/{dst_len}"
        )));
    }
    Ok(dst)
}

/// A zstd block has at least 4 bytes and decodes to at most 128 KiB, so a larger
/// size from a file is wrong. Checked before memory is allocated for it.
pub(crate) fn check_zstd_size(src_len: usize, dst_len: usize) -> Result<()> {
    const MAX_RATIO: usize = 128 * 1024 / 4;
    if dst_len.div_ceil(MAX_RATIO) > src_len {
        return Err(OpenSlideError::Decode(format!(
            "zstd data of {src_len} bytes cannot decompress to {dst_len} bytes"
        )));
    }
    Ok(())
}

/// Memory to reserve for PackBits data: two bytes expand to at most 128.
pub(crate) fn packbits_capacity(src_len: usize, expected_len: usize) -> usize {
    expected_len.min(src_len.saturating_mul(64))
}

/// Reject TIFF tiles and associated images whose decoded RGB pixels have more than `u32::MAX` bytes.
///
/// A missing tile is allocated from its declared size alone. The limit is above
/// 32767x32767, the largest cairo surface, and thus the largest tile that
/// OpenSlide can draw.
pub(crate) fn check_decoded_size(width: u32, height: u32) -> Result<()> {
    if u64::from(width) * u64::from(height) > u64::from(u32::MAX / 3) {
        return Err(OpenSlideError::Format(format!(
            "TIFF image or tile of {width}x{height} pixels is too large"
        )));
    }
    Ok(())
}

/// `Decoder::read_chunk` that also reads LZW data without an end code.
///
/// libtiff does not need the end code. The tiff crate 0.11 gives an error without
/// it, and sometimes also when it is there, although all samples have been decoded:
/// weezl 0.1 can report `NoProgress` together with the last samples
/// (<https://github.com/image-rs/image-tiff/issues/395>).
///
/// TODO: remove this, `decode_tiff_image` and `decode_lzw_chunk`, and the dependency on
/// weezl, when a tiff release after 0.11.3 is out. Its main branch reads these files.
pub(crate) fn decode_tiff_chunk<R: std::io::Read + std::io::Seek>(
    decoder: &mut tiff::decoder::Decoder<R>,
    chunk_index: u32,
) -> tiff::TiffResult<tiff::decoder::DecodingResult> {
    match decoder.read_chunk(chunk_index) {
        Err(err) if is_unexpected_eof(&err) => decode_lzw_chunk(decoder, chunk_index)?.ok_or(err),
        result => result,
    }
}

/// `Decoder::read_image` that also reads LZW data without an end code.
pub(crate) fn decode_tiff_image<R: std::io::Read + std::io::Seek>(
    decoder: &mut tiff::decoder::Decoder<R>,
) -> tiff::TiffResult<tiff::decoder::DecodingResult> {
    use tiff::decoder::DecodingResult;

    // The tiff crate panics for these, see
    // https://github.com/image-rs/image-tiff/issues/403
    let planar = decoder.find_tag_unsigned::<u16>(tiff::tags::Tag::PlanarConfiguration)?;
    let planar = planar.unwrap_or(1) != 1;
    if planar && decoder.get_chunk_type() == tiff::decoder::ChunkType::Tile {
        return Err(tiff::TiffError::IoError(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "tiled image with separate planes",
        )));
    }

    let err = match decoder.read_image() {
        Err(err) if is_unexpected_eof(&err) => err,
        result => return result,
    };
    let (width, height) = decoder.dimensions()?;
    let (chunk_w, chunk_h) = decoder.chunk_dimensions();
    if planar || check_decoded_size(width, height).is_err() {
        return Err(err);
    }
    let (width, chunk_w, chunk_h) = (width as usize, chunk_w as usize, chunk_h as usize);
    let across = width.div_ceil(chunk_w);
    let count = across * (height as usize).div_ceil(chunk_h);
    let mut image: Option<(Vec<u8>, usize)> = None;
    for index in 0..count {
        // The chunks before the one that failed can have an end code
        let Some(DecodingResult::U8(chunk)) = decode_lzw_chunk(decoder, index as u32)? else {
            return Err(err);
        };
        let (w, h) = decoder.chunk_data_dimensions(index as u32);
        let samples = chunk.len() / (w as usize * h as usize);
        let (data, image_samples) =
            image.get_or_insert_with(|| (vec![0; width * height as usize * samples], samples));
        if samples != *image_samples {
            return Err(err);
        }
        let (x, y) = (index % across * chunk_w, index / across * chunk_h);
        let row_len = w as usize * samples;
        for (row, src) in chunk.chunks_exact(row_len).enumerate() {
            let start = ((y + row) * width + x) * samples;
            data[start..start + row_len].copy_from_slice(src);
        }
    }
    image.map(|(data, _)| DecodingResult::U8(data)).ok_or(err)
}

fn is_unexpected_eof(err: &tiff::TiffError) -> bool {
    matches!(err, tiff::TiffError::IoError(err) if err.kind() == std::io::ErrorKind::UnexpectedEof)
}

/// Decode an LZW compressed strip or tile, cropped to the image.
///
/// Returns `None` if it is of another kind, or if it ends before all samples.
fn decode_lzw_chunk<R: std::io::Read + std::io::Seek>(
    decoder: &mut tiff::decoder::Decoder<R>,
    chunk_index: u32,
) -> tiff::TiffResult<Option<tiff::decoder::DecodingResult>> {
    use std::io::{Read, SeekFrom};
    use tiff::decoder::{ChunkType, DecodingResult};
    use tiff::tags::{ByteOrder, Tag};
    use tiff::ColorType;

    const COMPRESSION_LZW: u16 = 5;
    let mut tag = |tag, default: u16| {
        let value = decoder.find_tag_unsigned::<u16>(tag)?;
        tiff::TiffResult::Ok(value.unwrap_or(default))
    };
    let compression = tag(Tag::Compression, 1)?;
    let photometric = tag(Tag::PhotometricInterpretation, 0)?;
    let predictor = tag(Tag::Predictor, 1)?;
    let file_samples = tag(Tag::SamplesPerPixel, 1)?;
    let planar = tag(Tag::PlanarConfiguration, 1)?;
    let sample_format = decoder.find_tag_unsigned_vec::<u16>(Tag::SampleFormat)?;
    if compression != COMPRESSION_LZW
        || !matches!(photometric, 1 | 2 | 6)
        || !matches!(predictor, 1 | 2)
        || sample_format.is_some_and(|formats| formats.iter().any(|&format| format != 1))
    {
        return Ok(None);
    }
    let (color_samples, bits) = match decoder.colortype()? {
        ColorType::Gray(bits) => (1, bits),
        ColorType::RGB(bits) | ColorType::YCbCr(bits) => (3, bits),
        ColorType::RGBA(bits) => (4, bits),
        _ => return Ok(None),
    };
    let samples = match planar {
        1 if usize::from(file_samples) == color_samples => color_samples,
        2 => 1,
        _ => return Ok(None),
    };
    let sample_size = match bits {
        8 => 1,
        16 => 2,
        _ => return Ok(None),
    };

    let (chunk_w, chunk_h) = decoder.chunk_dimensions();
    let (data_w, data_h) = decoder.chunk_data_dimensions(chunk_index);
    let (offsets, byte_counts) = match decoder.get_chunk_type() {
        ChunkType::Strip => (Tag::StripOffsets, Tag::StripByteCounts),
        ChunkType::Tile => (Tag::TileOffsets, Tag::TileByteCounts),
    };
    let offsets = decoder.get_tag_u64_vec(offsets)?;
    let byte_counts = decoder.get_tag_u64_vec(byte_counts)?;
    let index = chunk_index as usize;
    let (Some(&offset), Some(&byte_count)) = (offsets.get(index), byte_counts.get(index)) else {
        return Ok(None);
    };
    if data_w == 0 || data_h == 0 || check_decoded_size(chunk_w, chunk_h).is_err() {
        return Ok(None);
    }
    let big_endian = decoder.byte_order() == ByteOrder::BigEndian;
    let mut encoded = Vec::new();
    let reader = decoder.inner();
    reader.seek(SeekFrom::Start(offset))?;
    reader.take(byte_count).read_to_end(&mut encoded)?;

    // The rows below the image are not needed
    let row_len = chunk_w as usize * samples * sample_size;
    let mut data = vec![0; row_len * data_h as usize];
    if !decode_lzw(&encoded, &mut data) {
        return Ok(None);
    }
    let used = data_w as usize * samples * sample_size;
    let rows = data.chunks_exact(row_len).map(|row| &row[..used]);
    if sample_size == 1 {
        let mut out = Vec::with_capacity(used * data_h as usize);
        for row in rows {
            let start = out.len();
            out.extend_from_slice(row);
            if predictor == 2 {
                for i in start + samples..out.len() {
                    out[i] = out[i].wrapping_add(out[i - samples]);
                }
            }
        }
        return Ok(Some(DecodingResult::U8(out)));
    }
    let mut out: Vec<u16> = Vec::with_capacity(used / 2 * data_h as usize);
    for row in rows {
        let start = out.len();
        out.extend(row.as_chunks::<2>().0.iter().map(|&bytes| {
            if big_endian {
                u16::from_be_bytes(bytes)
            } else {
                u16::from_le_bytes(bytes)
            }
        }));
        if predictor == 2 {
            for i in start + samples..out.len() {
                out[i] = out[i].wrapping_add(out[i - samples]);
            }
        }
    }
    Ok(Some(DecodingResult::U16(out)))
}

/// Fill `out` from TIFF LZW data, with or without an end code. Returns whether
/// there was enough data.
fn decode_lzw(mut input: &[u8], out: &mut [u8]) -> bool {
    let mut decoder = weezl::decode::Configuration::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
        .with_yield_on_full_buffer(true)
        .build();
    let mut filled = 0;
    let mut stalled = false;
    while filled < out.len() {
        let result = decoder.decode_bytes(input, &mut out[filled..]);
        input = &input[result.consumed_in..];
        filled += result.consumed_out;
        match result.status {
            Ok(weezl::LzwStatus::Ok) => stalled = false,
            // weezl 0.1 can report this with output, or once before it goes on
            Ok(weezl::LzwStatus::NoProgress) if result.consumed_out > 0 => stalled = false,
            Ok(weezl::LzwStatus::NoProgress) if !stalled => stalled = true,
            _ => break,
        }
    }
    filled == out.len()
}

/// Read a TIFF tile or strip with the full size of the tile, like libtiff.
///
/// The tiff crate crops tiles at the right and bottom edge to the image, so they
/// are padded with zeros here.
pub(crate) fn read_tiff_chunk<R: std::io::Read + std::io::Seek>(
    decoder: &mut tiff::decoder::Decoder<R>,
    chunk_index: u32,
) -> tiff::TiffResult<tiff::decoder::DecodingResult> {
    use tiff::decoder::{ChunkType, DecodingResult};

    fn pad<T: Copy + Default>(data: &[T], from: (u32, u32), to: (u32, u32)) -> Vec<T> {
        let samples = data.len() / (from.0 as usize * from.1 as usize);
        let mut out = vec![T::default(); to.0 as usize * to.1 as usize * samples];
        for (src, dst) in data
            .chunks_exact(from.0 as usize * samples)
            .zip(out.chunks_exact_mut(to.0 as usize * samples))
        {
            dst[..src.len()].copy_from_slice(src);
        }
        out
    }

    let image = decode_tiff_chunk(decoder, chunk_index)?;
    let from = decoder.chunk_data_dimensions(chunk_index);
    let to = decoder.chunk_dimensions();
    if decoder.get_chunk_type() == ChunkType::Strip || from == to {
        return Ok(image);
    }
    Ok(match image {
        DecodingResult::U8(data) => DecodingResult::U8(pad(&data, from, to)),
        DecodingResult::U16(data) => DecodingResult::U16(pad(&data, from, to)),
        other => other,
    })
}

pub(crate) fn read_file_range(path: &Path, offset: u64, len: u64) -> Result<Vec<u8>> {
    let mut file = _openslide_fopen(path)?;
    let file_len = u64::try_from(_openslide_fsize(&mut file)?).map_err(|_| {
        OpenSlideError::Format(format!("Negative file size for {}", path.display()))
    })?;
    read_file_range_from_open_file(&file, file_len, offset, len)
}

pub(crate) fn read_file_range_from_open_file(
    file: &OpenSlideFile,
    file_len: u64,
    offset: u64,
    len: u64,
) -> Result<Vec<u8>> {
    let len = usize::try_from(len).map_err(|_| {
        OpenSlideError::Format(format!("File range length does not fit memory: len={len}"))
    })?;
    // The length is from the file, so check it before allocating
    check_file_range(file_len, offset, len as u64)?;
    let mut data = vec![0u8; len];
    read_file_range_into_from_open_file(file, file_len, offset, &mut data)?;
    Ok(data)
}

pub(crate) fn check_file_range(file_len: u64, offset: u64, len: u64) -> Result<()> {
    let end = offset.checked_add(len).ok_or_else(|| {
        OpenSlideError::Format(format!(
            "File range overflows: offset={}, len={}",
            offset, len
        ))
    })?;
    if end > file_len {
        return Err(OpenSlideError::Format(format!(
            "File range extends outside file: offset={}, len={}, file_len={}",
            offset, len, file_len
        )));
    }
    Ok(())
}

pub(crate) fn read_file_range_into_from_open_file(
    file: &OpenSlideFile,
    file_len: u64,
    offset: u64,
    data: &mut [u8],
) -> Result<()> {
    let len = u64::try_from(data.len()).map_err(|_| {
        OpenSlideError::Format(format!(
            "File range length does not fit file offset: len={}",
            data.len()
        ))
    })?;
    check_file_range(file_len, offset, len)?;
    #[cfg(unix)]
    {
        file.file.read_exact_at(data, offset).map_err(|err| {
            OpenSlideError::Io(std::io::Error::new(
                err.kind(),
                format!("Short read of file range: {err}"),
            ))
        })?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let seek_offset = i64::try_from(offset).map_err(|_| {
            OpenSlideError::Format(format!(
                "File range offset does not fit OpenSlide seek: offset={offset}"
            ))
        })?;
        let mut file = _openslide_fclone(file)?;
        file.seek(SeekFrom::Start(seek_offset as u64))
            .map_err(|err| {
                OpenSlideError::Io(std::io::Error::new(
                    err.kind(),
                    format!("Couldn't seek file range: {err}"),
                ))
            })?;
        file.read_exact(data).map_err(|err| {
            OpenSlideError::Io(std::io::Error::new(
                err.kind(),
                format!("Short read of file range: {err}"),
            ))
        })?;
        Ok(())
    }
}

pub fn _openslide_parse_int64(value: &str) -> Option<i64> {
    let trimmed = value.trim_start_matches(|ch: char| ch.is_ascii_whitespace());
    if trimmed.is_empty() || trimmed.chars().any(|ch| ch.is_ascii_whitespace()) {
        return None;
    }
    let parsed = trimmed.parse::<i128>().ok()?;
    i64::try_from(parsed).ok()
}

pub fn _openslide_parse_uint64(value: &str, base: u32) -> Option<u64> {
    if base != 0 && !(2..=36).contains(&base) {
        return None;
    }
    let value = value.trim_start_matches(|ch: char| ch.is_ascii_whitespace());
    if value.is_empty() || value.chars().any(|ch| ch.is_ascii_whitespace()) {
        return None;
    }
    let (negative, digits) = match value.as_bytes()[0] {
        b'+' => (false, &value[1..]),
        b'-' => (true, &value[1..]),
        _ => (false, value),
    };
    if digits.is_empty() {
        return None;
    }
    let (base, digits) = strtoull_base_and_digits(digits, base)?;
    let magnitude = u64::from_str_radix(digits, base).ok()?;
    Some(if negative {
        0u64.wrapping_sub(magnitude)
    } else {
        magnitude
    })
}

pub fn _openslide_parse_double(value: &str) -> Option<f64> {
    let canonical = value
        .trim_start_matches(|ch: char| ch.is_ascii_whitespace())
        .replace(',', ".");
    if canonical.is_empty() {
        return None;
    }
    if is_infinity_literal(&canonical) {
        return Some(if canonical.starts_with('-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        });
    }
    if decimal_exponent_is_out_of_f64_range(&canonical) {
        return None;
    }
    match canonical.parse::<f64>() {
        Ok(value) if !value.is_nan() => Some(value),
        _ => None,
    }
}

pub fn _openslide_format_double(value: f64) -> String {
    const PRECISION: usize = 17;

    if value.is_nan() {
        return "nan".to_string();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-inf".to_string()
        } else {
            "inf".to_string()
        };
    }
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0".to_string()
        } else {
            "0".to_string()
        };
    }

    let sign = if value.is_sign_negative() { "-" } else { "" };
    let scientific = format!("{:.*e}", PRECISION - 1, value.abs());
    let (mantissa, exponent) = scientific
        .split_once('e')
        .expect("Rust scientific formatting always contains exponent");
    let exponent: i32 = exponent
        .parse()
        .expect("Rust scientific exponent is always numeric");
    let mut digits: String = mantissa.chars().filter(|ch| *ch != '.').collect();
    while digits.ends_with('0') {
        digits.pop();
    }
    if digits.is_empty() {
        digits.push('0');
    }

    if exponent >= -4 && exponent < PRECISION as i32 {
        let mut out = String::from(sign);
        let digits_before = exponent + 1;
        if digits_before <= 0 {
            out.push_str("0.");
            for _ in 0..(-digits_before) {
                out.push('0');
            }
            out.push_str(&digits);
        } else if digits_before as usize >= digits.len() {
            out.push_str(&digits);
            for _ in digits.len()..digits_before as usize {
                out.push('0');
            }
        } else {
            let split = digits_before as usize;
            out.push_str(&digits[..split]);
            out.push('.');
            out.push_str(&digits[split..]);
        }
        out
    } else {
        let mut out = String::from(sign);
        let mut chars = digits.chars();
        out.push(chars.next().unwrap_or('0'));
        let rest: String = chars.collect();
        if !rest.is_empty() {
            out.push('.');
            out.push_str(&rest);
        }
        out.push('e');
        if exponent >= 0 {
            out.push('+');
        }
        out.push_str(&exponent.to_string());
        out
    }
}

/// If `src` is an int property, canonicalize it and copy it to `dest`.
pub fn _openslide_duplicate_int_prop(props: &mut HashMap<String, String>, src: &str, dest: &str) {
    if props.contains_key(dest) {
        return;
    }
    if let Some(value) = props.get(src).cloned() {
        if let Some(value) = _openslide_parse_int64(&value) {
            props.insert(dest.to_string(), value.to_string());
        }
    }
}

/// If `src` is a double property, canonicalize it and copy it to `dest`.
pub fn _openslide_duplicate_double_prop(
    props: &mut HashMap<String, String>,
    src: &str,
    dest: &str,
) {
    if props.contains_key(dest) {
        return;
    }
    if let Some(value) = props.get(src).cloned() {
        if let Some(value) = _openslide_parse_double(&value) {
            props.insert(dest.to_string(), _openslide_format_double(value));
        }
    }
}

pub fn _openslide_set_background_color_prop(
    props: &mut HashMap<String, String>,
    r: u8,
    g: u8,
    b: u8,
) {
    if props.contains_key(properties::OPENSLIDE_PROPERTY_NAME_BACKGROUND_COLOR) {
        return;
    }
    props.insert(
        properties::OPENSLIDE_PROPERTY_NAME_BACKGROUND_COLOR.to_string(),
        format!("{r:02X}{g:02X}{b:02X}"),
    );
}

pub fn _openslide_set_bounds_props_from_grid_bounds(
    props: &mut HashMap<String, String>,
    bounds: (f64, f64, f64, f64),
) {
    if props.contains_key(properties::OPENSLIDE_PROPERTY_NAME_BOUNDS_X) {
        return;
    }
    let (x, y, w, h) = bounds;
    let floor_x = x.floor();
    let floor_y = y.floor();
    props.insert(
        properties::OPENSLIDE_PROPERTY_NAME_BOUNDS_X.to_string(),
        (floor_x as i64).to_string(),
    );
    props.insert(
        properties::OPENSLIDE_PROPERTY_NAME_BOUNDS_Y.to_string(),
        (floor_y as i64).to_string(),
    );
    props.insert(
        properties::OPENSLIDE_PROPERTY_NAME_BOUNDS_WIDTH.to_string(),
        (((x + w).ceil() - floor_x) as i64).to_string(),
    );
    props.insert(
        properties::OPENSLIDE_PROPERTY_NAME_BOUNDS_HEIGHT.to_string(),
        (((y + h).ceil() - floor_y) as i64).to_string(),
    );
}

pub fn _openslide_clip_tile(
    tiledata: &mut [u32],
    tile_w: i64,
    tile_h: i64,
    clip_w: i64,
    clip_h: i64,
) -> Result<()> {
    if tile_w < 0 || tile_h < 0 {
        return Err(OpenSlideError::InvalidArgument(format!(
            "tile dimensions must be non-negative: {tile_w}x{tile_h}"
        )));
    }
    let tile_w_usize = usize::try_from(tile_w)
        .map_err(|_| OpenSlideError::InvalidArgument(format!("tile width {tile_w} too large")))?;
    let tile_h_usize = usize::try_from(tile_h)
        .map_err(|_| OpenSlideError::InvalidArgument(format!("tile height {tile_h} too large")))?;
    let expected = tile_w_usize.checked_mul(tile_h_usize).ok_or_else(|| {
        OpenSlideError::InvalidArgument(format!("tile dimensions overflow: {tile_w}x{tile_h}"))
    })?;
    if tiledata.len() < expected {
        return Err(OpenSlideError::InvalidArgument(format!(
            "tile buffer has {} pixels, need {expected}",
            tiledata.len()
        )));
    }
    if clip_w >= tile_w && clip_h >= tile_h {
        return Ok(());
    }

    let clear_x_from = clip_w.clamp(0, tile_w) as usize;
    let clear_y_from = clip_h.clamp(0, tile_h) as usize;
    for y in 0..tile_h_usize {
        let row = y * tile_w_usize;
        if clear_x_from < tile_w_usize {
            tiledata[row + clear_x_from..row + tile_w_usize].fill(0);
        }
    }
    for y in clear_y_from..tile_h_usize {
        let row = y * tile_w_usize;
        tiledata[row..row + tile_w_usize].fill(0);
    }
    Ok(())
}

pub(crate) fn decode_xml_entity(token: &str) -> Option<char> {
    match token {
        "quot" => Some('"'),
        "apos" => Some('\''),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "amp" => Some('&'),
        _ => {
            let code = token
                .strip_prefix("#x")
                .or_else(|| token.strip_prefix("#X"))
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| {
                    token
                        .strip_prefix('#')
                        .and_then(|decimal| decimal.parse::<u32>().ok())
                })?;
            char::from_u32(code)
        }
    }
}

pub(crate) fn unescape_xml_entities(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 1..];
        if let Some(end) = after.find(';') {
            let token = &after[..end];
            match decode_xml_entity(token) {
                Some(ch) => out.push(ch),
                None => {
                    out.push('&');
                    out.push_str(token);
                    out.push(';');
                }
            }
            rest = &after[end + 1..];
        } else {
            out.push('&');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn decimal_exponent_is_out_of_f64_range(value: &str) -> bool {
    if is_infinity_literal(value) {
        return false;
    }
    let Some(exp_pos) = value.find(['e', 'E']) else {
        return false;
    };
    let mantissa = &value[..exp_pos];
    if !mantissa
        .bytes()
        .any(|byte| byte.is_ascii_digit() && byte != b'0')
    {
        return false;
    }
    let exponent = &value[exp_pos + 1..];
    let exponent = exponent.strip_prefix('+').unwrap_or(exponent);
    match exponent.parse::<i32>() {
        Ok(exp) => !(-324..=308).contains(&exp),
        Err(_) => false,
    }
}

fn is_infinity_literal(value: &str) -> bool {
    let value = value
        .strip_prefix('+')
        .or_else(|| value.strip_prefix('-'))
        .unwrap_or(value);
    value.eq_ignore_ascii_case("inf") || value.eq_ignore_ascii_case("infinity")
}

fn strtoull_base_and_digits(value: &str, base: u32) -> Option<(u32, &str)> {
    if base == 0 {
        if let Some(rest) = value
            .strip_prefix("0x")
            .or_else(|| value.strip_prefix("0X"))
        {
            if rest.is_empty() {
                return None;
            }
            return Some((16, rest));
        }
        if value.len() > 1 && value.starts_with('0') {
            return Some((8, &value[1..]));
        }
        return Some((10, value));
    }
    if base == 16 {
        if let Some(rest) = value
            .strip_prefix("0x")
            .or_else(|| value.strip_prefix("0X"))
        {
            if rest.is_empty() {
                return None;
            }
            return Some((16, rest));
        }
    }
    Some((base, value))
}

#[cfg(test)]
mod tests {
    use super::*;

    const UPSTREAM_OPENSLIDE_UTIL_HELPERS: &[&str] = &[
        "_openslide_check_cairo_status",
        "_openslide_clip_tile",
        "_openslide_compute_seek",
        "_openslide_debug",
        "_openslide_debug_init",
        "_openslide_duplicate_double_prop",
        "_openslide_duplicate_int_prop",
        "_openslide_format_double",
        "_openslide_inflate_buffer",
        "_openslide_parse_double",
        "_openslide_parse_int64",
        "_openslide_parse_uint64",
        "_openslide_performance_warn_once",
        "_openslide_read_key_file",
        "_openslide_set_background_color_prop",
        "_openslide_set_bounds_props_from_grid",
        "_openslide_zstd_decompress_buffer",
    ];

    const RUST_OPENSLIDE_UTIL_TRANSLATION_TARGETS: &[&str] = &[
        "decode/cairo_blit.c cairo status propagation",
        "_openslide_clip_tile",
        "_openslide_compute_seek",
        "debug::_openslide_debug",
        "debug::_openslide_debug_init",
        "_openslide_duplicate_double_prop",
        "_openslide_duplicate_int_prop",
        "_openslide_format_double",
        "_openslide_inflate_buffer",
        "_openslide_parse_double",
        "_openslide_parse_int64",
        "_openslide_parse_uint64",
        "debug::_openslide_performance_warn_once",
        "_openslide_read_key_file_data",
        "_openslide_set_background_color_prop",
        "_openslide_set_bounds_props_from_grid_bounds",
        "_openslide_zstd_decompress_buffer",
    ];

    const UPSTREAM_OPENSLIDE_FILE_HELPERS: &[&str] = &[
        "_openslide_dir_close",
        "_openslide_dir_next",
        "_openslide_dir_open",
        "_openslide_fclose",
        "_openslide_fexists",
        "_openslide_fopen",
        "_openslide_fread",
        "_openslide_fread_exact",
        "_openslide_fseek",
        "_openslide_fsize",
        "_openslide_ftell",
    ];

    const RUST_OPENSLIDE_FILE_TRANSLATION_TARGETS: &[&str] = &[
        "Drop for OpenSlideDir",
        "_openslide_dir_next",
        "_openslide_dir_open",
        "Drop for OpenSlideFile",
        "_openslide_fexists",
        "_openslide_fopen",
        "_openslide_fread",
        "_openslide_fread_exact",
        "_openslide_fseek",
        "_openslide_fsize",
        "_openslide_ftell",
    ];

    #[test]
    fn openslide_util_c_helper_inventory_has_rust_translation_targets() {
        assert_eq!(
            RUST_OPENSLIDE_UTIL_TRANSLATION_TARGETS.len(),
            UPSTREAM_OPENSLIDE_UTIL_HELPERS.len()
        );
        assert_eq!(
            UPSTREAM_OPENSLIDE_UTIL_HELPERS,
            &[
                "_openslide_check_cairo_status",
                "_openslide_clip_tile",
                "_openslide_compute_seek",
                "_openslide_debug",
                "_openslide_debug_init",
                "_openslide_duplicate_double_prop",
                "_openslide_duplicate_int_prop",
                "_openslide_format_double",
                "_openslide_inflate_buffer",
                "_openslide_parse_double",
                "_openslide_parse_int64",
                "_openslide_parse_uint64",
                "_openslide_performance_warn_once",
                "_openslide_read_key_file",
                "_openslide_set_background_color_prop",
                "_openslide_set_bounds_props_from_grid",
                "_openslide_zstd_decompress_buffer",
            ]
        );
    }

    #[test]
    fn openslide_file_c_helper_inventory_has_rust_translation_targets() {
        assert_eq!(
            RUST_OPENSLIDE_FILE_TRANSLATION_TARGETS.len(),
            UPSTREAM_OPENSLIDE_FILE_HELPERS.len()
        );
        assert_eq!(
            UPSTREAM_OPENSLIDE_FILE_HELPERS,
            &[
                "_openslide_dir_close",
                "_openslide_dir_next",
                "_openslide_dir_open",
                "_openslide_fclose",
                "_openslide_fexists",
                "_openslide_fopen",
                "_openslide_fread",
                "_openslide_fread_exact",
                "_openslide_fseek",
                "_openslide_fsize",
                "_openslide_ftell",
            ]
        );
    }

    #[test]
    fn compute_seek_matches_openslide_util_c() {
        assert_eq!(
            _openslide_compute_seek(10, 100, 7, OpenSlideSeekWhence::Set),
            7
        );
        assert_eq!(
            _openslide_compute_seek(10, 100, 7, OpenSlideSeekWhence::Cur),
            17
        );
        assert_eq!(
            _openslide_compute_seek(10, 100, -7, OpenSlideSeekWhence::End),
            93
        );
        assert_eq!(
            _openslide_compute_seek(10, 100, 7, OpenSlideSeekWhence::Set),
            _openslide_compute_seek(i64::MAX, i64::MIN, 7, OpenSlideSeekWhence::Set)
        );
        assert_eq!(
            _openslide_compute_seek(i64::MAX, 0, 1, OpenSlideSeekWhence::Cur),
            i64::MIN
        );
        assert_eq!(
            _openslide_compute_seek(0, i64::MIN, -1, OpenSlideSeekWhence::End),
            i64::MAX
        );
    }

    #[test]
    fn read_key_file_data_enforces_limit_and_skips_utf8_bom_like_openslide_util_c() {
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let name = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("openslide-rs-key-file-{name}.ini"));
        fs::write(&path, b"\xef\xbb\xbf[group]\nkey=value\n").unwrap();

        assert_eq!(
            _openslide_read_key_file_data(&path, 64).unwrap(),
            b"[group]\nkey=value\n"
        );
        assert!(matches!(
            _openslide_read_key_file_data(&path, 4),
            Err(OpenSlideError::Format(message))
                if message.contains("Key file") && message.contains("too large")
        ));
        assert_eq!(
            _openslide_read_key_file_data(&path, 0).unwrap(),
            b"[group]\nkey=value\n"
        );

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn file_helpers_match_openslide_file_c_read_seek_size_and_exists_shape() {
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let name = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("openslide-rs-file-helper-{name}.bin"));
        fs::write(&path, b"abcdef").unwrap();

        assert!(_openslide_fexists(&path));
        assert!(!_openslide_fexists(&path.with_extension("missing")));

        let mut file = _openslide_fopen(&path).unwrap();
        assert_eq!(_openslide_ftell(&mut file).unwrap(), 0);
        assert_eq!(_openslide_fsize(&mut file).unwrap(), 6);
        assert_eq!(_openslide_ftell(&mut file).unwrap(), 0);

        let mut first = [0u8; 2];
        assert_eq!(_openslide_fread(&mut file, &mut first).unwrap(), 2);
        assert_eq!(&first, b"ab");
        assert_eq!(_openslide_ftell(&mut file).unwrap(), 2);

        _openslide_fseek(&mut file, -1, OpenSlideSeekWhence::End).unwrap();
        assert_eq!(_openslide_ftell(&mut file).unwrap(), 5);
        let mut last = [0u8; 2];
        assert_eq!(_openslide_fread(&mut file, &mut last).unwrap(), 1);
        assert_eq!(&last[..1], b"f");

        _openslide_fseek(&mut file, 1, OpenSlideSeekWhence::Set).unwrap();
        _openslide_fseek(&mut file, 2, OpenSlideSeekWhence::Cur).unwrap();
        assert_eq!(_openslide_ftell(&mut file).unwrap(), 3);
        assert!(matches!(
            _openslide_fseek(&mut file, -1, OpenSlideSeekWhence::Set),
            Err(OpenSlideError::InvalidArgument(message))
                if message.contains("negative offset -1")
        ));

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn openslide_file_implements_standard_read_seek_for_streaming_parsers() {
        use std::fs;
        use std::io::{Read, Seek, SeekFrom};
        use std::time::{SystemTime, UNIX_EPOCH};

        let name = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("openslide-rs-file-traits-{name}.bin"));
        fs::write(&path, b"abcdef").unwrap();

        let mut file = _openslide_fopen(&path).unwrap();
        file.seek(SeekFrom::Start(2)).unwrap();
        let mut data = [0u8; 3];
        file.read_exact(&mut data).unwrap();
        assert_eq!(&data, b"cde");

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn fread_exact_reports_short_read_like_openslide_file_c() {
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let name = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("openslide-rs-file-short-{name}.bin"));
        fs::write(&path, b"abc").unwrap();

        let mut file = _openslide_fopen(&path).unwrap();
        let mut buf = [0u8; 4];
        assert!(matches!(
            _openslide_fread_exact(&mut file, &mut buf),
            Err(OpenSlideError::Format(message))
                if message.contains("Short read of file")
                    && message.contains("3 < 4")
        ));

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn dir_helpers_match_openslide_file_c_iteration_shape() {
        use std::collections::HashSet;
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let name = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir_path = std::env::temp_dir().join(format!("openslide-rs-dir-helper-{name}"));
        fs::create_dir(&dir_path).unwrap();
        fs::write(dir_path.join("a.dat"), b"a").unwrap();
        fs::write(dir_path.join("b.dat"), b"b").unwrap();

        let mut dir = _openslide_dir_open(&dir_path).unwrap();
        let mut names = HashSet::new();
        while let Some(name) = _openslide_dir_next(&mut dir).unwrap() {
            names.insert(name);
        }
        assert_eq!(
            names,
            HashSet::from([OsString::from("a.dat"), OsString::from("b.dat")])
        );
        assert_eq!(_openslide_dir_next(&mut dir).unwrap(), None);

        fs::remove_file(dir_path.join("a.dat")).unwrap();
        fs::remove_file(dir_path.join("b.dat")).unwrap();
        fs::remove_dir(dir_path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn dir_next_preserves_non_utf8_file_names() {
        use std::collections::HashSet;
        use std::fs;
        use std::os::unix::ffi::OsStringExt;
        use std::time::{SystemTime, UNIX_EPOCH};

        let name = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir_path = std::env::temp_dir().join(format!("openslide-rs-dir-nonutf8-{name}"));
        fs::create_dir(&dir_path).unwrap();

        let file_name = OsString::from_vec(b"slide-\xff.dcm".to_vec());
        if let Err(err) = fs::write(dir_path.join(&file_name), b"d") {
            fs::remove_dir(dir_path).unwrap();
            if matches!(err.raw_os_error(), Some(84 | 92)) {
                return;
            }
            panic!("failed to create non-UTF8 filename: {err}");
        }

        let mut dir = _openslide_dir_open(&dir_path).unwrap();
        let mut names = HashSet::new();
        while let Some(name) = _openslide_dir_next(&mut dir).unwrap() {
            names.insert(name);
        }
        assert_eq!(names, HashSet::from([file_name.clone()]));

        fs::remove_file(dir_path.join(file_name)).unwrap();
        fs::remove_dir(dir_path).unwrap();
    }

    #[test]
    fn read_file_range_checks_bounds_and_overflow_for_tiff_like_readers() {
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let name = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("openslide-rs-file-range-{name}.bin"));
        fs::write(&path, b"0123456789").unwrap();

        assert_eq!(read_file_range(&path, 2, 4).unwrap(), b"2345");
        assert_eq!(read_file_range(&path, 10, 0).unwrap(), b"");
        assert!(matches!(
            read_file_range(&path, 8, 3),
            Err(OpenSlideError::Format(message))
                if message.contains("File range extends outside file")
                    && message.contains("offset=8")
                    && message.contains("len=3")
        ));
        assert!(matches!(
            read_file_range(&path, u64::MAX, 1),
            Err(OpenSlideError::Format(message))
                if message.contains("File range overflows")
                    && message.contains("offset=18446744073709551615")
                    && message.contains("len=1")
        ));

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn inflate_buffer_requires_exact_output_size_like_openslide_util_c() {
        use flate2::write::ZlibEncoder;
        use flate2::Compression;
        use std::io::Write;

        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(b"abcdef").unwrap();
        let compressed = encoder.finish().unwrap();

        assert_eq!(
            _openslide_inflate_buffer(&compressed, 6).unwrap(),
            b"abcdef"
        );
        assert!(matches!(
            _openslide_inflate_buffer(&compressed, 7),
            Err(OpenSlideError::Decode(message))
                if message.contains("Short read while decompressing: 6/7")
        ));
    }

    #[test]
    fn zstd_decompress_buffer_requires_exact_output_size_like_openslide_util_c() {
        use zstd_pure_rs::prelude::{ZSTD_compress, ZSTD_compressBound, ZSTD_isError};

        let mut compressed = vec![0u8; ZSTD_compressBound(6)];
        let written = ZSTD_compress(&mut compressed, b"abcdef", 1);
        assert!(!ZSTD_isError(written), "zstd compression failed: {written}");
        compressed.truncate(written);

        assert_eq!(
            _openslide_zstd_decompress_buffer(&compressed, 6).unwrap(),
            b"abcdef"
        );
        assert!(matches!(
            _openslide_zstd_decompress_buffer(&compressed, 7),
            Err(OpenSlideError::Decode(message))
                if message.contains("Short read while decompressing: 6/7")
        ));
    }

    #[test]
    fn parse_int64_matches_openslide_strtoll_shape() {
        assert_eq!(_openslide_parse_int64(" \t+40"), Some(40));
        assert_eq!(_openslide_parse_int64("-40"), Some(-40));
        assert_eq!(_openslide_parse_int64("40 "), None);
        assert_eq!(_openslide_parse_int64(""), None);
        assert_eq!(_openslide_parse_int64("9223372036854775808"), None);
    }

    #[test]
    fn parse_uint64_matches_openslide_strtoull_shape_for_used_bases() {
        assert_eq!(_openslide_parse_uint64(" \tFF", 16), Some(255));
        assert_eq!(_openslide_parse_uint64("0xFF", 16), Some(255));
        assert_eq!(_openslide_parse_uint64("-0X1", 16), Some(u64::MAX));
        assert_eq!(_openslide_parse_uint64("+40", 10), Some(40));
        assert_eq!(_openslide_parse_uint64("40 ", 10), None);
        assert_eq!(_openslide_parse_uint64("-1", 10), Some(u64::MAX));
        assert_eq!(_openslide_parse_uint64("18446744073709551616", 10), None);
        assert_eq!(_openslide_parse_uint64("077", 0), Some(63));
        assert_eq!(_openslide_parse_uint64("0x10", 0), Some(16));
        assert_eq!(_openslide_parse_uint64("09", 0), None);
    }

    #[test]
    fn parse_and_format_double_match_openslide_ascii_shape() {
        assert_eq!(
            _openslide_parse_double(" \t+40,500").map(_openslide_format_double),
            Some("40.5".into())
        );
        assert_eq!(_openslide_parse_double("40,500 "), None);
        assert_eq!(
            _openslide_parse_double("-inf").map(_openslide_format_double),
            Some("-inf".into())
        );
        assert_eq!(_openslide_parse_double("NaN"), None);
        assert_eq!(_openslide_parse_double("1e9999"), None);
        assert_eq!(_openslide_parse_double("1e-9999"), None);
        assert_eq!(_openslide_parse_double("20X"), None);
    }

    #[test]
    fn decode_xml_entity_matches_reader_xml_unescape_shape() {
        assert_eq!(decode_xml_entity("amp"), Some('&'));
        assert_eq!(decode_xml_entity("lt"), Some('<'));
        assert_eq!(decode_xml_entity("gt"), Some('>'));
        assert_eq!(decode_xml_entity("quot"), Some('"'));
        assert_eq!(decode_xml_entity("apos"), Some('\''));
        assert_eq!(decode_xml_entity("#65"), Some('A'));
        assert_eq!(decode_xml_entity("#x42"), Some('B'));
        assert_eq!(decode_xml_entity("#X3c"), Some('<'));
        assert_eq!(decode_xml_entity("#x0x41"), None);
        assert_eq!(decode_xml_entity("#x"), None);
        assert_eq!(decode_xml_entity("#1114112"), None);
        assert_eq!(decode_xml_entity("AMP"), None);
    }

    #[test]
    fn unescape_xml_entities_preserves_reader_fallback_shape() {
        assert_eq!(unescape_xml_entities("A&amp;B&#32;&#x43;"), "A&B C");
        assert_eq!(unescape_xml_entities("A&unknown;B"), "A&unknown;B");
        assert_eq!(unescape_xml_entities("A&B"), "A&B");
    }

    #[test]
    fn duplicate_and_background_property_helpers_match_openslide_util_c() {
        let mut props = HashMap::from([
            ("src-int".to_string(), " +042".to_string()),
            ("src-double".to_string(), "0,2500".to_string()),
        ]);

        _openslide_duplicate_int_prop(&mut props, "src-int", "dst-int");
        _openslide_duplicate_double_prop(&mut props, "src-double", "dst-double");
        _openslide_set_background_color_prop(&mut props, 0, 255, 127);

        assert_eq!(props.get("dst-int").map(String::as_str), Some("42"));
        assert_eq!(props.get("dst-double").map(String::as_str), Some("0.25"));
        assert_eq!(
            props
                .get(properties::OPENSLIDE_PROPERTY_NAME_BACKGROUND_COLOR)
                .map(String::as_str),
            Some("00FF7F")
        );

        props.insert("dst-int".to_string(), "existing-int".to_string());
        props.insert("dst-double".to_string(), "existing-double".to_string());
        props.insert(
            properties::OPENSLIDE_PROPERTY_NAME_BACKGROUND_COLOR.to_string(),
            "ABCDEF".to_string(),
        );

        _openslide_duplicate_int_prop(&mut props, "src-int", "dst-int");
        _openslide_duplicate_double_prop(&mut props, "src-double", "dst-double");
        _openslide_set_background_color_prop(&mut props, 1, 2, 3);

        assert_eq!(
            props.get("dst-int").map(String::as_str),
            Some("existing-int")
        );
        assert_eq!(
            props.get("dst-double").map(String::as_str),
            Some("existing-double")
        );
        assert_eq!(
            props
                .get(properties::OPENSLIDE_PROPERTY_NAME_BACKGROUND_COLOR)
                .map(String::as_str),
            Some("ABCDEF")
        );
    }

    #[test]
    fn set_bounds_props_from_grid_bounds_matches_openslide_util_c() {
        let mut props = HashMap::new();

        _openslide_set_bounds_props_from_grid_bounds(&mut props, (-1.2, 3.7, 10.0, 2.1));

        assert_eq!(
            props
                .get(properties::OPENSLIDE_PROPERTY_NAME_BOUNDS_X)
                .map(String::as_str),
            Some("-2")
        );
        assert_eq!(
            props
                .get(properties::OPENSLIDE_PROPERTY_NAME_BOUNDS_Y)
                .map(String::as_str),
            Some("3")
        );
        assert_eq!(
            props
                .get(properties::OPENSLIDE_PROPERTY_NAME_BOUNDS_WIDTH)
                .map(String::as_str),
            Some("11")
        );
        assert_eq!(
            props
                .get(properties::OPENSLIDE_PROPERTY_NAME_BOUNDS_HEIGHT)
                .map(String::as_str),
            Some("3")
        );
    }

    #[test]
    fn set_bounds_props_from_grid_bounds_preserves_existing_bounds_precondition() {
        let mut props = HashMap::from([(
            properties::OPENSLIDE_PROPERTY_NAME_BOUNDS_X.to_string(),
            "already".to_string(),
        )]);

        _openslide_set_bounds_props_from_grid_bounds(&mut props, (1.0, 2.0, 3.0, 4.0));

        assert_eq!(
            props
                .get(properties::OPENSLIDE_PROPERTY_NAME_BOUNDS_X)
                .map(String::as_str),
            Some("already")
        );
        assert!(props
            .get(properties::OPENSLIDE_PROPERTY_NAME_BOUNDS_Y)
            .is_none());
    }

    #[test]
    fn clip_tile_clears_right_and_bottom_like_openslide_util_c() {
        let mut tile = vec![
            1, 2, 3, 4, //
            5, 6, 7, 8, //
            9, 10, 11, 12,
        ];

        _openslide_clip_tile(&mut tile, 4, 3, 2, 2).unwrap();

        assert_eq!(
            tile,
            vec![
                1, 2, 0, 0, //
                5, 6, 0, 0, //
                0, 0, 0, 0,
            ]
        );
    }

    #[test]
    fn clip_tile_noops_when_clip_contains_tile_like_openslide_util_c() {
        let mut tile = vec![1, 2, 3, 4];

        _openslide_clip_tile(&mut tile, 2, 2, 2, 2).unwrap();
        assert_eq!(tile, vec![1, 2, 3, 4]);

        _openslide_clip_tile(&mut tile, 2, 2, 4, 5).unwrap();
        assert_eq!(tile, vec![1, 2, 3, 4]);
    }

    #[test]
    fn clip_tile_negative_clip_clears_whole_axis_like_cairo_rectangle() {
        let mut tile = vec![
            1, 2, 3, //
            4, 5, 6,
        ];

        _openslide_clip_tile(&mut tile, 3, 2, -1, 2).unwrap();
        assert_eq!(tile, vec![0; 6]);

        let mut tile = vec![
            1, 2, 3, //
            4, 5, 6,
        ];
        _openslide_clip_tile(&mut tile, 3, 2, 3, -1).unwrap();
        assert_eq!(tile, vec![0; 6]);
    }

    /// OPENSLIDE-B023: sizes from a file are checked before allocating.
    #[test]
    fn sizes_from_files_are_checked_before_allocating() {
        const HUGE: usize = usize::MAX / 4;

        let path = std::env::temp_dir().join(format!("openslide-rs-sizes-{}", std::process::id()));
        std::fs::write(&path, b"abcdef").unwrap();
        assert!(read_file_range(&path, 0, HUGE as u64).is_err());
        assert!(read_file_range(&path, u64::MAX, 2).is_err());
        assert_eq!(read_file_range(&path, 4, 2).unwrap(), b"ef");
        std::fs::remove_file(path).unwrap();

        // zlib stream of "abcdef"
        let deflated = [
            0x78, 0x9c, 0x4b, 0x4c, 0x4a, 0x4e, 0x49, 0x4d, 0x03, 0x00, 0x08, 0x1e, 0x02, 0x56,
        ];
        assert_eq!(_openslide_inflate_buffer(&deflated, 6).unwrap(), b"abcdef");
        assert!(_openslide_inflate_buffer(&deflated, 5).is_err());
        assert!(_openslide_inflate_buffer(&deflated, HUGE).is_err());
        assert!(_openslide_zstd_decompress_buffer(&[0x28, 0xb5, 0x2f, 0xfd], HUGE).is_err());

        assert_eq!(packbits_capacity(2, 128), 128);
        assert_eq!(packbits_capacity(2, HUGE), 128);

        assert!(check_decoded_size(32767, 32767).is_ok());
        assert!(check_decoded_size(u32::MAX, u32::MAX).is_err());
    }

    #[test]
    fn zstd_size_check_allows_the_best_compression() {
        use zstd_pure_rs::prelude::{ZSTD_compress, ZSTD_compressBound, ZSTD_isError};

        let data = vec![0u8; 16 << 20];
        let mut compressed = vec![0u8; ZSTD_compressBound(data.len())];
        let written = ZSTD_compress(&mut compressed, &data, 19);
        assert!(!ZSTD_isError(written));
        assert!(check_zstd_size(written, data.len()).is_ok());
    }

    /// Tile or image of LZW literals without an end code, in a TIFF file.
    fn lzw_tiff(samples: &[u8], width: u32, end_code: bool, cut: usize, tags: [u16; 2]) -> Vec<u8> {
        let [bits, predictor] = tags;
        // Clear code, then one 9-bit code per byte: too few to need wider codes
        assert!(samples.len() < 250);
        let mut codes = vec![256u16];
        codes.extend(samples.iter().map(|&value| u16::from(value)));
        if end_code {
            codes.push(257);
        }
        let mut data = vec![0u8; (codes.len() * 9).div_ceil(8)];
        for (i, code) in codes.iter().enumerate() {
            for bit in 0..9 {
                let at = i * 9 + bit;
                data[at / 8] |= ((code >> (8 - bit) & 1) as u8) << (7 - at % 8);
            }
        }
        data.truncate(data.len() - cut);
        let height = (samples.len() / (usize::from(bits) / 8)) as u32 / width;
        let mut file = b"II*\0\x08\0\0\0".to_vec();
        let entries: [(u16, u32); 10] = [
            (256, width),
            (257, height),
            (258, bits.into()),
            (259, 5),
            (262, 1),
            (273, 8 + 2 + 12 * 10 + 4),
            (277, 1),
            (278, height),
            (279, data.len() as u32),
            (317, predictor.into()),
        ];
        file.extend((entries.len() as u16).to_le_bytes());
        for (tag, value) in entries {
            file.extend(tag.to_le_bytes());
            file.extend(4u16.to_le_bytes());
            file.extend(1u32.to_le_bytes());
            file.extend(value.to_le_bytes());
        }
        file.extend([0; 4]);
        file.extend(data);
        file
    }

    #[test]
    fn lzw_without_end_code_is_read_when_complete() {
        use tiff::decoder::{Decoder, DecodingResult};

        let open = |file: Vec<u8>| Decoder::new(std::io::Cursor::new(file)).unwrap();
        // Many sizes, as the error of the tiff crate depends on the alignment
        for height in 1..50u32 {
            let samples: Vec<u8> = (0..height * 5).map(|i| (i * 37) as u8).collect();
            let mut sums = samples.clone();
            for row in sums.as_chunks_mut::<5>().0 {
                for i in 1..5 {
                    row[i] = row[i].wrapping_add(row[i - 1]);
                }
            }
            for end_code in [true, false] {
                for (predictor, expected) in [(1, &samples), (2, &sums)] {
                    let file = lzw_tiff(&samples, 5, end_code, 0, [8, predictor]);
                    let image = decode_tiff_image(&mut open(file.clone())).unwrap();
                    assert!(matches!(image, DecodingResult::U8(data) if data == *expected));
                    let chunk = decode_tiff_chunk(&mut open(file), 0).unwrap();
                    assert!(matches!(chunk, DecodingResult::U8(data) if data == *expected));
                }
            }
            let cut = lzw_tiff(&samples, 5, false, 2, [8, 1]);
            assert!(decode_tiff_image(&mut open(cut.clone())).is_err());
            assert!(decode_tiff_chunk(&mut open(cut), 0).is_err());
        }
        // 16 bits, two rows of two samples
        let samples = [1, 2, 3, 4, 5, 6, 7, 8];
        for (predictor, expected) in [
            (1, [0x0201, 0x0403, 0x0605, 0x0807]),
            (2, [0x0201, 0x0604, 0x0605, 0x0e0c]),
        ] {
            let mut decoder = open(lzw_tiff(&samples, 2, false, 0, [16, predictor]));
            let chunk = decode_lzw_chunk(&mut decoder, 0).unwrap();
            assert!(matches!(chunk, Some(DecodingResult::U16(data)) if data == expected));
        }
    }
}
