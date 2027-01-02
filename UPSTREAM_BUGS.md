# Bugs in upstream OpenSlide

- Format: 1
- Upstream: OpenSlide v4.0.1-33-g7bebe7ee, commit 7bebe7ee2b51
- Audited: 2027-01-02, unknown number of rounds; list made afterwards from notes and code differences
- Not covered: openslide-vendor-synthetic.c, the command-line tools, tests and language bindings; libtiff, libjpeg, OpenJPEG, libdicom, cairo, glib, libxml2 and SQLite, except a few places in libjpeg-turbo 3.0.1 and libdicom 1.3.0 that the code relies on; code for Windows and macOS only; threads were only read; no sanitizers or fuzzing

Collected on 2027-01-02, after the port had been hardened, by comparing the C code with the port and its history, and from the
older list in `OPENSLIDE_BUGS.md`. The list gives cause, consequence and place only. It was compiled by an AI model and has not
been checked by a person. Files are in `openslide/src`. "Latest checked" is upstream's main branch: `src` has not changed since
the version above.

### OPENSLIDE-B001: `fix_offset_ndpi` mis-reconstructs offsets when JPEG data lives at the start of a >4 GB NDPI file
- Type: logic
- Effect: rejects-valid
- Trigger: rare-valid-input
- Input: user
- Severity: medium
- Security: no
- Evidence: reproduced
- Location: openslide-decode-tifflike.c:171 (in 0338fcf6), fix_offset_ndpi
- Upstream: found in 0338fcf6, also in 3.4.1; latest checked: e1721b448149 (2027-01-02); reported: https://github.com/openslide/openslide/issues/174; fixed in: 4.0.1 (commit 3181ac95)
- Port: fixed
- Old ID: 1

Present in 0338fcf6, the version the port first followed, and gone in 7bebe7ee2b51. Text of the old list:

**Reproduce**
```python
import openslide
openslide.OpenSlide("Dguok_A_6275_Con_OV_01.ndpi")
# OpenSlideError: Can't validate JPEG for directory 0:
#                 Expected marker at 4294976264, found none
```
Local fixtures: `imagesc-84874/Dguok_A_6275_Con_OV_01.ndpi` (4.2 GB),
`imagesc-84874/Topors_A-2634_OV_03.ndpi` (4.3 GB).

**Fixed in newer upstream.** This is a defect in **libopenslide ≤ 4.0.0
(v4.0.0-377, our vendored reference)** — including the 3.4.1 runtime we
parity-test against. Upstream **fixed it** in `v4.0.0-378` (commit `3181ac95`,
"hamamatsu: add support for NDPI images > 4 GB"), which is *ahead* of our
vendored tree — see `docs/upstream-sync/`.

**Root cause (in the buggy versions)**

NDPI is classic (32-bit) TIFF that addresses data beyond 4 GB by dropping the
high 32 bits of every offset. Old OpenSlide reconstructed them with a heuristic
(`fix_offset_ndpi`) that maximizes the high-order bits while keeping the offset
below the directory offset. That assumes image data *precedes* the IFDs, but
these writers place the directories at ~4.3 GB and the level-0 JPEG near the
**start** of the file (offset `0x2308`); the heuristic OR-s in the high bit and
yields `0x1_00002308` (≈ 4 GB) instead of the true `0x2308`, so libjpeg is handed
non-JPEG bytes. The strip byte count truncates the same way. Upstream's own
commit says the heuristic "fail[s] in some cases" and is "unnecessary".

**The real fix (upstream, and now us):** NDPI actually stores the high 32 bits of
every tag value/offset in 4-byte "value extension" blocks immediately after the
IFD, plus a dedicated `NDPI_MCU_STARTS_HIGH` (tag 65432) for MCU restart offsets.
Concatenating low+high gives every 64-bit value exactly — no guessing.

**Rust port.** `parse_tiff_dir` / `entry_value` (`src/format/hamamatsu.rs`) read
the NDPI value extensions (widening inline `LONG`→`LONG8` when the high bits are
set), and `ndpi_recorded_mcu_starts` combines `NDPI_MCU_STARTS_LOW | (HIGH<<32)`
— a faithful translation of `read_directory()` and
`ndpi_read_unreliable_mcu_starts()` from the fixed upstream. Dguok and Topors
read real pixel data; the 3.4.1 runtime and our vendored 4.0.0-377 reference
still fail on them.

