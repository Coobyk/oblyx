# `.ntb` (Notability cloud) File Format — Reverse-Engineering Notes

Status: **in progress.** This document records only what has been *verified
against sample files*. Unverified guesses are marked as hypotheses and must not
be relied on.

Samples used for verification were personal notebooks; they are **not** part of
this repository and no content derived from them is committed here. The
historical `ntb_probe` example used during reverse engineering is no longer in
the repository; it was invoked as `cargo run --example ntb_probe -- <path>`.
Current programmatic inspection uses the public `oblyx::ntb` API;
`tests/ntb_scan.rs` also provides diagnostic scans, run with
`NTB_DIR=<dir> cargo test --test ntb_scan -- --nocapture`.

Not affiliated with or endorsed by Notability or Notefile.

---

## 1. Container — VERIFIED

A `.ntb` file is a plain **ZIP archive**, members stored uncompressed
(`compression method = store`).

Observed member layout:

```
version                            1 B      ASCII "1"
manifest.json                      ~109 B   JSON, see below
noteBundle                         main payload
thumbnail.png                      cover thumbnail (PNG)
index/ios/HandwritingIndex.fb      FlatBuffer, per-page stroke OCR index
index/ios/ImageIndex.fb            FlatBuffer, raster image index
index/ios/PDFIndex.fb              FlatBuffer, PDF-page index
assets/<128-hex>.<ext>             content-addressed attachments
```

Notes:

- Only the index type actually present varies by notebook; a notebook with an
  imported PDF carries `PDFIndex.fb`, one with images carries `ImageIndex.fb`,
  and `HandwritingIndex.fb` is essentially always present.
- `assets/` names are the **first 128 hex characters of the SHA-512 of the file
  contents**, plus the extension. This makes assets trivially verifiable: hash
  the member and confirm it matches its own name. (It is *not* SHA-256; that was
  an early wrong guess.) Extensions observed: `.webp`, `.pdf`.
- All 24 assets across 9 sample notebooks verified against SHA-512[:128].
- No directory entries are required; the paths above are the logical layout.

## 2. `manifest.json` — VERIFIED

```json
{
  "subjectId": "<UUID>",
  "subjectName": "<display name>",
  "appVersion": "16.12.5"
}
```

Key order is not stable across files, so consumers must parse the JSON rather
than assume an ordering. `appVersion` is the Notability version that wrote the
archive.

## 3. `version` — VERIFIED

A single byte containing the ASCII character `1`.

## 4. `noteBundle` — FlatBuffer, PARTIALLY DECODED

`noteBundle` **is a standard FlatBuffer** (an earlier claim that it was ruled
out was wrong — the walker simply used a broken discriminator order). The root
`u32` uoffset sits at byte 0 and points to the root table.

### 4.1 Root table — VERIFIED (all 9 samples)

| field | type | meaning |
| --- | --- | --- |
| f0 @56 | 16 B inline | note GUID (raw bytes, not a FlatBuffer string) |
| f3 @120 | string | uppercase device UUID, e.g. `"798E2A39-…"` |
| f4 @40 | u64 | note create/modify timestamp, ms since Unix epoch |
| f5 @76 | string | lowercase device UUID |
| f6 | vector | list of element tables (see 4.2) |
| f7 @30 | u32 | version-like; `8650770` in one sample, `8388626` in another |

Element counts in `root.f6` (full walk, no cap):

| sample | elements |
| --- | --- |
| B1 | 802 |
| Cambridge | 19 |
| D1 | 1882 |
| E1 | 2265 |
| Eth1 | 282 |
| F1 | 1556 |
| G1 | 2802 |
| M1 | 24 |
| P1 | 1235 |

### 4.2 Element taxonomy — PARTIALLY DECODED

Each `root.f6[i]` is a **wrapper table** with `nf=6` vtable fields. The wrapper
holds u64 timestamps and a `f5` uoffset pointing at the **inner object** table.

The inner table's field count (`nf`) determines the element type:

| inner nf | count (Eth1) | type | key fields |
| --- | --- | --- | --- |
| 16 | 220 | **handwriting stroke** (§4.3) | f1 anchor, f7 colour, f8 width, f9 points |
| 12 | 19 | **shape / drawing** (§4.2) | f1 anchor, f5 vector, f9 colour, f10 width, f11 fill? |
| 4 | 16 | unknown | f1 u32 small, f3 u8 |
| 1 | 13 | lightweight element / annotation | f0 u32 (0, 4, or hash) |
| 15 | 7 | **shape / drawing** (§4.2) | f1 anchor, f5 vector, f7 colour, f8 width |
| 7 | 3 | unknown | f0 vector n=1, f5 u8, f6 u32 |
| 8 | 1 | **style record** — font "Inter", size 14 | f4 string (font), f5 f32 (size) |
| 2 | 1 | **page definition** | f1 vector: [width, height, …] in points |
| 13 | 1 | unknown | f0 vector n=1, f12 vector n=2 |
| 11 | 1 | **shape / drawing** (§4.2) | f1 anchor, f5 vector, f9/f10 colour |

