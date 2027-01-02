/*
 * The writing half of this file is from zune-jpeg
 * (https://github.com/etemesi254/zune-image), changed for openslide-pure-rs.
 * It is available under the MIT, Apache or Zlib license:
 *
 * Copyright (c) zune-image developers
 *
 * Permission is hereby granted, free of charge, to any person obtaining a copy
 * of this software and associated documentation files (the "Software"), to deal
 * in the Software without restriction, including without limitation the rights
 * to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
 * copies of the Software, and to permit persons to whom the Software is
 * furnished to do so, subject to the following conditions:
 *
 * The above copyright notice and this permission notice shall be included in all
 * copies or substantial portions of the Software.
 *
 * THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
 * IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
 * FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
 * AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
 * LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
 * OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
 * SOFTWARE.
 */

//! Cut a rectangle out of a JPEG image without changing the coefficients.
//!
//! Supports baseline Huffman images in a single scan without restart markers.
//! The blocks of the rectangle are written as they are read, with the Huffman
//! tables of the source, so nothing is stored in proportion to the image size
//! that the header claims.

use crate::error::{OpenSlideError, Result};

const MAX_COMPONENTS: usize = 4;
const MAX_TABLES: usize = 4;
const MAX_SAMPLING: u8 = 4;
/// Size of a block in pixels.
const BLOCK: usize = 8;

const MARKER_SOF0: u8 = 0xc0;
const MARKER_DHT: u8 = 0xc4;
const MARKER_RST0: u8 = 0xd0;

const MARKER_SOI: u8 = 0xd8;
const MARKER_EOI: u8 = 0xd9;
const MARKER_SOS: u8 = 0xda;
const MARKER_DQT: u8 = 0xdb;
const MARKER_DNL: u8 = 0xdc;
const MARKER_DRI: u8 = 0xdd;

/// Quantized coefficients in zigzag order.
type Block = [i16; 64];

fn unsupported(message: &str) -> OpenSlideError {
    OpenSlideError::UnsupportedFormat(format!("JPEG lossless crop unsupported: {message}"))
}

/// Produce a standalone JPEG image of a rectangle without decoding the pixels.
///
/// The origin must be on the MCU grid of the source, and the size a multiple of
/// the MCU size unless the rectangle ends at the edge of the image.
pub(crate) fn lossless_crop_jpeg(data: &[u8], x: u32, y: u32, w: u32, h: u32) -> Result<Vec<u8>> {
    let header = Header::parse(data)?;
    let crop = Crop::new(&header, [x, y, w, h].map(|value| value as usize))?;

    let mut out = vec![0xff, MARKER_SOI];
    header.write(crop.width, crop.height, &mut out);

    let mut reader = BitReader {
        data: header.scan_data,
        pos: 0,
        buffer: 0,
        bits: 0,
    };
    let mut writer = BitWriter {
        out: &mut out,
        buffer: 0,
        bits: 0,
    };
    let scan = header.scan_components()?;
    let mut read_dc = [0i32; MAX_COMPONENTS];
    let mut written_dc = [0i16; MAX_COMPONENTS];
    for mcu_row in 0..header.height.div_ceil(crop.mcu_height) {
        let row_kept = crop.rows.contains(&mcu_row);
        for mcu_col in 0..header.width.div_ceil(crop.mcu_width) {
            let kept = row_kept && crop.columns.contains(&mcu_col);
            for (index, component) in scan.iter().enumerate() {
                for v in 0..component.v {
                    for h in 0..component.h {
                        let block = component.read_block(&mut reader, &mut read_dc[index])?;
                        if !kept {
                            continue;
                        }
                        // Blocks outside of the image only fill the last MCU.
                        let block_x = (mcu_col - crop.columns.start) * component.h + h;
                        let block_y = (mcu_row - crop.rows.start) * component.v + v;
                        let inside = block_x * crop.mcu_width < crop.width * component.h
                            && block_y * crop.mcu_height < crop.height * component.v;
                        let block = if inside { block } else { [0; 64] };
                        component.write_block(&mut writer, &block, &mut written_dc[index])?;
                    }
                }
            }
        }
    }
    writer.finish();
    match reader.next_marker() {
        Some(MARKER_DNL) => return Err(unsupported("image height after the scan")),
        Some(MARKER_SOS | MARKER_DHT | MARKER_DQT) => return Err(unsupported("multiple scans")),
        _ => {}
    }
    out.extend_from_slice(&[0xff, MARKER_EOI]);
    Ok(out)
}

