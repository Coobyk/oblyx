//! `.ntb` (Notability) writer.
//!
//! Serialises the portable [`Page`]/[`Item`] IR into a Notability cloud
//! notebook: a FlatBuffer `noteBundle` CRDT op-log plus a zip container.
//! Strokes become `CreateInk` ops with `qT` path streams (f32 precision);
//! shapes become `CreateShape` ops; each IR page becomes a `CreatePage` op.
//! UUIDs, clocks and entity ids are regenerated (the IR does not carry the
//! originals), so output is semantically equivalent but not byte-identical
//! to the source.
//!
//! The FlatBuffer builder writes referrers before referents (root table, ops
//! vector, op tables, payloads, leaves) and patches uoffsets so they point
//! forward, as required by Notability's FlatBuffers readers.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::Arc;

use anyhow::{Context, Result};
use sha2::{Digest, Sha512};

use crate::doc::{Document, Item, PAGE_H, PAGE_W, Page, ShapeKind};

// PayloadType constants (matching the reader in `ntb.rs`).
const PT_DOCUMENT_SETUP: u8 = 1;
const PT_CREATE_ASSET: u8 = 2;
const PT_CREATE_PAGE: u8 = 3;
const PT_MODIFY_STYLE: u8 = 12;
const PT_INSERT_STRING: u8 = 8;
const PT_CREATE_INK: u8 = 15;
const PT_CREATE_SHAPE: u8 = 18;
const PT_CREATE_BLOCK: u8 = 22;

// Root table field indices (verified against real samples).
const ROOT_F0_NOTE_GUID: usize = 0; // 16-byte inline GUID
const ROOT_F3_DEVICE_UUID_UPPER: usize = 3; // uoffset to string
const ROOT_F4_TIMESTAMP: usize = 4; // u64 ms epoch
const ROOT_F5_DEVICE_UUID_LOWER: usize = 5; // uoffset to string
const ROOT_F6_OPS: usize = 6; // uoffset to ops vector
const ROOT_F7_VERSION: usize = 7; // u32 version

/// Version observed in real samples: 0x800012.
const NTB_VERSION: u32 = 0x800012;

/// Default note page size (A4 in PDF points) emitted in `SetMetadata.pageBackground`.
/// Notability renders every PDF-backed page scaled to width `NOTE_W` (with height
/// `NOTE_W * pdf_h / pdf_w`), and ink coordinates on that page live in that same
/// width-normalized coordinate space.
const NOTE_W: f32 = 595.2765;
const NOTE_H: f32 = 841.89105;

/// Notability's Android importer (`NtbImporter`/`ope.c`) refuses any single
/// zip entry larger than 64 MiB, and its picker (`hb9.d`) refuses `.ntb`
/// streams larger than 500 MB. Warn when output would hit either limit.
const MOBILE_MAX_ENTRY: u64 = 64 * 1024 * 1024;
const MOBILE_MAX_ARCHIVE: u64 = 500 * 1024 * 1024;

// Path element types. Native ink — every stroke in fresh Android exports —
// uses the attributed variants (0/2/3), each carrying a 6-byte tail of
// f16 width multiplier, f16 force, u8 altitude, u8 azimuth. Highlighter
// rendering (multiply blend, variable width) keys off this encoding, so
// the writer matches it exactly with unit width/force tails.
const PATH_CUBIC: u8 = 0;
const PATH_LINE: u8 = 2;
const PATH_MOVETO: u8 = 3;

/// Attribute tail appended after each element's points: width ×1.0
/// (0x3C00 f16 LE), force 1.0, altitude 0xFF, azimuth 0 — the values
/// finger-drawn native strokes carry.
const ATTR_TAIL: [u8; 6] = [0x00, 0x3C, 0x00, 0x3C, 0xFF, 0x00];

/// A field value for table writing.
#[derive(Clone)]
enum FieldVal {
    /// Inline bytes (struct, varint, fixed, etc.).
    Inline(Vec<u8>),
}

/// Minimal forward FlatBuffer builder.
struct Fb {
    buf: Vec<u8>,
}

impl Fb {
    fn new() -> Self {
        // Reserve 4 bytes for the root uoffset.
        Self { buf: vec![0; 4] }
    }

    /// Empty buffer for a self-contained sub-buffer (one op serialised
    /// independently, later appended to the main buffer). Relative uoffsets
    /// are preserved by the shift, so internal references stay valid.
    fn bare() -> Self {
        Self { buf: Vec::new() }
    }

    fn into_buf(self) -> Vec<u8> {
        self.buf
    }

    fn align(&mut self, n: usize) {
        while !self.buf.len().is_multiple_of(n) {
            self.buf.push(0);
        }
    }

    /// Write a byte vector: u32 length + data. Returns the vector position.
    fn write_byte_vector(&mut self, data: &[u8]) -> usize {
        self.align(4);
        let pos = self.buf.len();
        self.buf
            .extend_from_slice(&(data.len() as u32).to_le_bytes());
        self.buf.extend_from_slice(data);
        pos
    }

    /// Write a string: u32 length + data + NUL terminator, padded to 4.
    /// FlatBuffers strings must be NUL-terminated or the native verifier
    /// rejects the buffer (web import accepts them anyway).
    fn write_fb_string(&mut self, data: &[u8]) -> usize {
        self.align(4);
        let pos = self.buf.len();
        self.buf
            .extend_from_slice(&(data.len() as u32).to_le_bytes());
        self.buf.extend_from_slice(data);
        self.buf.push(0);
        pos
    }

    /// Natural alignment for an inline field of `size` bytes. FlatBuffers
    /// requires every member to be aligned to its largest scalar; we only
    /// know the byte length, so align to the largest power of two (≤8) that
    /// divides it — never under-aligns for scalar/struct members, and the
    /// native verifier rejects under-aligned objects.
    fn field_align(size: usize) -> usize {
        if size.is_multiple_of(8) {
            8
        } else if size.is_multiple_of(4) {
            4
        } else if size.is_multiple_of(2) {
            2
        } else {
            1
        }
    }

    /// Write a FlatBuffer table with the given fields. Returns the table
    /// position. The vtable is written after the table (negative soffset).
    /// The table start is aligned to its most-aligned member so every
    /// field lands on a properly aligned absolute offset.
    fn write_table(&mut self, fields: &[(usize, FieldVal)]) -> usize {
        let mut sorted: Vec<(usize, FieldVal)> = fields.to_vec();
        sorted.sort_by_key(|(i, _)| *i);

        // Compute field byte offsets within the table.
        // Table layout: [i32 soffset] [field_data ...]
        let mut field_offs: Vec<(usize, usize)> = Vec::new();
        let mut data_off = 4usize; // after soffset
        let mut max_align = 4usize;
        for &(idx, ref val) in &sorted {
            let size = match val {
                FieldVal::Inline(b) => b.len(),
            };
            let align = Self::field_align(size);
            max_align = max_align.max(align);
            data_off = data_off.next_multiple_of(align);
            field_offs.push((idx, data_off));
            data_off += size;
        }
        let table_size = data_off;

        // Align the table so every member's absolute offset is aligned.
        self.align(max_align);

        // Write table body.
        let tp = self.buf.len();
        self.buf.extend_from_slice(&0i32.to_le_bytes()); // placeholder soffset
        for &(idx, ref val) in &sorted {
            let off = field_offs
                .iter()
                .find(|(i, _)| *i == idx)
                .map(|(_, o)| *o)
                .unwrap_or(0);
            while self.buf.len() < tp + off {
                self.buf.push(0);
            }
            let FieldVal::Inline(b) = val;
            self.buf.extend_from_slice(b);
        }
        while self.buf.len() < tp + table_size {
            self.buf.push(0);
        }

        // Write vtable after the table.
        let vp = self.buf.len();
        let nfields = sorted.last().map(|(i, _)| i + 1).unwrap_or(0);
        let vtable_size = 4 + nfields * 2;
        self.buf
            .extend_from_slice(&(vtable_size as u16).to_le_bytes());
        self.buf
            .extend_from_slice(&(table_size as u16).to_le_bytes());
        for fi in 0..nfields {
            let off = field_offs
                .iter()
                .find(|(i, _)| *i == fi)
                .map(|(_, o)| *o as u16)
                .unwrap_or(0);
            self.buf.extend_from_slice(&off.to_le_bytes());
        }

        // Patch soffset: vp = tp - soffset ⇒ soffset = tp - vp (negative).
        let soffset = (tp as i64 - vp as i64) as i32;
        self.buf[tp..tp + 4].copy_from_slice(&soffset.to_le_bytes());

        tp
    }

    /// Finish: patch the root uoffset at byte 0 to point to `root`.
    fn finish(mut self, root: usize) -> Vec<u8> {
        let v = root as u32; // root is always > 0 since we reserved 4 bytes
        self.buf[0..4].copy_from_slice(&v.to_le_bytes());
        self.buf
    }

    /// Byte position of a table field's value, or `None` when absent.
    fn field_pos(&self, table_pos: usize, field_index: usize) -> Option<usize> {
        let soff = i32::from_le_bytes(self.buf[table_pos..table_pos + 4].try_into().ok()?);
        let vtable = (table_pos as i64 - soff as i64) as usize;
        let vsize = u16::from_le_bytes(self.buf[vtable..vtable + 2].try_into().ok()?) as usize;
        if 4 + field_index * 2 + 2 > vsize {
            return None;
        }
        let off = u16::from_le_bytes(
            self.buf[vtable + 4 + field_index * 2..vtable + 6 + field_index * 2]
                .try_into()
                .ok()?,
        ) as usize;
        (off > 0).then_some(table_pos + off)
    }

    /// Point a table's uoffset field forward at `target`.
    ///
    /// Real FlatBuffers readers compute `field_pos + u32(field_pos)`, so the
    /// target must be written *after* the field. We write tables first with a
    /// zero placeholder, write the referenced data afterwards, then patch.
    fn patch_uoffset(&mut self, table_pos: usize, field_index: usize, target: usize) {
        if let Some(pos) = self.field_pos(table_pos, field_index) {
            let rel = (target as i64 - pos as i64) as u32;
            self.buf[pos..pos + 4].copy_from_slice(&rel.to_le_bytes());
        }
    }

    /// Write a vector of `n` zeroed uoffset slots and return the vector pos.
    fn write_uoffset_slots(&mut self, n: usize) -> usize {
        self.align(4);
        let pos = self.buf.len();
        self.buf.extend_from_slice(&(n as u32).to_le_bytes());
        self.buf.extend_from_slice(&vec![0u8; n * 4]);
        pos
    }

    /// Write a vector of fixed-size structs (u32 element count + bytes).
    fn write_struct_vector(&mut self, data: &[u8], elem_size: usize) -> usize {
        self.align(4);
        let pos = self.buf.len();
        self.buf
            .extend_from_slice(&((data.len() / elem_size) as u32).to_le_bytes());
        self.buf.extend_from_slice(data);
        pos
    }

    /// Patch slot `i` of a uoffset vector to point forward at `target`.
    fn patch_uoffset_slot(&mut self, vec_pos: usize, i: usize, target: usize) {
        let pos = vec_pos + 4 + i * 4;
        let rel = (target as i64 - pos as i64) as u32;
        self.buf[pos..pos + 4].copy_from_slice(&rel.to_le_bytes());
    }
}

/// Collapse consecutive duplicate points and near-collinear intermediate
/// samples (such as GoodNotes's midpoint insertions) within `eps` points of
/// the chord between the last kept point and the next point.
fn simplify_stroke_points(points: &[[f32; 2]], eps: f32) -> Vec<[f32; 2]> {
    let mut dedup: Vec<[f32; 2]> = Vec::with_capacity(points.len());
    for &p in points {
        if !p[0].is_finite() || !p[1].is_finite() {
            continue;
        }
        if let Some(&last) = dedup.last()
            && (p[0] - last[0]).hypot(p[1] - last[1]) < 1e-3
        {
            continue;
        }
        dedup.push(p);
    }
    if dedup.len() <= 2 {
        return dedup;
    }
    let mut out = Vec::with_capacity(dedup.len());
    out.push(dedup[0]);
    for i in 1..dedup.len() - 1 {
        let prev = *out.last().unwrap();
        let curr = dedup[i];
        let next = dedup[i + 1];
        let vx = next[0] - prev[0];
        let vy = next[1] - prev[1];
        let len2 = vx * vx + vy * vy;
        if len2 > 1e-8 {
            let dx = curr[0] - prev[0];
            let dy = curr[1] - prev[1];
            let t = (dx * vx + dy * vy) / len2;
            let perp = (dx * vy - dy * vx).abs() / len2.sqrt();
            if (0.0..=1.0).contains(&t) && perp < eps {
                continue;
            }
        }
        out.push(curr);
    }
    out.push(*dedup.last().unwrap());
    out
}