**nf=2 (page definition):** The f1 vector's first two f32s are the page width
and height in points. The CreatePage **payload f2** is a u32 holding the
**pageCount** — the number of sibling pages the op materialises, SeqIds
`(site, seq, 0..N-1)` (default 1 when absent). For PDF-bound ops siblings
show consecutive source pages starting at the asset's page offset.
Verified across samples:

| sample | pages | dimensions (pt) | orientation |
| --- | --- | --- | --- |
| B1 | 2 | 651 × 407 | custom |
| E1 | 5 | 596 × 842 | A4 portrait |
| Eth1 | 1 | 596 × 842 | A4 portrait |
| F1 | 7 | 455 × 571 | custom |
| G1 | 6 | (varies) | — |
| P1 | 6 | 842 × 595 | A4 landscape |
| Cambridge, D1, M1 | 0 | — | continuous-scroll |

**nf=8 (style record):** f4 is a FlatBuffer string holding a font family
(e.g. `"Inter"`), f5 an f32 size (e.g. `14.0`), f3 a u8 flag (bold?).
Elem 0 is the *document-level* default style; the same table also appears
per pen. **No typed text exists in any of the 9 samples** — the actual
text characters (if any) are stored elsewhere (see open problem 2).

**nf=11 / 12 / 15 (shapes) — DECODED:**

- f1: struct 2×f32 `(X, Y)` — absolute page anchor, same layout as strokes.
- f5: uoffset → vector of f32s holding the geometry (table below).
- f4: u8 subtype (1 and 3 observed; 1 ↔ line-like vectors, 3 ↔ closed).
- colour: layout-driven (§4.6) — nf=15 → f7; nf=11 → f9 (f10 when f9 is
  not a colour); nf=12 → f9 or f7. Never a field scan — f0/f4 hold noise
  u32s with a valid-looking alpha byte.
- width: first plausible f32 (0.01..100) among f8/f9/f10 that is not the
  colour (e.g. 0.7751, 1.163, 1.550, 3.100 — the same base-width presets
  as strokes).
- f11 (nf=12 only): second colour, likely fill — left unused for now
  (fill renders transparent); semantics unconfirmed.

| vector len | dims | classification |
| --- | --- | --- |
| 8 | `(v0, v1)` | near-equal → ellipse; else → rectangle |
| 12 | `(v0, v1)` | line (2-pt stroke from anchor to anchor+dims) |
| 14 | header at v0; dims `(v1, v2)` | line |

Position convention (top-left vs centre of bbox) is **not** confirmed —
see open problem 3. Element counts: B1 4, D1 2, E1 4, Eth1 2, F1 3,
G1 4, M1 1, P1 4, Cambridge 0 (24 shapes total).

**nf=1 (lightweight element):** Single f0 u32 field with values `0`, `4`, or
a hash-like constant. The wrapper's f5 matches stroke-like table sizes
(32, 36, 44), suggesting a shared envelope. Purpose unknown — possibly an
annotation marker or a degenerate stroke.

Odd vtable field offsets (e.g. 7, 19, 23, 27) are **u8 / bool fields**, not
misaligned u32s. This was confirmed by the field-size gaps between consecutive
offsets.

### 4.3 Stroke table — VERIFIED (two primary subtypes)

Handwriting strokes are inner tables with `nf=16`. Two primary subtypes exist,
distinguished by table size and vtable layout (additional layout variants are
listed in §4.4):

| | Type A | Type B |
| --- | --- | --- |
| tsize | 44 | 40 |
| vtable fields | `[32,24,0,0,0,23,0,19,12,8,0,0,0,0,0,4]` | `[28,20,0,0,0,0,0,16,12,8,0,0,0,0,0,4]` |
| f9 uoffset value | 36 | 32 (layout B); **larger in shifted variants** |

An earlier revision of this table also compared a per-record `u16` (constant
`15360` for Type A, ~14681–15401 for Type B). That came from the superseded
19-byte record reading of the point blob; the real encoding is in §4.4.

Observed distribution (B1, all strokes as they stood before the CRDT fold was
implemented): 55 Type A, 506 Type B out of 561 strokes.

Decoded fields (offsets differ per subtype; shown for Type A → Type B):

| field | Type A off | Type B off | type | meaning |
| --- | --- | --- | --- | --- |
| f1 | 24 | 20 | struct 2×f32 | **stroke anchor (X, Y)** — absolute page coords, X horizontal, Y vertical (top-down). Thumbnail-overlay verified: plotting `(f32[0], f32[1])` tracks the handwriting exactly; the opposite order scatters over empty margin/grid. |
| f7 | 19 | 16 | u32 | **stroke colour** `0xAABBGGRR` (§4.6); f5 is noise (low byte always `0x01`) |
| f8 | 12 | 12 | f32 | **stroke width** in points |
| f9 | 8 | 8 | uoffset | **uoffset from its field slot** to the point-data blob: `P = (tp + fo5[9]) + u32(at slot)`. Equals `tp + tsize` only for layout A; shifted Type B layouts point *past* the table. Follow the uoffset — never assume `tp + tsize`. |
| f15 | 4 | 4 | u32 | optional `audioDuration` |

