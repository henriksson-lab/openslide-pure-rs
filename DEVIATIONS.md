# Deviations from OpenSlide

- Format: 1
- Upstream: OpenSlide v4.0.1-33-g7bebe7ee, commit 7bebe7ee2b51
- Audited: 2027-01-02, unknown number of rounds; list made afterwards from notes and code differences
- Not covered: a systematic comparison of error messages, property lists and the C interface; openslide-vendor-synthetic.c, the command-line tools; behaviour of readers for which no reference slide could be opened (see `docs/maturity-report.md`)

Collected on 2027-01-02 from the older list in `OPENSLIDE_BUGS.md`, the documentation and the differences between the C code and
the port. It was compiled by an AI model and has not been checked by a person. Differences that come from fixing a bug are in
`UPSTREAM_BUGS.md`.

### OPENSLIDE-D001: JPEG XR (`JPEGXR_NDPI`, compression 22610) NDPI files are read
- Reason: feature
- Output: content
- Upstream: cannot open them
- Here: reads them with the `jpegxr` feature
- Old ID: 3

**Reproduce**
```python
openslide.OpenSlide("DM0014 - 2020-04-02 10.25.21.ndpi")
# OpenSlideError: No such value: directory 0, tag 278
```
Local fixtures: `hamamatsu/DM0014 - 2020-04-02 10.25.21.ndpi` and `...11.10.47.ndpi`.

**Root cause**

These slides store tiles (and the macro image) as JPEG XR (TIFF compression
`22610`, `JPEGXR_NDPI`) rather than baseline JPEG. Upstream's Hamamatsu reader
assumes JPEG strips and dies looking for `ROWSPERSTRIP` (tag 278); it has no JPEG
XR decode path. **OpenSlide 4.x (current `main`) also has no NDPI JPEG-XR
support** — its `openslide-vendor-hamamatsu.c` contains no compression-22610 or
JPEG-XR handling — so no released or in-development OpenSlide reads these files.

**Rust port (now reads them)**

`--features jpegxr` now routes NDPI tiles and the macro image through the JPEG XR
backend (`src/decode/jpegxr.rs`) when the compression tag is `22610`. The DM0014
slides open and read: 69888×34944 (4 levels) and 66304×32256 (5 levels), with a
decoded macro associated image. Caveat: the TIFF tags declare YCbCr/3-sample/8-bit
but the JPEG-XR codestreams actually carry single-channel 16-bit gray, so we
decode them as `Gray16`. Pixel **correctness is unverifiable** — no reference
reader (including OpenSlide 4.x) opens these — so the grayscale interpretation is
our best-effort inference, not a checked baseline.

### OPENSLIDE-D002: `.ndpis` fluorescence set is read as one slide
- Reason: feature
- Output: content
- Upstream: unsupported file
- Here: one channel per member file
- Old ID: 4

**Reproduce**
```python
openslide.OpenSlide("test3.ndpis")
# OpenSlideUnsupportedFormatError: Unsupported or missing image file
```
Local fixture: `manuel/test3.ndpis` (+ its three `test3-*.ndpi` members).

**Root cause**

`.ndpis` is a small INI descriptor binding several single-channel `.ndpi` files
into one multi-channel fluorescence slide. Upstream (including OpenSlide 4.x)
does not model the set container.

**Rust port (now reads it):** a `NdpiSetSlide` backend parses the `.ndpis` INI,
opens each member `.ndpi`, and exposes one channel per member. `test3.ndpis`
opens as a single 3968×4864 / 7-level slide with three channels (DAPI/FITC/TRITC)
and reads distinct per-dye data. The per-member channel intensity uses
`max(R,G,B)` of the member — a defensible choice, not a documented spec.

### OPENSLIDE-D003: The hierarchical root table is a cross product, not consecutive blocks
- Reason: feature
- Output: none
- Upstream: reads the first zoom levels only
- Here: computes the entry for any hierarchy, e.g. channels
- Old ID: MIRAX 1

The index's hierarchical root table has `Π HIER_i_COUNT` entries, addressed
mixed-radix with the first hierarchy varying fastest. C OpenSlide reads the zoom
levels as the first `HIER_0_COUNT` entries, which is the same thing only because
the zoom hierarchy is first. Any addressing beyond the zoom axis — which the C
driver never does, and which this port needs for fluorescence channels — must
compute the entry. Searching the table for blocks that "look like" tile data
lands on a neighbouring hierarchy's records: on the SDK's own demo slide, the
fourth such block is the **Scan info layer**, not a channel.