/// The rectangle in pixels and in MCUs.
struct Crop {
    width: usize,
    height: usize,
    mcu_width: usize,
    mcu_height: usize,
    columns: std::ops::Range<usize>,
    rows: std::ops::Range<usize>,
}

impl Crop {
    fn new(header: &Header, [x, y, width, height]: [usize; 4]) -> Result<Self> {
        if width == 0 || height == 0 {
            return Err(unsupported("rectangle is empty"));
        }
        let right = x.checked_add(width).filter(|x| *x <= header.width);
        let bottom = y.checked_add(height).filter(|y| *y <= header.height);
        let (Some(right), Some(bottom)) = (right, bottom) else {
            return Err(unsupported("rectangle is outside image bounds"));
        };
        let (h_max, v_max) = header.max_sampling();
        let (mcu_width, mcu_height) = (h_max * BLOCK, v_max * BLOCK);
        if x % mcu_width != 0 || y % mcu_height != 0 {
            return Err(unsupported("origin is not MCU-aligned"));
        }
        if (right < header.width && width % mcu_width != 0)
            || (bottom < header.height && height % mcu_height != 0)
        {
            return Err(unsupported("size is not MCU-compatible"));
        }
        Ok(Self {
            width,
            height,
            mcu_width,
            mcu_height,
            columns: x / mcu_width..right.div_ceil(mcu_width),
            rows: y / mcu_height..bottom.div_ceil(mcu_height),
        })
    }
}

struct FrameComponent {
    id: u8,
    h: u8,
    v: u8,
    quantization_table: u8,
}

/// Everything before the entropy-coded data.
struct Header<'a> {
    width: usize,
    height: usize,
    components: Vec<FrameComponent>,
    /// Index in `components`, DC table and AC table.
    scan: Vec<(usize, u8, u8)>,
    quantization_tables: [Option<[u16; 64]>; MAX_TABLES],
    dc_tables: [Option<HuffmanTable>; MAX_TABLES],
    ac_tables: [Option<HuffmanTable>; MAX_TABLES],
    scan_data: &'a [u8],
}

impl<'a> Header<'a> {
    fn parse(data: &'a [u8]) -> Result<Self> {
        let truncated = || unsupported("header is truncated");
        let mut rest = data
            .strip_prefix(&[0xff, MARKER_SOI])
            .ok_or_else(|| unsupported("not a JPEG image"))?;
        let mut header = Self {
            width: 0,
            height: 0,
            components: Vec::new(),
            scan: Vec::new(),
            quantization_tables: [None; MAX_TABLES],
            dc_tables: [const { None }; MAX_TABLES],
            ac_tables: [const { None }; MAX_TABLES],
            scan_data: &[],
        };
        loop {
            let (&first, after) = rest.split_first().ok_or_else(truncated)?;
            if first != 0xff {
                return Err(unsupported("header has data between the markers"));
            }
            let (&marker, after) = after.split_first().ok_or_else(truncated)?;
            if marker == 0xff {
                // fill byte
                rest = &rest[1..];
                continue;
            }
            let (length, _) = after.split_first_chunk::<2>().ok_or_else(truncated)?;
            let length = usize::from(u16::from_be_bytes(*length));
            let segment = after.get(2..length).ok_or_else(truncated)?;
            rest = &after[length..];
            match marker {
                MARKER_DQT => header.parse_dqt(segment)?,
                MARKER_DHT => header.parse_dht(segment)?,
                MARKER_SOF0 => header.parse_sof(segment)?,
                // other kinds of SOF, and the conditioning of arithmetic coding
                0xc1..=0xcf => return Err(unsupported("not a baseline Huffman image")),
                MARKER_DRI => {
                    if segment != [0, 0] {
                        return Err(unsupported("restart markers are not rewritten"));
                    }
                }
                MARKER_SOS => {
                    header.parse_sos(segment)?;
                    header.scan_data = rest;
                    return Ok(header);
                }
                0 | 1 | MARKER_RST0..=MARKER_EOI => {
                    return Err(unsupported("unexpected marker in the header"))
                }
                _ => {}
            }
        }
    }