The f1 struct covers 8 bytes (two f32s). For Type A the second f32 sits at
offset 28 (not listed in the vtable — it is part of the struct, not a separate
field). Verified by thumbnail overlay (dots at `(f32[0], f32[1])`, page-scaled,
land exactly on the ink; the swapped order scatters over empty margin/grid):
`(X=48.97, Y=69.18)` for one Cambridge stroke, `(X=109.44, Y=65.15)` for one
Type B stroke. Across Eth1 strokes, X ranges 27.8–229.9, Y 23.7–153.7 —
page-plausible (handwriting sits in the upper-left of the imported page).
Note: this corrects an earlier reading that had the fields as `(Y, X)`; that
order made anchors exceed the page width on portrait notebooks (e.g. G1 X
up to 839.8 > 595) and put pagination splits on the wrong axis.

**Widths are integer multiples of a base pen width.** Base is `0.7751` (one
notebook uses `0.725`); observed multipliers `1, 2, 4, 5, 10, 15, 30` — matching
Notability's pen/highlighter size presets.

### 4.4 Point-data blob — VERIFIED (`qT` path stream)

Each stroke's `f9` uoffset points at a FlatBuffers **byte vector** (§4.3 —
the target is `follow(f9)`, **not** `tp + tsize`, for shifted Type B
layouts): a `u32` LE length `L`, then exactly `L` bytes of Notability's
`qT` path stream — the same codec Notability Web's `ProcessStroke` worker
decodes.

Stream header (3 bytes):

```
byte 0        version << 3 | precision   (version 0 is all that is seen;
                                          precision 0 = binary16 points,
                                          1 = binary32)
bytes 1-2     u16 LE                      element count
```

Each element then reads as:

```
u8            type, 0..=7 (table below)
1..3 points   type-dependent, 4 bytes each at precision 0, 8 at precision 1
6 bytes       types 0..=3 only: u16 LE width, u16 LE force,
              u8 altitude, u8 azimuth
```

| type | segment | points | attributed tail |
| --- | --- | --- | --- |
| 0 | cubic | 3 — c1, c2, end | yes |
| 1 | quadratic | 2 — control, end | yes |
| 2 | line | 1 — end | yes |
| 3 | moveto | 1 — origin | yes |
| 4 | cubic | 3 | no |
| 5 | quadratic | 2 | no |
| 6 | line | 1 | no |
| 7 | moveto | 1 | no |

- Points are **anchor-relative**, y top-down: absolute = `anchor + point`,
  where the anchor is the stroke's `f1` origin (§4.3). Omitting that
  offset scatters the path ("starburst" render).
- Precision 0 is IEEE-754 binary16, little-endian per component;
  precision 1 is binary32. Non-finite points are dropped, and a
  cubic/quad with a non-finite control still connects to a finite end
  point with a straight segment.
- The first element is normally a moveto, which starts the path at
  `anchor + p`; a stream that opens without one starts at the anchor
  itself.
- An unknown `version` (> 0), `precision` (> 1) or element type (> 7)
  rejects the whole stream — emitting guessed geometry is worse than
  emitting nothing.
- Curves are sampled at `BEZIER_SAMPLES = 12` steps per segment into a
  polyline. The attributed tail is parsed but unused: base width comes
  from table `f8` and colour from `f7` (§4.6).
- `decode_stroke_points()` in `src/ntb.rs` is the reference
  implementation.

This codec replaced an earlier, wrong reading of the same bytes as fixed
19-byte records located by a `00 3c ff 00 00` trailer scan. The trailer
heuristics ("non-standard trailers", shifted-header fallbacks) are gone.

#### Decoded totals (current reader, all 9 samples)

The counts below were originally produced by the historical probe example; they
can now be derived through `oblyx::ntb::open()` from `NtbDocument::strokes`,
`NtbStroke::point_count` and `NtbDocument::shapes`. Counts are the **live**
entities after the CRDT fold (creates patched by modifies, deletes
removed — §7); "path elements" is the sum of `NtbStroke::point_count`,
i.e. the `qT` elements, not the sampled polyline points:

| sample | strokes | path elements | shapes |
| --- | --- | --- | --- |
| B1 | 424 | 10 119 | 1 |
| Cambridge | 0 | 0 | 0 |
| D1 | 810 | 14 479 | 7 |
| E1 | 1 160 | 21 712 | 28 |
| Eth1 | 218 | 3 823 | 1 |
| F1 | 903 | 13 851 | 30 |
| G1 | 1 772 | 48 340 | 17 |
| M1 | 0 | 0 | 0 |
| P1 | 515 | 11 246 | 9 |

