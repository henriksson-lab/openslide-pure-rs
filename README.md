# openslide-pure-rs

A Rust translation of [OpenSlide](https://openslide.org/), a library for reading whole-slide images (digital pathology).

Includes full **Mirax (.mrxs)** support from 3DHISTECH scanners; format reverse engineered to support 4th channel,
trying to [address long-standing problems with this format](https://www.openmicroscopy.org/2016/01/06/format-support.html).
Fix yet to be contributed upstream (more testing needed)

* 2027-01-02 **v0.2.2** on crates.io, with everything below
* 2027-01-02: LZW compressed TIFF tiles and images without an end code, or that the `tiff` crate wrongly rejects, can be read; newer OpenJPEG and JPEG XR translations
* 2027-01-02: Mirax: red and blue are no longer swapped in `read_region_argb` and `openslide_read_region`, and exported slides have all colours; chroma of JPEG images is enlarged as in libjpeg; NDPI and VMS slides have the quickhash and the other properties of OpenSlide; DICOM slides no longer have properties for each frame; gray TIFF slides can be read with these functions too
* 2027-01-02: Regions that start between two pixels of a level are interpolated, and pixels outside the slide are transparent, as in OpenSlide (TIFF-based, NDPI/VMS and DICOM slides); DICOM files that are also TIFF open as DICOM unless named `.tif`/`.tiff`
* 2027-01-02: Closer to OpenSlide: colours of JPEG images in TIFF files follow the TIFF tag, reduced NDPI/VMS levels are averaged, DICOM properties keep the text in the file, and Zeiss, Sakura and VMU slides are transparent outside of the tiles
* 2027-01-02: Tiles at the right and bottom edge of TIFF slides: fixed errors (JPEG 2000, LZW) and shifted rows (uncompressed)
* 2027-01-02: Region properties of Ventana slides give where the areas are drawn (differs from OpenSlide); sizes and counts in damaged files are checked before allocating
* 2026-08-31: Fixes to Mirax reader
* 2026-06-30: More formats expose raw byte access
* 2026-07-29: Pure rust; vendoring modified zune-jpeg until upstream accepts patches
* 2026-07-13: Support to get raw compressed tile data out. Now tracking openslide 4.0.1
* 2026-06-07: Audits and performance work
* 2026-06-03: Audit on real data from https://openslide.cs.cmu.edu/download/openslide-testdata/ ; benchmarking
* 2026-05-30: Further audits. **This crate is still experimental**
* 2026-05-28: Blind-translated a large number of non-MRXS formats. **These need real data to be tested**; please provide files if you find bugs and I will make them work!

## This is an LLM-mediated faithful translation, not the original code

* You can [see how we approach translations here](https://github.com/henriksson-lab/rustification)
* In short, we mostly agree with [this manifesto](https://rewrites.bio/)
* **Check the original GitHub pages for information about the package**. This README is kept sparse on purpose. It is not meant to be the primary source of information.
* Translations are not endorsed by the original authors unless otherwise noted. **Do not send bug
  reports to the original developers**. Use the Rust translation GitHub issues page instead.
* If this is scientific code and you use it for your research:
  * Please cite the original authors
  * Behavior is not guaranteed to be the same as the original version. Be sure to specify the git commit hash of the Rust translation
  * If you like our translations, feel free to also cite [our preprint](https://doi.org/10.48550/arXiv.2608.13029)

## Format support

Original OpenSlide supports a broad set of vendor backends. This crate has a
MIRAX translation, including support for MRXS slides with missing fluorescence
channels, plus verified, blind, or partially verified translations for the other
OpenSlide formats listed below.

Real-data verification status is tracked in `docs/maturity-report.md`;
promotion criteria for moving a backend out of experimental status are tracked in
`MATURITY_PLAN.md` and `docs/status-policy.md`. A backend is only considered
mature after repeatable fixture parity, benchmark/RSS baselines, CI coverage,
and dependency caveats are recorded.

Source for the original OpenSlide format list:
[Virtual slide formats understood by OpenSlide](https://openslide.org/formats/).

## Comparison with OpenSlide

The Rust translation tracks upstream OpenSlide through commit
[`9b96e1add99e09b23c47a4e18e05450d507c8747`](https://github.com/openslide/openslide/commit/9b96e1add99e09b23c47a4e18e05450d507c8747).
The vendored C reference is `7bebe7ee2b51`; later commits do not change the C source.

On 2027-01-02 the crate was compared with this version of the C library on 55 public test slides:
levels, downsamples, properties, all associated images, and regions at whole and fractional
positions. The levels, downsamples and lists of associated images are the same for all of them. The table gives
the largest difference in any channel, out of 255, in the sampled regions and in the associated images.

| Format | Extensions | Slides | Regions | Associated images | Notes |
|---|---|---:|---:|---:|---|
| Aperio | `.svs`, `.tif` | 7 | 3 | 3 | |
| ARGOS | `.avs` | 2 | 3 | 3 | |
| DICOM | `.dcm` | 8 | 3 | 3 | Some properties are missing (D018) |
| Generic tiled TIFF | `.tif` | 1 | 3 | 3 | |
| Hamamatsu NDPI | `.ndpi` | 8 | 4 | 3 | |
| Hamamatsu VMS | `.vms` | 3 | 3 | 1 | |
| Hamamatsu VMU/NGR | `.vmu`, `.ngr` | 0 | | | **No real slide to test with** |
| Huron | `.tif` | 3 | 4 | 0 | |
| Leica | `.scn` | 2 | 3 | 3 | |
| MIRAX / 3DHISTECH | `.mrxs` | 9 | 5 | 3 | Differs on purpose at the higher levels (D009) |
| Philips | `.tiff` | 4 | 3 | 3 | |
| Sakura | `.svslide` | 0 | | | **No real slide to test with** |
| Trestle | `.tif` | 3 | 5 | 3 | |
| Ventana | `.bif`, `.tif` | 2 | 5 | 3 | Also opens `Ventana-1.bif`, which OpenSlide refuses |
| Zeiss CZI | `.czi` | 3 | 3 | 3 | With the feature `jpegxr` also JPEG XR files, which OpenSlide refuses |

The remaining differences are rounding in the JPEG, JPEG 2000 and drawing code. Deliberate ones are
listed in [DEVIATIONS.md](DEVIATIONS.md), and faults of OpenSlide itself in
[UPSTREAM_BUGS.md](UPSTREAM_BUGS.md). The synthetic debug backend of OpenSlide
(`OPENSLIDE_DEBUG=synthetic`) is included too.

Speed has not been measured again after these changes. In July 2026, reading small regions was about as
fast as with OpenSlide 3.4.1 or up to five times faster in most formats, with 0.2 to 0.8 times the memory
(`scripts/bench-realdata.py`).

The JPEG, PNG, and BMP decoders in this crate are tile/associated-image
decoders. Container support is listed separately above; reader maturity labels
describe fixture-backed OpenSlide parity, not broad vendor-format completeness.

There are no remaining original OpenSlide vendor formats without a Rust backend
in this repository. Unsupported reads should be reported as codec/layout
limitations through `UnsupportedFormat` errors rather than silent detection gaps.
The public wrapper also exposes `open_optional()` to mirror
`openslide_open()` returning NULL for unrecognized files while preserving
`Result` errors for recognized-but-failing opens. It also exposes sorted
`property_names()` enumeration and
`property_names_null_terminated()` to mirror OpenSlide core's stable
NULL-terminated property-name array in addition to the Rust `properties()` map
accessor and named `property_value(name)` lookup, plus
`associated_image_names_null_terminated()`,
`associated_image_dimensions(name)`, and `associated_image_dimensions_i64(name)`
to mirror OpenSlide's metadata-only associated-image size query where reader
metadata is available, including `(-1, -1)` invalid-name sentinel behavior.
Associated-image ICC profile queries are exposed through
`associated_image_icc_profile_size(name)` and
`associated_image_icc_profile_size_i64(name)`, plus
`associated_image_icc_profile(name)`; Aperio returns thumbnail ICC metadata only
when upstream's main/thumbnail `ICC Profile` names match, DICOM returns stored
sibling associated profiles, and readers without associated ICC metadata report
no profile. Slide-level ICC profile size is exposed as
`icc_profile_size()` and
`icc_profile_size_i64()` beside `icc_profile()`, plus copy-style
`read_icc_profile_into()` and
`read_associated_image_icc_profile_into()` helpers that mirror OpenSlide's
caller-provided destination-buffer API, including destination clearing on
undersized buffers and profile read failures. `best_level_for_downsample()`
follows OpenSlide core's forward level-scan semantics, including non-finite
comparison behavior, and `level0_dimensions()` mirrors OpenSlide's dedicated level-0
dimensions API. Signed/sentinel variants `level_count_i32()`,
`level_dimensions_i64()`,
`level0_dimensions_i64()`, `level_downsample_i32()`,
`best_level_for_downsample_i32()`, and `read_region_argb_into_i64()` expose the
C API's `int32_t`/`int64_t` argument and `-1` invalid-return shape where that is
useful. The
wrapper also exposes OpenSlide-shaped premultiplied ARGB reads through
`read_region_argb()` and `read_associated_image_argb()` for callers that want
the C API pixel layout instead of straight RGBA images, plus copy-style
`read_region_argb_into()` and `read_associated_image_argb_into()` helpers for
caller-provided destination buffers with OpenSlide-style destination clearing
on read failure. The
wrapper exposes an `OpenSlideCache` handle and `set_cache()` for translated
decoded-tile cache paths in Generic TIFF, Trestle, MIRAX, and the Philips and
Ventana Generic TIFF delegate paths. Cache eviction is byte-capacity driven,
matching OpenSlide's cache policy rather than imposing a fixed entry count;
over-capacity entries are refused and use the translated performance-warning
gate when `OPENSLIDE_DEBUG=performance`.
Core OpenSlide properties such as vendor, ICC size, level metadata, and
associated-image dimensions are finalized centrally after backend open; level
tile-geometry hints are also centralized for TIFF-like/tiled backends that
expose them.

Codec feasibility note: the current dependency graph provides JPEG Baseline
(`zune-jpeg`), PNG, BMP, JPEG 2000/HTJ2K (`dicom-toolkit-jpeg2000`), single-sample
DICOM JPEG Lossless Process 14/SV1 (`pure_jpegli`) and JPEG-LS
Lossless/Near-Lossless (`pure_jpegls`),
TIFF LZW, PackBits, deflate, and Zstd support. JPEG 2000 has a decoder-facing API
boundary with request/options/result types, source/region/tile context, backend
capabilities, a backend config wrapper, a pure-Rust default backend, and an
explicit no-backend implementation for tests or custom configurations;
codestream/JP2 headers are inspected and stream, output, and region capabilities
are checked before requests reach that backend hook. JPEG XR has a
decoder-facing API with request/options types, expected CZI
pixel layouts, decoded-image validation, grayscale channel extraction, backend
metadata/capabilities, a backend config wrapper, a no-backend implementation
for default builds/tests, and a feature-gated default backend. Format
handlers route through a central decoder facade. The
optional `jpegxr` feature adds [jpegxr-pure-rs](https://github.com/henriksson-lab/jpegxr-pure-rs),
a pure Rust translation of Microsoft's codec; without it, JPEG XR is reported as
`UnsupportedFormat`. The older `jpegxr-backend` feature name is kept as an alias. JPEG 2000 still needs broader
real-file fixture coverage and layout coverage; JPEG XR still needs fixture
parity plus broader color and bit-depth handling before it can promote reader
maturity.

Upstream-source audit from the OpenSlide code reviewed during this translation:
the JPEG 2000 path calls OpenJPEG, the DICOM backend uses libdicom and scans
sibling DICOM files by slide identity, and the Zeiss CZI backend names JPEG XR
compression but rejects it during level validation. The Rust dispatcher mirrors
OpenSlide's format registry order, including separate Hamamatsu VMS/VMU and
NDPI dispatch entries. The Rust code therefore documents JPEG 2000 breadth,
JPEG XR, broad multifile CZI, and multi-plane or multi-optical-path DICOM work
here as remaining fixture-backed audit areas.

## Test data

Public test data is available from the OpenSlide testdata archive for every
format in the table except Sakura, which is not currently listed in OpenSlide's
`index.json`. The downloader below keeps large fixtures under `.tmp/`, verifies
SHA-256 checksums, and can optionally extract zip-based formats.

```sh
# List all available public OpenSlide testdata entries and download profiles.
scripts/download-openslide-testdata.py --list

# Small MRXS set for this crate's translated backend.
scripts/download-openslide-testdata.py --profile mrxs --extract --allow-distributable

# Check selected files and total size before downloading.
scripts/download-openslide-testdata.py --profile coverage --dry-run --allow-distributable

# One representative sample for most original OpenSlide backends.
# This is large; check --list before running.
scripts/download-openslide-testdata.py --profile coverage --extract --allow-distributable

# Fetch only one backend family, for example Aperio or MIRAX.
scripts/download-openslide-testdata.py --format aperio
scripts/download-openslide-testdata.py --format argos
scripts/download-openslide-testdata.py --format huron
scripts/download-openslide-testdata.py --format mirax --extract --allow-distributable
```

By default the script refuses entries whose OpenSlide testdata license is
`distributable`; pass `--allow-distributable` when you intentionally want those
samples. Downloaded files are ignored by Git via `.tmp/`.

## Features

- **Rust format parsers and decoders** -- default builds avoid native codec and
  compositor libraries; optional oracle features can enable native helpers for
  regression comparison
- **Multi-channel fluorescence** -- reads individual filter channels (DAPI, FITC, TRITC, CY5, etc.) from packed JPEG tiles and separate filter level tile sets
- **Per-channel access** -- `read_region(channel, ...)` returns a single grayscale channel
- **RGBA compositing** -- `read_region_rgba(...)` maps any channels to R/G/B/A
- **JPEG/PNG/BMP decoding** -- declared-format tile decoding, with
  upstream-style JPEG-only Mirax associated images
- **Multi-level pyramid** -- access any zoom level from full resolution down to thumbnail
- **Tile caching** -- LRU cache avoids redundant JPEG decoding across channel reads
- **Associated images** -- macro, label, and thumbnail images
- **Properties** -- all Slidedat.ini metadata exposed as key-value pairs
- **CLI tool** -- `info` command shows all layers, filters, z-stacks, and tile formats
- **Extensible** -- `SlideBackend` trait allows adding new format vendors

## Native build dependencies

Default builds do not require a C compiler or native codec/compositor
development files.

Historical audit wording described this as "Rust format parsers with native helpers";
after the no-C refactor, native helpers are default-off oracle/test paths only.

The default JPEG decode paths use the vendored pure-Rust `zune-jpeg` backend,
including region decode, TIFF `JPEGTables` assembly, and sampled file-region
decode. MCU-aligned coefficient-domain lossless crop/transcode also uses the
vendored pure-Rust zune-jpeg backend. The optional default-off `native-jpeg`
feature links system `libjpeg` only for regression oracle tests. The optional
default-off `native-cairo-oracle` feature links Cairo for compositor regression
tests.

`zune-core` and `zune-jpeg` are vendored under `vendor/` from the upstream
0.5.x crates with the OpenSlide JPEG decode-control and coefficient-transcode
patches applied locally. This keeps normal JPEG decode and derived compressed
JPEG extraction pure Rust without depending on the temporary fork while the
upstream API review is pending.

## Quick start

### Library usage

```rust
use openslide_rs::OpenSlide;

let slide = OpenSlide::open("slide.mrxs")?;

println!("Levels: {}", slide.level_count());
println!("Channels: {}", slide.channel_count());
let (w, h) = slide.level_dimensions(0).unwrap();

// Read a single channel (e.g. DAPI = channel 0)
let gray = slide.read_region(0, (w / 2) as i64, (h / 2) as i64, 0, 256, 256)?;
// gray.data is Vec<u8>, 1 byte per pixel

// Read all channels composited into RGBA
let rgba = slide.read_region_rgba(
    [Some(0), Some(1), Some(2), Some(3)],  // ch0→R, ch1→G, ch2→B, ch3→A
    (w / 2) as i64, (h / 2) as i64,
    0, 256, 256,
)?;
```

### Lossy compressed tile extraction

For already-lossy source data, `compressed_level_info()` and
`read_compressed_tile()` can expose compressed blocks without decoding pixels
and recompressing them. This is intentionally not a general compressed export
API: lossless or uncompressed source data reports `NotSupported`, and callers
should use `read_region*` for those cases.

Returned tiles use either `CompressedTileMode::OriginalBytes`, which points at
exact source bytes, or `CompressedTileMode::DerivedLosslessJpeg`, which emits a
standalone JPEG stream by table merge or coefficient-domain crop/repack without
pixel-domain recompression. `CompressedBytes` may be in memory, a single file
range, or multiple source file ranges for fragmented data.

See [docs/compressed-extraction.md](docs/compressed-extraction.md) for support
details and OME-Zarr caveats. A runnable example is available at
[examples/compressed_extraction.rs](examples/compressed_extraction.rs):

```sh
cargo run --example compressed_extraction -- slide.svs
```

To write a standalone JPEG for one derived, jpegtran-style crop tile:

```sh
cargo run --example jpegtran_crop -- slide.mrxs 0 0 0 crop.jpg
```

### CLI

#### Slide info

```
$ openslide-pure-rs info slide.mrxs

=== Slide Info ===
Slide ID:       0A6E096C19BC4977A324C3AE7EFD105F
Slide type:     SLIDE_TYPE_FLUORESCENCE
Magnification:  20x
Image grid:     258 x 615

=== Hierarchical Layers (4) ===

HIER_0: "Slide zoom level" (10 levels)
  Level 0: "ZoomLevel_0" [...]  format=JPEG, tile=256x256, mpp=0.325

HIER_2: "Slide filter level" (4 levels)
  Level 0: "FilterLevel_0" [...]  filter="DAPI-5060C-ZHE-ZERO", z_steps=8
  Level 1: "FilterLevel_1" [...]  filter="LED-FITC-A-ZHE-ZERO", z_steps=8
  Level 2: "FilterLevel_2" [...]  filter="LED-TRITC-ZERO", z_steps=8
  Level 3: "FilterLevel_3" [...]  filter="CY5-4040C", z_steps=8

=== Channels (4) ===
  Ch 0: DAPI-5060C-ZHE-ZERO
  Ch 1: LED-FITC-A-ZHE-ZERO
  Ch 2: LED-TRITC-ZERO
  Ch 3: CY5-4040C

=== Computed Dimensions ===
  Level  0:  66048 x 157440  (downsample 1)
  ...
  Level  9:    129 x 307     (downsample 512)
```

#### Read a single channel

```sh
# DAPI channel at full resolution, 256x256 tile from the center
openslide-pure-rs read slide.mrxs 33024 78720 256 256 --channel 0 --out dapi.png

# CY5 channel (4th filter)
openslide-pure-rs read slide.mrxs 33024 78720 256 256 --channel 3 --out cy5.png

# Read from a lower zoom level (level 9 = 512x downsample)
openslide-pure-rs read slide.mrxs 0 0 129 307 --level 9 --channel 0 --out thumb.png
```

#### All channels side by side

```sh
# Horizontally concatenate all channels into one image
openslide-pure-rs read slide.mrxs 0 0 129 307 --level 9 --all --out all_channels.png
# → Wrote 516x307 (4 channels: DAPI | FITC | TRITC | CY5) to all_channels.png
```

#### RGB composite

```sh
# Map channels to RGB (e.g. DAPI→Red, FITC→Green, TRITC→Blue)
openslide-pure-rs read slide.mrxs 33024 78720 256 256 --rgb 0,1,2 --out composite.png
```

## API

| Method | Description |
|--------|-------------|
| `OpenSlide::open(path)` | Open a slide file |
| `OpenSlide::open_optional(path)` | Open with OpenSlide-style `NULL`/`None` for unrecognized files |
| `OpenSlide::open_c_api(path)` | Open with OpenSlide-style terminal-error handle for recognized open failures |
| `openslide_open(path)` | C API-shaped open helper returning `None` or an `OpenSlide` handle |
| `openslide_close(slide)` | C API-shaped close helper consuming the handle |
| `OpenSlide::detect_vendor(path)` | Detect format without opening |
| `openslide_detect_vendor(path)` | C API-shaped vendor detection helper |
| `OpenSlide::version()` | Crate implementation version |
| `OpenSlide::get_version()` / `openslide_get_version()` | OpenSlide C API-shaped version query |
| `slide.get_error()` | First terminal error string, mirroring `openslide_get_error()` |
| `OpenSlideCache::new(bytes)` | Create a detached shared tile cache |
| `openslide_cache_create(bytes)` | C API-shaped cache creation helper |
| `slide.set_cache(cache)` | Attach a shared tile cache |
| `openslide_set_cache(slide, cache)` / `openslide_cache_release(cache)` | C API-shaped cache helpers |
| `slide.channel_count()` | Number of channels (e.g. 4 for DAPI/FITC/TRITC/CY5) |
| `slide.channel_name(ch)` | Channel name (filter name for fluorescence) |
| `slide.level_count()` | Number of zoom levels |
| `slide.level_count_i32()` | Signed OpenSlide-style level count |
| `openslide_get_level_count(slide)` | C API-shaped signed level count |
| `slide.level_dimensions(level)` | (width, height) at a zoom level |
| `slide.level_dimensions_i64(level)` | Signed OpenSlide-style dimensions, `(-1, -1)` when invalid |
| `openslide_get_level_dimensions(slide, level)` | C API-shaped signed level dimensions |
| `slide.level0_dimensions()` | (width, height) at level 0 |
| `slide.level0_dimensions_i64()` | Signed OpenSlide-style level 0 dimensions |
| `openslide_get_level0_dimensions(slide)` | C API-shaped signed level 0 dimensions |
| `slide.level_downsample(level)` | Downsample factor (1.0 at level 0) |
| `slide.level_downsample_i32(level)` | Signed OpenSlide-style downsample, `-1.0` when invalid |
| `openslide_get_level_downsample(slide, level)` | C API-shaped signed level downsample |
| `slide.best_level_for_downsample(ds)` | Best level for a target downsample |
| `slide.best_level_for_downsample_i32(ds)` | Signed OpenSlide-style best-level result |
| `openslide_get_best_level_for_downsample(slide, ds)` | C API-shaped signed best-level query |
| `slide.read_region(ch, x, y, level, w, h)` | Read a single channel as `GrayImage` |
| `slide.read_region_rgba(chs, x, y, level, w, h)` | Composite channels into `RgbaImage` |
| `slide.read_region_argb(x, y, level, w, h)` | Read default RGB as premultiplied ARGB |
| `slide.read_region_argb_into(buf, x, y, level, w, h)` | Copy default RGB premultiplied ARGB into a buffer |
| `slide.read_region_argb_into_i64(buf, x, y, level, w, h)` | Signed OpenSlide-style ARGB region copy |
| `openslide_read_region(slide, buf, x, y, level, w, h)` | C API-shaped premultiplied ARGB region copy |
| `slide.compressed_level_info(level)` | Report whether a level can expose source lossy-compressed tiles |
| `slide.read_compressed_tile(level, col, row, preferred_modes)` | Return one lossy compressed tile as original source bytes or derived lossless JPEG bytes |
| `slide.properties()` | All metadata as HashMap |
| `slide.property_names()` | Sorted property names |
| `slide.property_names_null_terminated()` | OpenSlide-style NULL-terminated property-name array |
| `slide.property_value(name)` | Property value by name |
| `openslide_get_property_names(slide)` / `openslide_get_property_value(slide, name)` | C API-shaped property queries |
| `slide.associated_image_names()` | List associated images |
| `slide.associated_image_names_null_terminated()` | OpenSlide-style NULL-terminated associated-image name array |
| `slide.associated_image_dimensions(name)` | Associated image dimensions |
| `slide.associated_image_dimensions_i64(name)` | Signed OpenSlide-style associated image dimensions |
| `openslide_get_associated_image_names(slide)` / `openslide_get_associated_image_dimensions(slide, name)` | C API-shaped associated-image metadata queries |
| `slide.read_associated_image(name)` | Read an associated image |
| `slide.read_associated_image_argb(name)` | Read an associated image as premultiplied ARGB |
| `slide.read_associated_image_argb_into(name, buf)` | Copy associated image premultiplied ARGB into a buffer |
| `openslide_read_associated_image(slide, name, buf)` | C API-shaped associated-image ARGB copy |
| `slide.icc_profile_size()` | Slide ICC profile byte length |
| `slide.icc_profile_size_i64()` | Signed OpenSlide-style slide ICC profile byte length |
| `openslide_get_icc_profile_size(slide)` | C API-shaped signed slide ICC profile byte length |
| `slide.icc_profile()` | Slide ICC profile bytes |
| `slide.read_icc_profile_into(buf)` | Copy slide ICC profile into a buffer |
| `openslide_read_icc_profile(slide, buf)` | C API-shaped slide ICC profile copy |
| `slide.associated_image_icc_profile_size(name)` | Associated image ICC profile byte length |
| `slide.associated_image_icc_profile_size_i64(name)` | Signed OpenSlide-style associated ICC profile byte length |
| `openslide_get_associated_image_icc_profile_size(slide, name)` | C API-shaped signed associated ICC profile byte length |
| `slide.associated_image_icc_profile(name)` | Associated image ICC profile bytes |
| `slide.read_associated_image_icc_profile_into(name, buf)` | Copy associated image ICC profile into a buffer |
| `openslide_read_associated_image_icc_profile(slide, name, buf)` | C API-shaped associated ICC profile copy |
| `slide.vendor()` | Format vendor name |

`properties::OPENSLIDE_PROPERTY_NAME_*` aliases mirror OpenSlide's public
property-name macros for direct source translation; shorter `PROPERTY_*`
constants remain available.
`properties::_OPENSLIDE_PROPERTY_NAME_*` aliases mirror OpenSlide's private
level, associated-image, and region property-name templates used internally by
the C sources.
Crate-level `openslide_*` helpers cover the public functions in upstream
`openslide.h`; Rust methods remain available for idiomatic callers.
The `debug` module mirrors OpenSlide's private debug flag enum, keyword table,
`_openslide_debug()` helper, and `_openslide_performance_warn_once()` warning
gate; synthetic slide detection now uses that shared translation surface.
The `util` module mirrors selected private helpers from `openslide-util.c`,
including key-file size/BOM handling, exact-size zlib/Zstd decompression, seek
arithmetic, shared signed-integer and double parsing, numeric formatting,
duplicated property canonicalization, checked file-range reads for TIFF-like
tile/tag payloads,
background-color and bounds property formatting, and ARGB32 tile clipping.

## Building

```
cargo build
cargo test
```

## Project structure

```
src/
  lib.rs                 Public API (OpenSlide, RgbaImage)
  main.rs                CLI tool (info command)
  error.rs               Error types
  pixel.rs               RgbaImage buffer
  cache.rs               LRU tile cache
  grid.rs                Tile grid with region queries
  properties.rs          Property name constants
  decode/
    jpeg.rs              JPEG -> RGBA (3 or 4 component)
    png.rs               PNG -> RGBA
    bmp.rs               BMP24 -> RGBA
  format/
    aperio.rs            Aperio SVS/TIFF backend
    dicom.rs             DICOM WSI backend
    hamamatsu.rs         Hamamatsu VMS/VMU/NDPI backend
    leica.rs             Leica SCN backend
    mirax/
      mod.rs             MiraxSlide backend (open, read_region)
      slidedat.rs        Slidedat.ini parser
      index.rs           Index.dat binary parser
      tile.rs            Tile/Image/Level types
    philips.rs           Philips TIFF backend
    sakura.rs            Sakura SVSlide SQLite backend
    synthetic.rs         Debug-gated synthetic test backend
    tiff.rs              Shared tiled TIFF backend
    trestle.rs           Trestle TIFF backend
    ventana.rs           Ventana iScan/BIF backend
    zeiss.rs             Zeiss CZI backend
```

## Mirax format notes

A `.mrxs` slide consists of a companion directory containing:

- **Slidedat.ini** -- metadata, layer definitions, data file paths
- **Index.dat** -- binary index mapping tile coordinates to data file offsets
- **DataNNNN.dat** -- compressed tile data (JPEG/PNG/BMP)

Tiles are organized in a multi-level pyramid. Each level doubles the downsample factor. The index uses a linked-list page structure for tile entries.

Mirax slides can have multiple hierarchical dimensions beyond zoom:
- **Filter channels** (fluorescence: DAPI, FITC, TRITC, CY5, etc.)
- **Z-stack focus levels** (extended depth of field)
- **Zoom masks**

## License

LGPL-2.1

## Citing / Acknowledgements

From upstream repository:

> OpenSlide has been developed by Carnegie Mellon University and other contributors.

> OpenSlide has been supported by the National Institutes of Health and the Clinical and Translational Science Institute at the University of Pittsburgh.

> Development of DICOM and ICC functionality was supported by NCI Imaging Data Commons and has been funded in whole or in part with Federal funds from the National Cancer Institute, National Institutes of Health, under Task Order No. HHSN26110071 under Contract No. HHSN261201500003l.

If you use our translation, we recommend that you also cite the precise version you use. If you link to [crates.io](http://crates.io), you can cite the version number;
but if you link to our Git repository, for reproducibility, it is better that you provide the URL to the repository and the git hash (Github lists it high up on the page as 7 letters, under the Code button, e.g. '21751cd')

In addition, we appreciate if you cite the paper below describing the translation approach. If for some reason you struggle with journal citation limits, please prioritizing citing the original software over our translation paper.

> Johan Henriksson. Static analysis-guided agentic AI translation enables Rust as a full stack bioinformatics language. arXiv:2608.13029, 2026. https://doi.org/10.48550/arXiv.2608.13029