    fn parse_dqt(&mut self, mut segment: &[u8]) -> Result<()> {
        let invalid = || unsupported("invalid quantization table");
        while let Some((&info, rest)) = segment.split_first() {
            let table = self
                .quantization_tables
                .get_mut(usize::from(info & 15))
                .ok_or_else(invalid)?;
            let mut values = [0; 64];
            let size = match info >> 4 {
                0 => 64,
                1 => 128,
                _ => return Err(invalid()),
            };
            let (bytes, rest) = rest.split_at_checked(size).ok_or_else(invalid)?;
            if size == 64 {
                for (value, byte) in values.iter_mut().zip(bytes) {
                    *value = u16::from(*byte);
                }
            } else {
                for (value, bytes) in values.iter_mut().zip(bytes.as_chunks::<2>().0) {
                    *value = u16::from_be_bytes(*bytes);
                }
            }
            *table = Some(values);
            segment = rest;
        }
        Ok(())
    }

    fn parse_dht(&mut self, mut segment: &[u8]) -> Result<()> {
        let invalid = || unsupported("invalid Huffman table");
        while let Some((&info, rest)) = segment.split_first() {
            let tables = match info >> 4 {
                0 => &mut self.dc_tables,
                1 => &mut self.ac_tables,
                _ => return Err(invalid()),
            };
            let table = tables.get_mut(usize::from(info & 15)).ok_or_else(invalid)?;
            let (counts, rest) = rest.split_first_chunk::<16>().ok_or_else(invalid)?;
            let count = counts.iter().map(|&count| usize::from(count)).sum();
            let (symbols, rest) = rest.split_at_checked(count).ok_or_else(invalid)?;
            *table = Some(HuffmanTable::new(*counts, symbols).ok_or_else(invalid)?);
            segment = rest;
        }
        Ok(())
    }

    fn parse_sof(&mut self, segment: &[u8]) -> Result<()> {
        if !self.components.is_empty() {
            return Err(unsupported("more than one frame"));
        }
        let invalid = || unsupported("invalid frame header");
        let (&[precision, h1, h0, w1, w0, count], components) =
            segment.split_first_chunk::<6>().ok_or_else(invalid)?;
        let count = usize::from(count);
        if precision != 8 || !(1..=MAX_COMPONENTS).contains(&count) || components.len() != 3 * count
        {
            return Err(invalid());
        }
        self.height = usize::from(u16::from_be_bytes([h1, h0]));
        self.width = usize::from(u16::from_be_bytes([w1, w0]));
        for &[id, sampling, quantization_table] in components.as_chunks::<3>().0 {
            let (h, v) = (sampling >> 4, sampling & 15);
            if !(1..=MAX_SAMPLING).contains(&h)
                || !(1..=MAX_SAMPLING).contains(&v)
                || usize::from(quantization_table) >= MAX_TABLES
                || self.components.iter().any(|other| other.id == id)
            {
                return Err(invalid());
            }
            self.components.push(FrameComponent {
                id,
                h,
                v,
                quantization_table,
            });
        }
        Ok(())
    }