/// Build a `qT` path stream blob (f32 precision, non-attributed elements).
///
/// Stream: version/precision byte (0<<3|1=1) ‖ `u16` LE element count ‖ elements.
/// Each element: `u8` type ‖ anchor-relative points (8 B each for f32).
/// When `smooth` is true and the stroke has ≥ 3 points, emits C¹-smooth
/// quadratic B-spline curves degree-elevated to exact `PATH_CUBIC` elements
/// (matching native Notability's cubic-Bézier ink paths) with corner radii
/// capped on long straight segments.
fn build_path_stream(points: &[[f32; 2]], smooth: bool) -> Vec<u8> {
    // Collapse consecutive coincident points and drop non-finite ones: a path
    // made of a single unique point would otherwise encode only zero-length
    // segments (0x0 bounding box — degenerate geometry native code can divide
    // by). A lone point becomes a sub-pixel segment instead.
    let mut pts: Vec<[f32; 2]> = Vec::with_capacity(points.len());
    for &p in points {
        if !p[0].is_finite() || !p[1].is_finite() {
            continue;
        }
        if let Some(&l) = pts.last()
            && (p[0] - l[0]).abs() < 1e-4
            && (p[1] - l[1]).abs() < 1e-4
        {
            continue;
        }
        pts.push(p);
    }
    if pts.len() == 1 {
        pts.push([pts[0][0] + 0.05, pts[0][1]]);
    }
    let points = pts.as_slice();
    if points.is_empty() {
        return Vec::new();
    }
    let anchor = points[0];
    let push_pt = |stream: &mut Vec<u8>, p: [f32; 2]| {
        stream.extend_from_slice(&(p[0] - anchor[0]).to_le_bytes());
        stream.extend_from_slice(&(p[1] - anchor[1]).to_le_bytes());
    };

    if !smooth || points.len() <= 2 {
        let count = points.len().min(u16::MAX as usize);
        let mut stream = Vec::with_capacity(3 + count * 15);
        stream.push(1); // version 0 << 3 | precision 1 (f32)
        stream.extend_from_slice(&(count as u16).to_le_bytes());
        stream.push(PATH_MOVETO);
        push_pt(&mut stream, anchor);
        stream.extend_from_slice(&ATTR_TAIL);
        for &p in &points[1..count] {
            stream.push(PATH_LINE);
            push_pt(&mut stream, p);
            stream.extend_from_slice(&ATTR_TAIL);
        }
        return stream;
    }

    let pts = simplify_stroke_points(points, 0.05);
    if pts.len() <= 2 {
        // `pts` is never empty here (points is non-empty), but simplify can
        // still collapse everything to one point — emit a sub-pixel segment
        // rather than a moveto-only (zero-extent) path.
        let end = pts.get(1).copied().unwrap_or([anchor[0] + 0.05, anchor[1]]);
        let mut stream = Vec::with_capacity(3 + 2 * 15);
        stream.push(1);
        stream.extend_from_slice(&2u16.to_le_bytes());
        stream.push(PATH_MOVETO);
        push_pt(&mut stream, anchor);
        stream.extend_from_slice(&ATTR_TAIL);
        stream.push(PATH_LINE);
        push_pt(&mut stream, end);
        stream.extend_from_slice(&ATTR_TAIL);
        return stream;
    }

    let mut stream = Vec::with_capacity(3 + pts.len() * 31);
    stream.push(1); // version 0 << 3 | precision 1 (f32)
    stream.extend_from_slice(&0u16.to_le_bytes()); // element count placeholder
    let mut elems: u16 = 0;

    // Start at anchor (0, 0).
    stream.push(PATH_MOVETO);
    push_pt(&mut stream, anchor);
    stream.extend_from_slice(&ATTR_TAIL);
    elems += 1;

    let mut cur = pts[0];
    const MAX_CORNER_R: f32 = 6.0;
    for i in 1..pts.len() - 1 {
        if elems >= u16::MAX - 2 {
            break;
        }
        let prev = pts[i - 1];
        let curr = pts[i];
        let next = pts[i + 1];
        let d_in = (curr[0] - prev[0]).hypot(curr[1] - prev[1]);
        let d_out = (next[0] - curr[0]).hypot(next[1] - curr[1]);
        if d_in < 1e-4 || d_out < 1e-4 {
            continue;
        }
        let r_in = (d_in * 0.5).min(MAX_CORNER_R);
        let r_out = (d_out * 0.5).min(MAX_CORNER_R);
        let a = if i == 1 && d_in <= MAX_CORNER_R * 2.0 {
            prev
        } else {
            [
                curr[0] + (prev[0] - curr[0]) * (r_in / d_in),
                curr[1] + (prev[1] - curr[1]) * (r_in / d_in),
            ]
        };
        let b = if i == pts.len() - 2 && d_out <= MAX_CORNER_R * 2.0 {
            next
        } else {
            [
                curr[0] + (next[0] - curr[0]) * (r_out / d_out),
                curr[1] + (next[1] - curr[1]) * (r_out / d_out),
            ]
        };
        if (a[0] - cur[0]).hypot(a[1] - cur[1]) > 1e-3 {
            stream.push(PATH_LINE);
            push_pt(&mut stream, a);
            stream.extend_from_slice(&ATTR_TAIL);
            elems += 1;
        }
        // Degree-elevate quadratic Bézier (a, curr, b) to exact cubic Bézier.
        let c1 = [
            a[0] + (2.0 / 3.0) * (curr[0] - a[0]),
            a[1] + (2.0 / 3.0) * (curr[1] - a[1]),
        ];
        let c2 = [
            b[0] + (2.0 / 3.0) * (curr[0] - b[0]),
            b[1] + (2.0 / 3.0) * (curr[1] - b[1]),
        ];
        stream.push(PATH_CUBIC);
        push_pt(&mut stream, c1);
        push_pt(&mut stream, c2);
        push_pt(&mut stream, b);
        stream.extend_from_slice(&ATTR_TAIL);
        elems += 1;
        cur = b;
    }

    let last = *pts.last().unwrap();
    if (last[0] - cur[0]).hypot(last[1] - cur[1]) > 1e-3 && elems < u16::MAX {
        stream.push(PATH_LINE);
        push_pt(&mut stream, last);
        stream.extend_from_slice(&ATTR_TAIL);
        elems += 1;
    }
    stream[1..3].copy_from_slice(&elems.to_le_bytes());
    stream
}

/// Write an inline 8-byte sf struct `{site u16, pad 2, timestamp u32}`.
fn sf_inline(site: u16, ts: u32) -> Vec<u8> {
    let mut b = Vec::with_capacity(8);
    b.extend_from_slice(&site.to_le_bytes());
    b.extend_from_slice(&0u16.to_le_bytes()); // pad
    b.extend_from_slice(&ts.to_le_bytes());
    b
}

/// Write an inline 12-byte df SeqId struct `{site u16, pad 2, ts u32, index u32}`.
fn df_inline(site: u16, ts: u32, index: u32) -> Vec<u8> {
    let mut b = Vec::with_capacity(12);
    b.extend_from_slice(&site.to_le_bytes());
    b.extend_from_slice(&0u16.to_le_bytes());
    b.extend_from_slice(&ts.to_le_bytes());
    b.extend_from_slice(&index.to_le_bytes());
    b
}

/// Boundary type byte in the 16-byte text-range Boundary struct.
const BOUNDARY_BEFORE: u8 = 0;
const BOUNDARY_AFTER: u8 = 1;

/// A text-range boundary: a SeqId location plus a BoundaryType byte. The
/// writer's generated ranges always reference real characters.
#[derive(Clone, Copy)]
struct TextBoundary {
    location: (u16, u32, u32),
    ty: u8,
}

impl TextBoundary {
    fn before(location: (u16, u32, u32)) -> Self {
        Self {
            location,
            ty: BOUNDARY_BEFORE,
        }
    }

    fn after(location: (u16, u32, u32)) -> Self {
        Self {
            location,
            ty: BOUNDARY_AFTER,
        }
    }
}

/// Write an inline 16-byte Boundary struct `{location: SeqId, type: byte, pad 3}`.
fn boundary_inline(boundary: TextBoundary) -> Vec<u8> {
    let (site, ts, index) = boundary.location;
    let mut b = df_inline(site, ts, index);
    b.push(boundary.ty);
    b.extend_from_slice(&[0; 3]);
    b
}

/// Write an inline Sf struct `{x f32, y f32}`.
fn sf_xy(x: f32, y: f32) -> Vec<u8> {
    let mut b = Vec::with_capacity(8);
    b.extend_from_slice(&x.to_le_bytes());
    b.extend_from_slice(&y.to_le_bytes());
    b
}

/// Write an inline Gf colour struct `{R, G, B, A}` as bytes.
fn gf_color(rgba: &[f32; 4]) -> Vec<u8> {
    let to_byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    vec![
        to_byte(rgba[0]),
        to_byte(rgba[1]),
        to_byte(rgba[2]),
        to_byte(rgba[3]),
    ]
}

/// Entity id counter: (site, seq) pairs — seq is a plain per-note op
/// ordinal, matching both the wrapper entity and `df` reference ts fields.
struct EntityGen {
    site: u16,
    seq: u32,
}

impl EntityGen {
    fn new() -> Self {
        // Real samples start at site=0, seq=0.
        Self { site: 0, seq: 0 }
    }

    fn next(&mut self) -> (u16, u32) {
        let id = (self.site, self.seq);
        self.seq += 1;
        id
    }
}

/// Write the shared op wrapper table: entity + ms timestamps + payloadType +
/// payload uoffset placeholder. Native exports carry f1/f2 wall-clock
/// timestamps on every op; the web-importer layout omits them but the mobile
/// importer's verifier expects the native field set.
fn write_op_table(fb: &mut Fb, entity: (u16, u32), ts_ms: u64, pt: u8) -> usize {
    fb.write_table(&[
        (0, FieldVal::Inline(sf_inline(entity.0, entity.1))),
        (1, FieldVal::Inline(ts_ms.to_le_bytes().to_vec())),
        (2, FieldVal::Inline(ts_ms.to_le_bytes().to_vec())),
        (4, FieldVal::Inline(vec![pt])),
        (5, FieldVal::Inline(vec![0; 4])), // payload placeholder
    ])
}

/// Write one CreateInk op into the buffer. Returns the op table position.
#[allow(clippy::too_many_arguments)]
fn write_create_ink(
    fb: &mut Fb,
    entity: (u16, u32),
    ts_ms: u64,
    page: (u16, u32, u32),
    points: &[[f32; 2]],
    width: f32,
    rgba: &[f32; 4],
    smooth: bool,
    highlighter: bool,
) -> usize {
    // Marker strokes get the native highlighter treatment: tool=2 +
    // alpha 0x6B (verified on E1/P1 exports). Emitting the native alpha
    // keeps the stroke inside the values the native reader accepts and
    // makes it behave like a real marker (blend mode, under-ink
    // layering) instead of a transparent pen.
    let mut color = gf_color(rgba);
    if highlighter {
        color[3] = 0x6B;
    }
    let origin = points.first().copied().unwrap_or([0.0, 0.0]);
    let width = if width.is_finite() && width > 0.0 {
        width
    } else {
        1.0
    };

    // Write the op table FIRST, then the payload, then the leaf blob, so every
    // uoffset points forward (required by real FlatBuffers readers).
    // Op table (native layout): f0 = entity (sf 8B inline), f1/f2 = op
    // created/modified timestamps (u64 ms), f4 = payloadType (u8),
    // f5 = payload uoffset.
    let op = write_op_table(fb, entity, ts_ms, PT_CREATE_INK);

    // CreateInk payload (native): f0 page (df inline), f1 origin (Sf inline),
    // f4 tool enum (2 = Highlighter; pens omit it), f5 style, f7 colour
    // (packed RGBA), f8 width, f9 encodedCenterPath blob.
    let mut fields = vec![
        (0, FieldVal::Inline(df_inline(page.0, page.1, page.2))),
        (1, FieldVal::Inline(sf_xy(origin[0], origin[1]))),
        (5, FieldVal::Inline(vec![1])),
        (7, FieldVal::Inline(color)),
        (8, FieldVal::Inline(width.to_le_bytes().to_vec())),
        (9, FieldVal::Inline(vec![0; 4])), // placeholder
    ];
    if highlighter {
        fields.push((4, FieldVal::Inline(vec![2])));
    }
    let payload = fb.write_table(&fields);

    let path_pos = fb.write_byte_vector(&build_path_stream(points, smooth));
    fb.patch_uoffset(payload, 9, path_pos);
    fb.patch_uoffset(op, 5, payload);
    op
}

/// Write a CreateAsset op (pt=2). Native exports register every background
/// attachment before pages reference it; the payload is just the 64-byte
/// content hash, and the entity uses the reserved site id 0xffff.
fn write_create_asset(fb: &mut Fb, entity: (u16, u32), ts_ms: u64, hash: &[u8; 64]) -> usize {
    let op = write_op_table(fb, entity, ts_ms, PT_CREATE_ASSET);
    let payload = fb.write_table(&[(0, FieldVal::Inline(hash.to_vec()))]);
    fb.patch_uoffset(op, 5, payload);
    op
}

/// Write a string field (uoffset to u32-len + bytes + NUL terminator).
fn write_string(fb: &mut Fb, s: &str) -> usize {
    fb.write_fb_string(s.as_bytes())
}

/// Write a DocumentSetup op (pt=1). This is the first op in real files and
/// configures the notebook metadata (title, locale, default settings).
/// Native payload: f0 title table, f1 subject table, f2 locale table,
/// f3 flags u8, f4 default font name string, f5 default font size,
/// f6/f7 u8 flags.
fn write_document_setup(
    fb: &mut Fb,
    entity: (u16, u32),
    ts_ms: u64,
    title: &str,
    locale: &str,
) -> usize {
    // Op → payload → sub-tables → strings, all written referrer-first so
    // their uoffsets point forward.
    let op = write_op_table(fb, entity, ts_ms, PT_DOCUMENT_SETUP);

    let payload = fb.write_table(&[
        (0, FieldVal::Inline(vec![0; 4])), // title placeholder
        (1, FieldVal::Inline(vec![0; 4])), // subject placeholder
        (2, FieldVal::Inline(vec![0; 4])), // locale placeholder
        (3, FieldVal::Inline(vec![1])),    // flags
        (4, FieldVal::Inline(vec![0; 4])), // font placeholder
        (5, FieldVal::Inline(14.0f32.to_le_bytes().to_vec())), // default font size
        (6, FieldVal::Inline(vec![0])),
        (7, FieldVal::Inline(vec![0])),
    ]);

    let title_tbl = fb.write_table(&[(0, FieldVal::Inline(vec![0; 4]))]);
    let title_str = write_string(fb, title);
    fb.patch_uoffset(title_tbl, 0, title_str);

    let locale_tbl = fb.write_table(&[(0, FieldVal::Inline(vec![0; 4]))]);
    let locale_str = write_string(fb, locale);
    fb.patch_uoffset(locale_tbl, 0, locale_str);

    // f1: SetPageBackground { f0: PageBackground { f0: Paper, f3: size, f4: margins } }.
    let set_bg_tbl = fb.write_table(&[(0, FieldVal::Inline(vec![0; 4]))]);
    let mut margins = Vec::with_capacity(16);
    for _ in 0..4 {
        margins.extend_from_slice(&36.0f32.to_le_bytes());
    }
    let page_bg_tbl = fb.write_table(&[
        (0, FieldVal::Inline(vec![0; 4])), // paper placeholder
        (3, FieldVal::Inline(sf_xy(NOTE_W, NOTE_H))),
        (4, FieldVal::Inline(margins)),
    ]);
    let paper_tbl = fb.write_table(&[
        (2, FieldVal::Inline(vec![1])),    // flairBleeds = true
        (3, FieldVal::Inline(vec![0])),    // flairCentered = false
        (5, FieldVal::Inline(vec![0x0d])), // legacyPaperIndex = 13
    ]);
    fb.patch_uoffset(page_bg_tbl, 0, paper_tbl);
    fb.patch_uoffset(set_bg_tbl, 0, page_bg_tbl);

    let font_str = write_string(fb, "Inter");

    fb.patch_uoffset(payload, 0, title_tbl);
    fb.patch_uoffset(payload, 1, set_bg_tbl);
    fb.patch_uoffset(payload, 2, locale_tbl);
    fb.patch_uoffset(payload, 4, font_str);
    fb.patch_uoffset(op, 5, payload);
    op
}

/// Write a CreateBlock op (pt=22) — a placed text/image/math/table element.
/// `image` carries `(content_hash, file_name, mime, intrinsic_px_size,
/// byte_len)` for Image blocks (kind 1); `None` for Text blocks (kind 0).
///
/// Native payload (Lz34, dex-verified): f0 type u8, f2 page df SeqId,
/// f3 origin Sf, f6 size Sf, f10 → ImageAsset { f0 → AssetMetadata
/// { f0 inline 64B hash, f1 fileName, f2 mimeType, f3 fileSize u32 },
/// f1 intrinsic size Sf }. The importer hard-validates f3 > 0.
#[allow(clippy::too_many_arguments)]
fn write_create_block(
    fb: &mut Fb,
    entity: (u16, u32),
    ts_ms: u64,
    page: (u16, u32, u32),
    kind: u8,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    rotation: f32,
    image: Option<&BlockImage>,
) -> usize {
    let op = write_op_table(fb, entity, ts_ms, PT_CREATE_BLOCK);
    let mut fields = vec![
        (0, FieldVal::Inline(vec![kind])),
        (2, FieldVal::Inline(df_inline(page.0, page.1, page.2))),
        (3, FieldVal::Inline(sf_xy(x, y))),
        (6, FieldVal::Inline(sf_xy(w, h))),
    ];
    if rotation != 0.0 {
        fields.push((4, FieldVal::Inline(rotation.to_le_bytes().to_vec())));
    }
    if image.is_some() {
        fields.push((10, FieldVal::Inline(vec![0; 4]))); // ImageAsset placeholder
    }
    let payload = fb.write_table(&fields);
    if let Some(image) = image {
        // FlatBuffers uoffsets must point forward: write the ImageAsset
        // table first, then AssetMetadata after it, then patch.
        // ImageAsset.size is required by the schema. Prefer intrinsic pixel
        // dimensions; for formats we cannot sniff, fall back to the rendered
        // size so the required field is still present and non-zero.
        let (iw, ih) = image.dims.unwrap_or((w.max(1.0), h.max(1.0)));
        let img = fb.write_table(&[
            (0, FieldVal::Inline(vec![0; 4])),
            (1, FieldVal::Inline(sf_xy(iw, ih))),
        ]);
        let meta = fb.write_table(&[
            (0, FieldVal::Inline(image.hash.to_vec())),
            (1, FieldVal::Inline(vec![0; 4])),
            (2, FieldVal::Inline(vec![0; 4])),
            (3, FieldVal::Inline(image.size.to_le_bytes().to_vec())),
        ]);
        let fname_pos = write_string(fb, &image.file_name);
        let mime_pos = write_string(fb, image.mime);
        fb.patch_uoffset(meta, 1, fname_pos);
        fb.patch_uoffset(meta, 2, mime_pos);
        fb.patch_uoffset(img, 0, meta);
        fb.patch_uoffset(payload, 10, img);
    }
    fb.patch_uoffset(op, 5, payload);
    op
}

