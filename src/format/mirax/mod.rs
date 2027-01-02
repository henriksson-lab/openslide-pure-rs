//! Mirax (.mrxs) backend.
//!
//! This is a translation of the reference C driver
//! `openslide/src/openslide-vendor-mirax.c`. When auditing for translation
//! fidelity, that C file is the source of truth — EXCEPT for the parts marked
//! below.
//!
//! ## Auditing convention: `EXTENSION` markers
//!
//! Blocks tagged `EXTENSION (not in C OpenSlide)` are intentional additions
//! that have NO counterpart in the C driver and must NOT be "corrected" to
//! match it. The C driver exposes a Mirax slide as a single pre-composited
//! RGBA image; this crate additionally exposes the slide as separate logical
//! **channels** (`channel_count` / `channel_name` / `read_region(channel, ..)`)
//! so that fluorescence slides — whose filters are stored in distinct Mirax
//! "filter levels" — can be read one filter at a time. Grep `EXTENSION` to see
//! every such site.
//!
//! Everything NOT marked `EXTENSION` is meant to mirror the C driver exactly
//! (including its integer-truncation quirks — see `tile::compute_base_dimensions`),
//! and a divergence there is a bug to fix, not a feature to keep.
//!
//! Key invariant the extension preserves: for an ordinary brightfield slide
//! (no filter levels) the channels are simply `[R, G, B]` drawn from filter
//! level 0, and the level/dimension math is shared and untouched — so the
//! channel feature does not alter geometry parity with the C driver.

pub mod index;
pub mod slidedat;
pub mod tile;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::cache::{CachedTile, TileCache};
use crate::compressed::{
    mode_allowed, CompressedBytes, CompressedExtractionConstraint, CompressedExtractionSupport,
    CompressedLevelInfo, CompressedTile, CompressedTileMode, JpegColorSpace, LossyCodec,
};
use crate::decode::compositor::RgbBlit;
use crate::decode::{self, ImageFormat};
use crate::error::{OpenSlideError, Result};
use crate::format::tiff::OpenslideHash;
use crate::format::SlideBackend;
use crate::grid::{TileEntry, TileGrid};
use crate::pixel::{GrayImage, RgbaImage};
use crate::properties;
use crate::util::_openslide_format_double as format_float;

use self::index::{HierEntry, IndexFile};
use self::slidedat::SlideDat;
use self::tile::{compute_base_dimensions, compute_zoom_level_params, Image, MiraxLevel, Tile};

/// Check whether a path looks like a Mirax .mrxs slide.
pub fn detect(path: &Path) -> bool {
    let ext = path.extension().and_then(|e| e.to_str());
    if ext != Some("mrxs") {
        return false;
    }
    if !path.is_file() {
        return false;
    }
    let dirname = path.with_extension("");
    dirname.join("Slidedat.ini").is_file()
}

/// Try to open a Mirax slide, returning a SlideBackend.
pub(crate) fn open(path: &Path) -> Result<Box<dyn SlideBackend>> {
    if !detect(path) {
        return Err(OpenSlideError::UnsupportedFormat("Not a Mirax file".into()));
    }

    let dirname = path.with_extension("");
    let slide = MiraxSlide::open(&dirname)?;
    Ok(Box::new(slide))
}

/// EXTENSION (not in C OpenSlide): describes how to read a single logical
/// filter channel. The C driver has no channel concept; this maps each exposed
/// channel to (a Mirax filter level, an RGB plane within that level's tiles).
#[derive(Debug, Clone)]
struct ChannelMapping {
    /// Filter name (e.g. "DAPI-5060C-ZHE-ZERO")
    name: String,
    /// Which RGB channel to extract after decoding the tile JPEG (0=R, 1=G, 2=B)
    rgb_channel: u32,
    /// Index into `filter_level_grids` for this channel's tile data.
    filter_level_idx: usize,
}

/// The Mirax slide backend.
struct MiraxSlide {
    /// Zoom level data, indexed by filter level then zoom level.
    ///
    /// EXTENSION (not in C OpenSlide): the C driver keeps a single stack of
    /// levels. Here the outer Vec holds one stack PER Mirax filter level
    /// (index 0 = FilterLevel_0 = the primary/brightfield data), so fluorescence
    /// filters can be addressed separately. For a brightfield slide this Vec has
    /// length 1 and behaves exactly like the C driver.
    filter_level_grids: Vec<Vec<MiraxLevelData>>,
    /// EXTENSION (not in C OpenSlide): mapping from logical channel index to
    /// filter level + RGB channel. See [`ChannelMapping`].
    channels: Vec<ChannelMapping>,
    properties: HashMap<String, String>,
    datafile_paths: Vec<PathBuf>,
    associated_images: HashMap<String, AssociatedImageInfo>,
    cache: Arc<TileCache>,
    cache_binding_id: u64,
}

struct MiraxLevelData {
    level: MiraxLevel,
    grid: TileGrid,
}

struct AssociatedImageInfo {
    fileno: i32,
    offset: i32,
    size: i32,
    width: u32,
    height: u32,
}

fn mirax_hier_entries_or_extension_end<T>(
    result: Result<T>,
    is_primary_hierarchy: bool,
) -> Result<Option<T>> {
    match result {
        Ok(entries) => Ok(Some(entries)),
        Err(err) if is_primary_hierarchy => Err(err),
        Err(_) => Ok(None),
    }
}

/// Level 0 pixel positions of the camera images, by column and row.
struct SlidePositions {
    across: i32,
    down: i32,
    source: PositionSource,
}

enum PositionSource {
    /// From the file, row by row
    Table(Vec<(i32, i32)>),
    /// No position map: multiples of the size of a camera image, less the overlap
    Nominal { advance_x: f64, advance_y: f64 },
}

impl SlidePositions {
    fn get(&self, xp: i32, yp: i32) -> Option<(i32, i32)> {
        if xp >= self.across || yp >= self.down {
            return None;
        }
        match &self.source {
            PositionSource::Table(positions) => positions
                .get(yp as usize * self.across as usize + xp as usize)
                .copied(),
            PositionSource::Nominal {
                advance_x,
                advance_y,
            } => Some((
                (f64::from(xp) * advance_x) as i32,
                (f64::from(yp) * advance_y) as i32,
            )),
        }
    }
}

/// Images of a zoom level that have at least one active camera position, by image
/// coordinates in units of `image_concat`.
///
/// Going through the active positions, rather than through those of each image,
/// keeps to the positions of the slide (OPENSLIDE-B027).
fn images_with_active_positions(
    active_positions: &HashSet<(i32, i32)>,
    params: &tile::ZoomLevelParams,
    image_divisions: i32,
) -> HashSet<(i64, i64)> {
    let concat = i64::from(params.image_concat);
    let divisions = i64::from(image_divisions);
    // Image i has positions i * concat / divisions and up
    let image = |position: i32| {
        let position = i64::from(position);
        let i = ((position + 1) * divisions - 1) / concat;
        (position < i * concat / divisions + i64::from(params.positions_per_tile)).then_some(i)
    };
    active_positions
        .iter()
        .filter_map(|&(xp, yp)| Some((image(xp)?, image(yp)?)))
        .collect()
}

/// Read the slide position buffer from raw data.
///
/// Each record is 9 bytes: 1 byte flag + 4 byte x + 4 byte y (little-endian).
fn read_slide_position_buffer(data: &[u8], level_0_image_concat: i32) -> Result<Vec<(i32, i32)>> {
    const RECORD_SIZE: usize = 9;
    if !data.len().is_multiple_of(RECORD_SIZE) {
        return Err(OpenSlideError::Format("Unexpected buffer size".into()));
    }

    let count = data.len() / RECORD_SIZE;
    let mut positions = Vec::with_capacity(count);

    for i in 0..count {
        let base = i * RECORD_SIZE;
        let flag = data[base];
        if flag & 0xfe != 0 {
            return Err(OpenSlideError::Format(format!(
                "Unexpected flag value ({flag})"
            )));
        }

        let x = i32::from_le_bytes([
            data[base + 1],
            data[base + 2],
            data[base + 3],
            data[base + 4],
        ]);
        let y = i32::from_le_bytes([
            data[base + 5],
            data[base + 6],
            data[base + 7],
            data[base + 8],
        ]);

        positions.push(
            x.checked_mul(level_0_image_concat)
                .zip(y.checked_mul(level_0_image_concat))
                .ok_or_else(|| {
                    OpenSlideError::Format(format!("Slide position ({x}, {y}) is too large"))
                })?,
        );
    }

    Ok(positions)
}

/// Read raw data from a data file at a given offset.
fn read_record_data(path: &Path, offset: i64, size: i64) -> Result<Vec<u8>> {
    if offset < 0 || size < 0 {
        return Err(OpenSlideError::Format(format!(
            "Negative record offset/size: offset={}, size={}",
            offset, size
        )));
    }

    crate::util::read_file_range(path, offset as u64, size as u64)
}

#[cfg(test)]
fn read_record_data_to_end(path: &Path, offset: i64) -> Result<Vec<u8>> {
    if offset < 0 {
        return Err(OpenSlideError::Format(format!(
            "Negative record offset: offset={}",
            offset
        )));
    }

    let mut file = crate::util::_openslide_fopen(path)?;
    let file_len = crate::util::_openslide_fsize(&mut file)?;
    let offset = u64::try_from(offset)
        .map_err(|_| OpenSlideError::Format(format!("Negative record offset: offset={offset}")))?;
    let file_len = u64::try_from(file_len)
        .map_err(|_| OpenSlideError::Format(format!("Negative file size: file_len={file_len}")))?;
    let len = file_len.checked_sub(offset).ok_or_else(|| {
        OpenSlideError::Format(format!(
            "Record offset extends outside file: offset={}, file_len={}",
            offset, file_len
        ))
    })?;
    crate::util::read_file_range(path, offset, len)
}

fn validate_datafile_index(fileno: i32, datafile_count: usize, context: &str) -> Result<i32> {
    if fileno < 0 || fileno as usize >= datafile_count {
        return Err(OpenSlideError::Format(format!(
            "Invalid fileno for {context}"
        )));
    }
    Ok(fileno)
}