    fn parse_sos(&mut self, segment: &[u8]) -> Result<()> {
        let invalid = || unsupported("invalid scan header");
        if self.components.is_empty() {
            return Err(unsupported("scan without a frame"));
        }
        let (&count, rest) = segment.split_first().ok_or_else(invalid)?;
        if usize::from(count) != self.components.len() {
            return Err(unsupported("requires a single interleaved scan"));
        }
        let (components, parameters) = rest
            .split_at_checked(2 * usize::from(count))
            .ok_or_else(invalid)?;
        if parameters != [0, 63, 0] {
            return Err(invalid());
        }
        for &[id, tables] in components.as_chunks::<2>().0 {
            let index = self.components.iter().position(|c| c.id == id);
            let index = index.ok_or_else(invalid)?;
            if self.scan.iter().any(|(other, ..)| *other == index) {
                return Err(invalid());
            }
            self.scan.push((index, tables >> 4, tables & 15));
        }
        if self
            .components
            .iter()
            .any(|c| self.quantization_tables[usize::from(c.quantization_table)].is_none())
        {
            return Err(unsupported("missing quantization table"));
        }
        Ok(())
    }

    /// Blocks of a component in an MCU. A scan of one component has one block
    /// in each, whatever its sampling factors are.
    fn sampling(&self, component: &FrameComponent) -> (usize, usize) {
        if self.components.len() == 1 {
            (1, 1)
        } else {
            (usize::from(component.h), usize::from(component.v))
        }
    }

    fn max_sampling(&self) -> (usize, usize) {
        self.components
            .iter()
            .map(|component| self.sampling(component))
            .fold((1, 1), |max, (h, v)| (max.0.max(h), max.1.max(v)))
    }

    fn scan_components(&self) -> Result<Vec<ScanComponent<'_>>> {
        self.scan
            .iter()
            .map(|&(index, dc, ac)| {
                let (h, v) = self.sampling(&self.components[index]);
                Ok(ScanComponent {
                    h,
                    v,
                    dc_table: find_table(&self.dc_tables, dc)?,
                    ac_table: find_table(&self.ac_tables, ac)?,
                })
            })
            .collect()
    }

    fn write(&self, width: usize, height: usize, out: &mut Vec<u8>) {
        for (index, table) in self.quantization_tables.iter().enumerate() {
            let Some(table) = table else { continue };
            let wide = table.iter().any(|&value| value > 255);
            let info = u8::from(wide) << 4 | index as u8;
            if wide {
                let values: Vec<u8> = table.iter().flat_map(|v| v.to_be_bytes()).collect();
                write_segment(MARKER_DQT, &[&[info], &values], out);
            } else {
                write_segment(MARKER_DQT, &[&[info], &table.map(|v| v as u8)], out);
            }
        }

        let [h1, h0] = (height as u16).to_be_bytes();
        let [w1, w0] = (width as u16).to_be_bytes();
        let frame = [8, h1, h0, w1, w0, self.components.len() as u8];
        let components: Vec<u8> = self
            .components
            .iter()
            .flat_map(|c| [c.id, c.h << 4 | c.v, c.quantization_table])
            .collect();
        write_segment(MARKER_SOF0, &[&frame, &components], out);

        for (class, tables) in [(0, &self.dc_tables), (1, &self.ac_tables)] {
            for (index, table) in tables.iter().enumerate() {
                if let Some(table) = table {
                    let info = class << 4 | index as u8;
                    write_segment(MARKER_DHT, &[&[info], &table.counts, &table.symbols], out);
                }
            }
        }

        let scan: Vec<u8> = self
            .scan
            .iter()
            .flat_map(|&(index, dc, ac)| [self.components[index].id, dc << 4 | ac])
            .collect();
        write_segment(
            MARKER_SOS,
            &[&[self.scan.len() as u8], &scan, &[0, 63, 0]],
            out,
        );
    }
}

fn find_table(tables: &[Option<HuffmanTable>; MAX_TABLES], index: u8) -> Result<&HuffmanTable> {
    let table = tables.get(usize::from(index)).and_then(Option::as_ref);
    table.ok_or_else(|| unsupported("missing Huffman table"))
}

/// Write a marker segment, which is at most 275 bytes long here.
fn write_segment(marker: u8, parts: &[&[u8]], out: &mut Vec<u8>) {
    let length = 2 + parts.iter().map(|part| part.len()).sum::<usize>();
    out.extend_from_slice(&[0xff, marker]);
    out.extend_from_slice(&(length as u16).to_be_bytes());
    out.extend(parts.iter().copied().flatten());
}