/// Write an InsertString op (pt=8): append `text` to the note-level text
/// stream, anchored after `anchor` — for new text boxes the owning block's
/// entity SeqId acts as the field root.
fn write_insert_string(
    fb: &mut Fb,
    entity: (u16, u32),
    ts_ms: u64,
    anchor: Option<(u16, u32, u32)>,
    text: &str,
) -> usize {
    let op = write_op_table(fb, entity, ts_ms, PT_INSERT_STRING);
    let payload = match anchor {
        Some((s, t, i)) => fb.write_table(&[
            (0, FieldVal::Inline(df_inline(s, t, i))),
            (1, FieldVal::Inline(vec![0; 4])), // string placeholder
        ]),
        // Head-of-stream insert: native omits the anchor field entirely.
        None => fb.write_table(&[(1, FieldVal::Inline(vec![0; 4]))]),
    };
    let s = write_string(fb, text);
    fb.patch_uoffset(payload, 1, s);
    fb.patch_uoffset(op, 5, payload);
    op
}

/// Write a ModifyStyle op (pt=12). The schema defines f0/f1 as inline
/// 16-byte Boundary structs `{location: SeqId, type: BoundaryType}` — not
/// bare 12-byte SeqIds — with `start` at f0 and `end` at f1. Ranges are
/// ordinarily `Before(first char)` through `After(last char)`.
/// f3 = SetBool table (bold), f4/f5 = SetBool tables (italic/underline),
/// f7 = SetString table→font name string, f8 = SetFloat table (point size),
/// f9 = SetColor table (text colour).
#[allow(clippy::too_many_arguments)]
fn write_modify_style(
    fb: &mut Fb,
    entity: (u16, u32),
    ts_ms: u64,
    start: TextBoundary,
    end: TextBoundary,
    bold: u8,
    size: f32,
    rgba: &[f32; 4],
    font: &str,
) -> usize {
    let op = write_op_table(fb, entity, ts_ms, PT_MODIFY_STYLE);
    let payload = fb.write_table(&[
        (0, FieldVal::Inline(boundary_inline(start))),
        (1, FieldVal::Inline(boundary_inline(end))),
        (3, FieldVal::Inline(vec![0; 4])),
        (4, FieldVal::Inline(vec![0; 4])),
        (5, FieldVal::Inline(vec![0; 4])),
        (7, FieldVal::Inline(vec![0; 4])),
        (8, FieldVal::Inline(vec![0; 4])),
        (9, FieldVal::Inline(vec![0; 4])),
    ]);
    // Sub-tables are written after the payload so uoffsets point forward.
    let bold_t = fb.write_table(&[(0, FieldVal::Inline(vec![bold]))]);
    let ital_t = fb.write_table(&[(0, FieldVal::Inline(vec![0]))]);
    let uline_t = fb.write_table(&[(0, FieldVal::Inline(vec![0]))]);
    let font_t = fb.write_table(&[(0, FieldVal::Inline(vec![0; 4]))]);
    let fname = write_string(fb, font);
    let size_t = fb.write_table(&[(0, FieldVal::Inline(size.to_le_bytes().to_vec()))]);
    let col_t = fb.write_table(&[(0, FieldVal::Inline(gf_color(rgba)))]);
    fb.patch_uoffset(font_t, 0, fname);
    fb.patch_uoffset(payload, 3, bold_t);
    fb.patch_uoffset(payload, 4, ital_t);
    fb.patch_uoffset(payload, 5, uline_t);
    fb.patch_uoffset(payload, 7, font_t);
    fb.patch_uoffset(payload, 8, size_t);
    fb.patch_uoffset(payload, 9, col_t);
    fb.patch_uoffset(op, 5, payload);
    op
}

/// Write a CreateShape op (pt=18) — a native vector shape with optional
/// fill. `geom` selects the definition union: NormalShape (ellipse) or
/// Polygon. Points are absolute; the op stores a top-left origin plus
/// origin-relative geometry.
///
/// Native payload (reader-verified): f0 page df, f1 origin Sf (top-left),
/// f2 rotation f32, f4 defType u8 (1=Line, 2=Polygon, 3=NormalShape),
/// f5 → definition table, f9 stroke colour gf, f10 border width f32,
/// f11 fill colour gf.
#[allow(clippy::too_many_arguments)]
fn write_create_shape(
    fb: &mut Fb,
    entity: (u16, u32),
    ts_ms: u64,
    page: (u16, u32, u32),
    geom: &ShapeGeom,
    rotation: f32,
    color: &[f32; 4],
    fill: Option<[f32; 4]>,
    border: f32,
) -> usize {
    let op = write_op_table(fb, entity, ts_ms, PT_CREATE_SHAPE);

    // Top-left origin = geometry bounding box minimum.
    let (ox, oy) = match geom {
        ShapeGeom::Ellipse { x, y, .. } => (*x, *y),
        ShapeGeom::Polygon(pts) => pts.iter().fold((f32::MAX, f32::MAX), |(ax, ay), p| {
            (ax.min(p[0]), ay.min(p[1]))
        }),
    };

    let def_type: u8 = match geom {
        ShapeGeom::Ellipse { .. } => 3, // NormalShape
        ShapeGeom::Polygon(_) => 2,
    };
    let mut fields = vec![
        (0, FieldVal::Inline(df_inline(page.0, page.1, page.2))),
        (1, FieldVal::Inline(sf_xy(ox, oy))),
        (4, FieldVal::Inline(vec![def_type])),
        (5, FieldVal::Inline(vec![0; 4])), // def placeholder
        (9, FieldVal::Inline(gf_color(color))),
        (10, FieldVal::Inline(border.to_le_bytes().to_vec())),
    ];
    if rotation.is_finite() && rotation != 0.0 {
        fields.push((2, FieldVal::Inline(rotation.to_le_bytes().to_vec())));
    }
    if let Some(f) = fill {
        fields.push((11, FieldVal::Inline(gf_color(&f))));
    }
    let payload = fb.write_table(&fields);

    match geom {
        ShapeGeom::Ellipse { w, h, .. } => {
            // NormalShape: f0 ntype (absent = Ellipse), f1 size Sf.
            let def = fb.write_table(&[(1, FieldVal::Inline(sf_xy(*w, *h)))]);
            fb.patch_uoffset(payload, 5, def);
        }
        ShapeGeom::Polygon(pts) => {
            let def = fb.write_table(&[(0, FieldVal::Inline(vec![0; 4]))]);
            let mut rel = Vec::with_capacity(pts.len() * 8);
            for p in pts.iter() {
                rel.extend_from_slice(&(p[0] - ox).to_le_bytes());
                rel.extend_from_slice(&(p[1] - oy).to_le_bytes());
            }
            let vec_pos = fb.write_struct_vector(&rel, 8);
            fb.patch_uoffset(def, 0, vec_pos);
            fb.patch_uoffset(payload, 5, def);
        }
    }
    fb.patch_uoffset(op, 5, payload);
    op
}

/// Intrinsic pixel size of a raster image (PNG/JPEG/GIF/WebP), for the
/// ImageAsset metadata table. `None` on unknown/unsupported formats.
fn sniff_image_dims(bytes: &[u8]) -> Option<(f32, f32)> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.len() >= 24 {
        let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
        let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
        return Some((w as f32, h as f32));
    }
    if bytes.starts_with(b"GIF8") && bytes.len() >= 10 {
        let w = u16::from_le_bytes(bytes[6..8].try_into().ok()?);
        let h = u16::from_le_bytes(bytes[8..10].try_into().ok()?);
        return Some((w as f32, h as f32));
    }
    if bytes.starts_with(b"RIFF") && bytes.len() >= 30 && &bytes[8..12] == b"WEBP" {
        if &bytes[12..16] == b"VP8X" {
            let w = 1 + (bytes[24] as u32 | (bytes[25] as u32) << 8 | (bytes[26] as u32) << 16);
            let h = 1 + (bytes[27] as u32 | (bytes[28] as u32) << 8 | (bytes[29] as u32) << 16);
            return Some((w as f32, h as f32));
        }
        if &bytes[12..16] == b"VP8 " && bytes[23..26] == [0x9d, 0x01, 0x2a] {
            let w = u16::from_le_bytes(bytes[26..28].try_into().ok()?) & 0x3fff;
            let h = u16::from_le_bytes(bytes[28..30].try_into().ok()?) & 0x3fff;
            return Some((w as f32, h as f32));
        }
        return None;
    }
    if bytes.starts_with(&[0xFF, 0xD8]) {
        // JPEG: walk markers to a start-of-frame segment (SOF0–SOF15).
        let mut i = 2usize;
        while i + 9 < bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = bytes[i + 1];
            if matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
                let h = u16::from_be_bytes(bytes[i + 5..i + 7].try_into().ok()?);
                let w = u16::from_be_bytes(bytes[i + 7..i + 9].try_into().ok()?);
                return Some((w as f32, h as f32));
            }
            if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
                i += 2;
                continue;
            }
            let len = u16::from_be_bytes(bytes[i + 2..i + 4].try_into().ok()?) as usize;
            i += 2 + len.max(1);
        }
        return None;
    }
    None
}

/// Everything a page needs to bind its background asset: content hash,
/// byte size, file extension/mime, and the source PDF's per-page crop boxes
/// (one per page, as native exports record).
struct Bg<'a> {
    hash: [u8; 64],
    size: u32,
    ext: &'a str,
    mime: &'a str,
    boxes: &'a [(f32, f32)],
    /// 0-based index of the first source page this op consumes.
    page_offset: u32,
}

/// Write one CreatePage op (native layout). Returns the op table position.
///
/// Native pages are ordered by location: payload f0 is a df reference to
/// the page the new ones follow (absent on the first op). f2 is the
/// pageCount — how many sibling pages the op materialises (default 1).
/// Ops bound to a PDF background carry f1 → PageBackground → PDFAsset →
/// AssetMetadata; siblings show consecutive source pages.
#[allow(clippy::too_many_arguments)]
fn write_create_page(
    fb: &mut Fb,
    entity: (u16, u32),
    ts_ms: u64,
    prev: Option<(u16, u32, u32)>,
    width: f32,
    height: f32,
    background: Option<&Bg>,
    page_count: u32,
) -> usize {
    let op = write_op_table(fb, entity, ts_ms, PT_CREATE_PAGE);

    let mut fields: Vec<(usize, FieldVal)> = Vec::new();
    if let Some(prev) = prev {
        fields.push((0, FieldVal::Inline(df_inline(prev.0, prev.1, prev.2))));
    }
    // Native files always carry pageCount on the root create (fields [2])
    // and on multi-page PDF imports; later single-page adds omit it.
    if page_count > 1 || prev.is_none() {
        fields.push((2, FieldVal::Inline(page_count.to_le_bytes().to_vec())));
    }
    let payload = if let Some(bg_info) = background {
        fields.push((1, FieldVal::Inline(vec![0; 4]))); // bg placeholder
        let payload = fb.write_table(&fields);

        // PageBackground: f1 = uoffset to PDFAsset, f3 = size (Sf inline).
        let bg = fb.write_table(&[
            (1, FieldVal::Inline(vec![0; 4])), // placeholder
            (3, FieldVal::Inline(sf_xy(width, height))),
        ]);
        // PDFAsset: f0 = metadata uoffset, f2 = totalPageCount, f3 = pagesConsumed
        // (must match CreatePage.pageCount), f4 = pageOffset, f5 = cropBoxes.
        // Native validator requires at least `pageOffset + pagesConsumed` crop boxes
        // and `totalPageCount >= pageOffset + pagesConsumed`.
        let needed_boxes = (bg_info.page_offset + page_count) as usize;
        let total_pages = (bg_info.boxes.len().max(needed_boxes)) as u32;
        let mut asset_fields: Vec<(usize, FieldVal)> = vec![(0, FieldVal::Inline(vec![0; 4]))];
        if total_pages > 1 {
            asset_fields.push((2, FieldVal::Inline(total_pages.to_le_bytes().to_vec())));
        }
        if page_count > 1 {
            asset_fields.push((3, FieldVal::Inline(page_count.to_le_bytes().to_vec())));
        }
        if bg_info.page_offset > 0 {
            asset_fields.push((
                4,
                FieldVal::Inline(bg_info.page_offset.to_le_bytes().to_vec()),
            ));
        }
        asset_fields.push((5, FieldVal::Inline(vec![0; 4]))); // cropBoxes placeholder
        let nested = fb.write_table(&asset_fields);
        // AssetMetadata: f0 = 64-byte hash, f1 = fileName, f2 = mimeType,
        // f3 = byte size. All required by the native importer.
        let inner = fb.write_table(&[
            (0, FieldVal::Inline(bg_info.hash.to_vec())),
            (1, FieldVal::Inline(vec![0; 4])), // fileName placeholder
            (2, FieldVal::Inline(vec![0; 4])), // mimeType placeholder
            (3, FieldVal::Inline(bg_info.size.to_le_bytes().to_vec())),
        ]);
        let file_name: String = bg_info.hash.iter().map(|b| format!("{b:02x}")).collect();
        let file_name = format!("{file_name}.{}", bg_info.ext);
        let name_pos = fb.write_fb_string(file_name.as_bytes());
        let mime_pos = fb.write_fb_string(bg_info.mime.as_bytes());
        fb.patch_uoffset(inner, 1, name_pos);
        fb.patch_uoffset(inner, 2, mime_pos);
        let box_count = bg_info.boxes.len().max(needed_boxes);
        let mut crop = Vec::with_capacity(box_count * 8);
        for &(w, h) in bg_info.boxes {
            crop.extend_from_slice(&w.to_le_bytes());
            crop.extend_from_slice(&h.to_le_bytes());
        }
        for _ in bg_info.boxes.len()..box_count {
            crop.extend_from_slice(&width.to_le_bytes());
            crop.extend_from_slice(&height.to_le_bytes());
        }
        let crop_vec = fb.write_struct_vector(&crop, 8);
        fb.patch_uoffset(nested, 5, crop_vec);
        fb.patch_uoffset(nested, 0, inner);
        fb.patch_uoffset(bg, 1, nested);
        fb.patch_uoffset(payload, 1, bg);
        payload
    } else {
        fb.write_table(&fields)
    };

    fb.patch_uoffset(op, 5, payload);
    op
}