Earlier revisions of this document listed pre-fold, trailer-scan numbers
(B1 `563` strokes / `16 800` records, 24 shapes across all samples): those
counted entities the fold now removes, and "records" were 19-byte
trailer-scan rows rather than `qT` elements. P1's live count of `515`
matches the independent mirror in §9 (item 8).

#### Table-layout variants (G1)

The f1/f7/f8/f9 field *indices* are stable, but vtable field-offset arrays
vary with element count:

| tsize | vtable (first fields) | count |
| --- | --- | --- |
| 44 | `32,24,0,0,0,23,0,19,12,8,…` | 1 728 |
| 40 | `40,32,0,0,0,31,0,27,20,16,12,8,…` | 432 |
| 40 | `28,20,0,0,0,0,0,16,12,8,…` | 38 |
| 44 | `44,36,0,0,35,34,0,30,24,20,…` | 13 |
| 40 | `40,32,0,0,31,30,0,26,20,16,…` | 11 |
| 52 | `52,44,…` | 9 |
| 48 | `48,40,…` | 3 |
| 32 | `32,24,0,0,23,22,0,18,12,8,…` | 2 |

Always resolve f9 via the vtable (`field(9)`), never via a fixed offset.

### 4.5 PDF/thumbnail comparison — VERIFIED

Matching PDFs and thumbnails were used as oracles. Findings:

- PDF handwriting is **rasterized** (`/Im1 Do`, 0 vector paths) in Cambridge and
  M1; the other 7 PDFs contain **vector** paths using both `l` (lineto) and `c`
  (cubic Bezier) operators.
- PDF segment counts are comparable to .ntb stroke counts once subdivision
  is accounted for (Eth1: 218 live strokes vs 230 PDF paths; B1: 424 live
  strokes vs 3791 PDF paths after Bezier subdivision).
- PDF paths are drawn with the **identity transform** (page coordinates
  directly); a `cm` scale/flip appears only for embedded images.
- PDF y-axis is bottom-up; .ntb anchor Y is top-down. `pdf_y = pageH − ntb_Y`
  matches (Eth1 pageH = 841.89).
- The decisive check is a **thumbnail overlay** (§4.3, §4.4): page-scaled
  dots at `(f32[0], f32[1)` land on the ink in Eth1/G1/E1; the swapped order
  scatters over empty margin/grid. After the `qT` path decode, a
  three-panel overlay (thumbnail | reconstruction | overlay) matches the
  handwriting on Eth1 and G1 — including red underlines, purple
  highlighter, and small doodles — and matched M1 as well before the CRDT
  fold removed its only stroke (§7). Caveat: some thumbnails/PDFs are
  stale exports (Eth1's thumbnail
  and PDF contain no ink at all) — the recon itself is the authority once
  validated.
- The 24 decoded shapes could **not** be isolated as distinct PDF segments:
  under every transform tried, 0/4 sampled shapes matched a PDF line segment.
  Shapes are mostly template/annotation marks over imported-PDF thumbnails,
  so they may not export as vector ink at all.

### 4.6 Colour encoding — VERIFIED

A colour is a single u32 whose on-disk byte order is **R, G, B, A**, so it
reads as `0xAABBGGRR` in little-endian:

- Proof: ntb `0xff1515b5` appears where the matching PDF draws `#b51515`
  (E1 ×1, G1 ×3, P1 ×1); the reversed interpretation `#1515b5` never occurs
  in any of the 9 PDFs.
- **Alpha byte**: `0xFF` = opaque ink. `0x6B` (107 ≈ 42 %) = **highlighter**
  — PDF-confirmed: `0x6bff6f00`→`#006fff`, `0x6bff9cb0`→`#b09cff`,
  `0x6b00ffff`→`#ffff00`, `0x6bdec714`→`#14c7de`, `0x6b17ffa9`→`#a9ff17`,
  `0x6b0fc4f1`→`#f1c40f`.
- **Strokes**: colour is always at **f7** (both subtypes). f5 holds
  noise-like u32s whose low byte is always `0x01` (`0x8d41ac01`, …) — do
  not mistake them for colours by scanning fields.
- **Shapes**: colour at f7/f9/f10 depending on nf (§4.2) — a field scan
  false-positives on f0/f4 noise (`0xfffedc01`).
- `rgba_from_u32()` in `src/ntb.rs` performs the conversion; the reader
  accepts alpha `0xFF` and `0x6B` and rejects other patterns.

Example stroke colour histograms (after the f7 fix; `0x6b…` = highlighter):

| sample | top colours |
| --- | --- |
| E1 | black 1361, `#b09cff` 32, `#b51515` 21, `#622d90` 15, `#14c7de` 14, `#006fff` 13, `#a9ff17` 11, `#f1c40f` 9 |
| G1 | black 1704, `#b09cff` 23, `#b51515` 18, `#ed3624` 17, white 17, `#1749b3` 10 |
| P1 | black 619, `#ffff00` 6, `#8c54d0` 3, `#f5bdb6` 2, `#f1c40f` 1 |
| B1 | black 557, `#14c7de` 3, `#b09cff` 1 |