struct ScanComponent<'a> {
    h: usize,
    v: usize,
    dc_table: &'a HuffmanTable,
    ac_table: &'a HuffmanTable,
}

impl ScanComponent<'_> {
    fn read_block(&self, reader: &mut BitReader, dc: &mut i32) -> Result<Block> {
        let corrupt = || unsupported("corrupt coefficients");
        let mut block = [0; 64];
        let size = reader.read_symbol(self.dc_table)?;
        *dc = dc.wrapping_add(reader.read_value(size)?);
        block[0] = i16::try_from(*dc).map_err(|_| corrupt())?;
        let mut position = 1;
        while position < 64 {
            let symbol = reader.read_symbol(self.ac_table)?;
            let (run, size) = (usize::from(symbol >> 4), symbol & 15);
            position += run;
            if size == 0 {
                if run != 15 {
                    break;
                }
            } else {
                let value = reader.read_value(size)?;
                *block.get_mut(position).ok_or_else(corrupt)? = value as i16;
            }
            position += 1;
        }
        Ok(block)
    }

    fn write_block(&self, writer: &mut BitWriter, block: &Block, dc: &mut i16) -> Result<()> {
        let difference = i32::from(block[0]) - i32::from(*dc);
        *dc = block[0];
        writer.write_value(self.dc_table, 0, difference)?;
        let mut run = 0;
        for &value in &block[1..] {
            if value == 0 {
                run += 1;
                continue;
            }
            while run >= 16 {
                writer.write_symbol(self.ac_table, 0xf0)?;
                run -= 16;
            }
            writer.write_value(self.ac_table, run, i32::from(value))?;
            run = 0;
        }
        if run > 0 {
            writer.write_symbol(self.ac_table, 0)?;
        }
        Ok(())
    }
}

struct HuffmanTable {
    counts: [u8; 16],
    symbols: Vec<u8>,
    /// Length and symbol for the next eight bits, or a length of 0 for longer codes.
    lookup: [(u8, u8); 256],
    /// First code of each length, from 1, and the index of its symbol.
    first: [(u32, usize); 16],
    /// Code and length of each symbol. The length is 0 if there is none.
    codes: [(u16, u8); 256],
}

impl HuffmanTable {
    /// Returns `None` if there are more codes of a length than possible.
    fn new(counts: [u8; 16], symbols: &[u8]) -> Option<Self> {
        let mut table = Self {
            counts,
            symbols: symbols.to_vec(),
            lookup: [(0, 0); 256],
            first: [(0, 0); 16],
            codes: [(0, 0); 256],
        };
        let mut code = 0u32;
        let mut index = 0;
        for (length, &count) in (1u8..).zip(&counts) {
            table.first[usize::from(length) - 1] = (code, index);
            for _ in 0..count {
                let &symbol = symbols.get(index)?;
                // no code consists of ones only
                if code + 1 >= 1 << length {
                    return None;
                }
                table.codes[usize::from(symbol)] = (code as u16, length);
                if length <= 8 {
                    let first = (code as usize) << (8 - length);
                    table.lookup[first..first + (1 << (8 - length))].fill((length, symbol));
                }
                code += 1;
                index += 1;
            }
            code <<= 1;
        }
        Some(table)
    }

    /// The symbol at the start of 16 bits and the length of its code.
    fn find(&self, bits: u32) -> Option<(u8, u8)> {
        let (length, symbol) = self.lookup[(bits >> 8) as usize & 255];
        if length != 0 {
            return Some((length, symbol));
        }
        (9u8..=16).find_map(|length| {
            let (first, index) = self.first[usize::from(length) - 1];
            let offset = (bits >> (16 - length)).checked_sub(first)?;
            (offset < u32::from(self.counts[usize::from(length) - 1]))
                .then(|| self.symbols.get(index + offset as usize))
                .flatten()
                .map(|symbol| (length, *symbol))
        })
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    /// The last `bits` bits are not read yet.
    buffer: u64,
    bits: u32,
}

impl BitReader<'_> {
    /// Fill the buffer, up to the next marker or the end of the data.
    fn fill(&mut self) {
        while self.bits <= 56 {
            let Some(&byte) = self.data.get(self.pos) else {
                return;
            };
            self.pos += 1;
            if byte == 0xff {
                if self.data.get(self.pos) != Some(&0) {
                    self.pos -= 1;
                    return;
                }
                self.pos += 1;
            }
            self.buffer = self.buffer << 8 | u64::from(byte);
            self.bits += 8;
        }
    }