fn mirax_quickhash1_with_slidedat(dirname: &Path) -> Result<OpenslideHash> {
    let mut quickhash1 = OpenslideHash::openslide_hash_quickhash1_create();
    let slidedat_path = dirname.join("Slidedat.ini");
    let mut slidedat_file = crate::util::_openslide_fopen(&slidedat_path)?;
    let slidedat_len = u64::try_from(crate::util::_openslide_fsize(&mut slidedat_file)?)
        .map_err(|_| OpenSlideError::Format("Negative Slidedat.ini size".into()))?;
    quickhash1.openslide_hash_file_part(&slidedat_path, 0, slidedat_len)?;
    Ok(quickhash1)
}

fn mirax_quickhash1_add_tile(
    quickhash1: &mut OpenslideHash,
    datafile_paths: &[PathBuf],
    entry: &HierEntry,
) -> Result<()> {
    let fileno = validate_datafile_index(entry.fileno, datafile_paths.len(), "quickhash tile")?;
    if entry.offset < 0 || entry.length < 0 {
        return Err(OpenSlideError::Format(
            "Negative Mirax quickhash tile offset/length".into(),
        ));
    }
    quickhash1.openslide_hash_file_part(
        &datafile_paths[fileno as usize],
        entry.offset as u64,
        entry.length as u64,
    )
}

impl MiraxSlide {
    fn open(dirname: &Path) -> Result<Self> {
        // Parse Slidedat.ini
        let sd = SlideDat::parse(dirname)?;

        let images_x = sd.general.images_x;
        let images_y = sd.general.images_y;
        let image_divisions = sd.general.image_divisions;
        let zoom_level_count = sd.hierarchical.zoom_levels;

        // Open Index.dat
        let index_path = dirname.join(&sd.hierarchical.index_filename);
        let mut index = IndexFile::open(&index_path, &sd.general.slide_id)?;

        // Compute zoom level params
        let concat_exponents: Vec<i32> = sd.zoom_levels.iter().map(|z| z.concat_exponent).collect();
        let image_widths: Vec<i32> = sd.zoom_levels.iter().map(|z| z.image_w).collect();
        let image_heights: Vec<i32> = sd.zoom_levels.iter().map(|z| z.image_h).collect();
        let overlaps_x: Vec<f64> = sd.zoom_levels.iter().map(|z| z.overlap_x).collect();
        let overlaps_y: Vec<f64> = sd.zoom_levels.iter().map(|z| z.overlap_y).collect();

        let has_position_data = sd.hierarchical.nonhier_offsets.vimslide_position != -1
            || sd.hierarchical.nonhier_offsets.stitching_position != -1;
        let has_overlaps = sd.zoom_levels[0].overlap_x != 0.0 || sd.zoom_levels[0].overlap_y != 0.0;

        let zoom_params = compute_zoom_level_params(
            &concat_exponents,
            image_divisions,
            &image_widths,
            &image_heights,
            &overlaps_x,
            &overlaps_y,
            has_position_data,
            has_overlaps,
        )?;

        let mut quickhash1 = mirax_quickhash1_with_slidedat(dirname)?;

        // Compute base dimensions
        let (base_w, base_h) = compute_base_dimensions(
            images_x,
            images_y,
            image_divisions,
            sd.zoom_levels[0].image_w,
            sd.zoom_levels[0].image_h,
            sd.zoom_levels[0].overlap_x,
            sd.zoom_levels[0].overlap_y,
        );

        // Read slide positions
        let slide_positions = Self::load_slide_positions(&sd, &mut index, &zoom_params)?;

        // --- EXTENSION (not in C OpenSlide): filter-level discovery ---
        //
        // The C driver reads only the "Slide zoom level" hierarchy. Here we
        // additionally address the filter levels so each fluorescence channel's
        // tiles can be found.
        //
        // The address of a tile block is *computed*, not searched for: the
        // hierarchical root table is the cross product of every hierarchy
        // (SlideDat::hier_entry), and a channel names its own container level in
        // DATA_IN_THIS_FILTER_LEVEL. Earlier revisions probed the table for
        // blocks whose entries "looked like" tile data; that happened to work on
        // the common layout and silently read a neighbouring hierarchy's records
        // on others.
        let filter_channels = sd.filter_channels.clone();

        // The distinct container levels, in ascending order. A brightfield slide
        // yields exactly [0], so the loops below collapse to the C behaviour.
        let mut filter_levels: Vec<i32> = filter_channels
            .iter()
            .map(|fc| fc.filter_level_index)
            .collect();
        filter_levels.sort_unstable();
        filter_levels.dedup();
        if filter_levels.is_empty() {
            filter_levels.push(0);
        }
        // --- end EXTENSION ---

        // Build tile grids for each filter level.
        // EXTENSION (not in C OpenSlide): the outer loop runs once per filter
        // level. For a brightfield slide `filter_level_hier_offsets == [0]`, so
        // this builds the single level stack the C driver builds. The tile
        // placement inside the loop mirrors the C driver.
        let mut filter_level_grids: Vec<Vec<MiraxLevelData>> = Vec::new();

        for (filter_slot, &filter_level) in filter_levels.iter().enumerate() {
            // Build empty levels
            let mut levels = Vec::with_capacity(zoom_level_count as usize);
            for i in 0..zoom_level_count as usize {
                let zs = &sd.zoom_levels[i];
                let lp = &zoom_params[i];

                let level = MiraxLevel {
                    width: base_w / lp.image_concat as i64,
                    height: base_h / lp.image_concat as i64,
                    downsample: lp.image_concat as f64 / zoom_params[0].image_concat as f64,
                    image_width: zs.image_w,
                    image_height: zs.image_h,
                    tile_w: zs.image_w as f64 / lp.tiles_per_image as f64,
                    tile_h: zs.image_h as f64 / lp.tiles_per_image as f64,
                    image_format: zs.image_format,
                    params: lp.clone(),
                };

                let grid = TileGrid::new(lp.tile_advance_x, lp.tile_advance_y);
                levels.push(MiraxLevelData { level, grid });
            }

            // Read hierarchical entries for this filter level's zoom levels.
            // For FilterLevel_0 (offset 0), read records 0..zoom_level_count.
            // For FilterLevel_1 (e.g. offset 20), read records 20..20+zoom_level_count.
            // Only read as many zoom levels as we have entries for.
            let mut image_number: i32 = 0;
            let mut active_positions = HashSet::new();

            for zoom_level in 0..zoom_level_count as usize {
                // Cross-product address, not a running offset (spec §5.3).
                let entry = sd.hier_entry(&sd.level_vector(zoom_level as i32, filter_level))?;
                let is_primary = filter_slot == 0;
                let entries = match mirax_hier_entries_or_extension_end(
                    index.hier_records(entry),
                    is_primary,
                )? {
                    Some(entries) => entries,
                    None => continue, // this filter level has no tiles here
                };

                let lp = &zoom_params[zoom_level];
                let active_images = if zoom_level > 0 && lp.positions_per_tile > 1 {
                    images_with_active_positions(&active_positions, lp, image_divisions)
                } else {
                    HashSet::new()
                };

                for entry in &entries {
                    let x = entry.image_index % images_x;
                    let y = entry.image_index / images_x;

                    if y >= images_y {
                        return Err(OpenSlideError::Format(format!(
                            "y ({y}) outside of bounds for zoom level ({zoom_level})"
                        )));
                    }
                    if x % lp.image_concat != 0 {
                        return Err(OpenSlideError::Format(format!(
                            "x ({x}) not correct multiple for zoom level ({zoom_level})"
                        )));
                    }
                    if y % lp.image_concat != 0 {
                        return Err(OpenSlideError::Format(format!(
                            "y ({y}) not correct multiple for zoom level ({zoom_level})"
                        )));
                    }
                    if usize::try_from(entry.fileno)
                        .ok()
                        .is_none_or(|fileno| fileno >= sd.datafile_paths.len())
                    {
                        return Err(OpenSlideError::Format("Invalid fileno".into()));
                    }
                    if is_primary && zoom_level == zoom_level_count as usize - 1 {
                        mirax_quickhash1_add_tile(&mut quickhash1, &sd.datafile_paths, entry)?;
                    }

                    let image = Arc::new(Image {
                        fileno: entry.fileno,
                        offset: entry.offset,
                        length: entry.length,
                        imageno: image_number,
                    });
                    image_number += 1;

                    let tile_w = levels[zoom_level].level.tile_w;
                    let tile_h = levels[zoom_level].level.tile_h;

                    for yi in 0..lp.tiles_per_image {
                        let yy = y.saturating_add(yi * image_divisions);
                        if yy >= images_y {
                            break;
                        }

                        for xi in 0..lp.tiles_per_image {
                            let xx = x.saturating_add(xi * image_divisions);
                            if xx >= images_x {
                                break;
                            }

                            let xp = xx / image_divisions;
                            let yp = yy / image_divisions;
                            let position = slide_positions.get(xp, yp);

                            // A tile whose level step is no larger than the FOV
                            // division count lies wholly inside one camera FOV.
                            let inside_one_fov = lp.image_concat <= image_divisions;

                            // For the primary filter level, use the position
                            // buffer and active_positions filtering.
                            // For secondary filter levels, place tiles directly
                            // on a simple grid (the position buffer may not
                            // cover these tiles).
                            if is_primary {
                                if zoom_level == 0 {
                                    if position.is_none() {
                                        return Err(OpenSlideError::Format(format!(
                                            "Image ({xx}, {yy}) is outside of the slide \
                                             position map"
                                        )));
                                    }
                                    if position == Some((0, 0)) && (xp != 0 || yp != 0) {
                                        continue;
                                    }
                                    active_positions.insert((xp, yp));
                                } else {
                                    let found = if lp.positions_per_tile > 1 {
                                        active_images.contains(&(
                                            i64::from(x / lp.image_concat),
                                            i64::from(y / lp.image_concat),
                                        ))
                                    } else {
                                        active_positions.contains(&(xp, yp))
                                    };
                                    if !found {
                                        continue;
                                    }
                                }
                            }

                            // Where a tile goes depends on the level.
                            // (`inside_one_fov` is computed above.)
                            //
                            // A tile whose level step is no larger than the FOV
                            // division count lies wholly inside one camera FOV,
                            // and is placed from that FOV's measured position.
                            //
                            // Above that a tile spans whole FOVs, and the stored
                            // pixels are *already* a downsample of the nominal
                            // grid — the reduced pyramid is built from the
                            // seam-duplicated mosaic, not from the stitched
                            // image. Scaling a FOV position there applies a
                            // correction the pixels do not have, and stretches
                            // the level relative to level 0.
                            let (pos_x, pos_y) =
                                if let Some((fov_x, fov_y)) = position.filter(|_| inside_one_fov) {
                                    let image0_w = i64::from(levels[0].level.image_width);
                                    let image0_h = i64::from(levels[0].level.image_height);
                                    let pos0_x = i64::from(fov_x)
                                        + image0_w * i64::from(xx - xp * image_divisions);
                                    let pos0_y = i64::from(fov_y)
                                        + image0_h * i64::from(yy - yp * image_divisions);
                                    (
                                        pos0_x as f64 / lp.image_concat as f64,
                                        pos0_y as f64 / lp.image_concat as f64,
                                    )
                                } else if inside_one_fov {
                                    // No position for this cell: fall back to the
                                    // advance grid, which honours the overlap.
                                    let tile_col = (x / lp.tile_count_divisor + xi) as f64;
                                    let tile_row = (y / lp.tile_count_divisor + yi) as f64;
                                    (tile_col * lp.tile_advance_x, tile_row * lp.tile_advance_y)
                                } else {
                                    // Nominal grid: tile index × tile size, with no
                                    // overlap subtracted.
                                    let tile_col = (x / lp.tile_count_divisor + xi) as f64;
                                    let tile_row = (y / lp.tile_count_divisor + yi) as f64;
                                    (tile_col * tile_w, tile_row * tile_h)
                                };

                            let tile_col = (x / lp.tile_count_divisor + xi) as i64;
                            let tile_row = (y / lp.tile_count_divisor + yi) as i64;

                            let offset_x = pos_x - (tile_col as f64 * lp.tile_advance_x);
                            let offset_y = pos_y - (tile_row as f64 * lp.tile_advance_y);

                            let tile = Tile {
                                image: Arc::clone(&image),
                                src_x: tile_w * xi as f64,
                                src_y: tile_h * yi as f64,
                            };

                            levels[zoom_level].grid.add_tile(
                                tile_col, tile_row, offset_x, offset_y, tile_w, tile_h, tile,
                            );
                        }
                    }
                }
            }

            filter_level_grids.push(levels);
        }

        // ===================== EXTENSION (not in C OpenSlide) =====================
        // Everything from here to "end EXTENSION: channel mapping" builds the
        // logical-channel table. The C driver has no equivalent — it always
        // composites tiles to RGBA. Do not delete this to match the C source.
        //
        // A channel occupies one component slot of the tiles of its container
        // filter level. The slot is STORING_CHANNEL_NUMBER, and it indexes the
        // decoder's memory order — which for the ordinary chroma-subsampled
        // JPEG tile is BGR, so the RGB plane is `2 - slot`. Neither the slot nor
        // the container is guessed; both come from the slide's own keys.
        //
        // IMAGE_FORMAT does not decide the component order: the scanner can emit
        // a 4:4:4 tile under `JPEG` and a subsampled one under `JPEG_RGB`. The
        // tile's own bitstream decides, so we test one tile per filter level.
        let mut level_is_bgr: HashMap<i32, bool> = HashMap::new();
        for &filter_level in &filter_levels {
            let bgr = (|| -> Option<bool> {
                let entry = sd.hier_entry(&sd.level_vector(0, filter_level)).ok()?;
                let entries = index.hier_records(entry).ok()?;
                let probe = entries.iter().find(|e| e.length > 0)?;
                let path = sd.datafile_paths.get(probe.fileno as usize)?;
                let data = read_record_data(path, probe.offset as i64, probe.length as i64).ok()?;
                decode::tile_is_bgr(sd.zoom_levels[0].image_format, &data)
            })();
            // With no tile to inspect, fall back to the format's usual order.
            level_is_bgr.insert(
                filter_level,
                bgr.unwrap_or_else(|| {
                    decode::format_is_bgr_by_default(sd.zoom_levels[0].image_format)
                }),
            );
        }

        // An exported brightfield slide has one filter, which stands for all
        // three colours and not for the slot it names.
        let is_color = match filter_channels.as_slice() {
            [] => true,
            [_] => sd.general.slide_type.as_deref() == Some("SLIDE_TYPE_BRIGHTFIELD"),
            _ => false,
        };
        let channels: Vec<ChannelMapping> = if is_color {
            // Three channels in slots 0, 1, 2 of every tile. Name them after
            // the colour the slot resolves to.
            let bgr = *level_is_bgr.get(&filter_levels[0]).unwrap_or(&true);
            (0..3u32)
                .map(|slot| {
                    let plane = if bgr { 2 - slot } else { slot };
                    ChannelMapping {
                        name: ["Red", "Green", "Blue"][plane as usize].into(),
                        rgb_channel: plane,
                        filter_level_idx: 0,
                    }
                })
                .collect()
        } else {
            filter_channels
                .iter()
                .map(|fc| {
                    let bgr = *level_is_bgr.get(&fc.filter_level_index).unwrap_or(&true);
                    let filter_level_idx = filter_levels
                        .iter()
                        .position(|&l| l == fc.filter_level_index)
                        .unwrap_or(0);
                    ChannelMapping {
                        name: fc.name.clone(),
                        rgb_channel: fc.plane(bgr),
                        filter_level_idx,
                    }
                })
                .collect()
        };
        // =================== end EXTENSION: channel mapping ===================

        // Build properties
        let mut props = sd.raw_properties;
        props.insert(properties::PROPERTY_VENDOR.into(), "mirax".into());
        props.insert(
            properties::PROPERTY_MPP_X.into(),
            format_float(sd.zoom_levels[0].mpp_x),
        );
        props.insert(
            properties::PROPERTY_MPP_Y.into(),
            format_float(sd.zoom_levels[0].mpp_y),
        );
        if let Some(objective_magnification) = sd.general.objective_magnification {
            props.insert(
                properties::PROPERTY_OBJECTIVE_POWER.into(),
                objective_magnification.to_string(),
            );
        }
        let fill = sd.zoom_levels[0].fill_rgb;
        props.insert(
            properties::PROPERTY_BACKGROUND_COLOR.into(),
            format_mirax_background_color(fill),
        );
        if let Some(quickhash1) = quickhash1.openslide_hash_get_string() {
            props.insert(properties::PROPERTY_QUICKHASH1.into(), quickhash1);
        }
        add_level_properties(&mut props, filter_level_grids.first().map(Vec::as_slice));

        // Bounds of the scanned (non-background) region, derived from the
        // populated tiles of the primary filter level's level 0. Matches the
        // reference OpenSlide `_openslide_set_bounds_props_from_grid`:
        //   x = floor(left), width = ceil(left + w) - floor(left), etc.
        if let Some((bx, by, bw, bh)) = filter_level_grids
            .first()
            .and_then(|levels| levels.first())
            .and_then(|l0| l0.grid.bounds())
        {
            crate::util::_openslide_set_bounds_props_from_grid_bounds(&mut props, (bx, by, bw, bh));
        }

        // Associated images info
        let mut associated_images = HashMap::new();
        let offsets = &sd.hierarchical.nonhier_offsets;
        for (name, recordno) in [
            ("macro", offsets.macro_image),
            ("label", offsets.label_image),
            ("thumbnail", offsets.thumbnail_image),
        ] {
            if recordno >= 0 {
                let record = index
                    .nonhier_record_at(recordno, 0)
                    .map_err(|err| {
                        OpenSlideError::Format(format!(
                            "Cannot read {name} associated image: {err}"
                        ))
                    })?
                    .ok_or_else(|| {
                        OpenSlideError::Format(format!("No {name} associated image record"))
                    })?;
                let fileno = validate_datafile_index(
                    record.fileno,
                    sd.datafile_paths.len(),
                    "associated image",
                )?;
                let data = read_record_data(
                    &sd.datafile_paths[fileno as usize],
                    record.offset as i64,
                    record.size as i64,
                )?;
                let decoded = decode::decode_to_rgba(ImageFormat::Jpeg, &data).map_err(|err| {
                    OpenSlideError::Format(format!("Cannot read {name} associated image: {err}"))
                })?;
                props.insert(
                    properties::associated_width(name),
                    decoded.width.to_string(),
                );
                props.insert(
                    properties::associated_height(name),
                    decoded.height.to_string(),
                );
                associated_images.insert(
                    name.to_string(),
                    AssociatedImageInfo {
                        fileno,
                        offset: record.offset,
                        size: record.size,
                        width: decoded.width,
                        height: decoded.height,
                    },
                );
            }
        }

        let cache = Arc::new(TileCache::new());
        let cache_binding_id = cache.next_binding_id();

        Ok(MiraxSlide {
            filter_level_grids,
            channels,
            properties: props,
            datafile_paths: sd.datafile_paths,
            associated_images,
            cache,
            cache_binding_id,
        })
    }