### OPENSLIDE-B002: Ventana BIF tile joins reject `LEFT` direction
- Type: validation
- Effect: rejects-valid
- Trigger: rare-valid-input
- Input: user
- Severity: medium
- Security: no
- Evidence: reproduced
- Location: openslide-vendor-ventana.c:572-589, parse_level0_xml
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed
- Old ID: 5

Run again on 2027-01-02 with `slidetool` built from 7bebe7ee2b51, with the same error. `DOWN` is rejected by the same code; the fixture has no such joins. Text of the old list:

**Reproduce**
```sh
openslide/builddir/tools/slidetool slide vendor \
  Ventana/Ventana-1.bif
# ventana

openslide/builddir/tools/slidetool prop list \
  Ventana/Ventana-1.bif
# slidetool: .../Ventana-1.bif: Bad direction attribute "LEFT"
```

Fixture: public OpenSlide testdata `Ventana/Ventana-1.bif`.

**Root cause**

The BIF XML contains `TileJointInfo Direction="LEFT"`. Current OpenSlide
recognizes the file as Ventana but only accepts `RIGHT` and `UP` stitch
directions while parsing tile overlaps, so it rejects the slide before exposing
metadata or pixels.

`LEFT` is the symmetric horizontal form of `RIGHT`: it names the neighboring
tile in the opposite order, with the same overlap magnitude. `DOWN` is likewise
the symmetric vertical form of `UP`.

**Rust port (now reads it):** `parse_bif_info` accepts `LEFT` when `Tile2` is
immediately left of `Tile1`, and `DOWN` when `Tile2` is immediately below
`Tile1`. Both contribute the same negative overlap advance as their existing
`RIGHT`/`UP` counterparts. The public `Ventana-1.bif` fixture now opens as a
Ventana slide.

### OPENSLIDE-B003: Region properties of Ventana slides do not match where the areas are drawn
- Type: logic
- Effect: wrong-result
- Trigger: default
- Input: user
- Severity: high
- Security: no
- Evidence: reproduced
- Location: openslide-vendor-ventana.c:734-739, set_region_props
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

`openslide.region[i].x` and `.y` are computed as tile advance times `start_col`/`start_row`, the position in the grid of stored tiles. The tiles are drawn at `area->x`/`area->y`, taken from the slide metadata (create_bif_grid, lines 709-712). The properties were right when they were added (f6297378) and became stale when 0b08502a changed the placement of the areas.

Reproduced with the public test slide OS-2.bif: `slidetool prop list` gives region[1].x = 27333 and width 86669, but the level is 114943 wide, which is 28274 + 86669, and the metadata also gives 28274 (`Pos-X`). x is 941 pixels too small. region[0].y is 34994, while the metadata gives about 31293. OS-1.bif, with one area, is not affected. A program that reads a region by its properties gets a shifted area.

Suggested fix: report `area->x` and `area->y`. The port does this (`add_region_properties` in `src/format/ventana.rs`), so these two properties differ from those of OpenSlide on slides where the areas are not on the tile grid.

### OPENSLIDE-B004: Length of an NDPI JPEG segment is truncated to int
- Type: integer (CWE-190)
- Effect: memory-write
- Trigger: malformed-file
- Input: user
- Severity: high
- Security: possible
- Evidence: read
- Location: openslide-vendor-hamamatsu.c:197-208, jpeg_random_access_src
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

`data_length` is an int, set to the 64-bit `stop_position - start_position`. The check above it only requires start < stop and that the header lies before start. For the last segment, stop comes from the strip byte count in the file. A difference just below 4 GiB becomes negative, so `buffer_size = header_length + data_length` can be smaller than the header, which is then copied with its full length.

Suggested fix: 64-bit lengths, and reject segments above a sane size and beyond the end of the file.