    fn consume(&mut self, count: u32) -> Result<()> {
        self.bits = self
            .bits
            .checked_sub(count)
            .ok_or_else(|| unsupported("image data is truncated"))?;
        Ok(())
    }

    fn read_symbol(&mut self, table: &HuffmanTable) -> Result<u8> {
        if self.bits < 16 {
            self.fill();
        }
        let bits = if self.bits >= 16 {
            self.buffer >> (self.bits - 16)
        } else {
            self.buffer << (16 - self.bits)
        };
        let (length, symbol) = table
            .find(bits as u32 & 0xffff)
            .ok_or_else(|| unsupported("invalid Huffman code"))?;
        self.consume(u32::from(length))?;
        Ok(symbol)
    }

    /// Read a number of a size of up to 15 bits.
    fn read_value(&mut self, size: u8) -> Result<i32> {
        if size == 0 {
            return Ok(0);
        }
        if size > 15 {
            return Err(unsupported("coefficient is too large"));
        }
        if self.bits < u32::from(size) {
            self.fill();
        }
        self.consume(u32::from(size))?;
        let value = (self.buffer >> self.bits) as i32 & ((1 << size) - 1);
        if value < 1 << (size - 1) {
            // negative numbers are stored minus one
            Ok(value - (1 << size) + 1)
        } else {
            Ok(value)
        }
    }

    /// The next marker in the data that is not read yet.
    fn next_marker(&self) -> Option<u8> {
        let rest = self.data.get(self.pos..)?;
        rest.windows(2)
            .find(|pair| pair[0] == 0xff && pair[1] != 0 && pair[1] != 0xff)
            .map(|pair| pair[1])
    }
}

struct BitWriter<'a> {
    out: &'a mut Vec<u8>,
    /// The last `bits` bits, always less than eight, are not written yet.
    buffer: u32,
    bits: u32,
}