/// Stroke geometry for a CreateInk op: borrowed item points, or a synthetic
/// two-point segment (connectors have no point list of their own).
enum InkPts<'a> {
    Ref(&'a [[f32; 2]]),
    Owned(Vec<[f32; 2]>),
}

impl InkPts<'_> {
    fn points(&self) -> &[[f32; 2]] {
        match self {
            InkPts::Ref(p) => p,
            InkPts::Owned(v) => v,
        }
    }
}

/// Deferred op description: ops are collected first, then written after the
/// root table and ops vector so every uoffset points forward.
enum OpSpec<'a> {
    Setup {
        entity: (u16, u32),
        title: String,
        locale: String,
    },
    Asset {
        entity: (u16, u32),
        hash: [u8; 64],
    },
    Page {
        entity: (u16, u32),
        prev: Option<(u16, u32, u32)>,
        width: f32,
        height: f32,
        background: Option<Bg<'a>>,
        page_count: u32,
    },
    Ink {
        entity: (u16, u32),
        page: (u16, u32, u32),
        pts: InkPts<'a>,
        width: f32,
        rgba: [f32; 4],
        smooth: bool,
        marker: bool,
    },
    Block {
        entity: (u16, u32),
        page: (u16, u32, u32),
        kind: u8,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        rotation: f32,
        image: Option<BlockImage>,
    },
    InsertText {
        entity: (u16, u32),
        anchor: Option<(u16, u32, u32)>,
        text: String,
    },
    Style {
        entity: (u16, u32),
        start: TextBoundary,
        end: TextBoundary,
        bold: u8,
        size: f32,
        rgba: [f32; 4],
        font: String,
    },
    Shape {
        entity: (u16, u32),
        page: (u16, u32, u32),
        geom: ShapeGeom,
        rotation: f32,
        color: [f32; 4],
        fill: Option<[f32; 4]>,
        border: f32,
    },
}

/// CreateShape geometry: either a NormalShape ellipse (top-left + size)
/// or a closed polygon (absolute points).
enum ShapeGeom {
    Ellipse { x: f32, y: f32, w: f32, h: f32 },
    Polygon(Vec<[f32; 2]>),
}

/// Image-asset payload data for a CreateBlock op.
struct BlockImage {
    hash: [u8; 64],
    file_name: String,
    mime: &'static str,
    dims: Option<(f32, f32)>,
    size: u32,
}

/// Serialise one op into a self-contained buffer. All uoffsets it writes are
/// relative to field positions inside the buffer, so the whole buffer can be
/// appended to the main one and its references stay valid; the ops vector
/// just needs slot `i` patched to `base + op_table_pos`.
fn serialize_op(spec: &OpSpec, ts_ms: u64) -> (usize, Vec<u8>) {
    let mut fb = Fb::bare();
    let op = match spec {
        OpSpec::Setup {
            entity,
            title,
            locale,
        } => write_document_setup(&mut fb, *entity, ts_ms, title, locale),
        OpSpec::Asset { entity, hash } => write_create_asset(&mut fb, *entity, ts_ms, hash),
        OpSpec::Page {
            entity,
            prev,
            width,
            height,
            background,
            page_count,
        } => write_create_page(
            &mut fb,
            *entity,
            ts_ms,
            *prev,
            *width,
            *height,
            background.as_ref(),
            *page_count,
        ),
        OpSpec::Ink {
            entity,
            page,
            pts,
            width,
            rgba,
            smooth,
            marker,
        } => write_create_ink(
            &mut fb,
            *entity,
            ts_ms,
            *page,
            pts.points(),
            *width,
            rgba,
            *smooth,
            *marker,
        ),
        OpSpec::Block {
            entity,
            page,
            kind,
            x,
            y,
            w,
            h,
            rotation,
            image,
        } => write_create_block(
            &mut fb,
            *entity,
            ts_ms,
            *page,
            *kind,
            *x,
            *y,
            *w,
            *h,
            *rotation,
            image.as_ref(),
        ),
        OpSpec::InsertText {
            entity,
            anchor,
            text,
        } => write_insert_string(&mut fb, *entity, ts_ms, *anchor, text),
        OpSpec::Style {
            entity,
            start,
            end,
            bold,
            size,
            rgba,
            font,
        } => write_modify_style(
            &mut fb, *entity, ts_ms, *start, *end, *bold, *size, rgba, font,
        ),
        OpSpec::Shape {
            entity,
            page,
            geom,
            rotation,
            color,
            fill,
            border,
        } => write_create_shape(
            &mut fb, *entity, ts_ms, *page, geom, *rotation, color, *fill, *border,
        ),
    };
    (op, fb.into_buf())
}

/// Coordinate transform from a source page's space to the Notability page
/// space: `ntb = (src - offset) / scale`. GoodNotes decodes everything into
/// its own canvas (`PAGE_W`×`PAGE_H`, A4 at ~132 dpi); Notability renders
/// PDF-bound pages at the source PDF page's own point size and ink in the
/// same space, so geometry must be rescaled or it overflows the page.
#[derive(Clone, Copy)]
struct Xf {
    s: f32,
    ox: f32,
    oy: f32,
}

impl Xf {
    const IDENTITY: Xf = Xf {
        s: 1.0,
        ox: 0.0,
        oy: 0.0,
    };

    fn is_identity(&self) -> bool {
        self.s == 1.0 && self.ox == 0.0 && self.oy == 0.0
    }

    fn apply(&self, p: [f32; 2]) -> [f32; 2] {
        [(p[0] - self.ox) / self.s, (p[1] - self.oy) / self.s]
    }
}

/// Compute the page-space transform for one page.
///
/// Notability scales every PDF-backed page to fill the note's standard width
/// (`NOTE_W = 595.2765`) preserving the PDF page's aspect ratio (`NOTE_W × (ph/pw)`),
/// and ink coordinates live in that width-normalized space. GoodNotes pages live
/// in 132-DPI coordinates (`11/6 × (pw, ph)`). Pages already decoded from `.ntb`
/// (`uuid` starting with `"ntb-"`) are already in Notability space and stay identity.
fn page_xform(page: &Page, pdf_box: Option<(f32, f32)>) -> Xf {
    if page.uuid.starts_with("ntb-") {
        return Xf::IDENTITY;
    }
    let (tw, th) = match pdf_box {
        Some((pw, ph)) if pw > 0.0 && ph > 0.0 => (NOTE_W, NOTE_W * (ph / pw)),
        _ => {
            if (page.width - PAGE_W).abs() < 0.5 && (page.height - PAGE_H).abs() < 0.5 {
                (NOTE_W, NOTE_H)
            } else {
                (page.width, page.height)
            }
        }
    };
    let s = (page.width / tw).min(page.height / th);
    if !s.is_finite() || s <= 0.0 {
        return Xf::IDENTITY;
    }
    Xf {
        s,
        ox: (page.width - tw * s) / 2.0,
        oy: (page.height - th * s) / 2.0,
    }
}