### OPENSLIDE-D004: Non-hierarchical records are 20 bytes and there can be more than one
- Reason: feature
- Output: content
- Upstream: reads the first record, and requires x and y to be 0
- Here: reads all records, with x and y
- Old ID: MIRAX 2

A non-hierarchical record is `{x, y, offset, length, fileno}`. C OpenSlide reads
the first record of the first page only, and requires the `x` and `y` fields to
be zero — it treats them as padding. That makes every record other than the one
at the origin unreachable, including the intensity-correction table at `x = 1`
and the slide-flag records.

### OPENSLIDE-D005: First page of a MIRAX page chain may have records
- Reason: feature
- Output: content
- Upstream: a first page with a count other than 0 is an error
- Here: accepted
- Old ID: MIRAX 3

Both drivers walk `{count, next}` pages. C OpenSlide additionally requires the
first page's `count` to be 0 and treats anything else as a corrupt level. A
non-zero count on the first page is legal; only `next == 0` ends a chain.

That this is valid rests on the format description that the port was made from, and could not be confirmed in the OpenSlide source, so it is not listed as a bug. The missing seek to the next page is OPENSLIDE-B031.

### OPENSLIDE-D006: The MIRAX index header has fixed offsets
- Reason: feature
- Output: content
- Upstream: offsets follow from the length of the expected slide ID
- Here: the slide ID is a field of 32 bytes
- Old ID: MIRAX 4

C OpenSlide computes the root-table offsets as
`strlen("01.02") + strlen(uuid)`, i.e. from the expected slide ID's length. The
slide-ID field is a fixed 32 bytes. A slide whose `SLIDE_ID` is not exactly 32
characters shifts both roots and misparses instead of failing cleanly.

That this is valid rests on the format description that the port was made from, and could not be confirmed in the OpenSlide source, so it is not listed as a bug.

### OPENSLIDE-D007: MIRAX index version `01.01` is accepted
- Reason: feature
- Output: content
- Upstream: only `01.02`
- Here: also `01.01`
- Old ID: MIRAX 5

C OpenSlide accepts only `01.02`. `01.01` differs solely in having no
non-hierarchical root, and its slide ID is not cross-checked.

### OPENSLIDE-D008: MIRAX channels index a BGR component slot
- Reason: feature
- Output: none
- Upstream: has no channels
- Here: channels are mapped to slots of the decoded tile
- Old ID: MIRAX 6

`STORING_CHANNEL_NUMBER` indexes the decoder's memory order, which for the
ordinary MIRAX JPEG tile is BGR — so the RGB plane is `2 - slot`. The C driver
has no channel concept at all (it composites to RGBA and exposes nothing), so
this is an extension rather than a divergence, but it is the single easiest
thing to get wrong: a reader that treats the slot as an RGB plane index names
every channel after the wrong dye, and returns an all-zero array for channel 0
of a two-channel filter level.

Reads without a choice of channels (`read_region_argb`, `openslide_read_region`)
give the colours of the tile, as in the C driver. An exported slide has a single
filter of the type `SLIDE_TYPE_BRIGHTFIELD`, which stands for all three colours.

Note also that `IMAGE_FORMAT` does **not** determine the component order. The
scanner emits `JPEG_RGB` for tiles encoded exactly like `JPEG` ones, and selects
the 4:4:4 encoder while still writing `JPEG`. The tile's own bitstream decides.

### OPENSLIDE-D009: The stored MIRAX pyramid is on the nominal grid
- Reason: precision
- Output: content
- Upstream: camera positions are applied at all levels
- Here: camera positions are applied only where a tile lies inside one field of view
- Old ID: MIRAX 7

Camera positions place tiles only at the levels where a tile lies inside one
FOV. Above that the stored pixels are already a downsample of the *nominal*
mosaic — measured at r = 1.00000 against a nominal reconstruction and r = 0.03
against a stitched one — so scaling a FOV position there applies a correction
the pixels do not have. A consequence worth knowing: a MIRAX slide's own pyramid
is **not** a reduction of its own stitched level 0, and is larger by the overlap
fraction (about 7 % on the demo slide).