impl BitWriter<'_> {
    /// Write the last `count` bits, up to 16.
    fn write_bits(&mut self, bits: u32, count: u32) {
        self.buffer = self.buffer << count | (bits & ((1 << count) - 1));
        self.bits += count;
        while self.bits >= 8 {
            self.bits -= 8;
            let byte = (self.buffer >> self.bits) as u8;
            self.out.push(byte);
            if byte == 0xff {
                self.out.push(0);
            }
        }
    }

    fn write_symbol(&mut self, table: &HuffmanTable, symbol: u8) -> Result<()> {
        let (code, length) = table.codes[usize::from(symbol)];
        if length == 0 {
            return Err(OpenSlideError::Decode(
                "JPEG lossless crop encode failed: no Huffman code for a coefficient".into(),
            ));
        }
        self.write_bits(u32::from(code), u32::from(length));
        Ok(())
    }

    /// Write a number, with a symbol that has its size and the zeros before it.
    fn write_value(&mut self, table: &HuffmanTable, run: u8, value: i32) -> Result<()> {
        let size = 32 - value.unsigned_abs().leading_zeros();
        if size > 15 {
            return Err(unsupported("coefficient is too large"));
        }
        self.write_symbol(table, run << 4 | size as u8)?;
        let bits = if value < 0 { value - 1 } else { value };
        self.write_bits(bits as u32, size);
        Ok(())
    }

    fn finish(mut self) {
        if self.bits > 0 {
            self.write_bits(0xff, 8 - self.bits);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Tables in which most symbols have a code of 16 bits, as the rare ones in
    /// the standard tables.
    fn tables() -> (HuffmanTable, HuffmanTable) {
        let dc: Vec<u8> = (0..12).collect();
        let ac: Vec<u8> = [0x01, 0x02, 0x00, 0xf0]
            .into_iter()
            .chain((0..16).flat_map(|run| (1..11).map(move |size| run << 4 | size)))
            .filter({
                let mut seen = [false; 256];
                move |&symbol| !std::mem::replace(&mut seen[usize::from(symbol)], true)
            })
            .collect();
        [(dc, 2), (ac, 4)]
            .map(|(symbols, short)| {
                let mut counts = [0; 16];
                counts[2] = short;
                counts[15] = symbols.len() as u8 - short;
                HuffmanTable::new(counts, &symbols).unwrap()
            })
            .into()
    }

    /// A baseline image with pseudo-random coefficients.
    pub(crate) fn synthetic_jpeg(width: usize, height: usize, sampling: &[(u8, u8)]) -> Vec<u8> {
        let components: Vec<FrameComponent> = (1..)
            .zip(sampling)
            .map(|(id, &(h, v))| FrameComponent {
                id,
                h,
                v,
                quantization_table: 0,
            })
            .collect();
        let (dc, ac) = tables();
        let header = Header {
            width,
            height,
            scan: (0..components.len()).map(|index| (index, 0, 0)).collect(),
            components,
            quantization_tables: [Some([4; 64]), None, None, None],
            dc_tables: [Some(dc), None, None, None],
            ac_tables: [Some(ac), None, None, None],
            scan_data: &[],
        };
        let mut out = vec![0xff, MARKER_SOI];
        header.write(width, height, &mut out);
        let mut writer = BitWriter {
            out: &mut out,
            buffer: 0,
            bits: 0,
        };
        let (h_max, v_max) = header.max_sampling();
        let mcus = width.div_ceil(8 * h_max) * height.div_ceil(8 * v_max);
        let mut random = 1u32;
        let mut next = |limit: u32| {
            random = random.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (random >> 16) % limit
        };
        let mut dc = [0; MAX_COMPONENTS];
        for _ in 0..mcus {
            for (index, component) in header.scan_components().unwrap().iter().enumerate() {
                for _ in 0..component.h * component.v {
                    let mut block = [0; 64];
                    block[0] = next(300) as i16 - 150;
                    for _ in 0..next(6) {
                        block[1 + next(63) as usize] = next(60) as i16 - 30;
                    }
                    component
                        .write_block(&mut writer, &block, &mut dc[index])
                        .unwrap();
                }
            }
        }
        writer.finish();
        out.extend_from_slice(&[0xff, MARKER_EOI]);
        out
    }

    /// The blocks of each component, in rows, and the blocks in each row.
    fn read_blocks(data: &[u8]) -> Vec<(Vec<Block>, usize)> {
        let header = Header::parse(data).unwrap();
        let (h_max, v_max) = header.max_sampling();
        let columns = header.width.div_ceil(8 * h_max);
        let rows = header.height.div_ceil(8 * v_max);
        let scan = header.scan_components().unwrap();
        let mut planes: Vec<_> = scan
            .iter()
            .map(|c| (vec![[0; 64]; columns * rows * c.h * c.v], columns * c.h))
            .collect();
        let mut reader = BitReader {
            data: header.scan_data,
            pos: 0,
            buffer: 0,
            bits: 0,
        };
        let mut dc = [0; MAX_COMPONENTS];
        for mcu in 0..columns * rows {
            for (index, c) in scan.iter().enumerate() {
                for block in 0..c.h * c.v {
                    let x = mcu % columns * c.h + block % c.h;
                    let y = mcu / columns * c.v + block / c.h;
                    let (blocks, stride) = &mut planes[index];
                    blocks[y * *stride + x] = c.read_block(&mut reader, &mut dc[index]).unwrap();
                }
            }
        }
        planes
    }

    const SAMPLINGS: [&[(u8, u8)]; 7] = [
        &[(1, 1)],
        &[(2, 2)],
        &[(1, 1), (1, 1), (1, 1)],
        &[(2, 1), (1, 1), (1, 1)],
        &[(2, 2), (1, 1), (1, 1)],
        &[(1, 2), (1, 1), (1, 1)],
        &[(2, 2), (1, 2), (2, 1)],
    ];

    #[test]
    fn crop_keeps_the_coefficients() {
        for sampling in SAMPLINGS {
            let (width, height) = (77, 69);
            let source = synthetic_jpeg(width, height, sampling);
            let header = Header::parse(&source).unwrap();
            let (h_max, v_max) = header.max_sampling();
            let source_planes = read_blocks(&source);
            for (x, y, w, h) in [
                (0, 0, 77, 69),
                (16, 16, 32, 48),
                (48, 32, 29, 37),
                (64, 64, 13, 5),
            ] {
                let crop = lossless_crop_jpeg(&source, x, y, w, h).unwrap();
                let cropped = Header::parse(&crop).unwrap();
                assert_eq!(
                    (cropped.width, cropped.height),
                    (w as usize, h as usize),
                    "{sampling:?}"
                );
                let planes = read_blocks(&crop);
                for (index, component) in header.components.iter().enumerate() {
                    let (ch, cv) = header.sampling(component);
                    let (blocks, stride) = &planes[index];
                    let (source_blocks, source_stride) = &source_planes[index];
                    let left = x as usize * ch / (8 * h_max);
                    let top = y as usize * cv / (8 * v_max);
                    for row in 0..(h as usize * cv).div_ceil(8 * v_max) {
                        for column in 0..(w as usize * ch).div_ceil(8 * h_max) {
                            assert!(
                                blocks[row * stride + column]
                                    == source_blocks[(top + row) * source_stride + left + column],
                                "{sampling:?} {x},{y} component {index} block {column},{row}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn crop_rejects_rectangles_that_need_recompression() {
        let source = synthetic_jpeg(77, 69, &[(2, 2), (1, 1), (1, 1)]);
        for (rectangle, message) in [
            ([0, 0, 0, 16], "rectangle is empty"),
            ([0, 0, 78, 69], "rectangle is outside image bounds"),
            (
                [16, 0, u32::MAX, u32::MAX],
                "rectangle is outside image bounds",
            ),
            ([8, 0, 16, 16], "origin is not MCU-aligned"),
            ([0, 0, 24, 16], "size is not MCU-compatible"),
        ] {
            let [x, y, w, h] = rectangle;
            let error = lossless_crop_jpeg(&source, x, y, w, h).unwrap_err();
            assert!(error.to_string().contains(message), "{error}");
        }
    }

    #[test]
    fn crop_rejects_other_kinds_of_jpeg() {
        let source = synthetic_jpeg(16, 16, &[(1, 1), (1, 1), (1, 1)]);
        let sof = source
            .windows(2)
            .position(|pair| pair == [0xff, MARKER_SOF0])
            .unwrap();
        let mut progressive = source.clone();
        progressive[sof + 1] = 0xc2;
        let mut restart = source.clone();
        restart.splice(sof..sof, [0xff, MARKER_DRI, 0, 4, 0, 1]);
        let mut second_scan = source.clone();
        second_scan.truncate(source.len() - 2);
        second_scan.extend([0xff, MARKER_SOS, 0, 2]);
        for (data, message) in [
            (progressive, "not a baseline Huffman image"),
            (restart, "restart markers"),
            (second_scan, "multiple scans"),
        ] {
            let error = lossless_crop_jpeg(&data, 0, 0, 16, 16).unwrap_err();
            assert!(error.to_string().contains(message), "{error}");
        }
    }

    #[test]
    fn crop_of_damaged_data_returns() {
        let source = synthetic_jpeg(32, 32, &[(2, 2), (1, 1), (1, 1)]);
        for length in 0..source.len() - 2 {
            assert!(lossless_crop_jpeg(&source[..length], 0, 0, 16, 16).is_err());
        }
        for position in 0..source.len() {
            for value in [0, 1, 0x7f, 0xff] {
                let mut data = source.clone();
                data[position] = value;
                let _ = lossless_crop_jpeg(&data, 0, 0, 16, 16);
            }
        }
    }
}