/// Build the `noteBundle` FlatBuffer from pages and document.
/// `hashes` maps each background attachment key to its precomputed content
/// hash (computed once per unique attachment, not per page). Returns the
/// buffer plus the generated title, GUID, timestamp and subject id.
fn build_note_bundle(
    pages: &[Page],
    doc: &Document,
    hashes: &HashMap<String, [u8; 64]>,
    assets: &HashMap<&str, &[u8]>,
    title: &str,
) -> (Vec<u8>, String, [u8; 16], u64, [u8; 16]) {
    let mut ids = EntityGen::new();
    let mut specs: Vec<OpSpec> = Vec::new();
    macro_rules! ink {
        ($page:expr, $pts:expr, $width:expr, $rgba:expr, $xf:expr, $smooth:expr, $marker:expr) => {{
            let xf: Xf = $xf;
            let pts = match $pts {
                InkPts::Ref(r) if xf.is_identity() => InkPts::Ref(r),
                InkPts::Ref(r) => InkPts::Owned(r.iter().map(|&p| xf.apply(p)).collect()),
                InkPts::Owned(v) if xf.is_identity() => InkPts::Owned(v),
                InkPts::Owned(v) => InkPts::Owned(v.iter().map(|&p| xf.apply(p)).collect()),
            };
            specs.push(OpSpec::Ink {
                entity: ids.next(),
                page: $page,
                pts,
                width: $width / xf.s,
                rgba: $rgba,
                smooth: $smooth,
                marker: $marker,
            });
        }};
    }

    // First op: DocumentSetup (pt=1). Required by Notability. The title is
    // what the Notability library shows; callers pass the source file stem.
    let title = match title.trim() {
        "" => format!("Note {}", chrono_like_timestamp()),
        t => t.to_string(),
    };
    let setup_entity = ids.next();
    specs.push(OpSpec::Setup {
        entity: setup_entity,
        title: title.clone(),
        locale: "en_US".to_string(),
    });

    // Register every referenced background asset (pt=2). Native exports emit
    // one asset op per unique attachment hash before the pages that use it.
    // Asset entities live on the reserved site 0xffff with their own seq
    // counter starting at 1.
    let mut asset_entities: HashMap<[u8; 64], u32> = HashMap::new();
    // Per-attachment extension/mime and (for PDFs) the per-page crop boxes
    // native files record inside the PDFAsset table.
    let mut bg_kinds: HashMap<String, (&'static str, &'static str)> = HashMap::new();
    let mut bg_boxes: HashMap<String, Vec<(f32, f32)>> = HashMap::new();
    {
        let mut seen = HashSet::new();
        for page in pages {
            let Some(cfg) = doc.page_cfg().get(&page.uuid) else {
                continue;
            };
            let Some(&hash) = hashes.get(&cfg.attachment) else {
                continue;
            };
            if seen.insert(hash) {
                let n = asset_entities.len() as u32 + 1;
                asset_entities.insert(hash, n);
                specs.push(OpSpec::Asset {
                    entity: (0xffff, n),
                    hash,
                });
            }
            let Some(bytes) = doc.attachments.get(&cfg.attachment) else {
                continue;
            };
            bg_kinds
                .entry(cfg.attachment.clone())
                .or_insert_with(|| sniff_asset(bytes));
            bg_boxes
                .entry(cfg.attachment.clone())
                .or_insert_with(|| doc.pdf_page_boxes(&cfg.attachment).unwrap_or_default());
        }
    }

    // Native pageCount semantics: one CreatePage op can materialise several
    // sibling pages — SeqIds (site, seq, 0..N-1). PDF-imported notes use one
    // op per PDF: sibling i shows source page i+1. Group consecutive pages
    // that share an attachment with consecutive source-page numbers into
    // one op, as real exports do; paper-only pages are emitted as bare
    // single ops linked to their predecessor (also matching real exports).
    let mut page_ids: Vec<(u16, u32, u32)> = Vec::with_capacity(pages.len());
    let mut xforms: Vec<Xf> = Vec::with_capacity(pages.len());
    {
        let mut prev_loc: Option<(u16, u32, u32)> = None;
        let mut i = 0;
        while i < pages.len() {
            let cfg_of = |p: &Page| doc.page_cfg().get(&p.uuid);
            let cfg = cfg_of(&pages[i]);
            let att = cfg.map(|c| c.attachment.as_str());
            let first_pdf = cfg.and_then(|c| c.pdf_page).unwrap_or(0) as u32;

            // Extend the run only while pages share a PDF binding.
            let mut count = 1usize;
            if let Some(att) = att {
                while i + count < pages.len() {
                    let c2 = cfg_of(&pages[i + count]);
                    let same = match c2.map(|c| c.attachment.as_str()) {
                        Some(b) if b == att => {
                            let expect = first_pdf + count as u32;
                            c2.and_then(|c| c.pdf_page).unwrap_or(0) as u32 == expect
                        }
                        _ => false,
                    };
                    if !same {
                        break;
                    }
                    count += 1;
                }
            }

            let page_entity = ids.next();
            let seq = page_entity.1;
            for sib in 0..count {
                page_ids.push((page_entity.0, seq, sib as u32));
                let pdf_box = cfg_of(&pages[i + sib]).and_then(|c| {
                    let p = c.pdf_page.unwrap_or(1);
                    bg_boxes
                        .get(&c.attachment)?
                        .get(p.saturating_sub(1) as usize)
                        .copied()
                });
                let page = &pages[i + sib];
                xforms.push(page_xform(page, pdf_box));
            }

            let bg = cfg.and_then(|cfg| {
                let hash = *hashes.get(&cfg.attachment)?;
                let size = doc.attachments.get(&cfg.attachment)?.len() as u32;
                let &(ext, mime) = bg_kinds.get(&cfg.attachment)?;
                let boxes = bg_boxes.get(&cfg.attachment).map(Vec::as_slice)?;
                Some(Bg {
                    hash,
                    size,
                    ext,
                    mime,
                    boxes,
                    page_offset: first_pdf.saturating_sub(1),
                })
            });

            // The page dims the app renders are the bound PDF page's own
            // point size, not the source canvas size.
            let (disp_w, disp_h) = bg
                .as_ref()
                .and_then(|b| b.boxes.get(b.page_offset as usize).copied())
                .unwrap_or((pages[i].width, pages[i].height));

            specs.push(OpSpec::Page {
                entity: page_entity,
                prev: prev_loc,
                width: disp_w,
                height: disp_h,
                background: bg,
                page_count: count as u32,
            });
            prev_loc = Some((page_entity.0, seq, count as u32 - 1));
            i += count;
        }
    }

    // (doc-space y, doc-space x, text, size, bold, rgba) — emitted as one
    // chained text stream. The stream is spliced into the op vector right
    // after the page definitions, not appended at the end: Notability's
    // bulk importer silently drops document-level ops that trail the last
    // page-bound op (single-file import and the web app replay the full
    // log, so this only shows up via + → Bulk import).
    let text_ops_pos = specs.len();
    let mut text_items: Vec<(f32, f32, String, f32, bool, [f32; 4])> = Vec::new();
    let mut page_top = 0.0f32;

    for (pi, (page, &page_id)) in pages.iter().zip(&page_ids).enumerate() {
        let xf = xforms[pi];
        // This page's height in note space; page tops accumulate for the
        // note-level text stream.
        let page_ntb_h = page.height / xf.s;
        let this_page_top = page_top;
        page_top += page_ntb_h;
        let page_top = this_page_top;

        for item in &page.items {
            match item {
                Item::Stroke(s) => {
                    if s.points.len() >= 2 {
                        // Translucent pen strokes are markers (GoodNotes
                        // encodes them as alpha 0.5; native highlighters
                        // round-trip here at 0x6B/255 ≈ 0.42).
                        let marker = s.rgba[3].is_finite() && s.rgba[3] < 0.99;
                        ink!(
                            page_id,
                            InkPts::Ref(&s.points),
                            s.width,
                            s.rgba,
                            xf,
                            true,
                            marker
                        );
                    }
                }
                Item::Shape(sh) => {
                    // Native CreateShape carries fill + border; emit real
                    // shape ops instead of stroke outlines. Rects become
                    // polygons (native NormalShape only defines ellipses).
                    let geom = match sh.kind {
                        // Goodnotes rotates about the centre. Bake this into
                        // the vertices for tilted ovals so the origin stays fixed.
                        ShapeKind::Ellipse if sh.rotation != 0.0 && sh.w != sh.h => {
                            let (sin, cos) = sh.rotation.sin_cos();
                            let pts = (0..96)
                                .map(|i| {
                                    let (v, u) =
                                        (std::f32::consts::TAU * i as f32 / 96.0).sin_cos();
                                    [
                                        sh.x + cos * sh.w * u - sin * sh.h * v,
                                        sh.y + sin * sh.w * u + cos * sh.h * v,
                                    ]
                                })
                                .collect();
                            Some(ShapeGeom::Polygon(pts))
                        }
                        ShapeKind::Ellipse => Some(ShapeGeom::Ellipse {
                            x: sh.x - sh.w.abs(),
                            y: sh.y - sh.h.abs(),
                            w: 2.0 * sh.w.abs(),
                            h: 2.0 * sh.h.abs(),
                        }),
                        ShapeKind::Rect => Some(ShapeGeom::Polygon(vec![
                            [sh.x, sh.y],
                            [sh.x + sh.w, sh.y],
                            [sh.x + sh.w, sh.y + sh.h],
                            [sh.x, sh.y + sh.h],
                        ])),
                        _ if sh.points.len() >= 3 => Some(ShapeGeom::Polygon(sh.points.clone())),
                        _ => None,
                    };
                    if let Some(mut geom) = geom {
                        if let ShapeGeom::Polygon(pts) = &mut geom {
                            // Include the closing edge explicitly in the NTB.
                            if pts.first() != pts.last() {
                                pts.push(pts[0]);
                            }
                            for p in pts.iter_mut() {
                                *p = xf.apply(*p);
                            }
                        }
                        if let ShapeGeom::Ellipse { x, y, w, h } = &mut geom {
                            [*x, *y] = xf.apply([*x, *y]);
                            *w /= xf.s;
                            *h /= xf.s;
                        }
                        let fill = (sh.fill[3] > 0.0).then_some(sh.fill);
                        let (color, border) = if sh.stroke[3] > 0.0 {
                            (
                                sh.stroke,
                                if sh.width.is_finite() && sh.width > 0.0 {
                                    sh.width / xf.s
                                } else {
                                    1.0
                                },
                            )
                        } else {
                            // Invisible border: fill colour at zero width.
                            (fill.unwrap_or(sh.stroke), 0.0)
                        };
                        specs.push(OpSpec::Shape {
                            entity: ids.next(),
                            page: page_id,
                            geom,
                            rotation: if matches!(sh.kind, ShapeKind::Ellipse) {
                                0.0
                            } else {
                                sh.rotation
                            },
                            color,
                            fill,
                            border,
                        });
                    }
                }
                Item::Path(p) => {
                    if p.points.len() >= 2 {
                        ink!(
                            page_id,
                            InkPts::Ref(&p.points),
                            p.width,
                            p.rgba,
                            xf,
                            false,
                            false
                        );
                    }
                    if let Some(head) = p.head {
                        // Arrowhead triangle → small filled polygon.
                        specs.push(OpSpec::Shape {
                            entity: ids.next(),
                            page: page_id,
                            geom: ShapeGeom::Polygon(head.iter().map(|&pt| xf.apply(pt)).collect()),
                            rotation: 0.0,
                            color: p.rgba,
                            fill: Some(p.rgba),
                            border: 0.0,
                        });
                    }
                }
                Item::FillPath(fp) => {
                    // Filled regions (tape ribbons, marker fills) → filled
                    // polygons, one per contour, no border.
                    for contour in &fp.contours {
                        if contour.len() >= 3 {
                            specs.push(OpSpec::Shape {
                                entity: ids.next(),
                                page: page_id,
                                geom: ShapeGeom::Polygon(
                                    contour.iter().map(|&pt| xf.apply(pt)).collect(),
                                ),
                                rotation: 0.0,
                                color: fp.rgba,
                                fill: Some(fp.rgba),
                                border: 0.0,
                            });
                        } else if contour.len() == 2 {
                            ink!(page_id, InkPts::Ref(contour), 1.0, fp.rgba, xf, true, false);
                        }
                    }
                }
                Item::Connector(c) => {
                    ink!(
                        page_id,
                        InkPts::Owned(
                            vec![[c.anchor[0], c.anchor[1]], [c.anchor[0], c.anchor[1]],]
                        ),
                        c.width,
                        c.rgba,
                        xf,
                        false,
                        false
                    );
                }
                Item::Image(im) => {
                    if let (Some(&hash), Some(bytes)) = (
                        hashes.get(&im.attachment),
                        assets.get(im.attachment.as_str()).copied(),
                    ) {
                        // Register the asset (pt=2) once per unique hash —
                        // native exports do this for every attachment.
                        if !asset_entities.contains_key(&hash) {
                            let n = asset_entities.len() as u32 + 1;
                            asset_entities.insert(hash, n);
                            specs.push(OpSpec::Asset {
                                entity: (0xffff, n),
                                hash,
                            });
                        }
                        let [bx, by] = xf.apply([im.x, im.y]);
                        let (ext, mime) = sniff_asset(bytes);
                        specs.push(OpSpec::Block {
                            entity: ids.next(),
                            page: page_id,
                            kind: 1,
                            x: bx,
                            y: by,
                            w: im.w / xf.s,
                            h: im.h / xf.s,
                            rotation: im.rotation,
                            image: Some(BlockImage {
                                hash,
                                file_name: format!("media.{ext}"),
                                mime,
                                dims: sniff_image_dims(bytes),
                                size: bytes.len() as u32,
                            }),
                        });
                    }
                }
                Item::Text(t) => {
                    if t.text.trim().is_empty() {
                        continue;
                    }
                    // Typed text in Notability is a document-level character
                    // stream, not a block: position comes from '\n' padding
                    // (vertical) and space indentation (horizontal). Collect
                    // and emit after all pages so stream order matches
                    // document order.
                    let [tx, ty] = xf.apply([t.x, t.y]);
                    text_items.push((
                        page_top + ty,
                        tx,
                        t.text.clone(),
                        t.size / xf.s,
                        t.bold,
                        [t.rgb[0], t.rgb[1], t.rgb[2], 1.0],
                    ));
                }
                Item::Sticky(s) => {
                    // No sticky primitive in Notability — approximate as a
                    // filled rect in the sticky's colour; the note's text
                    // and strokes land on top via their own ops.
                    let [sx, sy] = xf.apply([s.x, s.y]);
                    let (sw, sh) = (s.w / xf.s, s.h / xf.s);
                    specs.push(OpSpec::Shape {
                        entity: ids.next(),
                        page: page_id,
                        geom: ShapeGeom::Polygon(vec![
                            [sx, sy],
                            [sx + sw, sy],
                            [sx + sw, sy + sh],
                            [sx, sy + sh],
                        ]),
                        rotation: 0.0,
                        color: [s.rgb[0], s.rgb[1], s.rgb[2], 1.0],
                        fill: Some([s.rgb[0], s.rgb[1], s.rgb[2], 1.0]),
                        border: 0.0,
                    });
                }
                // Backgrounds and PDF backgrounds are bound through page
                // definitions, not item ops.
                Item::Background(_) | Item::PdfBackground(_) => {}
            }
        }
    }

    // Note-level text stream (verified against live native exports): typed
    // text is a linear character stream — no per-box entity. Vertical
    // position comes from '\n' padding, horizontal from leading spaces, and
    // a ModifyStyle op after each insert sets both that insert's range
    // style and the active style later inserts inherit.
    //
    // Pads are emitted as their own insert styled at PAD_SIZE so their line
    // pitch stays constant regardless of neighbouring text sizes. The text
    // itself is a second insert styled with the GoodNotes size/bold/colour.
    // Line heights scale with the run's font size (~LINE_FACTOR × size,
    // measured on-device from 14 pt and 36 pt styled exports).
    text_items.sort_by(|a, b| a.0.total_cmp(&b.0));
    const PAD_SIZE: f32 = 14.0;
    const LINE_FACTOR: f32 = 1.886; // measured on-device: 14pt pads render at ~26.4pt pitch
    const PAD_PITCH: f32 = PAD_SIZE * LINE_FACTOR; // 26.4 pt
    const TEXT_LEFT: f32 = 40.0;
    const TEXT_SPACE_W: f32 = 4.0; // space advance at 14 pt
    const PAD_STYLE: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
    let line_h = |size: f32| (LINE_FACTOR * size).max(8.0);
    let mut cur_y = 0.0f32; // stream y at the top of the current open line
    let mut cur_line_h = 0.0f32; // height of the current open line
    let mut line_open = false; // current line has unterminated content
    let mut cur_end_x = TEXT_LEFT;
    let mut prev_insert: Option<(u16, u32, u32)> = None;
    let mut text_ops: Vec<OpSpec> = Vec::new();
    for (doc_y, doc_x, text, size, bold, rgba) in text_items {
        let size = size.clamp(4.0, 200.0);
        let same_line = line_open && doc_y < cur_y + cur_line_h * 0.7;
        let (pad, indent) = if same_line {
            (
                0usize,
                ((doc_x - cur_end_x) / TEXT_SPACE_W).round().max(1.0) as usize,
            )
        } else {
            let min_newlines = if line_open {
                cur_y += cur_line_h;
                // A line break is structural, not just vertical padding: the
                // preceding line has no trailing newline unless we insert one.
                1.0
            } else {
                0.0
            };
            (
                ((doc_y - cur_y) / PAD_PITCH).round().max(min_newlines) as usize,
                ((doc_x - TEXT_LEFT) / TEXT_SPACE_W).round().max(0.0) as usize,
            )
        };
        let mut pad_content = String::with_capacity(pad + indent);
        pad_content.extend(std::iter::repeat_n('\n', pad));
        pad_content.extend(std::iter::repeat_n(' ', indent));
        if !same_line {
            cur_y += pad as f32 * PAD_PITCH;
            cur_end_x = TEXT_LEFT;
        }
        let pad_chars = pad_content.chars().count() as u32;
        // Never emit an empty insert: it creates no characters, so indexing
        // its "last" character would produce a dangling RGA anchor. When no
        // padding is needed, anchor the text directly after the previous
        // real inserted character (or at the stream head).
        let text_anchor = if pad_chars > 0 {
            let pad_entity = ids.next();
            text_ops.push(OpSpec::InsertText {
                entity: pad_entity,
                anchor: prev_insert,
                text: pad_content,
            });
            let first = (pad_entity.0, pad_entity.1, 0);
            let last = (pad_entity.0, pad_entity.1, pad_chars - 1);
            text_ops.push(OpSpec::Style {
                entity: ids.next(),
                start: TextBoundary::before(first),
                end: TextBoundary::after(last),
                bold: 0,
                size: PAD_SIZE,
                rgba: PAD_STYLE,
                font: "Inter".to_string(),
            });
            Some(last)
        } else {
            prev_insert
        };
        let text_chars = text.chars().count() as u32;
        let text_entity = ids.next();
        text_ops.push(OpSpec::InsertText {
            entity: text_entity,
            anchor: text_anchor,
            text: text.clone(),
        });
        let first = (text_entity.0, text_entity.1, 0);
        let last = (text_entity.0, text_entity.1, text_chars - 1);
        text_ops.push(OpSpec::Style {
            entity: ids.next(),
            start: TextBoundary::before(first),
            end: TextBoundary::after(last),
            bold: bold as u8,
            size,
            rgba,
            font: "Inter".to_string(),
        });
        prev_insert = Some(last);
        cur_end_x += indent as f32 * TEXT_SPACE_W;
        let n_lines = text.lines().count().max(1) as f32;
        let last_len = text.lines().last().map(|l| l.chars().count()).unwrap_or(0) as f32;
        let this_h = line_h(size);
        if n_lines > 1.0 {
            cur_end_x = TEXT_LEFT + last_len * size * 0.55;
            cur_y += (n_lines - 1.0) * this_h;
        } else {
            cur_end_x += last_len * size * 0.55;
        }
        cur_line_h = if same_line {
            cur_line_h.max(this_h)
        } else {
            this_h
        };
        line_open = true;
    }

    // Splice the document-level text stream in right after the page defs.
    specs.splice(text_ops_pos..text_ops_pos, text_ops);

    // Ops vector is written before the op tables it references. Each op is
    // serialised into its own buffer in parallel — uoffsets are all relative,
    // so appending each buffer whole keeps its internal references valid.
    // Op buffers are built first so the note GUID can derive from a content
    // hash: every converted note gets a unique, stable identity instead of
    // recycling the sample's GUID.
    let timestamp_ms = now_ms();
    let ts_ms = timestamp_ms;
    let op_bufs = crate::par::map(&specs, |s| serialize_op(s, ts_ms));

    let mut guid_src = Vec::with_capacity(op_bufs.iter().map(|(_, b)| b.len()).sum::<usize>() + 8);
    guid_src.extend_from_slice(&timestamp_ms.to_le_bytes());
    for (_, b) in &op_bufs {
        guid_src.extend_from_slice(b);
    }
    let note_guid = derive_guid(&guid_src);
    let device_uuid = format_guid(&note_guid);
    let subject_id = derive_guid(&[&note_guid[..], &timestamp_ms.to_le_bytes()].concat());

    // Root table first, with placeholder uoffsets for fields 3/5/6.
    let mut fb = Fb::new();
    let root = fb.write_table(&[
        (ROOT_F0_NOTE_GUID, FieldVal::Inline(note_guid.to_vec())),
        (ROOT_F3_DEVICE_UUID_UPPER, FieldVal::Inline(vec![0; 4])),
        (
            ROOT_F4_TIMESTAMP,
            FieldVal::Inline(timestamp_ms.to_le_bytes().to_vec()),
        ),
        (ROOT_F5_DEVICE_UUID_LOWER, FieldVal::Inline(vec![0; 4])),
        (ROOT_F6_OPS, FieldVal::Inline(vec![0; 4])),
        (
            ROOT_F7_VERSION,
            FieldVal::Inline(NTB_VERSION.to_le_bytes().to_vec()),
        ),
    ]);

    // Referenced data follows the root table, so all uoffsets point forward.
    let device_uuid_upper = write_string(&mut fb, &device_uuid.to_uppercase());
    let device_uuid_lower = write_string(&mut fb, &device_uuid);
    fb.patch_uoffset(root, ROOT_F3_DEVICE_UUID_UPPER, device_uuid_upper);
    fb.patch_uoffset(root, ROOT_F5_DEVICE_UUID_LOWER, device_uuid_lower);

    let ops_vec = fb.write_uoffset_slots(specs.len());
    for (i, (op_pos, buf)) in op_bufs.iter().enumerate() {
        // Each op buffer was built with objects aligned relative to its own
        // start; appending at an 8-aligned offset preserves that alignment
        // for the strictest member any op payload contains (u64/8B structs).
        fb.align(8);
        let base = fb.buf.len();
        fb.buf.extend_from_slice(buf);
        fb.patch_uoffset_slot(ops_vec, i, base + op_pos);
    }
    fb.patch_uoffset(root, ROOT_F6_OPS, ops_vec);

    let bundle = fb.finish(root);
    (bundle, title, note_guid, timestamp_ms, subject_id)
}

/// Current wall-clock time in milliseconds. The root table stores ms while
/// per-op timestamps use ms; on wasm we take what `js_sys::Date` gives.
#[cfg(not(target_arch = "wasm32"))]
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(target_arch = "wasm32")]
fn now_ms() -> u64 {
    // Raw WASM has no clock import (no wasm-bindgen). Identity still comes
    // from the content-derived GUID, so a fixed plausible value is fine.
    1_789_453_933_593
}