    fn load_slide_positions(
        sd: &SlideDat,
        index: &mut IndexFile,
        zoom_params: &[tile::ZoomLevelParams],
    ) -> Result<SlidePositions> {
        let image_divisions = sd.general.image_divisions;
        let offsets = &sd.hierarchical.nonhier_offsets;

        // The compressed stitching layer wins when it declares a version; the
        // uncompressed VIMSLIDE_POSITION_BUFFER is the fallback. A slide can
        // carry both.
        let use_stitching = offsets.stitching_position != -1 && offsets.stitching_is_compressed;
        let record_no = if use_stitching {
            offsets.stitching_position
        } else if offsets.vimslide_position != -1 {
            offsets.vimslide_position
        } else {
            offsets.stitching_position
        };

        if record_no != -1 {
            // The position table is the record at x = 0; x >= 1 are the
            // per-focus-layer intensity-correction tables.
            let record = index
                .nonhier_record_at(record_no, 0)?
                .ok_or_else(|| OpenSlideError::Format("No position record".into()))?;

            if record.fileno < 0 || record.fileno as usize >= sd.datafile_paths.len() {
                return Err(OpenSlideError::Format(
                    "Invalid fileno in position record".into(),
                ));
            }

            let raw_data = read_record_data(
                &sd.datafile_paths[record.fileno as usize],
                record.offset as i64,
                record.size as i64,
            )?;

            // Only whole camera images have a record, so an image at the right or
            // bottom edge can be outside of the map
            let across = sd.general.images_x / image_divisions;
            let down = sd.general.images_y / image_divisions;
            let slide_position_buffer_size = 9 * across as usize * down as usize;

            let data = if record_no == offsets.stitching_position {
                crate::util::_openslide_inflate_buffer(&raw_data, slide_position_buffer_size)
                    .map_err(|e| {
                        OpenSlideError::Format(format!("Error decompressing position buffer: {e}"))
                    })?
            } else {
                if raw_data.len() != slide_position_buffer_size {
                    return Err(OpenSlideError::Format(
                        "Slide position file not of the expected size".into(),
                    ));
                }
                raw_data
            };

            Ok(SlidePositions {
                across,
                down,
                source: PositionSource::Table(read_slide_position_buffer(
                    &data,
                    zoom_params[0].image_concat,
                )?),
            })
        } else {
            // No position map -- use our own values. They are not limited to whole
            // camera images, so round up.
            let level0 = &sd.zoom_levels[0];
            Ok(SlidePositions {
                across: (sd.general.images_x - 1) / image_divisions + 1,
                down: (sd.general.images_y - 1) / image_divisions + 1,
                source: PositionSource::Nominal {
                    advance_x: f64::from(level0.image_w) * f64::from(image_divisions)
                        - level0.overlap_x,
                    advance_y: f64::from(level0.image_h) * f64::from(image_divisions)
                        - level0.overlap_y,
                },
            })
        }
    }