### OPENSLIDE-B005: Image width of a JPEG is overridden after the header was read
- Type: memory (CWE-787)
- Effect: memory-write
- Trigger: malformed-file
- Input: user
- Severity: high
- Security: possible
- Evidence: read
- Location: openslide-vendor-hamamatsu.c:633-634, read_from_jpeg
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

After `jpeg_read_header`, `image_width` and `image_height` are replaced by the tile size. libjpeg has by then derived the component sizes (`width_in_blocks`) from the SOF marker. It allocates the row buffers from those, but takes the number of MCUs per row from the new width (checked in libjpeg-turbo 3.0.1: jdinput.c, jdmainct.c, jdcoefct.c). This is safe only if the SOF is at least as wide as the tile. For directories above 65500 pixels the TIFF tags are used instead and the SOF is never compared with them (`validate_jpeg_header` with `use_jpeg_dimensions` false, called at line 2215). If the SOF width is smaller than the tile width, libjpeg writes past its row buffers.

`jpeg_random_access_src` corrects the SOF only if a dimension is 0 or above 65500 (lines 232-247).

Suggested fix: always write the tile size into the SOF there, or reject a SOF that is smaller than the tile.

### OPENSLIDE-B006: MIRAX tile size overflows when the pixel buffer is allocated
- Type: integer (CWE-190)
- Effect: memory-write
- Trigger: malformed-file
- Input: user
- Severity: high
- Security: possible
- Evidence: read
- Location: openslide-vendor-mirax.c:223, read_image
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

`w * h` is an int product of the image size in `Slidedat.ini`. It can wrap to a small positive number, after which the PNG or BMP decoder writes `w` times `h` pixels, as the decoded image only has to match `w` and `h`. The size passed to the cache (line 294) has the same product.

Suggested fix: check the product in 64 bits when the slide is opened.

### OPENSLIDE-B007: Ventana tile count overflows before the array of tiles is allocated
- Type: integer (CWE-190)
- Effect: memory-write
- Trigger: malformed-file
- Input: user
- Severity: high
- Security: possible
- Evidence: read
- Location: openslide-vendor-ventana.c:538-539, parse_level0_xml
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

`tiles_across * tiles_down` from `NumCols` and `NumRows` is only checked to have both factors positive. The int64 product can wrap to a small number. `get_tile_coordinates` checks tile numbers against that wrapped count, and then computes a row from the bottom with the unwrapped `tiles_down`, so lines 575 and 581 give a pointer outside of the array, through which the joint is written (lines 600-607).

Suggested fix: checked multiplication, and limit the area to the TIFF tile grid (see OPENSLIDE-B013).

### OPENSLIDE-B008: Search for a JPEG marker goes on past the end of the segment
- Type: integer (CWE-195)
- Effect: memory-error
- Trigger: malformed-file
- Input: user
- Severity: medium
- Security: possible
- Evidence: read
- Location: openslide-vendor-hamamatsu.c:405, find_next_ff_marker
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

`bytes_to_read = MIN(buf_size, file_size - file_pos)` is only tested for 0. `file_size` is the end of the JPEG according to the file, so `file_pos` can already be beyond it, and the negative number becomes a very large size in the read into a stack buffer of 4096 bytes. What then happens depends on the C library and on how much of the file is left; the direction was not established.

Suggested fix: fail if `bytes_to_read <= 0`.

### OPENSLIDE-B009: Empty key in a VMS or VMU file is read past its terminator
- Type: memory (CWE-125)
- Effect: memory-read
- Trigger: malformed-file
- Input: user
- Severity: medium
- Security: possible
- Evidence: read
- Location: openslide-vendor-hamamatsu.c:1843, 1853, 1862, hamamatsu_vms_vmu_open
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

`split[0] + 1` skips the opening parenthesis without checking that there is one. If the part is empty, parsing starts one byte after the string's terminator.

Suggested fix: check that `split[0][0]` is `(`.

### OPENSLIDE-B010: JPEG 2000 component sizes are not checked
- Type: validation (CWE-125)
- Effect: memory-read
- Trigger: malformed-file
- Input: user
- Severity: medium
- Security: possible
- Evidence: read
- Location: openslide-decode-jp2k.c:268-280, _openslide_jp2k_decode_buffer; used in unpack_argb (60-167)
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