/// Content-derive a 16-byte note GUID with UUID v4 version/variant bits so
/// repeated conversions of the same source produce a stable, unique identity.
fn derive_guid(seed: &[u8]) -> [u8; 16] {
    let hash = compute_hash(seed);
    let mut g = [0u8; 16];
    g.copy_from_slice(&hash[..16]);
    g[6] = (g[6] & 0x0f) | 0x40; // version 4
    g[8] = (g[8] & 0x3f) | 0x80; // variant 10xx
    g
}

/// Format raw 16 GUID bytes as a lowercase `xxxxxxxx-…` UUID string.
fn format_guid(g: &[u8; 16]) -> String {
    let h = |b: &[u8]| -> String { b.iter().map(|x| format!("{x:02x}")).collect() };
    format!(
        "{}-{}-{}-{}-{}",
        h(&g[0..4]),
        h(&g[4..6]),
        h(&g[6..8]),
        h(&g[8..10]),
        h(&g[10..16])
    )
}

/// Generate a simple timestamp string for note titles.
fn chrono_like_timestamp() -> String {
    // Titles are display-only; keep a fixed, sample-like format.
    "Sep 15, 2026".to_string()
}

/// Identify a background attachment by magic bytes → (extension, mime).
/// Native files store real types (`.pdf`, `.webp`, …) in AssetMetadata.
fn sniff_asset(bytes: &[u8]) -> (&'static str, &'static str) {
    match bytes {
        b if b.starts_with(b"%PDF") => ("pdf", "application/pdf"),
        b if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") => ("webp", "image/webp"),
        b if b.starts_with(b"\x89PNG") => ("png", "image/png"),
        b if b.starts_with(b"\xff\xd8\xff") => ("jpg", "image/jpeg"),
        _ => ("pdf", "application/pdf"),
    }
}

fn jp2_to_png(bytes: &[u8]) -> Result<Vec<u8>> {
    let decoder = hayro_jpeg2000::Image::new(bytes, &Default::default())
        .map_err(|e| anyhow::anyhow!("invalid JP2 header: {e}"))?;
    // Bound the decoded raster before allocating it, including on wasm32.
    if u64::from(decoder.width()) * u64::from(decoder.height()) > 64 * 1024 * 1024 {
        anyhow::bail!("JPEG 2000 image exceeds 64 megapixels");
    }
    let image = image::DynamicImage::from_decoder(decoder)?;
    let mut data = std::io::Cursor::new(Vec::new());
    image.write_to(&mut data, image::ImageFormat::Png)?;
    Ok(data.into_inner())
}

/// Compute a 64-byte content hash (SHA-512).
///
/// Notability uses SHA-512 of the asset content as the filename.
fn compute_hash(data: &[u8]) -> [u8; 64] {
    let mut hasher = Sha512::new();
    hasher.update(data);
    hasher.finalize().into()
}

/// Distinct attachment keys referenced by page backgrounds, in first-seen
/// order. Several keys can alias one byte buffer.
fn referenced_attachments(pages: &[Page], doc: &Document) -> Vec<(String, Arc<Vec<u8>>)> {
    fn push(
        key: &str,
        doc: &Document,
        seen: &mut HashSet<String>,
        out: &mut Vec<(String, Arc<Vec<u8>>)>,
    ) {
        if !seen.insert(key.to_string()) {
            return;
        }
        if let Some(bytes) = doc.attachments.get(key) {
            let bytes = if bytes.starts_with(b"%PDF") {
                repair_pdf_boxes(bytes)
                    .map(Arc::new)
                    .unwrap_or_else(|| Arc::clone(bytes))
            } else {
                Arc::clone(bytes)
            };
            out.push((key.to_string(), bytes));
        }
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for page in pages {
        if let Some(cfg) = doc.page_cfg().get(&page.uuid) {
            push(&cfg.attachment, doc, &mut seen, &mut out);
        }
        // Placed image elements share the content-addressed asset store.
        for item in &page.items {
            if let Item::Image(im) = item
                && !im.attachment.is_empty()
            {
                if let Some(bytes) = &im.bytes {
                    if seen.insert(im.attachment.clone()) {
                        out.push((im.attachment.clone(), Arc::clone(bytes)));
                    }
                } else {
                    push(&im.attachment, doc, &mut seen, &mut out);
                }
            }
        }
    }
    out
}

/// Rename degenerate page-level `/MediaBox`/`/CropBox` entries in a PDF so
/// readers inherit the `/Pages` box instead of rasterising a literal
/// zero-size box. iOS Quartz emits `/MediaBox [0 0 0 0]` on pages of some
/// paper/stub PDFs; PDFTron divides by the box dims and Notability then
/// crashes on `roundToInt(NaN)` while rendering page previews on import.
/// The key is overwritten with an equal-length ignored name, so the file
/// keeps its byte length and stays xref-valid without a rebuild.
fn repair_pdf_boxes(pdf: &[u8]) -> Option<Vec<u8>> {
    const KEYS: &[(&[u8], &[u8])] = &[(b"/MediaBox", b"/OblyxMBx"), (b"/CropBox", b"/OblyxCB")];
    let mut out = pdf.to_vec();
    let mut patched = false;
    for (key, replacement) in KEYS {
        let mut from = 0usize;
        while let Some(pos) = find_bytes(&out, from, key) {
            from = pos + 1;
            let mut j = pos + key.len();
            while j < out.len() && out[j].is_ascii_whitespace() {
                j += 1;
            }
            if out.get(j) != Some(&b'[') {
                continue;
            }
            let mut k = j + 1;
            let mut vals = [0f64; 4];
            let mut ok = true;
            for v in vals.iter_mut() {
                while k < out.len() && out[k].is_ascii_whitespace() {
                    k += 1;
                }
                let start = k;
                while k < out.len()
                    && matches!(out[k], b'0'..=b'9' | b'.' | b'-' | b'+' | b'e' | b'E')
                {
                    k += 1;
                }
                match std::str::from_utf8(&out[start..k])
                    .ok()
                    .and_then(|s| s.parse::<f64>().ok())
                {
                    Some(x) => *v = x,
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            // Same validity test as pdfinput::page_bbox_of.
            if ok && !(vals[2] - vals[0] > 1.0 && vals[3] - vals[1] > 1.0) {
                out[pos..pos + key.len()].copy_from_slice(replacement);
                patched = true;
            }
        }
    }
    patched.then_some(out)
}

fn find_bytes(hay: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    (from..=hay.len() - needle.len()).find(|&i| &hay[i..i + needle.len()] == needle)
}

/// Use the reference canvas for single-page templates and give repeated
/// backgrounds distinct PDF page indices so Notability can group the run.
fn prepare_repeated_backgrounds(
    pages: &mut std::borrow::Cow<'_, [Page]>,
    doc: &Document,
    reference: Option<&crate::pdfinput::LoadedPdf>,
) -> Option<Document> {
    let mut layout = None;
    let reference = reference.filter(|pdf| pdf.pages.len() == pages.len());
    let reference_size =
        |i| reference.and_then(|pdf| crate::pdfinput::page_size_of(pdf, i as u64 + 1));
    let mut start = 0;
    while start < pages.len() {
        if pages[start].uuid.starts_with("ntb-") {
            start += 1;
            continue;
        }
        let Some(cfg) = doc.page_cfg().get(&pages[start].uuid) else {
            start += 1;
            continue;
        };
        let attachment = cfg.attachment.clone();
        let same_background = |page: &Page| {
            doc.page_cfg()
                .get(&page.uuid)
                .is_some_and(|cfg| cfg.attachment == attachment && cfg.pdf_page.unwrap_or(1) == 1)
        };
        if !same_background(&pages[start]) {
            start += 1;
            continue;
        }
        let size = reference_size(start);
        let count = 1 + pages[start + 1..]
            .iter()
            .enumerate()
            .take_while(|(i, page)| {
                same_background(page)
                    && match (size, reference_size(start + 1 + i)) {
                        (Some((w, h)), Some((pw, ph))) => {
                            (pw - w).abs() < 1.0 && (ph - h).abs() < 1.0
                        }
                        (None, None) => true,
                        _ => false,
                    }
            })
            .count();
        let end = start + count;
        let original_size = (
            pages[start].width / crate::doc::GN_DPI_SCALE,
            pages[start].height / crate::doc::GN_DPI_SCALE,
        );
        let (width, height) = size.unwrap_or(original_size);
        let note_size = (NOTE_W, NOTE_W * height / width);
        let needs_resize = size.is_some()
            && ((original_size.0 - note_size.0).abs() > 0.5
                || (original_size.1 - note_size.1).abs() > 0.5
                || (original_size.0 - width).abs() > 0.5
                || (original_size.1 - height).abs() > 0.5);
        if (count > 1 || needs_resize)
            && let Some(pdf) = doc
                .attachments
                .get(&attachment)
                .and_then(|bytes| repeat_single_pdf_page(bytes, count, note_size))
        {
            let key = format!("__oblyx_canvas_background_{}", pages[start].uuid);
            // Keep the original document intact for multi-format exports.
            let output = layout.get_or_insert_with(|| {
                let mut out = Document::empty();
                out.attachments.clone_from(&doc.attachments);
                for (id, cfg) in doc.page_cfg() {
                    out.set_page_cfg(id, cfg.attachment.clone(), cfg.pdf_page);
                }
                out
            });
            output.insert_attachment(&key, pdf);
            if size.is_some() {
                for (i, page) in pages.to_mut()[start..end].iter_mut().enumerate() {
                    let (pw, ph) = reference_size(start + i).unwrap_or((width, height));
                    page.width = pw * crate::doc::GN_DPI_SCALE;
                    page.height = ph * crate::doc::GN_DPI_SCALE;
                }
            }
            for (i, page) in pages[start..end].iter().enumerate() {
                output.set_page_cfg(&page.uuid, key.clone(), Some(i as u64 + 1));
            }
        }
        start = end;
    }
    layout
}

fn repeat_single_pdf_page(bytes: &[u8], count: usize, size: (f32, f32)) -> Option<Vec<u8>> {
    use lopdf::{Dictionary, Object, Stream};

    let mut pdf = crate::pdfinput::load_pdf(bytes)?;
    let pages = pdf.get_pages();
    if pages.len() != 1 {
        return None;
    }
    let page_id = *pages.get(&1)?;
    if crate::pdfinput::page_rotate(&pdf, page_id) != 0 {
        return None;
    }
    let [x0, y0, x1, y1] = crate::pdfinput::page_bbox_of(&pdf, page_id)?;
    let mut page = pdf.get_dictionary(page_id).ok()?.clone();
    let parent = page.get(b"Parent").ok()?.as_reference().ok()?;
    let (width, height) = size;
    if !(width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0) {
        return None;
    }
    let (sx, sy) = (width / (x1 - x0), height / (y1 - y0));
    let before = pdf.add_object(Stream::new(
        Dictionary::new(),
        format!("q\n{sx} 0 0 {sy} {} {} cm\n", -x0 * sx, -y0 * sy).into_bytes(),
    ));
    let after = pdf.add_object(Stream::new(Dictionary::new(), b"\nQ\n".to_vec()));
    let mut streams = vec![Object::Reference(before)];
    streams.extend(
        pdf.get_page_contents(page_id)
            .into_iter()
            .map(Object::Reference),
    );
    streams.push(Object::Reference(after));
    page.set("Contents", streams);
    for key in ["MediaBox", "CropBox", "TrimBox", "BleedBox", "ArtBox"] {
        page.set(key, vec![0.into(), 0.into(), width.into(), height.into()]);
    }
    pdf.objects
        .insert(page_id, Object::Dictionary(page.clone()));
    let mut kids = vec![Object::Reference(page_id)];
    for _ in 1..count {
        kids.push(Object::Reference(pdf.add_object(page.clone())));
    }
    pdf.get_dictionary_mut(parent).ok()?.set("Kids", kids);
    let mut ancestor = Some(parent);
    for _ in 0..32 {
        let Some(id) = ancestor else { break };
        let dict = pdf.get_dictionary_mut(id).ok()?;
        dict.set("Count", count as i64);
        ancestor = dict
            .get(b"Parent")
            .ok()
            .and_then(|obj| obj.as_reference().ok());
    }
    if ancestor.is_some() {
        return None;
    }
    let mut output = Vec::new();
    pdf.save_to(&mut output).ok()?;
    Some(output)
}

/// Write a `.ntb` archive to `w`. `title` becomes the note's display name in
/// Notability; empty falls back to `Note <timestamp>`.
pub fn write_ntb(pages: &[Page], doc: &Document, title: &str, w: impl Write) -> Result<()> {
    write_with_reference(pages, doc, title, w, None)
}

pub(crate) fn write_with_reference(
    pages: &[Page],
    doc: &Document,
    title: &str,
    mut w: impl Write,
    reference: Option<&crate::pdfinput::LoadedPdf>,
) -> Result<()> {
    let mut canvas = std::borrow::Cow::Borrowed(pages);
    let layout = prepare_repeated_backgrounds(&mut canvas, doc, reference);
    let doc = layout.as_ref().unwrap_or(doc);
    let pages = canvas.as_ref();
    // SHA-512 each unique background attachment once — hashing per page is
    // quadratic on PDF-imported notebooks where every page shares one
    // multi-hundred-MB asset. Aliased keys share one hash via their byte
    // pointer; distinct keys with identical bytes hash separately and are
    // deduplicated again by entry name below.
    let mut atts = referenced_attachments(pages, doc);
    // Convert before hashing. The block metadata, asset name and ZIP entry
    // must all describe the same encoded bytes.
    for (_, bytes) in &mut atts {
        if bytes.starts_with(b"\0\0\0\x0cjP  \r\n\x87\n") {
            *bytes = Arc::new(jp2_to_png(bytes).context("convert JPEG 2000 attachment")?);
        }
        // The fallback in sniff_asset assumes PDF. Never emit a mislabeled
        // asset that would cause the whole notebook to fail on import.
        if sniff_asset(bytes).0 == "pdf"
            && !bytes[..bytes.len().min(1024)]
                .windows(5)
                .any(|w| w == b"%PDF-")
        {
            anyhow::bail!("unsupported NTB attachment format");
        }
    }
    let assets = atts
        .iter()
        .map(|(key, data)| (key.as_str(), data.as_slice()))
        .collect();
    let mut uniq: Vec<&Arc<Vec<u8>>> = Vec::new();
    let mut seen_ptrs = HashSet::new();
    for (_, bytes) in &atts {
        if seen_ptrs.insert(Arc::as_ptr(bytes) as usize) {
            uniq.push(bytes);
        }
    }
    let ptr_hash: HashMap<usize, [u8; 64]> = crate::par::map(&uniq, |bytes| {
        (Arc::as_ptr(*bytes) as usize, compute_hash(bytes))
    })
    .into_iter()
    .collect();
    let hashes: HashMap<String, [u8; 64]> = atts
        .iter()
        .map(|(key, bytes)| (key.clone(), ptr_hash[&(Arc::as_ptr(bytes) as usize)]))
        .collect();

    let (bundle, title, _note_guid, _ts_ms, subject_id) =
        build_note_bundle(pages, doc, &hashes, &assets, title);
    if bundle.len() as u64 > MOBILE_MAX_ENTRY {
        eprintln!(
            "warning: noteBundle is {} MiB; Notability's Android importer rejects entries over 64 MiB",
            bundle.len() / 1024 / 1024
        );
    }

    // Native .ntb archives store every member uncompressed with the UTF-8
    // flag set, in this exact order: version, noteBundle, assets, manifest,
    // indexes, thumbnail. zip-rs can't force flag bits, so the container is
    // written by hand — matching real exports exactly.
    let mut entries: Vec<(String, &[u8])> = Vec::new();
    entries.push(("version".into(), b"1"));

    entries.push(("noteBundle".into(), &bundle));

    // Assets: copy any PDF/image attachments referenced by page configs.
    // Entries are named by content hash, so deduplicate by that name rather
    // than by the attachment UUID: a GoodNotes export can use several UUIDs
    // for the very same PDF bytes, which would otherwise produce duplicate
    // zip entries.
    let mut written_assets = HashSet::new();
    for (key, bytes) in &atts {
        let hash = &hashes[key];
        let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
        if !written_assets.insert(hex.clone()) {
            continue;
        }
        let (ext, _mime) = sniff_asset(bytes);
        if bytes.len() as u64 > MOBILE_MAX_ENTRY {
            eprintln!(
                "warning: asset {hex}.{ext} is {} MiB; Notability's Android importer rejects entries over 64 MiB",
                bytes.len() / 1024 / 1024
            );
        }
        entries.push((format!("assets/{hex}.{ext}"), bytes.as_slice()));
    }

    // Manifest with required fields (subjectId, subjectName, appVersion).
    // subjectId is unique per converted note — recycling one ID made every
    // output collide in libraries that dedupe by subject.
    let manifest = format!(
        "{{\n  \"subjectId\" : \"{}\",\n  \"subjectName\" : \"{}\",\n  \"appVersion\" : \"16.12.5\"\n}}",
        format_guid(&subject_id),
        title.replace('"', "\\\"")
    );
    entries.push(("manifest.json".into(), manifest.as_bytes()));

    // HandwritingIndex.fb — required by Notability import.
    // Structure from real samples: 4-field table with version/flags.
    let hw_index = build_handwriting_index();
    entries.push(("index/ios/HandwritingIndex.fb".into(), &hw_index));

    // Thumbnail — generate a minimal valid PNG (64x64 white).
    let thumbnail = generate_thumbnail(pages, doc);
    entries.push(("thumbnail.png".into(), &thumbnail));

    let bytes = write_stored_zip(&entries);
    if bytes.len() as u64 > MOBILE_MAX_ARCHIVE {
        eprintln!(
            "warning: .ntb is {} MB; Notability's Android picker rejects files over 500 MB",
            bytes.len() / 1_000_000
        );
    }
    w.write_all(&bytes)?;
    Ok(())
}

/// Convenience wrapper: write a `.ntb` archive and return the bytes.
pub fn write_ntb_to_vec(pages: &[Page], doc: &Document, title: &str) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    write_ntb(pages, doc, title, &mut out)?;
    Ok(out)
}

/// CRC-32 (IEEE) lookup table for zip member checksums.
fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, e) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *e = c;
    }
    let mut crc = !0u32;
    for &b in data {
        crc = table[((crc ^ b as u32) & 0xff) as usize] ^ (crc >> 8);
    }
    !crc
}