### 4.7 Rejected nf=11/12 elements — NOT DECODED (intentionally skipped)

Many nf=11/12 elements share the shape layout (f1 anchor and f9/f10
colour/width are readable in-table) but their f5 vector's **first slot is a
negative i32**, not a count. For every such element,
`landing + |i32|` points at a **shared table** — most rejected elements in a
notebook converge on one of a handful of such tables (B1: 34 of 40 → a single
table whose inline f32 is `36.0`, matching B1's 36 pt grid paper). The dims
readable around those tables form repeating 18/36-multiple grid patterns.

Counts: B1 40, D1 10, E1 181, G1 121, P1 108. Colours include red and
purple in E1 (`0xff902d62`, `0xff1515b5`) and grays. Thumbnails show the
affected notebooks are grid-paper pages (B1), imported PDF worksheets
(D1), and template pages with ruled tables (E1) — the shared-table +
grid-spacing evidence is consistent with **page-grid/table marks of imports
rather than user shapes**.

The reader **rejects** these elements (vector count ∉ {8,12,14}). Semantics
unverified — do not emit them until decoded. See open problem 5.

### 4.8 Page SeqIds and pagination — VERIFIED

Each CreateInk/CreateShape payload carries **f0 = page SeqId** (df struct,
12 bytes, aligned: `site u16 @0`, `pad 2 @2`, `timestamp u32 @4`,
`index u32 @8`). CreatePage's **entity id** (its own SeqId, not f0) plus
**pageCount** (payload f2, default 1) creates N sibling pages with ids
`(site, ts, 0)`, …, `(site, ts, N-1)` — this matches Notability Web's
`bv.init(metadata.id.site, metadata.id.timestamp, pageInPayload)`. The
payload's **location** field (f0) is a *background target* (see §4.9).

**SeqId layout** (from the web-app `createSeqId` builder): `prep(4, 12)`,
then `writeInt32(index)`, `writeInt32(timestamp)`, `pad(2)`,
`writeInt16(site)` — i.e. little-endian with the site in the low 2 bytes
and 2 bytes of padding before the timestamp. Reading as packed
`(u16, u32, u32)` is wrong; the correct read is aligned as above.

**Pagination** groups live strokes/shapes by their final page SeqId.
Page sequence follows the CreatePage defs in first-appearance order; pages
that carry live ink are emitted, as are sibling pages of a multi-page
import when any sibling carries ink (E1's two-page Facts-B import
annotates only page 1, but the GT export still shows page 2). Bare
CreatePage ops with no ink and no ink-bearing import siblings are dropped
— they often mark scratch/deleted pages. Dimensions come from the
matching CreatePage background, defaulting to A4 (595.28 × 841.89). This
replaces the old Y-slice approximation, which collapsed multi-page
notebooks onto one page because pages share a local coordinate space
(each page's Y restarts near 0).

CreatePage ops come in two shapes: *full* (f1 background with f3 size) and
*bare* (no background). Bare creates still register the page id — later
full creates for the same id merge in the dimensions (first-appearance
order preserved; a later bare re-create never clears recorded dims).
D1/Eth1 consist only of bare creates, so their defs carry unknown dims and
fall back to A4 (which matches their PDF exports).

**Location-target background binding.** A single-page CreatePage
(pageCount==1) with a location (f0) also binds its background to that
existing page — but only when the target is a **root page** (created by
the notebook's initial CreatePage op, which has no location of its own).
This is how iOS "set background on the initial blank page" works: the ink
stays on the root page, and a later single-page CreatePage updates it.
Non-root pages (which carry their own location) never receive this
binding — E1's Spider-Man page (0,1430,0) must stay on grid paper even
though a later Two-Sides import references it as its insert-after
location. Multi-page imports (pageCount>1) use the location purely for
ordering and never bind a background onto it. A later single-page "set
background" op with the *same* asset hash preserves an existing
pdf_page > 1 rather than resetting it to 1.

**Grid paper.** Notability's default paper style is an 18 pt grid
(rgb 163,183,211, 0.5 pt lines, white fill). It is *not* stored per-page;
it applies to any page with no PDF/image background. The renderer draws
it as coloured rects (`Item::Background`) so PNG/SVG/PDF output matches
the GT exports' built-in grid pages.

`ModifyPositions` (payloadType 24) entries carry f1 = page SeqId and f2 =
origin; the fold applies both, so strokes moved between pages after
creation land on the correct page.

Observed live page groups (aligned SeqId layout, after deletes):

| sample | ink page groups | CreatePage defs | notes |
| --- | --- | --- | --- |
| G1 | 10 | 13 | A4 pages; bare+full creates merge |
| B1 | 6 | 8 | mixed sizes (651×407, 768×1024, A4) |
| E1 | 10 | 6 | A4 pages; sibling emission adds (0,1872,1) |
| D1 | 5 | 3 | bare creates only (A4 fallback) |
| P1 | 3 | 5 | includes landscape 842×595 |

PDF exports of the same notebooks report different page counts (stale
exports from earlier notebook states); the thumbnail (embedded in the
`.ntb`) is the ground truth for page 1 and matches the grouped render.

### 4.9 PageBackground asset binding — VERIFIED

Full CreatePage payloads (payloadType 3) carry **f1 = PageBackground**,
a nested table that links the page to an imported PDF (or other asset)
inside the zip container.

**Nested layout:**

```
PageBackground.f1          → nested table (nf=6)
  nested.f0                → inner table (nf=4)
    inner.f0               → 64-byte content hash, INLINE at the field
                              position (matches assets/<128hex>.pdf)
    inner.s1, inner.s2     → small ints (88/92, 72/76 — semantics unknown)
    inner.s3               → asset file size in bytes
                              (matches zip member sizes exactly)
  nested other fields      → unknown / unused by the reader
```

**CreatePage payload f2** is a u32: the **pageCount** — how many sibling
pages the op creates (default 1 when absent). The sibling pages share the
background; their 1-based index within the asset is `idx + 1` for page
`(site, ts, idx)`. The payload's **location** field (f0) additionally
binds the background to an existing *root* page id (see §4.2 pagination):
single-page creates bind to root pages only (the notebook's initial blank
pages, created by the root CreatePage op with no location of its own);
multi-page imports use the location purely for ordering. Together with the
hash this yields the full background binding: `assets/<hash hex>.pdf`,
page N.

Verified counts of CreatePage defs carrying an asset hash:

| sample | defs with hash | notes |
| --- | --- | --- |
| B1 | 3 / 8 | pdf_page 1 and 6 |
| E1 | 4 / 6 | pdf_page 1, 2 |
| F1 | 4 / 7 | pdf_page 2, 3 |
| G1 | 5 / 13 | multi-page worksheet |
| P1 | 4 / 5 | pdf_page 4 |
| D1, Eth1, M1, Cambridge | 0 | no nested background tables (bare creates / no import) |

The reader encodes the binding as `ntb-pNNNN#<128 hex hash>:<pdf_page>`
in the page UUID; the convert pipeline resolves the hex against the
attachment map, calls `Document::set_page_cfg`, and
`Document::inject_pdf_backgrounds` rasterizes the PDF page (at the
chosen `--dpi`) and inserts it as `items[0]` so renderers draw it
behind the ink.

**Open:** the inner table's s1/s2 small ints and the full semantics of
the outer nf=6 table are not decoded; only the hash (f0) and file size
(s3) are used. D1/Eth1 have `assets/` members but zero nested background
tables — their background structure (if any) differs and is unexamined.

## 5. `index/ios/*.fb` — FlatBuffers, OCR side-car

Filenames track content: `HandwritingIndex` is present in every notebook,
`PDFIndex` when the notebook has PDF pages, `ImageIndex` when it has raster
images. Sizes are highly variable (256 B to 119 KB).

These buffers hold **UTF-8 recognized text** (OCR output) plus page geometry.
They are a derived, lossy side-car — not the source of truth for page content —
but a cheap oracle for what text a page contains.

The buffers are standard FlatBuffers (same walker as noteBundle). Per-field
schemas are not yet decoded.

## 6. Conversion implications

### 6.1 Rendering (`→` SVG/PDF/PNG)

**Full-fidelity rendering is available.** Stroke anchors, widths, colours, and
intra-stroke path segments are all decoded (§4.3, §4.4); the reader emits
real polylines sampled from the decoded curve segments. Renders of Eth1/G1
match the handwriting on the corresponding thumbnails (§4.5); M1 renders
without ink because the CRDT fold removes its only stroke (§7). Shapes fare as
well as before: ellipse/rect/line classification from the f5 vector (§4.2) is
decoded and emitted as portable-IR shapes with colour + width.

Page geometry: each page carries its own local coordinate space (Y restarts
near 0). Pagination groups entities by their final page SeqId (§4.8) and
takes dimensions from the matching CreatePage background (A4 fallback).
`ntb::paginate()` implements this; the old Y-slice approximation remains as
a fallback for entities without page ids.

Page size is carried on the portable IR (`Page.width/height`). `.ntb` pages
use their nf=2 dimensions (fallback A4 595.28×841.89); GoodNotes pages keep
the historical 1091.35×1543.5 canvas. Renderers honour per-page size: SVG/PNG
use it for the canvas; the PDF renderer scales page width onto a fixed A4
MediaBox (`595.28/page.width` — 0.5455 for GoodNotes, ≈1.0 for `.ntb`), which
fixes the old bug where `.ntb` coordinates were double-shrunk into the upper
quarter of the A4 page.

**PDF backgrounds.** Pages whose CreatePage carries a PageBackground
(§4.9) are bound to an `assets/<hash>.pdf` member at a 1-based page
index. `to_pages` encodes the binding in the page UUID; the convert
pipeline resolves it against the attachment map, rasterizes the PDF
page at the chosen `--dpi` (default 144), and inserts it as the
bottom-most `Item::Image` so SVG/PNG/PDF renderers draw the worksheet
behind the ink. Verified visually on B1/E1/F1/P1/G1.

### 6.2 Editable export (`→` `.ntb` or `→` `.goodnotes`)

The format must be *understood*, not merely read, and additionally must be
validated by round-tripping through the real applications. No writer should be
considered correct until it has been opened and re-saved by Notability /
GoodNotes on a device.

**Coordinate space & native schema (writer — VERIFIED on Android Notability):**
- **GoodNotes canvas**: every PDF-backed GoodNotes page uses a 132-DPI canvas of
  `(pdf_w × 11/6, pdf_h × 11/6)` with zero centering offset (A4 `595.28×841.89`
  × `11/6` = `1091.35×1543.5`; GoodNotes Standard `455.04×588.45` × `11/6` =
  `834.24×1078.83`; Letter `612×792` × `11/6` = `1122×1452`).
- **Notability page space**: `SetMetadata` (`pt=1`) sets `f1` to a
  `SetPageBackground { f0: PageBackground { f0: Paper, f3: (595.2765, 841.89105),
  f4: margins(36, 36, 36, 36) } }` table (emitting a raw float vector here crashes
  native `NtbImporter` with `IndexOutOfBoundsException` when reading
  `PageBackground.paper`). On each PDF-backed `CreatePage`, `PageBackground.f3`
  carries the PDF page's own point size `(pw, ph)` and `PDFAsset` carries
  `totalPageCount` (`f2`), `pagesConsumed` (`f3`, validated to equal
  `CreatePage.pageCount`), `pageOffset` (`f4`), and `cropBoxes` (`f5`, at least
  `pageOffset + pagesConsumed` entries). Notability renders every PDF page scaled
  to the note width `NOTE_W = 595.2765`, so ink coordinates on that page live in
  `(NOTE_W, NOTE_W × ph / pw)`; ink anchors, `qT` path points, stroke widths, and
  shape geometry are rescaled into that width-normalized space (while `.ntb`
  round-trips stay identity).
- Pages bound to no asset are emitted as bare `pl=[0]` creates (one op each),
  and the first create op always carries `f2` (`pageCount`). The zip container
  stores every member uncompressed (`method=0`) with the UTF-8 flag (`0x800`)
  set, in the order version → noteBundle → assets → manifest → index/ios/* →
  thumbnail.png.

## 7. Rust reader — IMPLEMENTED

`src/ntb.rs` provides a schema-less FlatBuffer walker and a `.ntb` container
parser. Verified against all 9 sample notebooks (Notability 16.12.5):

| sample | strokes | path elements | shapes |
| --- | --- | --- | --- |
| B1 | 424 | 10 119 | 1 |
| Cambridge | 0 | 0 | 0 |
| D1 | 810 | 14 479 | 7 |
| E1 | 1 160 | 21 712 | 28 |
| Eth1 | 218 | 3 823 | 1 |
| F1 | 903 | 13 851 | 30 |
| G1 | 1 772 | 48 340 | 17 |
| M1 | 0 | 0 | 0 |
| P1 | 515 | 11 246 | 9 |

These are the live counts after the CRDT fold, as exposed by the current
`oblyx::ntb` API (`NtbDocument::strokes`, `NtbStroke::point_count` and
`NtbDocument::shapes`). The pre-fold numbers previously listed here (B1 563
strokes / 16 800 records) counted entities the fold now removes; Cambridge
and M1 have no live ink at all, so their paired PDFs — which still carry
rasterized handwriting — are stale exports (§4.5).

Public API:

- `ntb::open(path)` → `NtbDocument` (meta + live strokes + live shapes +
  page defs + assets). The fold applies the CRDT op log in order: creates
  insert, modifies patch (origin/colour/width/path/page), deletes remove;
  only live entities are emitted.
- `ntb::parse_bundle_public(bytes)` → same, from an in-memory `noteBundle`
- `ntb::paginate(doc, page_h)` → `Vec<NtbPage>` (groups by page SeqId when
  every entity carries one — sequence from CreatePage defs, ink-bearing
  pages only, dimensions from CreatePage defs with A4 fallback; falls back
  to Y-slicing at `page_h` otherwise)
- `ntb::to_pages(doc, page_h)` → `Vec<Page>` (portable IR items with true
  per-page dimensions; strokes emitted as decoded Bézier polylines — a lone
  moveto degenerates to a 2-point zero-length segment; shapes →
  ellipse/rect/line with fill; colours via `rgba_from_u32` with alpha)

Stroke/shape tables carry tool (Pen/Pencil/Highlighter/Tape) and style
(VariableWidth/FixedWidth/Dash/Dots) enums; shape definitions decode as
Line / Polygon / NormalShape with top-left origin and optional fill
(§4.2 web-schema notes in the source). Anchor fields are `(X, Y)`
(thumbnail-overlay verified). Point paths are `qT` streams of typed
elements — cubic, quadratic, line and moveto, with an optional attributed
tail — carrying f16 or f32 anchor-relative points, sampled at 12 steps per
curve segment (§4.4); `decode_stroke_points()` in `src/ntb.rs` is the
reference implementation.

Two render-pipeline pitfalls fixed during shape verification:

- **2-point shape lines must not be gap-split.** `geom::smooth()` splits
  multi-point strokes into runs at gaps > `MAX_GAP` (15 pt) to model
  pen-up/pen-down. A 2-point path (shape Lines, straight strokes) whose
  endpoints exceed that distance was split into two 1-point runs, both
  discarded, leaving an empty path (`PathBuilder::finish()` → `None`).
  This silently dropped every long highlight underline and shape line
  (78 across the 9 samples). A 2-point path is now emitted as a single
  segment unconditionally.
- **Ellipse IR convention is centre + radii.** The portable `ShapeEl`
  treats `ShapeKind::Ellipse` `x/y` as the centre and `w/h` as radii
  (matches the GoodNotes decoder). Notability `Box` geometry is top-left
  + full size, so `shape_to_item` converts (`c = origin + size/2`,
  `r = size/2`) rather than passing top-left through.

The convert pipeline dispatches `.ntb` files via `is_ntb()`; assets are
loaded into the document attachment map. Example: `cargo run --bin oblyx
-- -f svg,pdf ntb/Eth1.ntb`.

## 9. Open problems

1. **Typed text** (4.2, nf=8) — no user-typed text exists in any of the 9
   samples; noteBundles contain only UUIDs, MIME types, and asset-title
   fragments. If the feature exists, its storage is undiscovered.
2. **Shape position convention** (4.2) — web schema confirms top-left origin
   for CreateShape; Line/Polygon points are origin-relative. Verified in the
   reader; residual risk is low.
3. **Rejected nf=11/12 elements** (4.7) — negative-i32 header resolves to a
   shared table (grid spacing 36.0 in B1); now decoded as CreateShape Line
   entities (grid marks). Double-draw vs paper flair background unconfirmed.
4. **nf=1 purpose** — single u32 field (0, 4, or hash). Wrapper envelope matches
   strokes. Possibly annotations or degenerate strokes.
5. **nf=4, 7, 13** — undecoded payload types (not in the known enum).
6. **Attributed tail fields** — types 0-3 carry `u16 width`, `u16 force`,
   `u8 altitude`, `u8 azimuth` after their points (§4.4). The renderer
   ignores them; whether `width` scales the table `f8` base width, and how
   force/attitude are meant to be used, is unverified.
7. ~~**Non-standard trailers**~~ — resolved: the 19-byte record/trailer-scan
   model was a misreading of the `qT` path stream; the codec and its
   fallbacks are gone (§4.4).
8. ~~**P1 live count**~~ — resolved: the old "505" came from a buggy Python
   fold (missed undeletes). A corrected mirror gives 515; the 1-stroke gap
   vs Rust's 514 is the `point_count > 0` filter dropping a path-less
   CreateInk. Rust count is correct.
9. **No device validation** — no Notability/GoodNotes round-trip has been
   performed; any future writer must be validated on a real device.
10. **PageBackground inner-table extras** (§4.9) — s1/s2 small ints
    (88/92, 72/76) and the outer nf=6 fields beyond the hash/size are
    undecoded; only the content hash and file size are used.
11. ~~**D1/Eth1 background structure**~~ — resolved: both have `assets/`
    members but zero CreatePage defs with a nested PageBackground; they
    use Notability's built-in grid paper (§4.9), which is the default for
    pages with no background asset.
12. **G1 duplicate pages** — pages `(0,4754,0)`, `(0,4755,0)`,
    `(0,4906,0)`, `(0,4907,0)` carry the same ink as the textbook pages
    but are created by single-page ops with f2 absent (pdf_page defaults
    to 1). Likely CRDT re-import artifacts; the correct pdf_page for the
    second copies is not encoded in the ops.
13. ~~**E1 grid-template backgrounds**~~ — resolved: Notability's default
    paper style is an 18 pt grid (rgb 163,183,211, 0.5 pt lines) applied
    to any page with no background asset. It is not stored per-page; the
    renderer draws it as `Item::Background` rects (§4.9).

Point coordinate encoding, shape schema, fill colour, CRDT delete/modify
folding, page-id pagination, CreatePage pageCount/location semantics, and
PDF background asset binding are **solved** — see §4.4, §4.2, §4.8,
§4.9.