    /// EXTENSION (not in C OpenSlide): decode a tile and return a single RGB
    /// plane as grayscale. The C driver decodes tiles straight into the RGBA
    /// output buffer; here we decode to RGB (cached) and pick `channel`'s plane
    /// so callers can read one filter/channel at a time.
    fn decode_tile_channel(
        &self,
        tile: &Tile,
        filter_level_idx: usize,
        level: u32,
        image_format: ImageFormat,
        image_width: u32,
        image_height: u32,
        channel: u32,
    ) -> Result<GrayImage> {
        let rgb_tile = self.decode_tile_rgb(
            tile,
            filter_level_idx,
            level,
            image_format,
            image_width,
            image_height,
        )?;

        // Extract the requested channel
        let pixel_count = rgb_tile.width as usize * rgb_tile.height as usize;
        let ch = channel.min(2) as usize;
        let mut gray = Vec::with_capacity(pixel_count);
        for pixel in rgb_tile.rgb.as_chunks::<3>().0.iter() {
            gray.push(pixel[ch]);
        }
        Ok(GrayImage {
            width: rgb_tile.width,
            height: rgb_tile.height,
            data: gray,
        })
    }

    fn decode_tile_rgb(
        &self,
        tile: &Tile,
        filter_level_idx: usize,
        level: u32,
        image_format: ImageFormat,
        image_width: u32,
        image_height: u32,
    ) -> Result<CachedTile> {
        let imageno = tile.image.imageno;
        if let Some(cached) = self.cache.get(
            self.cache_binding_id,
            filter_level_idx,
            level,
            i64::from(imageno),
        ) {
            return Ok(cached);
        }

        let fileno = tile.image.fileno;
        if fileno < 0 || fileno as usize >= self.datafile_paths.len() {
            return Err(OpenSlideError::Format(format!(
                "Invalid data file number {}",
                fileno
            )));
        }
        let datafile_path = &self.datafile_paths[fileno as usize];
        let (rgb, width, height) = match image_format {
            ImageFormat::Jpeg => decode::decode_rgb_region_from_file(
                image_format,
                datafile_path,
                tile.image.offset as u64,
                0,
                0,
                image_width,
                image_height,
            )?,
            _ => {
                let data = read_record_data(
                    datafile_path,
                    tile.image.offset as i64,
                    tile.image.length as i64,
                )?;
                decode::decode_rgb_libjpeg(image_format, &data)?
            }
        };
        let cached = CachedTile {
            width,
            height,
            rgb: rgb.into(),
        };
        self.cache.put(
            self.cache_binding_id,
            filter_level_idx,
            level,
            i64::from(imageno),
            cached.clone(),
        );
        Ok(cached)
    }

    fn compressed_level_info_impl(&self, level_index: u32) -> Result<CompressedExtractionSupport> {
        let Some(level_data) = self
            .filter_level_grids
            .first()
            .and_then(|levels| levels.get(level_index as usize))
        else {
            return Err(OpenSlideError::InvalidArgument(format!(
                "Invalid level {level_index}"
            )));
        };
        if level_data.level.image_format != ImageFormat::Jpeg {
            return Ok(CompressedExtractionSupport::NotSupported {
                reason: mirax_compressed_unsupported_reason(level_data),
            });
        }
        let Some((tile_width, tile_height)) = mirax_level_tile_dimensions(&level_data.level) else {
            return Ok(CompressedExtractionSupport::NotSupported {
                reason: "MIRAX level has invalid tile dimensions; use read_region instead".into(),
            });
        };
        let width = u64::try_from(level_data.level.width)
            .map_err(|_| OpenSlideError::Format("MIRAX level has negative width".into()))?;
        let height = u64::try_from(level_data.level.height)
            .map_err(|_| OpenSlideError::Format("MIRAX level has negative height".into()))?;
        Ok(CompressedExtractionSupport::Supported(
            CompressedLevelInfo {
                level: level_index,
                width,
                height,
                tile_width,
                tile_height,
                tiles_across: width.div_ceil(u64::from(tile_width)),
                tiles_down: height.div_ceil(u64::from(tile_height)),
                codec: LossyCodec::Jpeg {
                    color_space: JpegColorSpace::YCbCr,
                    subsampling: None,
                },
                modes: vec![
                    CompressedTileMode::OriginalBytes,
                    CompressedTileMode::DerivedLosslessJpeg,
                ],
                constraints: vec![
                    CompressedExtractionConstraint::RequiresCustomZarrCodec,
                    CompressedExtractionConstraint::EdgeTilesMayBePartial,
                ],
            },
        ))
    }

    fn read_compressed_tile_impl(
        &self,
        level_index: u32,
        col: u64,
        row: u64,
        preferred_modes: &[CompressedTileMode],
    ) -> Result<CompressedTile> {
        let level_data = self
            .filter_level_grids
            .first()
            .and_then(|levels| levels.get(level_index as usize))
            .ok_or_else(|| {
                OpenSlideError::InvalidArgument(format!("Invalid level {level_index}"))
            })?;
        if level_data.level.image_format != ImageFormat::Jpeg {
            return Err(OpenSlideError::UnsupportedFormat(
                mirax_compressed_unsupported_reason(level_data),
            ));
        }
        let col_i64 = i64::try_from(col)
            .map_err(|_| OpenSlideError::InvalidArgument("MIRAX tile column overflow".into()))?;
        let row_i64 = i64::try_from(row)
            .map_err(|_| OpenSlideError::InvalidArgument("MIRAX tile row overflow".into()))?;
        let Some(entry) = level_data.grid.get_tile(col_i64, row_i64) else {
            return Err(OpenSlideError::UnsupportedFormat(
                "MIRAX tile is missing and cannot be emitted as original lossy bytes".into(),
            ));
        };
        let mode = mirax_compressed_tile_mode(level_data, entry, preferred_modes)?;
        let image = &entry.tile.image;
        if image.fileno < 0 || image.fileno as usize >= self.datafile_paths.len() {
            return Err(OpenSlideError::Format(format!(
                "Invalid data file number {}",
                image.fileno
            )));
        }
        if image.offset < 0 || image.length <= 0 {
            return Err(OpenSlideError::UnsupportedFormat(
                "MIRAX tile has no bounded JPEG record range".into(),
            ));
        }
        let (tile_width, tile_height) =
            mirax_level_tile_dimensions(&level_data.level).ok_or_else(|| {
                OpenSlideError::UnsupportedFormat(
                    "MIRAX level has invalid tile dimensions; use read_region instead".into(),
                )
            })?;
        let record_width = u32::try_from(level_data.level.image_width)
            .map_err(|_| OpenSlideError::Format("MIRAX JPEG record has negative width".into()))?;
        let record_height = u32::try_from(level_data.level.image_height)
            .map_err(|_| OpenSlideError::Format("MIRAX JPEG record has negative height".into()))?;
        let (width, height) = match mode {
            CompressedTileMode::OriginalBytes => (record_width, record_height),
            CompressedTileMode::DerivedLosslessJpeg => (
                mirax_f64_to_u32(entry.w, "width")?,
                mirax_f64_to_u32(entry.h, "height")?,
            ),
        };
        Ok(CompressedTile {
            level: level_index,
            col,
            row,
            origin_x: mirax_tile_origin(
                col_i64,
                level_data.grid.tile_advance_x,
                entry.offset_x,
                "x",
            )?,
            origin_y: mirax_tile_origin(
                row_i64,
                level_data.grid.tile_advance_y,
                entry.offset_y,
                "y",
            )?,
            width,
            height,
            nominal_tile_width: tile_width,
            nominal_tile_height: tile_height,
            codec: LossyCodec::Jpeg {
                color_space: JpegColorSpace::YCbCr,
                subsampling: None,
            },
            mode,
            bytes: match mode {
                CompressedTileMode::OriginalBytes => CompressedBytes::FileRange {
                    path: self.datafile_paths[image.fileno as usize].clone(),
                    offset: image.offset as u64,
                    length: image.length as u64,
                },
                CompressedTileMode::DerivedLosslessJpeg => {
                    let path = &self.datafile_paths[image.fileno as usize];
                    let data = read_record_data(path, image.offset as i64, image.length as i64)?;
                    CompressedBytes::Owned(decode::jpeg_crop::lossless_crop_jpeg(
                        &data,
                        mirax_f64_to_u32(entry.tile.src_x, "source x")?,
                        mirax_f64_to_u32(entry.tile.src_y, "source y")?,
                        mirax_f64_to_u32(entry.w, "width")?,
                        mirax_f64_to_u32(entry.h, "height")?,
                    )?)
                }
            },
        })
    }
}

fn mirax_level_tile_dimensions(level: &MiraxLevel) -> Option<(u32, u32)> {
    if level.tile_w <= 0.0 || level.tile_h <= 0.0 {
        return None;
    }
    let width = level.tile_w.ceil();
    let height = level.tile_h.ceil();
    if width > f64::from(u32::MAX) || height > f64::from(u32::MAX) {
        return None;
    }
    Some((width as u32, height as u32))
}

fn mirax_compressed_unsupported_reason(level_data: &MiraxLevelData) -> String {
    match level_data.level.image_format {
        ImageFormat::Jpeg => "MIRAX JPEG level is not supported for compressed extraction".into(),
        ImageFormat::Png => "MIRAX level uses lossless PNG; use read_region instead".into(),
        ImageFormat::Bmp => "MIRAX level is uncompressed BMP; use read_region instead".into(),
    }
}