Only `x1`, `y1` and the number of components are compared with what is expected (the code has "TODO more checks?"). Two things are left open. With a non-zero image offset (`x0`, `y0`), or a subsampling that does not divide the size, the components have fewer samples than `w / sub` times `h / sub`, and the loops read past `comps[i].data`. A component with zero width or height gives a division by zero in lines 64-69.

Suggested fix: require `x0 == y0 == 0` and check each component's `w` and `h` against `dx` and `dy`, rounding up.

### OPENSLIDE-B011: Row size of a BMP overflows before it is widened
- Type: integer (CWE-190)
- Effect: memory-read
- Trigger: malformed-file
- Input: user
- Severity: medium
- Security: possible
- Evidence: read
- Location: openslide-decode-bmp.c:66, bmp_row_bytes
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

`w * (BMP_DEPTH / 8)` is an int32 product that is stored in an int64. For a width above 715827882 it wraps, the row buffer (line 173) is too small, and the conversion reads `w` pixels from it. The width has to match the one in the MIRAX `Slidedat.ini`, so both files have to be made for it.

Suggested fix: `(int64_t) w * (BMP_DEPTH / 8)`.

### OPENSLIDE-B012: MIRAX position table is indexed out of range
- Type: validation (CWE-125)
- Effect: memory-read
- Trigger: malformed-file
- Input: user
- Severity: medium
- Security: possible
- Evidence: read
- Location: openslide-vendor-mirax.c:629-635, get_tile_position; table sized at 1033-1034 and 1131
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

The table has `(images_x / divisions) * (images_y / divisions)` entries, rounded down. If the number of images is not a multiple of `CameraImageDivisionsPerSide`, the last columns and rows give an index for the next row or after the end. The int product can also overflow.

Suggested fix: reject such files, or round up and check the index. The port returns an error if an image is outside of the table (`SlidePositions` in `src/format/mirax/mod.rs`), and checks the number of positions for overflow. If the slide has no table and the positions are calculated, they include the last columns and rows.

### OPENSLIDE-B013: Ventana areas are not checked against the TIFF tile grid
- Type: validation (CWE-125)
- Effect: memory-read
- Trigger: malformed-file
- Input: user
- Severity: medium
- Security: possible
- Evidence: read
- Location: openslide-decode-tiff.c:339, _openslide_tiff_read_tile_data; values from openslide-vendor-ventana.c:513-524
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

Origin and tile count of an area come from the XML. They are not compared with the number of tiles in the TIFF directory, and create_bif_grid (lines 714-717) adds all of them to the grid. The tile number from `TIFFComputeTile` can then be outside of the directory, and indexes the byte counts, `sizes[tile_no]`, without a check. Callers that take the grid from the TIFF itself are not affected. A large area also creates one hash table entry per tile.

Suggested fix: check the area when parsing, and the tile number with `TIFFCheckTile`.

### OPENSLIDE-B014: Leica image without a dimension in focal plane 0 is used as if it had one
- Type: validation (CWE-125)
- Effect: memory-read
- Trigger: malformed-file
- Input: user
- Severity: medium
- Security: possible
- Evidence: read
- Location: openslide-vendor-leica.c:680, 731, 739, create_levels_from_collection
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

Dimensions with another z-plane are skipped while parsing, so the array of an image can be empty. `pdata[len - 1]` and `pdata[0]` are then read from an empty array and dereferenced.

Suggested fix: return an error for an image without dimensions.

### OPENSLIDE-B015: Uninitialized pointer is printed for DICOM files without a SOP class
- Type: uninitialized (CWE-457)
- Effect: memory-read
- Trigger: malformed-file
- Input: user
- Severity: medium
- Security: possible
- Evidence: read
- Location: openslide-vendor-dicom.c:321-325, dicom_file_new
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

If MediaStorageSOPClassUID is missing, `get_tag_str` returns false without setting `sop`, and the error message prints `sop` with `%s`. This runs during detection, and for the other DICOM files in the same directory as the slide.

Suggested fix: `const char *sop = NULL`, and a separate message.