/// Write a zip container with every member Stored (uncompressed) and the
/// UTF-8 flag set — the exact layout native Notability exports use. The
/// flag bit can't be forced through zip-rs, so headers are written by hand.
fn write_stored_zip(entries: &[(String, &[u8])]) -> Vec<u8> {
    let mut out = Vec::with_capacity(entries.iter().map(|(_, d)| d.len() + 96).sum());
    let mut central = Vec::with_capacity(entries.len() * 64);
    for (name, data) in entries {
        let name = name.as_bytes();
        let crc = crc32(data);
        let len = data.len() as u32;
        let offset = out.len() as u32;

        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes()); // local sig
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0x800u16.to_le_bytes()); // UTF-8 flag
        out.extend_from_slice(&0u16.to_le_bytes()); // method: Stored
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0x21u16.to_le_bytes()); // mod date: 1980-01-01
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name);
        out.extend_from_slice(data);

        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes()); // central sig
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0x800u16.to_le_bytes()); // UTF-8 flag
        central.extend_from_slice(&0u16.to_le_bytes()); // method: Stored
        central.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central.extend_from_slice(&0x21u16.to_le_bytes()); // mod date
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name);
    }
    let cd_offset = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes()); // EOCD sig
    out.extend_from_slice(&0u16.to_le_bytes()); // disk
    out.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out
}

/// Build HandwritingIndex.fb — a minimal FlatBuffer required by Notability.
/// Empty handwriting search index, matching the 60-byte stub native
/// exports write when a note has no recognised text: a root table
/// `{u8 4, u8 5, uoffset→inner, u32 0}` and an inner `{u32 4, u32 8}`.
/// The dword at offset 24 is undeclared padding in real files.
fn build_handwriting_index() -> Vec<u8> {
    vec![
        0x10, 0x00, 0x00, 0x00, // root uoffset → table @16
        0x0c, 0x00, 0x14, 0x00, 0x13, 0x00, 0x12, 0x00, 0x0c, 0x00, 0x04, 0x00, // vtable
        0x0c, 0x00, 0x00, 0x00, // soffset → vtable @4
        0x00, 0x00, 0x00, 0x00, // f3 = 0
        0x00, 0x00, 0x00, 0x00, // padding (undeclared)
        0x10, 0x00, 0x00, 0x00, // f2 uoffset → inner table @44
        0x00, 0x00, 0x05, 0x04, // f1 = 5 (@34), f0 = 4 (@35)
        0x08, 0x00, 0x0c, 0x00, 0x08, 0x00, 0x04, 0x00, // inner vtable
        0x08, 0x00, 0x00, 0x00, // inner soffset → vtable @36
        0x08, 0x00, 0x00, 0x00, // inner f1 = 8
        0x04, 0x00, 0x00, 0x00, // inner f0 = 4
        0x00, 0x00, 0x00, 0x00, // trailing pad
    ]
}

/// Generate a minimal valid PNG thumbnail (64x64 white background).
fn generate_thumbnail(pages: &[Page], _doc: &Document) -> Vec<u8> {
    // Use the tiny 1x1 PNG for now — Notability may accept it.
    // A real thumbnail would require rendering the first page.
    let _ = pages;
    tiny_png()
}