fn mirax_tile_is_whole_jpeg_record(level_data: &MiraxLevelData, entry: &TileEntry) -> bool {
    approx_eq(entry.tile.src_x, 0.0)
        && approx_eq(entry.tile.src_y, 0.0)
        && approx_eq(entry.w, f64::from(level_data.level.image_width))
        && approx_eq(entry.h, f64::from(level_data.level.image_height))
}

fn mirax_compressed_tile_mode(
    level_data: &MiraxLevelData,
    entry: &TileEntry,
    preferred_modes: &[CompressedTileMode],
) -> Result<CompressedTileMode> {
    if mirax_tile_is_whole_jpeg_record(level_data, entry) {
        if mode_allowed(preferred_modes, CompressedTileMode::OriginalBytes) {
            return Ok(CompressedTileMode::OriginalBytes);
        }
    }
    if mode_allowed(preferred_modes, CompressedTileMode::DerivedLosslessJpeg) {
        return Ok(CompressedTileMode::DerivedLosslessJpeg);
    }
    Err(OpenSlideError::UnsupportedFormat(
        "requested compressed tile modes are not available for MIRAX".into(),
    ))
}

fn mirax_f64_to_u32(value: f64, field: &str) -> Result<u32> {
    if !value.is_finite() || value < 0.0 || !approx_eq(value, value.round()) {
        return Err(OpenSlideError::UnsupportedFormat(format!(
            "MIRAX JPEG crop {field} is not an integer"
        )));
    }
    if value > f64::from(u32::MAX) {
        return Err(OpenSlideError::Format(format!(
            "MIRAX JPEG crop {field} is too large"
        )));
    }
    Ok(value.round() as u32)
}

fn approx_eq(a: f64, b: f64) -> bool {
    (a - b).abs() <= 0.001
}

fn mirax_tile_origin(col_or_row: i64, advance: f64, offset: f64, axis: &str) -> Result<u64> {
    let origin = col_or_row as f64 * advance + offset;
    if !origin.is_finite() || origin < 0.0 || !approx_eq(origin, origin.round()) {
        return Err(OpenSlideError::UnsupportedFormat(format!(
            "MIRAX tile {axis} origin is not block-aligned"
        )));
    }
    Ok(origin.round() as u64)
}

impl SlideBackend for MiraxSlide {
    fn vendor(&self) -> &'static str {
        "mirax"
    }

    // EXTENSION (not in C OpenSlide): per-channel query API. The C driver has
    // no notion of channels (a Mirax slide is one RGBA image).
    fn channel_count(&self) -> u32 {
        self.channels.len() as u32
    }

    fn channel_name(&self, channel: u32) -> Option<&str> {
        self.channels.get(channel as usize).map(|c| c.name.as_str())
    }

    fn natural_rgb_channels(&self) -> [Option<u32>; 4] {
        self.natural_rgb_channels_impl()
    }

    fn level_count(&self) -> u32 {
        // Use the first filter level's grid count (all filter levels share the same zoom structure)
        self.filter_level_grids
            .first()
            .map_or(0, |g| g.len() as u32)
    }

    fn level_dimensions(&self, level: u32) -> Option<(u64, u64)> {
        self.filter_level_grids
            .first()?
            .get(level as usize)
            .map(|l| (l.level.width as u64, l.level.height as u64))
    }

    fn level_tile_dimensions(&self, level: u32) -> Option<(u64, u64)> {
        let level = self.filter_level_grids.first()?.get(level as usize)?;
        mirax_level_tile_dimensions(&level.level).map(|(w, h)| (u64::from(w), u64::from(h)))
    }

    fn compressed_level_info(&self, level: u32) -> Result<CompressedExtractionSupport> {
        self.compressed_level_info_impl(level)
    }

    fn read_compressed_tile(
        &self,
        level: u32,
        col: u64,
        row: u64,
        preferred_modes: &[CompressedTileMode],
    ) -> Result<CompressedTile> {
        self.read_compressed_tile_impl(level, col, row, preferred_modes)
    }

    fn level_downsample(&self, level: u32) -> Option<f64> {
        self.filter_level_grids
            .first()?
            .get(level as usize)
            .map(|l| l.level.downsample)
    }

    fn read_region(
        &self,
        channel: u32,
        x: i64,
        y: i64,
        level: u32,
        w: u32,
        h: u32,
    ) -> Result<GrayImage> {
        // EXTENSION (not in C OpenSlide): the `channel` parameter and the
        // channel→(filter level, RGB plane) resolution below are additions. The
        // C driver's read_region has no channel argument and always returns
        // composited RGBA. Once `levels`/`level_data` are resolved, the geometry
        // (downsample, tiles_in_region, per-tile blit) mirrors the C driver.
        let mapping = self.channels.get(channel as usize).ok_or_else(|| {
            OpenSlideError::InvalidArgument(format!(
                "Invalid channel {} (slide has {} channels)",
                channel,
                self.channels.len()
            ))
        })?;

        let levels = self
            .filter_level_grids
            .get(mapping.filter_level_idx)
            .ok_or_else(|| {
                OpenSlideError::Format(format!(
                    "Filter level {} not found for channel {}",
                    mapping.filter_level_idx, channel
                ))
            })?;

        let level_data = levels
            .get(level as usize)
            .ok_or_else(|| OpenSlideError::InvalidArgument(format!("Invalid level {}", level)))?;

        let downsample = level_data.level.downsample;
        let lx = x as f64 / downsample;
        let ly = y as f64 / downsample;

        let mut output = GrayImage::new(w, h);

        let tiles = level_data.grid.tiles_in_region(lx, ly, w as f64, h as f64);

        for (col, row, entry) in tiles {
            let decoded = self.decode_tile_channel(
                &entry.tile,
                mapping.filter_level_idx,
                level,
                level_data.level.image_format,
                level_data.level.image_width as u32,
                level_data.level.image_height as u32,
                mapping.rgb_channel,
            )?;

            let tile_origin_x = col as f64 * level_data.grid.tile_advance_x + entry.offset_x;
            let tile_origin_y = row as f64 * level_data.grid.tile_advance_y + entry.offset_y;

            blit_gray(
                &decoded,
                entry.tile.src_x,
                entry.tile.src_y,
                entry.w,
                entry.h,
                &mut output,
                tile_origin_x - lx,
                tile_origin_y - ly,
            );
        }

        Ok(output)
    }

    /// OpenSlide shows the colours of the tiles in the first filter level,
    /// whatever the channels are.
    fn read_region_default(&self, x: i64, y: i64, level: u32, w: u32, h: u32) -> Result<RgbaImage> {
        self.read_planes(0, [Some(0), Some(1), Some(2), None], x, y, level, w, h)
    }

    fn read_region_rgba(
        &self,
        channels: [Option<u32>; 4],
        x: i64,
        y: i64,
        level: u32,
        w: u32,
        h: u32,
    ) -> Result<RgbaImage> {
        for channel in channels.into_iter().flatten() {
            if channel as usize >= self.channels.len() {
                return Err(OpenSlideError::InvalidArgument(format!(
                    "Invalid channel {} (slide has {} channels)",
                    channel,
                    self.channels.len()
                )));
            }
        }

        if let Some((filter_level_idx, planes)) = self.same_filter_level_cairo_channels(channels) {
            return self.read_planes(filter_level_idx, planes, x, y, level, w, h);
        }

        let mut output = RgbaImage::new(w, h);
        for (out_idx, channel) in channels.iter().enumerate() {
            let Some(channel) = channel else {
                continue;
            };
            let mapping = &self.channels[*channel as usize];
            let levels = self
                .filter_level_grids
                .get(mapping.filter_level_idx)
                .ok_or_else(|| {
                    OpenSlideError::Format(format!(
                        "Filter level {} not found for channel {}",
                        mapping.filter_level_idx, channel
                    ))
                })?;
            let level_data = levels.get(level as usize).ok_or_else(|| {
                OpenSlideError::InvalidArgument(format!("Invalid level {}", level))
            })?;

            let downsample = level_data.level.downsample;
            let lx = x as f64 / downsample;
            let ly = y as f64 / downsample;
            let tiles = level_data.grid.tiles_in_region(lx, ly, w as f64, h as f64);
            for (col, row, entry) in tiles {
                let decoded = self.decode_tile_channel(
                    &entry.tile,
                    mapping.filter_level_idx,
                    level,
                    level_data.level.image_format,
                    level_data.level.image_width as u32,
                    level_data.level.image_height as u32,
                    mapping.rgb_channel,
                )?;
                let tile_origin_x = col as f64 * level_data.grid.tile_advance_x + entry.offset_x;
                let tile_origin_y = row as f64 * level_data.grid.tile_advance_y + entry.offset_y;
                blit_gray_into_rgba(
                    &decoded,
                    entry.tile.src_x,
                    entry.tile.src_y,
                    entry.w,
                    entry.h,
                    &mut output,
                    out_idx,
                    tile_origin_x - lx,
                    tile_origin_y - ly,
                    channels[3].is_none(),
                );
            }
        }

        Ok(output)
    }

    fn properties(&self) -> &HashMap<String, String> {
        &self.properties
    }

    fn associated_image_names(&self) -> Vec<&str> {
        let mut names = self
            .associated_images
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        names.sort_unstable();
        names
    }

    fn associated_image_dimensions(&self, name: &str) -> Option<(u64, u64)> {
        let info = self.associated_images.get(name)?;
        Some((u64::from(info.width), u64::from(info.height)))
    }

    fn read_associated_image(&self, name: &str) -> Result<RgbaImage> {
        let info = self.associated_images.get(name).ok_or_else(|| {
            OpenSlideError::InvalidArgument(format!("No associated image '{}'", name))
        })?;

        if info.fileno < 0 || info.fileno as usize >= self.datafile_paths.len() {
            return Err(OpenSlideError::Format(format!(
                "Invalid data file number {}",
                info.fileno
            )));
        }
        let path = &self.datafile_paths[info.fileno as usize];
        let data = read_record_data(path, info.offset as i64, info.size as i64)?;
        decode::decode_to_rgba(ImageFormat::Jpeg, &data)
    }

    fn set_cache(&mut self, cache: Arc<TileCache>) {
        self.cache_binding_id = cache.next_binding_id();
        self.cache = cache;
    }

    fn debug_grid_tile_count(&self, channel: u32, level: u32) -> usize {
        let mapping = match self.channels.get(channel as usize) {
            Some(m) => m,
            None => return 0,
        };
        let levels = match self.filter_level_grids.get(mapping.filter_level_idx) {
            Some(l) => l,
            None => return 0,
        };
        levels
            .get(level as usize)
            .map_or(0, |l| l.grid.tile_count())
    }

    fn debug_grid_bounds(&self, channel: u32, level: u32) -> Option<(f64, f64, f64, f64)> {
        let mapping = self.channels.get(channel as usize)?;
        let levels = self.filter_level_grids.get(mapping.filter_level_idx)?;
        levels.get(level as usize)?.grid.bounds()
    }
}