### OPENSLIDE-B016: Wrong VMU pixel format is reported, but opening goes on
- Type: error-handling (CWE-476)
- Effect: crash
- Trigger: malformed-file
- Input: user
- Severity: medium
- Security: no
- Evidence: read
- Location: openslide-vendor-hamamatsu.c:1971-1991, hamamatsu_vms_vmu_open
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

If BitsPerPixel is not 36 or PixelOrder is not RGB, the error is set but there is no `return false`. No levels are created, and `osr->levels[0]` is then read through a null pointer.

Suggested fix: return after setting the error.

### OPENSLIDE-B017: Last JPEG of a VMS row or column with too many tiles fails an assertion
- Type: validation (CWE-617)
- Effect: crash
- Trigger: malformed-file
- Input: user
- Severity: medium
- Security: no
- Evidence: read
- Location: openslide-vendor-hamamatsu.c:1468-1484, hamamatsu_vms_part2; asserted at 661-662, read_jpeg_tile
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

The number of tiles has to equal that of JPEG 0 except in the last column and row, where any number is accepted, also a larger one. The level is then wider than the grid of JPEGs, and reading there aborts in `g_assert(jpeg_col < l->jpegs_across)`.

Suggested fix: also reject a larger number in the last column and row.

### OPENSLIDE-B018: Partial tiles at the right and bottom edge of Hamamatsu JPEGs are dropped
- Type: logic
- Effect: wrong-result
- Trigger: rare-valid-input
- Input: user
- Severity: medium
- Security: no
- Evidence: read
- Location: openslide-vendor-hamamatsu.c:2266-2267, hamamatsu_ndpi_open; same at 1425-1426
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

`tiles_across` and `tiles_down` are rounded down. If the width or height is not a multiple of the restart interval or MCU size, the last column or row of tiles is not in the grid. The level has the full size, but that part of it stays empty. An image smaller than a tile has no tiles at all; for VMS this fails the assertion at line 1457.

Suggested fix: round up, and crop the last tile.

### OPENSLIDE-B019: Division by zero for a CZI subblock with stored size 0
- Type: validation (CWE-369)
- Effect: crash
- Trigger: malformed-file
- Input: user
- Severity: medium
- Security: no
- Evidence: read
- Location: openslide-vendor-zeiss.c:649, read_dim_entry
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

The downsample is the size divided by the stored size, both from the subblock directory. Zero sizes are only rejected afterwards, at line 699.

Suggested fix: check `stored_size > 0` first.

### OPENSLIDE-B020: NULL values in a Sakura database are dereferenced
- Type: error-handling (CWE-476)
- Effect: crash
- Trigger: malformed-file
- Input: user
- Severity: medium
- Security: no
- Evidence: read
- Location: openslide-vendor-sakura.c:151-152, sakura_detect; 594-595, add_properties
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

`sqlite3_column_text` returns NULL for an SQL NULL, and the result goes directly to `strcmp`, or is read as `value[0]` for the text properties. The second case needs only an empty optional column, which may also exist in valid files; no such file was seen.

Suggested fix: test for NULL.

### OPENSLIDE-B021: Leica slide without an objective crashes
- Type: error-handling (CWE-476)
- Effect: crash
- Trigger: malformed-file
- Input: user
- Severity: medium
- Security: no
- Evidence: read
- Location: openslide-vendor-leica.c:597, create_levels_from_collection
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

The objective is optional when parsing and stays NULL if missing, but is compared with `strcmp`. This also happens with one image, as the first is compared with itself.

Suggested fix: `g_strcmp0`, or a parse error.

### OPENSLIDE-B022: Division by zero when a missing Aperio tile is propagated
- Type: numeric (CWE-369)
- Effect: crash
- Trigger: malformed-file
- Input: user
- Severity: medium
- Security: no
- Evidence: read
- Location: openslide-vendor-aperio.c:359-365, propagate_missing_tile
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

The number of tiles per tile of the next level is rounded. If the next level has more than twice as many tiles across or down as this one, it is 0, and is divided by. It needs a missing tile and levels in an unusual order.