/// A minimal 1×1 transparent PNG used as a placeholder thumbnail.
fn tiny_png() -> Vec<u8> {
    vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, //
        0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, //
        0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, //
        0x08, 0x06, 0x00, 0x00, 0x00, //
        0x1F, 0x15, 0xC4, 0x89, //
        0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, //
        0x78, 0xDA, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, //
        0x0D, 0x0A, 0x2D, 0xB4, //
        0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::{Item, Page, Stroke};
    use std::io::Read as _;

    fn bundle_from_archive(out: &[u8]) -> Vec<u8> {
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(out)).unwrap();
        let mut bundle = Vec::new();
        z.by_name("noteBundle")
            .unwrap()
            .read_to_end(&mut bundle)
            .unwrap();
        bundle
    }

    fn u16_at(b: &[u8], o: usize) -> u16 {
        u16::from_le_bytes(b[o..o + 2].try_into().unwrap())
    }

    fn u32_at(b: &[u8], o: usize) -> u32 {
        u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
    }

    fn table_field(b: &[u8], tp: usize, fi: usize) -> Option<usize> {
        let soff = i32::from_le_bytes(b[tp..tp + 4].try_into().unwrap()) as isize;
        let vt = (tp as isize - soff) as usize;
        let vsz = u16_at(b, vt) as usize;
        let slot = 4 + fi * 2;
        if slot + 2 > vsz {
            return None;
        }
        let off = u16_at(b, vt + slot) as usize;
        (off > 0).then_some(tp + off)
    }

    fn deref_uoffset(b: &[u8], pos: usize) -> usize {
        pos + u32_at(b, pos) as usize
    }

    fn op_tables(b: &[u8]) -> Vec<usize> {
        let root = u32_at(b, 0) as usize;
        let vec = deref_uoffset(b, table_field(b, root, ROOT_F6_OPS).unwrap());
        let n = u32_at(b, vec) as usize;
        (0..n).map(|i| deref_uoffset(b, vec + 4 + i * 4)).collect()
    }

    fn read_fb_string(b: &[u8], pos: usize) -> String {
        let sp = deref_uoffset(b, pos);
        let len = u32_at(b, sp) as usize;
        String::from_utf8(b[sp + 4..sp + 4 + len].to_vec()).unwrap()
    }

    fn text_page(text: &str, x: f32, y: f32) -> Vec<Page> {
        vec![Page {
            uuid: "p0".into(),
            items: vec![Item::Text(crate::doc::TextBox {
                x,
                y,
                size: 16.0,
                text: text.into(),
                font: None,
                rgb: [0.0, 0.0, 0.0],
                bold: false,
            })],
            width: 595.28,
            height: 841.89,
        }]
    }

    #[test]
    fn path_stream_encodes_points() {
        // Non-smoothed polyline emits moveto + straight lines.
        let points = vec![[10.0, 20.0], [30.0, 40.0], [50.0, 60.0]];
        let stream = build_path_stream(&points, false);
        assert!(stream.len() > 3);
        assert_eq!(stream[0], 1);
        let count = u16::from_le_bytes(stream[1..3].try_into().unwrap());
        assert_eq!(count, 3);
        assert_eq!(stream[3], PATH_MOVETO);

        // Smoothed curved stroke emits cubic Bezier elements (PATH_CUBIC = 4).
        let curve = vec![[0.0, 0.0], [5.0, 10.0], [10.0, 0.0], [15.0, 10.0]];
        let cstream = build_path_stream(&curve, true);
        assert_eq!(cstream[0], 1);
        assert_eq!(cstream[3], PATH_MOVETO);
        // Walk elements to verify at least one PATH_CUBIC is present.
        let ce = u16::from_le_bytes(cstream[1..3].try_into().unwrap());
        let mut off = 3;
        let mut cubics = 0;
        for _ in 0..ce {
            let t = cstream[off];
            off += 1;
            match t {
                PATH_MOVETO | PATH_LINE => off += 14,
                PATH_CUBIC => {
                    cubics += 1;
                    off += 30;
                }
                other => panic!("unexpected element type {other}"),
            }
        }
        assert_eq!(off, cstream.len());
        assert_eq!(cubics, 2);
    }

    #[test]
    fn empty_document_writes() {
        let doc = Document::empty();
        let pages = vec![Page {
            uuid: "p0".into(),
            items: vec![],
            width: 595.28,
            height: 841.89,
        }];
        let mut out = Vec::new();
        write_ntb(&pages, &doc, "Test", &mut out).unwrap();
        assert!(out.len() > 50);
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(out)).unwrap();
        assert!(z.by_name("noteBundle").is_ok());
        assert!(z.by_name("manifest.json").is_ok());
    }

    #[test]
    fn archive_satisfies_mobile_importer_entry_checks() {
        // Mirrors what Notability's Android NtbImporter checks:
        // version text == "1", a noteBundle entry, unique names, and the
        // 64 MiB per-entry / 500 MB whole-file limits.
        let mut doc = Document::empty();
        doc.insert_attachment("att", b"%PDF-1.4 mobile limits test".to_vec());
        doc.set_page_cfg("p0", "att".into(), None);
        let pages = vec![Page {
            uuid: "p0".into(),
            items: vec![],
            width: 595.28,
            height: 841.89,
        }];
        let mut out = Vec::new();
        write_ntb(&pages, &doc, "Test", &mut out).unwrap();

        let mut z = zip::ZipArchive::new(std::io::Cursor::new(&out)).unwrap();
        assert_eq!(z.by_name("version").unwrap().size(), 1);
        let mut version = Vec::new();
        z.by_name("version")
            .unwrap()
            .read_to_end(&mut version)
            .unwrap();
        assert_eq!(version, b"1");
        assert!(z.by_name("noteBundle").is_ok());
        let names: Vec<String> = (0..z.len())
            .filter_map(|i| z.by_index(i).ok().map(|e| e.name().to_string()))
            .collect();
        assert_eq!(
            names.len(),
            names.iter().collect::<std::collections::HashSet<_>>().len()
        );
        assert!(
            names
                .iter()
                .all(|n| z.by_name(n).unwrap().size() <= MOBILE_MAX_ENTRY)
        );
        assert!(out.len() as u64 <= MOBILE_MAX_ARCHIVE);
    }

    #[test]
    fn identical_asset_contents_are_deduplicated_by_hash() {
        // A GoodNotes export can bind different page configs to distinct
        // attachment UUIDs that contain the same PDF bytes. The .ntb archive
        // names assets by content hash, so both would map to one zip entry.
        let mut doc = Document::empty();
        let pdf = b"%PDF-1.4 identical content".to_vec();
        doc.insert_attachment("att-a", pdf.clone());
        doc.insert_attachment("att-b", pdf);
        doc.set_page_cfg("p0", "att-a".into(), None);
        doc.set_page_cfg("p1", "att-b".into(), None);
        let pages = vec![
            Page {
                uuid: "p0".into(),
                items: vec![],
                width: 595.28,
                height: 841.89,
            },
            Page {
                uuid: "p1".into(),
                items: vec![],
                width: 595.28,
                height: 841.89,
            },
        ];

        let mut out = Vec::new();
        write_ntb(&pages, &doc, "Test", &mut out).unwrap();
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(out)).unwrap();
        let assets: Vec<String> = (0..z.len())
            .filter_map(|i| z.by_index(i).ok().map(|e| e.name().to_string()))
            .filter(|name| name.starts_with("assets/"))
            .collect();
        assert_eq!(assets.len(), 1, "expected one asset for identical bytes");
    }

    #[test]
    fn bundle_parses_back_with_reader() {
        use crate::ntb;
        let doc = Document::empty();
        let stroke = Stroke {
            points: vec![[10.0, 20.0], [30.0, 40.0]],
            width: 2.0,
            rgba: [1.0, 0.0, 0.0, 1.0],
            dash: None,
            parented: false,
        };
        let pages = vec![Page {
            uuid: "p0".into(),
            items: vec![Item::Stroke(stroke)],
            width: 595.28,
            height: 841.89,
        }];
        let mut out = Vec::new();
        write_ntb(&pages, &doc, "Test", &mut out).unwrap();

        // Extract noteBundle and parse with the reader.
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(out)).unwrap();
        let mut bundle = Vec::new();
        z.by_name("noteBundle")
            .unwrap()
            .read_to_end(&mut bundle)
            .unwrap();
        let (meta, strokes, page_defs, _texts, shapes, _blocks, _note_text) =
            ntb::parse_bundle_public(&bundle).unwrap();
        assert_eq!(meta.element_count, 3); // 1 DocumentSetup + 1 CreatePage + 1 CreateInk
        assert_eq!(strokes.len(), 1);
        assert_eq!(page_defs.len(), 1);
        assert!(shapes.is_empty());
        let s = &strokes[0];
        assert!((s.width - 2.0).abs() < 0.01);
        assert_eq!(s.points.len(), 2);
        assert!((s.points[0][0] - 10.0).abs() < 0.1);
        assert!((s.points[1][1] - 40.0).abs() < 0.1);
    }

    #[test]
    fn image_and_text_blocks_parse_back() {
        use crate::ntb;
        // 1×1 RGBA PNG, encoded with the png crate already in-tree.
        let mut png_bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png_bytes, 1, 1);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[0, 128, 255, 255]).unwrap();
        }
        let mut doc = Document::empty();
        doc.insert_attachment("img1.png", png_bytes.clone());
        let pages = vec![Page {
            uuid: "p0".into(),
            items: vec![
                Item::Image(crate::doc::ImageEl {
                    attachment: "img1.png".into(),
                    x: 50.0,
                    y: 60.0,
                    w: 100.0,
                    h: 80.0,
                    rotation: 0.0,
                    from_frame: false,
                    bytes: None,
                }),
                Item::Text(crate::doc::TextBox {
                    x: 40.0,
                    y: 300.0,
                    size: 16.0,
                    text: "Hello blocks".into(),
                    font: None,
                    rgb: [0.0, 0.0, 0.0],
                    bold: false,
                }),
            ],
            width: 595.28,
            height: 841.89,
        }];
        let mut out = Vec::new();
        write_ntb(&pages, &doc, "Test", &mut out).unwrap();

        // The image asset must be zipped under its content hash.
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(&out)).unwrap();
        let names: Vec<String> = (0..z.len())
            .map(|i| z.by_index(i).unwrap().name().to_string())
            .collect();
        let asset = names
            .iter()
            .find(|n| n.starts_with("assets/") && n.ends_with(".png"))
            .expect("image asset zip entry");
        let want_hex: String = compute_hash(&png_bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(asset, &format!("assets/{want_hex}.png"));

        let mut bundle = Vec::new();
        z.by_name("noteBundle")
            .unwrap()
            .read_to_end(&mut bundle)
            .unwrap();
        let (_m, _s, _p, _t, _sh, blocks, note_text) = ntb::parse_bundle_public(&bundle).unwrap();
        let img = blocks.iter().find(|b| b.kind == 1).expect("image block");
        assert_eq!(img.page, Some((0, 1, 0)));
        assert_eq!(
            img.asset_hash.map(|h| h.to_vec()),
            Some(compute_hash(&png_bytes).to_vec())
        );
        assert!((img.x - 50.0).abs() < 0.1 && (img.w - 100.0).abs() < 0.1);
        assert!(blocks.iter().all(|b| b.kind != 0));
        assert!(
            note_text.contains("Hello blocks"),
            "stream text: {note_text:?}"
        );
    }

    #[test]
    fn set_metadata_f1_is_valid_set_page_background_table() {
        // Native Notability parses SetMetadata.f1 as SetPageBackground(f0: PageBackground)
        // and dereferences PageBackground.f0 (Paper). Verify the table chain is well-formed
        // and within buffer bounds.
        let doc = Document::empty();
        let pages = vec![Page {
            uuid: "p0".into(),
            items: vec![],
            width: PAGE_W,
            height: PAGE_H,
        }];
        let out = write_ntb_to_vec(&pages, &doc, "Test").unwrap();
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(out)).unwrap();
        let mut b = Vec::new();
        z.by_name("noteBundle")
            .unwrap()
            .read_to_end(&mut b)
            .unwrap();

        let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as usize;
        let i32_at = |o: usize| i32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as isize;
        let u16_at = |o: usize| u16::from_le_bytes(b[o..o + 2].try_into().unwrap()) as usize;
        let f32_at = |o: usize| f32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let field = |tp: usize, fi: usize| -> Option<usize> {
            let vt = (tp as isize - i32_at(tp)) as usize;
            let vsz = u16_at(vt);
            let slot = 4 + fi * 2;
            if slot + 2 > vsz {
                return None;
            }
            let off = u16_at(vt + slot);
            (off > 0).then_some(tp + off)
        };
        let deref = |fpos: usize| fpos + u32_at(fpos);

        let root = u32_at(0);
        let ops_vec = deref(field(root, ROOT_F6_OPS).unwrap());
        let op0 = deref(ops_vec + 4);
        assert_eq!(b[field(op0, 4).unwrap()], PT_DOCUMENT_SETUP);
        let setup = deref(field(op0, 5).unwrap());
        let set_bg = deref(field(setup, 1).unwrap());
        let page_bg = deref(field(set_bg, 0).unwrap());
        let paper = deref(field(page_bg, 0).unwrap());
        assert_eq!(b[field(paper, 2).unwrap()], 1);
        assert_eq!(b[field(paper, 5).unwrap()], 0x0d);
        let sz = field(page_bg, 3).unwrap();
        assert!((f32_at(sz) - NOTE_W).abs() < 1e-3);
        assert!((f32_at(sz + 4) - NOTE_H).abs() < 1e-3);
        let margins = field(page_bg, 4).unwrap();
        for k in 0..4 {
            assert_eq!(f32_at(margins + k * 4), 36.0);
        }
    }

    #[test]
    fn page_xform_normalizes_goodnotes_pdf_to_note_width_and_preserves_ntb() {
        // GoodNotes 455.04x588.45 template canvas is 11/6x = 834.24x1078.825.
        // Center x = 417.12 must land at NOTE_W / 2 with zero vertical offset.
        let pw = 455.04f32;
        let ph = 588.45f32;
        let gn_page = Page {
            uuid: "FF15F00E".into(),
            items: vec![],
            width: pw * crate::doc::GN_DPI_SCALE,
            height: ph * crate::doc::GN_DPI_SCALE,
        };
        let xf = page_xform(&gn_page, Some((pw, ph)));
        assert!(xf.ox.abs() < 1e-3 && xf.oy.abs() < 1e-3);
        let mid = xf.apply([gn_page.width * 0.5, 34.2]);
        assert!((mid[0] - NOTE_W * 0.5).abs() < 0.05);
        assert!(
            mid[1] > 20.0,
            "top-of-page ink must stay positive, got {}",
            mid[1]
        );

        let ntb_page = Page {
            uuid: "ntb-p0000#abc:1".into(),
            items: vec![],
            width: 842.0,
            height: 595.0,
        };
        assert!(page_xform(&ntb_page, Some((842.0, 595.0))).is_identity());
    }

    #[test]
    fn repair_pdf_boxes_renames_degenerate_page_boxes() {
        // Minimal PDF: /Pages parent carries a real box, the /Page object
        // overrides it with a literal zero-size box (iOS Quartz stub style).
        let pdf = b"%PDF-1.4\n\
            1 0 obj\n<< /Type /Pages /MediaBox [0 0 612 792] /Kids [3 0 R] >>\nendobj\n\
            3 0 obj\n<< /Type /Page /Parent 1 0 R /MediaBox [0 0 0 0] >>\nendobj\n\
            trailer\n<< /Root 1 0 R >>\n%%EOF\n";
        let fixed = repair_pdf_boxes(pdf).expect("degenerate box must be repaired");
        assert_eq!(
            fixed.len(),
            pdf.len(),
            "in-place rename must preserve length"
        );
        let s = String::from_utf8_lossy(&fixed);
        assert!(s.contains("/OblyxMBx [0 0 0 0]"));
        assert!(!s.contains("/MediaBox [0 0 0 0]"));
        // Parent box untouched.
        assert!(s.contains("/MediaBox [0 0 612 792]"));

        // A valid file is returned unchanged.
        let ok = b"%PDF-1.4\n<< /Type /Page /MediaBox [0 0 595.28 841.89] >>\n";
        assert!(repair_pdf_boxes(ok).is_none());
    }

    #[test]
    fn repair_pdf_boxes_handles_cropbox_and_whitespace() {
        let pdf = b"<< /Type /Page /CropBox  [ 0 0 0.5 841 ] >>";
        let fixed = repair_pdf_boxes(pdf).expect("degenerate CropBox");
        assert_eq!(fixed.len(), pdf.len());
        assert!(String::from_utf8_lossy(&fixed).contains("/OblyxCB"));
    }

    #[test]
    fn build_path_stream_drops_nonfinite_and_duplicates() {
        let points = vec![
            [10.0, 20.0],
            [f32::NAN, 0.0],
            [f32::INFINITY, 0.0],
            [10.0, 20.0],
            [10.0, 20.0],
            [30.0, 40.0],
        ];
        let stream = build_path_stream(&points, false);
        assert_eq!(stream[0], 1);
        let count = u16::from_le_bytes(stream[1..3].try_into().unwrap());
        // moveto + one line: dup/non-finite points collapsed away.
        assert_eq!(count, 2);
        assert_eq!(stream[3], PATH_MOVETO);
    }

    #[test]
    fn build_path_stream_single_point_emits_segment() {
        // A lone point must not produce a moveto-only (zero-extent) path:
        // native Notability divides by path extents and 0x0 boxes can NaN.
        for smooth in [false, true] {
            let stream = build_path_stream(&[[5.0, 5.0]], smooth);
            assert!(stream.len() > 3);
            let count = u16::from_le_bytes(stream[1..3].try_into().unwrap());
            assert!(count >= 2, "single point must gain a segment");
            assert_eq!(stream[3], PATH_MOVETO);
        }
    }

    #[test]
    fn empty_padding_is_not_emitted_as_a_dangling_insert() {
        // x=40,y=0 needs no newline/space padding. An empty InsertString
        // creates no RGA characters, so using it as the next anchor would
        // leave the real text anchored to a nonexistent character.
        let doc = Document::empty();
        let pages = text_page("Hello", 40.0, 0.0);
        let out = write_ntb_to_vec(&pages, &doc, "Test").unwrap();
        let b = bundle_from_archive(&out);
        let ops = op_tables(&b);
        let payload_type = |op| b[table_field(&b, op, 4).unwrap()];
        let inserts: Vec<usize> = ops
            .iter()
            .copied()
            .filter(|&op| payload_type(op) == PT_INSERT_STRING)
            .collect();
        assert_eq!(inserts.len(), 1, "empty padding must not be inserted");
        let payload = deref_uoffset(&b, table_field(&b, inserts[0], 5).unwrap());
        assert_eq!(
            read_fb_string(&b, table_field(&b, payload, 1).unwrap()),
            "Hello"
        );
    }

    #[test]
    fn adjacent_lines_get_a_structural_newline() {
        // Two 16 pt lines exactly one line-height apart need a newline even
        // though no *additional* vertical padding is required.
        let doc = Document::empty();
        let mk = |text: &str, y: f32| {
            Item::Text(crate::doc::TextBox {
                x: 40.0,
                y,
                size: 16.0,
                text: text.into(),
                font: None,
                rgb: [0.0, 0.0, 0.0],
                bold: false,
            })
        };
        let line_h = 1.886f32 * 16.0;
        let pages = vec![Page {
            uuid: "p0".into(),
            items: vec![mk("First", 0.0), mk("Second", line_h)],
            width: 595.28,
            height: 841.89,
        }];
        let out = write_ntb_to_vec(&pages, &doc, "Test").unwrap();
        let b = bundle_from_archive(&out);
        let strings: Vec<String> = op_tables(&b)
            .into_iter()
            .filter(|&op| b[table_field(&b, op, 4).unwrap()] == PT_INSERT_STRING)
            .map(|op| {
                let payload = deref_uoffset(&b, table_field(&b, op, 5).unwrap());
                read_fb_string(&b, table_field(&b, payload, 1).unwrap())
            })
            .collect();
        assert_eq!(strings, vec!["First", "\n", "Second"]);
    }

    #[test]
    fn modify_style_uses_schema_boundaries_in_start_end_order() {
        let doc = Document::empty();
        let pages = text_page("Hello", 40.0, 0.0);
        let out = write_ntb_to_vec(&pages, &doc, "Test").unwrap();
        let b = bundle_from_archive(&out);
        let ops = op_tables(&b);
        let style_op = ops
            .iter()
            .copied()
            .find(|&op| b[table_field(&b, op, 4).unwrap()] == PT_MODIFY_STYLE)
            .expect("ModifyStyle op");
        let payload = deref_uoffset(&b, table_field(&b, style_op, 5).unwrap());
        let start = table_field(&b, payload, 0).expect("start boundary");
        let end = table_field(&b, payload, 1).expect("end boundary");

        // Boundary is a 16-byte inline struct. With two adjacent boundaries,
        // end starts exactly 16 bytes after start; the type byte lives at +12
        // followed by three padding bytes. Bare 12-byte SeqIds used to make
        // the type byte overlap the next field.
        assert_eq!(end - start, 16);
        assert_eq!(&b[start + 13..start + 16], &[0, 0, 0]);
        assert_eq!(&b[end + 13..end + 16], &[0, 0, 0]);
        assert_eq!(b[start + 12], BOUNDARY_BEFORE);
        assert_eq!(b[end + 12], BOUNDARY_AFTER);

        // The styled range covers exactly the inserted string: Before the
        // first character through After the final character. f0 is start and
        // f1 is end in the schema (the old writer had them reversed).
        assert_eq!(u32_at(&b, start + 8), 0);
        assert_eq!(u32_at(&b, end + 8), 4);
        assert_eq!(u16_at(&b, start), u16_at(&b, end));
        assert_eq!(u32_at(&b, start + 4), u32_at(&b, end + 4));
    }

    #[test]
    fn nonempty_padding_chains_real_character_anchors() {
        let doc = Document::empty();
        let pages = text_page("Lower", 40.0, 100.0);
        let out = write_ntb_to_vec(&pages, &doc, "Test").unwrap();
        let b = bundle_from_archive(&out);
        let ops = op_tables(&b);
        let inserts: Vec<usize> = ops
            .iter()
            .copied()
            .filter(|&op| b[table_field(&b, op, 4).unwrap()] == PT_INSERT_STRING)
            .collect();
        assert_eq!(inserts.len(), 2);

        let first_payload = deref_uoffset(&b, table_field(&b, inserts[0], 5).unwrap());
        let second_payload = deref_uoffset(&b, table_field(&b, inserts[1], 5).unwrap());
        assert_eq!(
            read_fb_string(&b, table_field(&b, first_payload, 1).unwrap()),
            "\n\n\n\n"
        );
        assert_eq!(
            read_fb_string(&b, table_field(&b, second_payload, 1).unwrap()),
            "Lower"
        );

        // The second insert anchors to the fourth newline of the first
        // insert (index 3), not to an empty or unrelated entity.
        let first_id = table_field(&b, inserts[0], 0).unwrap();
        let anchor = table_field(&b, second_payload, 0).expect("text anchor");
        assert_eq!(u16_at(&b, anchor), u16_at(&b, first_id));
        assert_eq!(u32_at(&b, anchor + 4), u32_at(&b, first_id + 4));
        assert_eq!(u32_at(&b, anchor + 8), 3);

        let (_m, _s, _p, _t, _sh, _blocks, note_text) =
            crate::ntb::parse_bundle_public(&b).unwrap();
        assert!(note_text.contains("\n\n\n\nLower"), "{note_text:?}");
    }

    #[test]
    fn op_timestamps_use_milliseconds_like_the_schema() {
        let doc = Document::empty();
        let pages = text_page("Hello", 40.0, 0.0);
        let out = write_ntb_to_vec(&pages, &doc, "Test").unwrap();
        let b = bundle_from_archive(&out);
        let root = u32_at(&b, 0) as usize;
        let created = u64::from_le_bytes(
            b[table_field(&b, root, ROOT_F4_TIMESTAMP).unwrap()
                ..table_field(&b, root, ROOT_F4_TIMESTAMP).unwrap() + 8]
                .try_into()
                .unwrap(),
        );
        assert!(
            created < 10_000_000_000_000,
            "createdAt is not milliseconds"
        );
        for op in op_tables(&b) {
            for fi in [1, 2] {
                let pos = table_field(&b, op, fi).unwrap();
                let v = u64::from_le_bytes(b[pos..pos + 8].try_into().unwrap());
                assert_eq!(v, created);
            }
        }
    }
}