impl MiraxSlide {
    /// Composite planes of the decoded tiles of one filter level.
    #[allow(clippy::too_many_arguments)]
    fn read_planes(
        &self,
        filter_level_idx: usize,
        cairo_channels: [Option<u32>; 4],
        x: i64,
        y: i64,
        level: u32,
        w: u32,
        h: u32,
    ) -> Result<RgbaImage> {
        let levels = self
            .filter_level_grids
            .get(filter_level_idx)
            .ok_or_else(|| {
                OpenSlideError::Format(format!("Filter level {filter_level_idx} not found"))
            })?;
        let level_data = levels
            .get(level as usize)
            .ok_or_else(|| OpenSlideError::InvalidArgument(format!("Invalid level {}", level)))?;

        let downsample = level_data.level.downsample;
        let lx = x as f64 / downsample;
        let ly = y as f64 / downsample;
        let mut output = RgbaImage::new(w, h);
        let mut tiles = level_data.grid.tiles_in_region(lx, ly, w as f64, h as f64);
        tiles.reverse();
        for (col, row, entry) in tiles {
            let decoded = self.decode_tile_rgb(
                &entry.tile,
                filter_level_idx,
                level,
                level_data.level.image_format,
                level_data.level.image_width as u32,
                level_data.level.image_height as u32,
            )?;
            let tile_origin_x = col as f64 * level_data.grid.tile_advance_x + entry.offset_x;
            let tile_origin_y = row as f64 * level_data.grid.tile_advance_y + entry.offset_y;
            cairo_blit_rgb_rgba(
                &decoded,
                cairo_channels,
                entry.tile.src_x,
                entry.tile.src_y,
                entry.w,
                entry.h,
                &mut output,
                tile_origin_x - lx,
                tile_origin_y - ly,
            )?;
        }
        decode::compositor::unpremultiply_rgba(&mut output);
        Ok(output)
    }

    /// The channel indices that composite to a true-colour RGB image.
    ///
    /// A channel's index is its position in the filter hierarchy, and its
    /// `rgb_channel` is the plane it occupies. On the ordinary BGR tile those
    /// are reversed, so for a brightfield slide channel 0 is *blue*, not red,
    /// and `[0, 1, 2]` composites to BGR. This returns the channels ordered by
    /// the plane they occupy, so index 0 of the result is the red channel.
    pub(crate) fn natural_rgb_channels_impl(&self) -> [Option<u32>; 4] {
        let mut by_plane: [Option<u32>; 4] = [None; 4];
        for (idx, mapping) in self.channels.iter().enumerate() {
            if let Some(slot) = by_plane.get_mut(mapping.rgb_channel as usize) {
                if slot.is_none() {
                    *slot = Some(idx as u32);
                }
            }
        }
        by_plane
    }

    fn same_filter_level_cairo_channels(
        &self,
        channels: [Option<u32>; 4],
    ) -> Option<(usize, [Option<u32>; 4])> {
        if channels[0].is_none() || channels[1].is_none() || channels[2].is_none() {
            return None;
        }

        let mut filter_level_idx = None;
        let mut rgb_channels = [None; 4];
        for (out_idx, channel) in channels.iter().enumerate() {
            let Some(channel) = channel else {
                continue;
            };
            let mapping = self.channels.get(*channel as usize)?;
            match filter_level_idx {
                Some(filter_level_idx) if filter_level_idx != mapping.filter_level_idx => {
                    return None;
                }
                None => filter_level_idx = Some(mapping.filter_level_idx),
                _ => {}
            }
            rgb_channels[out_idx] = Some(mapping.rgb_channel);
        }
        filter_level_idx.map(|idx| (idx, rgb_channels))
    }
}

fn add_level_properties(props: &mut HashMap<String, String>, levels: Option<&[MiraxLevelData]>) {
    let Some(levels) = levels else {
        return;
    };
    props.insert(
        properties::PROPERTY_LEVEL_COUNT.into(),
        levels.len().to_string(),
    );
    for (i, level) in levels.iter().enumerate() {
        props.insert(properties::level_width(i), level.level.width.to_string());
        props.insert(properties::level_height(i), level.level.height.to_string());
        props.insert(
            properties::level_downsample(i),
            format_float(level.level.downsample),
        );
    }
}

fn blit_gray(
    src: &GrayImage,
    src_x: f64,
    src_y: f64,
    src_w: f64,
    src_h: f64,
    dst: &mut GrayImage,
    dst_x: f64,
    dst_y: f64,
) {
    let sx0 = src_x.round() as i64;
    let sy0 = src_y.round() as i64;
    let sw = src_w.ceil() as i64;
    let sh = src_h.ceil() as i64;
    let dx0 = dst_x.round() as i64;
    let dy0 = dst_y.round() as i64;

    for row in 0..sh {
        let sy = sy0 + row;
        let dy = dy0 + row;

        if sy < 0 || sy >= src.height as i64 || dy < 0 || dy >= dst.height as i64 {
            continue;
        }

        for col in 0..sw {
            let sx = sx0 + col;
            let dx = dx0 + col;

            if sx < 0 || sx >= src.width as i64 || dx < 0 || dx >= dst.width as i64 {
                continue;
            }

            let src_idx = sy as usize * src.width as usize + sx as usize;
            let dst_idx = dy as usize * dst.width as usize + dx as usize;

            dst.data[dst_idx] = src.data[src_idx];
        }
    }
}

fn blit_gray_into_rgba(
    src: &GrayImage,
    src_x: f64,
    src_y: f64,
    src_w: f64,
    src_h: f64,
    dst: &mut RgbaImage,
    out_channel: usize,
    dst_x: f64,
    dst_y: f64,
    default_opaque_alpha: bool,
) {
    let sx0 = src_x.round() as i64;
    let sy0 = src_y.round() as i64;
    let sw = src_w.ceil() as i64;
    let sh = src_h.ceil() as i64;
    let dx0 = dst_x.round() as i64;
    let dy0 = dst_y.round() as i64;

    for row in 0..sh {
        let sy = sy0 + row;
        let dy = dy0 + row;

        if sy < 0 || sy >= src.height as i64 || dy < 0 || dy >= dst.height as i64 {
            continue;
        }

        for col in 0..sw {
            let sx = sx0 + col;
            let dx = dx0 + col;

            if sx < 0 || sx >= src.width as i64 || dx < 0 || dx >= dst.width as i64 {
                continue;
            }

            let src_idx = sy as usize * src.width as usize + sx as usize;
            let dst_idx = (dy as usize * dst.width as usize + dx as usize) * 4;

            dst.data[dst_idx + out_channel] = src.data[src_idx];
            if default_opaque_alpha {
                dst.data[dst_idx + 3] = 255;
            }
        }
    }
}

fn cairo_blit_rgb_rgba(
    src: &CachedTile,
    channels: [Option<u32>; 4],
    src_x: f64,
    src_y: f64,
    src_w: f64,
    src_h: f64,
    dst: &mut RgbaImage,
    dst_x: f64,
    dst_y: f64,
) -> Result<()> {
    decode::compositor::blit_rgb_to_rgba_clipped_dst(
        &mut dst.data,
        dst.width,
        dst.height,
        RgbBlit {
            src_rgb: &src.rgb,
            src_width: src.width,
            src_height: src.height,
            valid_width: src.width,
            valid_height: src.height,
            src_x,
            src_y,
            src_w: src_w.ceil() as u32,
            src_h: src_h.ceil() as u32,
            channels,
            dst_x,
            dst_y,
        },
    )
    .map_err(|err| OpenSlideError::Decode(format!("Mirax tile blit failed: {err}")))
}