Suggested fix: at least 1, or reject such levels.

### OPENSLIDE-B023: Sizes from the file are passed to allocators that abort
- Type: resource (CWE-789)
- Effect: crash
- Trigger: malformed-file
- Input: user
- Severity: medium
- Security: possible
- Evidence: read
- Location: openslide-decode-tiff.c:342; openslide-util.c:162, _openslide_inflate_buffer; openslide-vendor-mirax.c:915, 1494, 1511; openslide-vendor-hamamatsu.c:679, 1576; openslide-vendor-ventana.c:180; openslide-vendor-sakura.c:297-299, 342
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

Tile byte counts, record sizes, decompressed sizes, numbers of files and tile sizes go to `g_malloc` and `g_new`, which end the process if the allocation fails. Some are int products that overflow to a negative number first. A damaged slide therefore ends the calling program instead of giving an error. Other places in OpenSlide already use `g_try_malloc` for this.

Suggested fix: `g_try_malloc` and limits from the size of the file. The port compares byte counts with the size of the file, decompressed sizes with the best possible ratio of the compression, and counts with the number of keys, before it allocates (e.g. `check_file_range` and `check_decoded_size` in `src/util.rs`, `check_level_count` in `src/format/mirax/slidedat.rs`). Tiles may have up to 2^32 / 3 pixels, which is more than cairo can draw in OpenSlide.

### OPENSLIDE-B024: Memory for all VMS image names is allocated before they are checked
- Type: resource (CWE-789)
- Effect: resource-exhaustion
- Trigger: malformed-file
- Input: user
- Severity: medium
- Security: possible
- Evidence: read
- Location: openslide-vendor-hamamatsu.c:1768-1776, hamamatsu_vms_vmu_open
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

Columns times rows from the key file is only limited to 2^31 - 1, and as many pointers, up to 16 GiB, are allocated and cleared before looking for the names.

Suggested fix: count the keys in the file first. The port does this (`collect_vms_image_files` in `src/format/hamamatsu.rs`).

### OPENSLIDE-B025: Number of NDPI tiles is not limited
- Type: resource (CWE-789)
- Effect: resource-exhaustion
- Trigger: malformed-file
- Input: user
- Severity: medium
- Security: possible
- Evidence: read
- Location: openslide-vendor-hamamatsu.c:2266-2278, hamamatsu_ndpi_open
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

The restart offsets are allocated and filled for as many tiles as follow from the TIFF width and height, up to 2^31 - 1, or more with an int32 overflow of the product. Nothing relates the number to the size of the file, although each tile needs at least a restart marker.

Suggested fix: compare it with the byte count. The port does this (`restart_tiles_fit` in `src/format/hamamatsu.rs`), and then treats the JPEG as one without usable restart markers.

### OPENSLIDE-B026: One displaced tile makes every read search the whole grid
- Type: resource (CWE-400)
- Effect: hang
- Trigger: malformed-file
- Input: user
- Severity: medium
- Security: possible
- Evidence: read
- Location: openslide-grid.c:634-656, _openslide_grid_tilemap_add_tile; used in 579-589
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

The range of tiles that is searched for a region is extended by the largest offset of any tile. Offsets come from the file (MIRAX positions, Ventana areas). One far tile adds up to 2^31 columns or rows to every read, each with a hash table lookup, however small the region is. The comment at openslide-vendor-mirax.c:646 shows that this is known for positions at (0, 0), which are filtered there.

Suggested fix: limit the offsets, or use a spatial index. The port goes through the list of tiles instead if the range has more positions than there are tiles (`tiles_in_region` in `src/grid.rs`), so a read never takes more steps than the number of tiles.

### OPENSLIDE-B027: MIRAX positions are searched beyond the slide
- Type: resource (CWE-400)
- Effect: hang
- Trigger: malformed-file
- Input: user
- Severity: medium
- Security: possible
- Evidence: read
- Location: openslide-vendor-mirax.c:662-669, get_tile_position
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

For each tile at higher zoom levels, `positions_per_tile`^2 positions are looked up. The number follows from the sum of the concatenation exponents in `Slidedat.ini`, and is not limited to the positions of the slide. The loop is only this long in slides without a position table and overlaps.