### OPENSLIDE-D010: MIRAX records with a negative image index are skipped
- Reason: feature
- Output: content
- Upstream: error `image_index < 0`, the slide does not open
- Here: the record is ignored, as it is taken to mean "no position"

### OPENSLIDE-D011: Compressed MIRAX stitching positions are preferred
- Reason: feature
- Output: content
- Upstream: `VIMSLIDE_POSITION_BUFFER` is used if present, else the stitching layer (openslide-vendor-mirax.c:1063-1068)
- Here: the stitching layer is used if present and compressed, else `VIMSLIDE_POSITION_BUFFER`

Only slides with both tables are affected.

### OPENSLIDE-D012: Codecs and compositing are written in Rust
- Reason: portability
- Output: numeric
- Upstream: libjpeg, OpenJPEG and cairo
- Here: pure Rust JPEG, JPEG 2000 and compositing

JPEG images give the same pixels as with libjpeg-turbo, at full and reduced size. Lossy JPEG 2000 differs by at most 1. Other differences come from drawing: a region or tile that starts between two pixels of a level is interpolated with weights in steps of 1/128 pixel, and cairo rounds differently, as it does for edges with low alpha. Together, pixels of the test slides differ by at most 5 in a channel, and regions at whole positions of slides with a regular tile grid not at all. A damaged JPEG tile is an error as in OpenSlide, but when only the upper part of a tile is needed, the rows below are not decoded and damage there is not noticed.

### OPENSLIDE-D013: Single channels can be read
- Reason: api
- Output: none
- Upstream: only ARGB
- Here: `read_region(channel, ...)` and `channel_count()`; RGBA reads exist as well

### OPENSLIDE-D014: Compressed tiles can be read
- Reason: api
- Output: none
- Upstream: not available
- Here: `read_compressed_tile()`, see `docs/compressed-extraction.md`

### OPENSLIDE-D015: More kinds of CZI subblocks are read
- Reason: feature
- Output: content
- Upstream: only BGR24 and BGR48, channel 0, uncompressed or zstd; otherwise an error
- Here: also gray, float and BGRA pixels, several channels, other dimensions, and JPEG XR with the `jpegxr` feature

### OPENSLIDE-D016: More DICOM transfer syntaxes are read
- Reason: feature
- Output: content
- Upstream: uncompressed explicit VR little endian, JPEG baseline and JPEG 2000
- Here: also e.g. implicit VR, big endian, deflated, RLE, JPEG lossless, JPEG-LS and HTJ2K

### OPENSLIDE-D017: Unusual Ventana geometry is rejected when opening
- Reason: unsupported
- Output: none
- Upstream: opens the slide; reading then fails
- Here: error for a tile advance that is zero or negative

### OPENSLIDE-D018: Some DICOM keywords are not exported as properties
- Reason: unsupported
- Output: content
- Upstream: a property `dicom.<keyword>` for every attribute, named by the dictionary of libdicom
- Here: only for attributes whose keyword is known to the port, which has no full DICOM dictionary

The attributes that the port itself uses, and many common ones, are exported with the same names and values. In the test slides 56 keywords are missing, e.g. `PatientID`, `CodeMeaning` and `ImplementationClassUID`; as many of them are repeated in sequences, this is 33 to 123 properties for each slide.

### OPENSLIDE-D019: Tile size properties differ, and some slides have more properties
- Reason: feature
- Output: content
- Upstream: `openslide.level[N].tile-width` and `tile-height` of NDPI and VMS levels give the area between JPEG restart markers, if there are any; no such properties for Leica, Trestle, Ventana and stitched Mirax slides
- Here: NDPI and VMS levels give the size of the whole JPEG image; the other slides have these properties too

The port also has `openslide.comment` for Philips, `zeiss.FileGuid` and `zeiss.PrimaryFileGuid` for CZI, and `ventana.SlideAnnotation`. Apart from this, DICOM (D018), the Ventana regions (see `UPSTREAM_BUGS.md`) and the bounds of a Mirax slide saved at 1:16 (they follow from D009), the names and values of all properties, the quickhash included, are those of OpenSlide in the test slides.