fn format_mirax_background_color(fill: u32) -> String {
    format!("{fill:06X}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE_PIXEL_JPEG: &[u8] = &[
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
    fn formats_mirax_properties_through_shared_openslide_formatter() {
        assert_eq!(format_float(1.0 / 3.0), "0.33333333333333331");
        assert_eq!(format_float(123456789012345670.0), "1.2345678901234566e+17");
    }

    #[test]
    fn formats_mirax_background_color_as_uppercase_rgb_hex() {
        assert_eq!(format_mirax_background_color(0), "000000");
        assert_eq!(format_mirax_background_color(0x00ab_cdef), "ABCDEF");
        assert_eq!(format_mirax_background_color(0x0100_0000), "1000000");
    }

    #[test]
    fn reads_mirax_slide_position_buffer_like_upstream() {
        let data = [
            0x00, 2, 0, 0, 0, 3, 0, 0, 0, 0x01, 0xff, 0xff, 0xff, 0xff, 4, 0, 0, 0,
        ];

        assert_eq!(
            read_slide_position_buffer(&data, 5).unwrap(),
            [(10, 15), (-5, 20)]
        );
    }

    #[test]
    fn rejects_mirax_slide_position_buffer_malformed_like_upstream() {
        let size_err = read_slide_position_buffer(&[0; 8], 1).unwrap_err();
        assert!(format!("{size_err}").contains("Unexpected buffer size"));

        let flag_err = read_slide_position_buffer(&[0x02, 0, 0, 0, 0, 0, 0, 0, 0], 1).unwrap_err();
        assert!(format!("{flag_err}").contains("Unexpected flag value (2)"));
    }

    #[test]
    fn reads_mirax_record_data_through_shared_file_helpers() {
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let name = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("openslide-rs-mirax-record-{name}.dat"));
        fs::write(&path, b"abcdef").unwrap();

        assert_eq!(read_record_data(&path, 2, 3).unwrap(), b"cde");
        assert_eq!(read_record_data_to_end(&path, 3).unwrap(), b"def");
        assert!(read_record_data(&path, -1, 1).is_err());
        assert!(read_record_data(&path, 4, 3).is_err());
        assert!(read_record_data_to_end(&path, 7).is_err());

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn mirax_tile_payload_reads_from_indexed_offset_to_eof() {
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let name = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("openslide-rs-mirax-offset-{name}.dat"));
        fs::write(&path, b"ignored-junk\xff\xd8payload-through-eof").unwrap();

        assert_eq!(
            read_record_data_to_end(&path, 12).unwrap(),
            b"\xff\xd8payload-through-eof"
        );
        assert_ne!(
            read_record_data(&path, 12, 4).unwrap(),
            read_record_data_to_end(&path, 12).unwrap()
        );

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn primary_hierarchy_errors_propagate_but_extension_hierarchy_errors_end_extension() {
        let primary = mirax_hier_entries_or_extension_end::<Vec<HierEntry>>(
            Err(OpenSlideError::Format("primary hierarchy failure".into())),
            true,
        )
        .unwrap_err();
        assert!(format!("{primary}").contains("primary hierarchy failure"));

        let extension = mirax_hier_entries_or_extension_end::<Vec<HierEntry>>(
            Err(OpenSlideError::Format(
                "extension hierarchy exhausted".into(),
            )),
            false,
        )
        .unwrap();
        assert!(extension.is_none());

        let entries = mirax_hier_entries_or_extension_end(
            Ok(vec![HierEntry {
                image_index: 1,
                offset: 2,
                length: 3,
                fileno: 4,
            }]),
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!(entries[0].image_index, 1);
    }

    #[test]
    fn mirax_associated_image_dimensions_use_open_time_metadata() {
        let cache = Arc::new(TileCache::new());
        let mut associated_images = HashMap::new();
        associated_images.insert(
            "label".into(),
            AssociatedImageInfo {
                fileno: 0,
                offset: 0,
                size: 0,
                width: 17,
                height: 19,
            },
        );
        let slide = MiraxSlide {
            filter_level_grids: Vec::new(),
            channels: Vec::new(),
            properties: HashMap::new(),
            datafile_paths: Vec::new(),
            associated_images,
            cache_binding_id: cache.next_binding_id(),
            cache,
        };

        assert_eq!(slide.associated_image_dimensions("label"), Some((17, 19)));
        assert_eq!(slide.associated_image_dimensions("missing"), None);
    }

    #[test]
    fn mirax_level_tile_dimensions_use_translated_tile_metadata() {
        let cache = Arc::new(TileCache::new());
        let slide = MiraxSlide {
            filter_level_grids: vec![vec![MiraxLevelData {
                level: MiraxLevel {
                    width: 1000,
                    height: 800,
                    downsample: 1.0,
                    image_width: 513,
                    image_height: 257,
                    tile_w: 256.5,
                    tile_h: 128.25,
                    image_format: ImageFormat::Jpeg,
                    params: tile::ZoomLevelParams {
                        image_concat: 1,
                        tile_count_divisor: 1,
                        tiles_per_image: 2,
                        positions_per_tile: 1,
                        tile_advance_x: 256.5,
                        tile_advance_y: 128.25,
                    },
                },
                grid: TileGrid::new(256.5, 128.25),
            }]],
            channels: Vec::new(),
            properties: HashMap::new(),
            datafile_paths: Vec::new(),
            associated_images: HashMap::new(),
            cache_binding_id: cache.next_binding_id(),
            cache,
        };

        assert_eq!(slide.level_tile_dimensions(0), Some((257, 129)));
        assert_eq!(slide.level_tile_dimensions(1), None);
    }

    #[test]
    fn compressed_extraction_returns_whole_mirax_jpeg_record_range() {
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let name = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("openslide-rs-mirax-compressed-{name}.dat"));
        let prefix = b"record-prefix";
        let jpeg = [0xff, 0xd8, 0xff, 0xd9];
        let mut payload = prefix.to_vec();
        payload.extend_from_slice(&jpeg);
        payload.extend_from_slice(b"record-suffix");
        fs::write(&path, payload).unwrap();

        let image = Arc::new(Image {
            fileno: 0,
            offset: prefix.len() as i32,
            length: jpeg.len() as i32,
            imageno: 7,
        });
        let mut grid = TileGrid::new(16.0, 8.0);
        grid.add_tile(
            0,
            0,
            0.0,
            0.0,
            16.0,
            8.0,
            Tile {
                image,
                src_x: 0.0,
                src_y: 0.0,
            },
        );
        let cache = Arc::new(TileCache::new());
        let slide = MiraxSlide {
            filter_level_grids: vec![vec![MiraxLevelData {
                level: MiraxLevel {
                    width: 16,
                    height: 8,
                    downsample: 1.0,
                    image_width: 16,
                    image_height: 8,
                    tile_w: 16.0,
                    tile_h: 8.0,
                    image_format: ImageFormat::Jpeg,
                    params: tile::ZoomLevelParams {
                        image_concat: 1,
                        tile_count_divisor: 1,
                        tiles_per_image: 1,
                        positions_per_tile: 1,
                        tile_advance_x: 16.0,
                        tile_advance_y: 8.0,
                    },
                },
                grid,
            }]],
            channels: Vec::new(),
            properties: HashMap::new(),
            datafile_paths: vec![path.clone()],
            associated_images: HashMap::new(),
            cache_binding_id: cache.next_binding_id(),
            cache,
        };

        let support = slide.compressed_level_info(0).unwrap();
        assert!(matches!(
            support,
            crate::compressed::CompressedExtractionSupport::Supported(_)
        ));
        let tile = slide.read_compressed_tile(0, 0, 0, &[]).unwrap();

        assert_eq!(tile.level, 0);
        assert_eq!(tile.width, 16);
        assert_eq!(tile.height, 8);
        assert_eq!(
            tile.bytes,
            crate::compressed::CompressedBytes::FileRange {
                path: path.clone(),
                offset: prefix.len() as u64,
                length: jpeg.len() as u64,
            }
        );

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn compressed_extraction_returns_mirax_jpeg_subregion_as_derived_lossless_jpeg() {
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let name = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("openslide-rs-mirax-derived-compressed-{name}.dat"));
        fs::write(&path, ONE_PIXEL_JPEG).unwrap();
        let image = Arc::new(Image {
            fileno: 0,
            offset: 0,
            length: ONE_PIXEL_JPEG.len() as i32,
            imageno: 7,
        });
        let mut grid = TileGrid::new(1.0, 1.0);
        grid.add_tile(
            0,
            0,
            0.0,
            0.0,
            1.0,
            1.0,
            Tile {
                image,
                src_x: 0.0,
                src_y: 0.0,
            },
        );
        let cache = Arc::new(TileCache::new());
        let slide = MiraxSlide {
            filter_level_grids: vec![vec![MiraxLevelData {
                level: MiraxLevel {
                    width: 8,
                    height: 8,
                    downsample: 1.0,
                    image_width: 2,
                    image_height: 1,
                    tile_w: 1.0,
                    tile_h: 1.0,
                    image_format: ImageFormat::Jpeg,
                    params: tile::ZoomLevelParams {
                        image_concat: 1,
                        tile_count_divisor: 1,
                        tiles_per_image: 2,
                        positions_per_tile: 1,
                        tile_advance_x: 1.0,
                        tile_advance_y: 1.0,
                    },
                },
                grid,
            }]],
            channels: Vec::new(),
            properties: HashMap::new(),
            datafile_paths: vec![path.clone()],
            associated_images: HashMap::new(),
            cache_binding_id: cache.next_binding_id(),
            cache,
        };

        let err = slide
            .read_compressed_tile(
                0,
                0,
                0,
                &[crate::compressed::CompressedTileMode::OriginalBytes],
            )
            .unwrap_err();
        assert!(format!("{err}").contains("requested compressed tile modes"));

        let tile = slide.read_compressed_tile(0, 0, 0, &[]).unwrap();
        assert_eq!(
            tile.mode,
            crate::compressed::CompressedTileMode::DerivedLosslessJpeg
        );
        assert_eq!(tile.width, 1);
        assert_eq!(tile.height, 1);
        let crate::compressed::CompressedBytes::Owned(bytes) = tile.bytes else {
            panic!("expected MIRAX subregion tile to return owned derived JPEG bytes");
        };
        assert_eq!(
            crate::decode::jpeg::decode_jpeg_dimensions(&bytes).unwrap(),
            (1, 1)
        );

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn mirax_tile_decode_uses_declared_image_format_without_sniffing() {
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let name = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("openslide-rs-mirax-png-tile-{name}.dat"));
        let prefix = b"not-image-prefix";
        let png = one_pixel_png_rgb([12, 34, 56]);
        let mut payload = prefix.to_vec();
        payload.extend_from_slice(&png);
        fs::write(&path, payload).unwrap();

        let cache = Arc::new(TileCache::new());
        let slide = MiraxSlide {
            filter_level_grids: Vec::new(),
            channels: Vec::new(),
            properties: HashMap::new(),
            datafile_paths: vec![path.clone()],
            associated_images: HashMap::new(),
            cache_binding_id: cache.next_binding_id(),
            cache,
        };
        let tile = Tile {
            image: Arc::new(Image {
                fileno: 0,
                offset: prefix.len() as i32,
                length: png.len() as i32,
                imageno: 17,
            }),
            src_x: 0.0,
            src_y: 0.0,
        };

        let decoded = slide
            .decode_tile_rgb(&tile, 0, 0, ImageFormat::Png, 1, 1)
            .unwrap();
        assert_eq!(decoded.width, 1);
        assert_eq!(decoded.height, 1);
        assert_eq!(decoded.rgb, vec![12, 34, 56].into());

        let err = match slide.decode_tile_rgb(&tile, 1, 0, ImageFormat::Jpeg, 1, 1) {
            Ok(_) => panic!("expected PNG bytes declared as JPEG to fail"),
            Err(err) => err,
        };
        assert!(format!("{err}").contains("JPEG"));

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn mirax_quickhash_hashes_slidedat_then_indexed_lowest_tiles() {
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let name = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("openslide-rs-mirax-quickhash-{name}"));
        fs::create_dir_all(&dir).unwrap();
        let slidedat_path = dir.join("Slidedat.ini");
        let data_path = dir.join("Data0000.dat");
        fs::write(&slidedat_path, b"[GENERAL]\nSLIDE_ID=abc\n").unwrap();
        fs::write(&data_path, b"xxLOWEST-TILE-BYTESyyignored").unwrap();

        let entry = HierEntry {
            image_index: 0,
            offset: 2,
            length: 17,
            fileno: 0,
        };
        let datafile_paths = vec![data_path.clone()];
        let mut actual = mirax_quickhash1_with_slidedat(&dir).unwrap();
        mirax_quickhash1_add_tile(&mut actual, &datafile_paths, &entry).unwrap();

        let mut expected = OpenslideHash::openslide_hash_quickhash1_create();
        expected
            .openslide_hash_file_part(&slidedat_path, 0, 23)
            .unwrap();
        expected
            .openslide_hash_file_part(&data_path, 2, 17)
            .unwrap();
        let expected = expected.openslide_hash_get_string();
        assert_eq!(actual.openslide_hash_get_string(), expected);

        let mut different_length = mirax_quickhash1_with_slidedat(&dir).unwrap();
        mirax_quickhash1_add_tile(
            &mut different_length,
            &datafile_paths,
            &HierEntry {
                length: 16,
                ..entry
            },
        )
        .unwrap();
        assert_ne!(different_length.openslide_hash_get_string(), expected);

        fs::remove_dir_all(dir).unwrap();
    }

    fn one_pixel_png_rgb(rgb: [u8; 3]) -> Vec<u8> {
        let mut data = Vec::new();
        {
            let mut encoder = ::png::Encoder::new(&mut data, 1, 1);
            encoder.set_color(::png::ColorType::Rgb);
            encoder.set_depth(::png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&rgb).unwrap();
        }
        data
    }

    /// Write a slide with two zoom levels and images of 1x1 pixel, given as
    /// positions of records in the two levels.
    fn write_slide(
        name: &str,
        (images_x, images_y): (i32, i32),
        divisions: i32,
        concat_exponent: i32,
        positions: Option<&[u8]>,
        levels: [&[i32]; 2],
    ) -> PathBuf {
        const ID: &str = "0123456789ABCDEF0123456789ABCDEF";
        let path =
            std::env::temp_dir().join(format!("openslide-rs-{name}-{}.mrxs", std::process::id()));
        let dir = path.with_extension("");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, b"").unwrap();

        let nonhier = if positions.is_some() {
            "NONHIER_COUNT=1\nNONHIER_0_NAME=VIMSLIDE_POSITION_BUFFER\nNONHIER_0_COUNT=1"
        } else {
            "NONHIER_COUNT=0"
        };
        let mut ini = format!(
            "[GENERAL]\nSLIDE_ID={ID}\nIMAGENUMBER_X={images_x}\nIMAGENUMBER_Y={images_y}\n\
             CameraImageDivisionsPerSide={divisions}\n\
             [HIERARCHICAL]\nHIER_COUNT=1\n{nonhier}\nINDEXFILE=Index.dat\n\
             HIER_0_NAME=Slide zoom level\nHIER_0_COUNT=2\n\
             HIER_0_VAL_0_SECTION=L0\nHIER_0_VAL_1_SECTION=L1\n\
             [DATAFILE]\nFILE_COUNT=1\nFILE_0=Data0000.dat\n"
        );
        for (level, exponent) in [0, concat_exponent].into_iter().enumerate() {
            ini += &format!(
                "[L{level}]\nIMAGE_CONCAT_FACTOR={exponent}\nOVERLAP_X=0\nOVERLAP_Y=0\n\
                 MICROMETER_PER_PIXEL_X=1\nMICROMETER_PER_PIXEL_Y=1\nIMAGE_FILL_COLOR_BGR=0\n\
                 IMAGE_FORMAT=JPEG\nDIGITIZER_WIDTH=1\nDIGITIZER_HEIGHT=1\n"
            );
        }
        std::fs::write(dir.join("Slidedat.ini"), ini).unwrap();

        let positions = positions.unwrap_or_default();
        let mut data = ONE_PIXEL_JPEG.to_vec();
        data.extend_from_slice(positions);
        std::fs::write(dir.join("Data0000.dat"), data).unwrap();

        // Header, root tables with 2 entries and 1 entry, then one page for each
        let jpeg_len = ONE_PIXEL_JPEG.len() as i32;
        let mut pages: Vec<Vec<i32>> = levels
            .iter()
            .map(|level| {
                let records = level.iter().flat_map(|&i| [i, 0, jpeg_len, 0]);
                [level.len() as i32, 0].into_iter().chain(records).collect()
            })
            .collect();
        pages.push(vec![1, 0, 0, 0, jpeg_len, positions.len() as i32, 0]);
        let roots = 5 + 32 + 8;
        let mut words = vec![roots, roots + 8];
        let mut offset = roots + 12;
        for page in &pages {
            words.push(offset);
            offset += 4 * page.len() as i32;
        }
        words.extend(pages.into_iter().flatten());
        let mut index = format!("01.02{ID}").into_bytes();
        index.extend(words.into_iter().flat_map(i32::to_le_bytes));
        std::fs::write(dir.join("Index.dat"), index).unwrap();
        path
    }

    fn open_and_remove(path: PathBuf) -> Result<crate::OpenSlide> {
        let slide = crate::OpenSlide::open(&path);
        std::fs::remove_dir_all(path.with_extension("")).unwrap();
        std::fs::remove_file(path).unwrap();
        slide
    }

    /// The default read gives the colours of the tile, whatever the channels are.
    #[test]
    fn default_read_has_the_colours_of_the_tile() {
        let rgb = [200, 100, 50];
        let mut png = one_pixel_png_rgb(rgb);
        png.resize(ONE_PIXEL_JPEG.len(), 0);
        let argb = u32::from_be_bytes([255, rgb[0], rgb[1], rgb[2]]);

        // No filters; one filter for all colours, as in an exported slide; and
        // one fluorescence filter, which has one of the colours.
        for (name, filter, channels) in [
            ("none", None, 3),
            ("brightfield", Some("SLIDE_TYPE_BRIGHTFIELD"), 3),
            ("fluorescence", Some("SLIDE_TYPE_FLUORESCENCE"), 1),
        ] {
            let path = write_slide(name, (1, 1), 1, 1, None, [&[0], &[0]]);
            let dir = path.with_extension("");
            std::fs::write(dir.join("Data0000.dat"), &png).unwrap();
            let ini = std::fs::read_to_string(dir.join("Slidedat.ini")).unwrap();
            let mut ini = ini.replace("IMAGE_FORMAT=JPEG", "IMAGE_FORMAT=PNG");
            if let Some(slide_type) = filter {
                ini = ini
                    .replace(
                        "[GENERAL]\n",
                        &format!("[GENERAL]\nSLIDE_TYPE={slide_type}\n"),
                    )
                    .replace("HIER_COUNT=1\n", "HIER_COUNT=2\n")
                    .replace(
                        "[DATAFILE]\n",
                        "HIER_1_NAME=Slide filter level\nHIER_1_COUNT=1\n\
                         HIER_1_VAL_0=FilterLevel_0\nHIER_1_VAL_0_SECTION=F0\n\
                         [F0]\nFILTER_NAME=default\nSTORING_CHANNEL_NUMBER=0\n\
                         DATA_IN_THIS_FILTER_LEVEL=FilterLevel_0\n[DATAFILE]\n",
                    );
            }
            std::fs::write(dir.join("Slidedat.ini"), ini).unwrap();
            let slide = crate::OpenSlide::open(&path).unwrap();
            assert_eq!(slide.channel_count(), channels, "{name}");
            assert_eq!(
                slide.read_region_argb(0, 0, 0, 1, 1).unwrap(),
                [argb],
                "{name}"
            );
            let mut buffer = [0; 1];
            slide
                .read_region_argb_into(&mut buffer, 0, 0, 0, 1, 1)
                .unwrap();
            crate::openslide_read_region(&slide, &mut buffer, 0, 0, 0, 1, 1).unwrap();
            assert_eq!(buffer, [argb], "{name}");
            if channels == 3 {
                let natural = slide.natural_rgb_channels();
                let image = slide.read_region_rgba(natural, 0, 0, 0, 1, 1).unwrap();
                assert_eq!(image.data[..3], rgb, "{name}");
            }
            open_and_remove(path).unwrap();
        }
    }

    /// OPENSLIDE-B012: an image at the edge can be outside of the position map.
    #[test]
    fn image_outside_of_position_map_is_an_error() {
        // 3x3 images are one whole camera image of 2x2
        let positions = Some([0u8; 9].as_slice());
        let slide = open_and_remove(write_slide(
            "map-in",
            (3, 3),
            2,
            1,
            positions,
            [&[0, 4], &[0]],
        ));
        assert_eq!(slide.unwrap().debug_grid_tile_count(0, 0), 2);
        for image in [2, 6, 8] {
            let path = write_slide("map-out", (3, 3), 2, 1, positions, [&[0, image], &[0]]);
            let err = open_and_remove(path).err().unwrap();
            assert!(format!("{err}").contains("position map"), "{err}");
        }
    }

    #[test]
    fn slide_without_position_map_has_positions_for_partial_camera_images() {
        let path = write_slide("no-map", (3, 3), 2, 1, None, [&[0, 2, 6, 8], &[0, 2, 6, 8]]);
        let slide = open_and_remove(path).unwrap();
        assert_eq!(slide.debug_grid_tile_count(0, 0), 4);
        assert_eq!(slide.debug_grid_bounds(0, 0), Some((0.0, 0.0, 3.0, 3.0)));
        assert_eq!(slide.debug_grid_tile_count(0, 1), 4);
    }

    /// OPENSLIDE-B027: only positions of the slide are searched.
    #[test]
    fn image_with_more_positions_than_the_slide_opens() {
        let path = write_slide("concat", (3, 2), 1, 30, None, [&[0, 5], &[0]]);
        let slide = open_and_remove(path).unwrap();
        assert_eq!(slide.debug_grid_tile_count(0, 1), 1);
    }

    #[test]
    fn images_with_active_positions_match_a_search_of_each_image() {
        for divisions in 1..6 {
            for exponent in 0..5 {
                let params = compute_zoom_level_params(
                    &[exponent],
                    divisions,
                    &[1],
                    &[1],
                    &[0.0],
                    &[0.0],
                    false,
                    false,
                )
                .unwrap()
                .remove(0);
                if params.positions_per_tile == 1 {
                    continue;
                }
                for position in 0..40 {
                    let active = HashSet::from([(position, 0)]);
                    let found = images_with_active_positions(&active, &params, divisions);
                    let expected: HashSet<_> = (0..200)
                        .filter(|i| {
                            let first = i * params.image_concat / divisions;
                            (first..first + params.positions_per_tile).contains(&position)
                        })
                        .map(|i| (i64::from(i), 0))
                        .collect();
                    assert_eq!(found, expected, "{divisions} {exponent} {position}");
                }
            }
        }
    }
}