Suggested fix: stop at the last column and row. The port instead calculates from the active positions which images have one, once for each level (`images_with_active_positions` in `src/format/mirax/mod.rs`).

### OPENSLIDE-B028: Number of CZI scenes is not limited
- Type: resource (CWE-789)
- Effect: resource-exhaustion
- Trigger: malformed-file
- Input: user
- Severity: medium
- Security: possible
- Evidence: read
- Location: openslide-vendor-zeiss.c:1061-1076, read_scenes_set_prop
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

Five arrays are allocated for `SizeS` scenes and four are filled, up to 80 GB, before the subblocks are looked at. A scene without subblocks is an error, so the number can never be more than that of subblocks. The int64 value is also cut to int32 at line 1019.

Suggested fix: reject SizeS above the number of subblocks. The port checks that each scene has a subblock before it allocates (`summarize_scenes` in `src/format/zeiss.rs`).

### OPENSLIDE-B029: Work for a sparse DICOM level depends on its declared size only
- Type: resource (CWE-400)
- Effect: hang
- Trigger: malformed-file
- Input: user
- Severity: medium
- Security: possible
- Evidence: read
- Location: openslide-vendor-dicom.c:1152-1187, finalize_level
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

Opening a sparse or concatenated level asks libdicom for each position in the tile matrix whether it has a frame. The size of the matrix is the declared TotalPixelMatrix size divided by the frame size, and does not have to relate to the number of frames. A small file can declare billions of tiles; the bitmap of missing tiles (openslide-grid.c:467) and, for concatenations, `tile_files` are allocated by the same number.

Suggested fix: go through the frames instead of the positions, and limit the matrix. The port goes through the frames and only stores the positions that have one (`build_frame_tile_map` in `src/format/dicom.rs`). The assembly of a concatenation is limited by the number of frames found.

### OPENSLIDE-B030: Tile advance of a Ventana slide becomes NaN without weighted joins
- Type: numeric (CWE-369)
- Effect: hang
- Trigger: rare-valid-input
- Input: user
- Severity: medium
- Security: possible
- Evidence: read
- Location: openslide-vendor-ventana.c:625-626, parse_level0_xml
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

The mean overlap is divided by the sum of the confidences of the joins in that direction. An area with one column or row has no joins in one direction, and all confidences can be 0. 0/0 gives NaN for the tile advance, and with it the level size. In `read_tiles` (openslide-grid.c:233-241) the checks of the advance are false for NaN. The conversion of NaN to tile numbers is undefined; on x86-64 it gives the smallest int64, for which the loop is expected not to end. Not run, as no such slide was at hand.

Suggested fix: use an overlap of 0 if the weight is 0, as the port does.

### OPENSLIDE-B031: Next page of MIRAX tile records is not read from where the file says
- Type: logic
- Effect: rejects-valid
- Trigger: rare-valid-input
- Input: user
- Severity: medium
- Security: no
- Evidence: read
- Location: openslide-vendor-mirax.c:742-893, process_hier_data_pages_from_indexfile
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

Each page of records starts with its length and a pointer to the next page. The pointer is only tested for 0. There is no seek, and the bytes that follow the page are read as the next one. This works if the pages are stored after one another. Otherwise records are read from unrelated data, which usually ends with an error, as the values are checked.

Suggested fix: seek to `next_ptr`. The port does (`walk_pages` in `src/format/mirax/index.rs`).

### OPENSLIDE-B032: CZI slides with more than 128 scenes are rejected
- Type: integer (CWE-197)
- Effect: rejects-valid
- Trigger: rare-valid-input
- Input: user
- Severity: medium
- Security: no
- Evidence: read
- Location: openslide-vendor-zeiss.c:251 (struct czi_subblk) and 654, read_dim_entry
- Upstream: found in 7bebe7ee2b51; latest checked: e1721b448149 (2027-01-02); reported: unknown
- Port: fixed

The scene number is stored in an int8_t. Scene 128 becomes -128, and read_scenes_set_prop rejects the slide with "out-of-range scene".

Suggested fix: int32_t.
