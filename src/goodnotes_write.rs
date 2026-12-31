//! `.goodnotes` writer.
//!
//! Serialises the portable [`Page`]/[`Item`] IR back into a GoodNotes zip
//! archive: schema, page/attachment/event indexes, per-page record streams
//! and raw attachment bytes. Strokes are encoded via TPL → `bv41` LZ4 →
//! kind-7 content records; images via kind-1 placements; shapes and text via
//! kind-21 serialized-shape records. UUIDs and clocks are regenerated
//! (the IR does not carry the originals), so output is semantically
//! equivalent but not byte-identical to the source.
//!
//! The writer targets schema 24 and the container layout/record lifecycle of
//! known iOS-importable GoodNotes notebooks.

use std::collections::{HashMap, HashSet};
use std::io::Write;

use anyhow::{Context, Result, bail};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use crate::bv4::compress_bv4;
use crate::doc::{Document, GN_DPI_SCALE, Item, Page, ShapeKind, Stroke, TextBox};
use crate::pbw::*;
use crate::tpl;

/// Document id observed in the schema-24 reference archive.
const DOC_ID: u64 = 5_891_318_924_945_854_415;
const SCHEMA_VERSION: u64 = 24;
const WRAPPER_14: u64 = 5381;
const EVENT_CLOCK_SEQ: u64 = 1;
const NOTE_CLOCK_SEQ: u64 = 2;
const ZINDEX_BATCH: u64 = 256_655_486;
/// Deterministic epoch-milliseconds base used in event metadata. wasm has no
/// wall clock, and GoodNotes only requires monotonic plausible timestamps.
const EVENT_TIME_MS: u64 = 1_795_591_581_452;
const THUMBNAIL_WIDTH: f32 = 298.0;

/// Deterministic UUID + clock generator so writes are reproducible.
struct IdGen {
    uuid_counter: u64,
    clock_counter: u64,
    actor: u64,
}

impl IdGen {
    fn new() -> Self {
        Self {
            uuid_counter: 1,
            clock_counter: 1,
            actor: 0xABCDEF01,
        }
    }

    /// Generator for content records of one page when pages are encoded in
    /// parallel: the actor (last UUID group) is namespaced by page index so
    /// page-local counters can restart at 1 without colliding with the main
    /// generator or other pages.
    fn for_page(idx: usize) -> Self {
        Self {
            uuid_counter: 1,
            clock_counter: 1,
            actor: 0xABCDEF01u64.wrapping_add(1 + idx as u64),
        }
    }

    /// Mint a 36-char uppercase hyphenated UUID from the counter.
    fn uuid(&mut self) -> String {
        let c = self.uuid_counter;
        self.uuid_counter += 1;
        format!("{c:08X}-0000-4000-8000-{:012X}", self.actor & 0xFFFF_FFFF)
    }

    fn clock_with_seq(&mut self, seq: u64) -> Vec<u8> {
        let n = self.clock_counter;
        self.clock_counter += 1;
        let actor = self
            .actor
            .wrapping_add(n.wrapping_mul(0x9E37_79B1))
            .wrapping_add(0x1000_0000);
        let mut out = Vec::new();
        write_varint_field(&mut out, 1, seq);
        write_varint_field(&mut out, 2, actor);
        out
    }

    fn event_clock(&mut self) -> Vec<u8> {
        self.clock_with_seq(EVENT_CLOCK_SEQ)
    }

    fn note_clock(&mut self) -> Vec<u8> {
        self.clock_with_seq(NOTE_CLOCK_SEQ)
    }
}

/// Encode a wrapper record: `{1: uuid, 2: clock, 8: doc_id, 9: ordinal, 14: 5381, 16: 24}`.
fn wrapper_rec(obj_uuid: &str, clock: &[u8], ordinal: u64) -> Vec<u8> {
    let mut w = Vec::new();
    write_bytes_field(&mut w, 1, obj_uuid.as_bytes());
    write_bytes_field(&mut w, 2, clock);
    write_varint_field(&mut w, 8, DOC_ID);
    write_varint_field(&mut w, 9, ordinal);
    write_varint_field(&mut w, 14, WRAPPER_14);
    write_varint_field(&mut w, 16, SCHEMA_VERSION);
    w
}

fn notes_zindex(ordinal: u64) -> Vec<u8> {
    let mut inner = Vec::new();
    write_varint_field(&mut inner, 1, ordinal);
    write_varint_field(&mut inner, 2, ZINDEX_BATCH);
    let mut out = Vec::new();
    write_bytes_field(&mut out, 1, &inner);
    out
}

/// Colour sub-message `{1:R,2:G,3:B,4:A}` with f32-bit channels.
fn color_msg(rgba: &[f32; 4]) -> Vec<u8> {
    let mut c = Vec::new();
    write_f32_field(&mut c, 1, rgba[0].clamp(0.0, 1.0));
    write_f32_field(&mut c, 2, rgba[1].clamp(0.0, 1.0));
    write_f32_field(&mut c, 3, rgba[2].clamp(0.0, 1.0));
    write_f32_field(&mut c, 4, rgba[3].clamp(0.0, 1.0));
    c
}

/// Encode a stroke as a kind-7 content record using the schema-24 envelope.
fn stroke_content(obj_uuid: &str, stroke: &Stroke, clock: &[u8], ordinal: u64) -> Vec<u8> {
    let tpl_img = tpl::encode_stroke(&stroke.points, stroke.width, stroke.dash);
    let blob = compress_bv4(&tpl_img);
    let color = color_msg(&stroke.rgba);
    let zindex = notes_zindex(ordinal);

    let mut inner = Vec::new();
    write_bytes_field(&mut inner, 1, obj_uuid.as_bytes());
    write_bytes_field(&mut inner, 2, &blob);
    write_bytes_field(&mut inner, 4, &color);
    write_bytes_field(&mut inner, 6, b"");
    write_bytes_field(&mut inner, 7, &zindex);
    write_bytes_field(&mut inner, 9, b"");
    write_bytes_field(&mut inner, 15, clock);
    write_bytes_field(&mut inner, 20, b"");
    write_varint_field(&mut inner, 21, SCHEMA_VERSION);

    let mut rec = Vec::new();
    write_bytes_field(&mut rec, 7, &inner);
    rec
}

/// Encode an image placement as a kind-1 content record.
#[allow(clippy::too_many_arguments)]
fn image_content(
    obj_uuid: &str,
    att_uuid: &str,
    image: &crate::doc::ImageEl,
    clock: &[u8],
    ordinal: u64,
    format: u64,
) -> Vec<u8> {
    let [left, top, right, bottom] = image.bounds();
    let mut pt_xy = Vec::new();
    write_f32_field(&mut pt_xy, 1, left);
    write_f32_field(&mut pt_xy, 2, top);
    let mut frame_size = Vec::new();
    write_f32_field(&mut frame_size, 1, right - left);
    write_f32_field(&mut frame_size, 2, bottom - top);
    let mut frame = Vec::new();
    write_bytes_field(&mut frame, 1, &pt_xy);
    write_bytes_field(&mut frame, 2, &frame_size);

    let mut center = Vec::new();
    write_f32_field(&mut center, 1, (left + right) / 2.0);
    write_f32_field(&mut center, 2, (top + bottom) / 2.0);
    let mut size = Vec::new();
    write_f32_field(&mut size, 1, image.w);
    write_f32_field(&mut size, 2, image.h);
    let mut actual = Vec::new();
    write_bytes_field(&mut actual, 1, &center);
    write_bytes_field(&mut actual, 2, &size);
    write_f32_field(&mut actual, 3, image.rotation);
    let zindex = notes_zindex(ordinal);

    let mut inner = Vec::new();
    write_bytes_field(&mut inner, 1, obj_uuid.as_bytes());
    write_bytes_field(&mut inner, 2, &frame);
    write_bytes_field(&mut inner, 3, &actual);
    write_bytes_field(&mut inner, 4, att_uuid.as_bytes());
    write_bytes_field(&mut inner, 5, &zindex);
    write_varint_field(&mut inner, 6, format);
    write_bytes_field(&mut inner, 15, clock);
    write_varint_field(&mut inner, 18, SCHEMA_VERSION);

    let mut rec = Vec::new();
    write_bytes_field(&mut rec, 1, &inner);
    rec
}

/// Encode a vector shape as a kind-21 SerializedShapeNotesItem.
#[allow(clippy::too_many_arguments)]
fn shape_content(
    obj_uuid: &str,
    kind: ShapeKind,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    points: &[[f32; 2]],
    rotation: f32,
    fill: &[f32; 4],
    stroke: &[f32; 4],
    width: f32,
    dash: Option<[f32; 2]>,
    radius: f32,
    clock: &[u8],
    ordinal: u64,
) -> Vec<u8> {
    let (rx, ry, rw, rh) = match kind {
        ShapeKind::Ellipse => (x - w, y - h, w * 2.0, h * 2.0),
        _ => (x, y, w, h),
    };
    let transform = shape_transform_rotated(rx, ry, rotation);
    let sizing = fixed_width_auto_height(rw, rh);
    let zindex = notes_zindex(ordinal);

    let mut geometry = Vec::new();
    match kind {
        ShapeKind::Rect => {
            if radius.is_finite() && radius > 0.0 {
                let mut rounded = Vec::new();
                write_f32_field(&mut rounded, 1, radius);
                write_bytes_field(&mut geometry, 1, &rounded);
            } else {
                write_bytes_field(&mut geometry, 1, b"");
            }
        }
        ShapeKind::Ellipse => {
            let mut center = Vec::new();
            write_f32_field(&mut center, 1, 0.5);
            write_f32_field(&mut center, 2, 0.5);
            let mut radii = Vec::new();
            write_f32_field(&mut radii, 1, 0.5);
            write_f32_field(&mut radii, 2, 0.5);
            let mut ellipse = Vec::new();
            write_bytes_field(&mut ellipse, 1, &center);
            write_bytes_field(&mut ellipse, 2, &radii);
            write_f32_field(&mut ellipse, 3, 0.0);
            write_bytes_field(&mut geometry, 2, &ellipse);
        }
        ShapeKind::Triangle | ShapeKind::Diamond | ShapeKind::Polygon => {
            let unit_points: Vec<[f32; 2]> = match kind {
                ShapeKind::Triangle => vec![[0.5, 0.0], [0.0, 1.0], [1.0, 1.0]],
                ShapeKind::Diamond => vec![[0.5, 0.0], [1.0, 0.5], [0.5, 1.0], [0.0, 0.5]],
                ShapeKind::Polygon => {
                    let mut pts = points.to_vec();
                    if pts.len() > 1 && pts.first() == pts.last() {
                        pts.pop();
                    }
                    pts.into_iter()
                        .map(|[px, py]| {
                            [
                                if rw > 0.0 { (px - rx) / rw } else { 0.0 },
                                if rh > 0.0 { (py - ry) / rh } else { 0.0 },
                            ]
                        })
                        .collect()
                }
                _ => Vec::new(),
            };
            let mut contour = Vec::new();
            for [ux, uy] in unit_points {
                let mut location = Vec::new();
                write_f32_field(&mut location, 1, ux);
                write_f32_field(&mut location, 2, uy);
                let mut point = Vec::new();
                write_bytes_field(&mut point, 1, &location);
                write_varint_field(&mut point, 2, 1);
                write_bytes_field(&mut contour, 1, &point);
            }
            write_varint_field(&mut contour, 2, 1);
            let mut hobby = Vec::new();
            write_bytes_field(&mut hobby, 1, &contour);
            write_bytes_field(&mut geometry, 3, &hobby);
        }
    }

    let fill_color = color_msg(fill);
    let mut fill_shading = Vec::new();
    write_bytes_field(&mut fill_shading, 1, &fill_color);
    let mut fill_msg = Vec::new();
    write_bytes_field(&mut fill_msg, 1, &fill_shading);

    let stroke_color = color_msg(stroke);
    let mut stroke_shading = Vec::new();
    write_bytes_field(&mut stroke_shading, 1, &stroke_color);
    let mut pattern = Vec::new();
    if let Some([seg, gap]) = dash {
        let mut dashed = Vec::new();
        write_f32_field(&mut dashed, 1, seg);
        write_f32_field(&mut dashed, 2, gap);
        write_bytes_field(&mut pattern, 2, &dashed);
    } else {
        write_bytes_field(&mut pattern, 1, b"");
    }
    let mut stroke_msg = Vec::new();
    write_f32_field(&mut stroke_msg, 1, width);
    write_bytes_field(&mut stroke_msg, 2, &pattern);
    write_bytes_field(&mut stroke_msg, 3, &stroke_shading);
    let empty_text = rich_text_raw("", rw, rh, None, 12.0, false);

    let mut inner = Vec::new();
    write_bytes_field(&mut inner, 1, obj_uuid.as_bytes());
    write_varint_field(&mut inner, 2, SCHEMA_VERSION);
    write_bytes_field(&mut inner, 3, clock);
    write_bytes_field(&mut inner, 7, &zindex);
    write_varint_field(&mut inner, 9, 1);
    write_bytes_field(&mut inner, 20, &transform);
    write_bytes_field(&mut inner, 21, &sizing);
    write_bytes_field(&mut inner, 22, &geometry);
    write_bytes_field(&mut inner, 30, &fill_msg);
    write_bytes_field(&mut inner, 31, &stroke_msg);
    write_bytes_field(&mut inner, 32, &empty_text);

    let mut rec = Vec::new();
    write_bytes_field(&mut rec, 21, &inner);
    rec
}

/// Encode a text box as a kind-21 content record.
fn rich_text_raw(
    text: &str,
    w: f32,
    h: f32,
    font: Option<&str>,
    font_size: f32,
    bold: bool,
) -> Vec<u8> {
    let mut inline = Vec::new();
    if let Some(font) = font.filter(|s| !s.is_empty()) {
        write_bytes_field(&mut inline, 30, font.as_bytes());
    }
    if font_size.is_finite() && font_size > 0.0 {
        write_f32_field(&mut inline, 40, font_size);
    }
    if bold {
        write_varint_field(&mut inline, 60, 700);
    }

    // The compressed plaintext is a tiny protobuf paragraph tree:
    // repeated field 1 paragraphs, each with text in field 1 and optional
    // inline attributes in field 2.
    let mut blocks = Vec::new();
    let mut paragraph = Vec::new();
    write_bytes_field(&mut paragraph, 1, text.as_bytes());
    if !inline.is_empty() {
        write_bytes_field(&mut paragraph, 2, &inline);
    }
    write_bytes_field(&mut blocks, 1, &paragraph);
    let blob = compress_bv4(&blocks);

    let mut raw = Vec::new();
    write_bytes_field(&mut raw, 2, &blob);
    write_varint_field(&mut raw, 4, 1);
    let mut size = Vec::new();
    write_f32_field(&mut size, 1, w);
    write_f32_field(&mut size, 2, h);
    let mut padding = Vec::new();
    write_f32_field(&mut padding, 1, 10.0);
    write_f32_field(&mut padding, 2, 10.0);
    write_f32_field(&mut padding, 3, 10.0);
    write_f32_field(&mut padding, 4, 10.0);

    let mut out = Vec::new();
    write_bytes_field(&mut out, 1, &raw);
    write_bytes_field(&mut out, 2, &size);
    if !inline.is_empty() {
        let mut default_attrs = Vec::new();
        write_bytes_field(&mut default_attrs, 1, &inline);
        write_bytes_field(&mut out, 5, &default_attrs);
    }
    write_bytes_field(&mut out, 10, &padding);
    out
}

fn fixed_width_auto_height(w: f32, h: f32) -> Vec<u8> {
    let mut auto = Vec::new();
    write_f32_field(&mut auto, 1, w);
    write_f32_field(&mut auto, 2, h);
    let mut out = Vec::new();
    write_bytes_field(&mut out, 2, &auto);
    out
}

fn shape_transform_rotated(x: f32, y: f32, rotation: f32) -> Vec<u8> {
    let mut translation = Vec::new();
    write_f32_field(&mut translation, 1, x);
    write_f32_field(&mut translation, 2, y);
    let mut out = Vec::new();
    write_bytes_field(&mut out, 1, &translation);
    write_f32_field(&mut out, 2, rotation);
    write_f32_field(&mut out, 3, 1.0);
    out
}

fn shape_transform(x: f32, y: f32) -> Vec<u8> {
    shape_transform_rotated(x, y, 0.0)
}

fn text_content(obj_uuid: &str, text: &TextBox, clock: &[u8], ordinal: u64) -> Vec<u8> {
    let w = text.size * 10.0;
    let h = text.size * 1.5;
    let text_field = rich_text_raw(&text.text, w, h, text.font.as_deref(), text.size, text.bold);
    let transform = shape_transform(text.x, text.y);
    let zindex = notes_zindex(ordinal);
    let sizing = fixed_width_auto_height(w, h);

    let mut inner = Vec::new();
    write_bytes_field(&mut inner, 1, obj_uuid.as_bytes());
    write_varint_field(&mut inner, 2, SCHEMA_VERSION);
    write_bytes_field(&mut inner, 3, clock);
    write_bytes_field(&mut inner, 7, &zindex);
    write_varint_field(&mut inner, 9, 2);
    write_bytes_field(&mut inner, 20, &transform);
    write_bytes_field(&mut inner, 21, &sizing);
    write_bytes_field(&mut inner, 32, &text_field);

    let mut rec = Vec::new();
    write_bytes_field(&mut rec, 21, &inner);
    rec
}

/// Encode a sticky note as a kind-20 content record.
#[allow(clippy::too_many_arguments)]
fn sticky_content(
    obj_uuid: &str,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    color: &[f32; 4],
    clock: &[u8],
    ordinal: u64,
) -> Vec<u8> {
    let color_m = color_msg(color);
    let transform = shape_transform(x, y);
    let zindex = notes_zindex(ordinal);
    let rich_text = rich_text_raw("", w, h, None, 12.0, false);
    let sizing = fixed_width_auto_height(w, h);

    let mut inner = Vec::new();
    write_bytes_field(&mut inner, 1, obj_uuid.as_bytes());
    write_varint_field(&mut inner, 2, SCHEMA_VERSION);
    write_bytes_field(&mut inner, 3, clock);
    write_bytes_field(&mut inner, 7, &zindex);
    write_bytes_field(&mut inner, 20, &transform);
    write_bytes_field(&mut inner, 21, &sizing);
    write_bytes_field(&mut inner, 30, &color_m);
    write_bytes_field(&mut inner, 31, &rich_text);
    write_varint_field(&mut inner, 40, 1);

    let mut rec = Vec::new();
    write_bytes_field(&mut rec, 20, &inner);
    rec
}

/// Emit one wrapper+content pair into the page record stream.
fn emit_pair(
    out: &mut Vec<u8>,
    ids: &mut IdGen,
    ordinal: &mut u64,
    content: Vec<u8>,
    clock: &[u8],
) {
    // The content record's inner message field 1 holds the object uuid.
    let obj_uuid = extract_uuid(&content).unwrap_or_else(|| ids.uuid());
    let wrapper = wrapper_rec(&obj_uuid, clock, *ordinal);
    write_record(out, &wrapper);
    write_record(out, &content);
    *ordinal += 1;
}

/// Pull the object uuid (inner field 1) out of an encoded content record.
fn extract_uuid(rec: &[u8]) -> Option<String> {
    use crate::pb::{Wire, bytes_of, parse};
    let fs = parse(rec).ok()?;
    let first = fs.first()?;
    let Wire::Bytes(inner_bytes) = first.wire else {
        return None;
    };
    let inner_fs = parse(inner_bytes).ok()?;
    let uuid_raw = bytes_of(&inner_fs, 1)?;
    std::str::from_utf8(uuid_raw).ok().map(String::from)
}

fn remap_attachment<'a>(att_uuid_map: &'a HashMap<String, String>, key: &'a str) -> &'a str {
    att_uuid_map.get(key).map_or(key, String::as_str)
}

/// Encode one page's items into a record stream (wrapper + content pairs).
fn encode_page(
    ids: &mut IdGen,
    page: &Page,
    att_uuid_map: &HashMap<String, String>,
    att_format_map: &HashMap<String, u64>,
) -> Vec<u8> {
    let mut out = Vec::new();
    let mut ordinal = 1u64;
    for item in &page.items {
        match item {
            Item::Stroke(s) => {
                if s.points.len() < 2 {
                    continue;
                }
                let uuid = ids.uuid();
                let clock = ids.note_clock();
                let content = stroke_content(&uuid, s, &clock, ordinal);
                emit_pair(&mut out, ids, &mut ordinal, content, &clock);
            }
            Item::Image(img) => {
                let uuid = ids.uuid();
                let clock = ids.note_clock();
                let att = remap_attachment(att_uuid_map, &img.attachment);
                let format = att_format_map.get(&img.attachment).copied().unwrap_or(0);
                let content = image_content(&uuid, att, img, &clock, ordinal, format);
                emit_pair(&mut out, ids, &mut ordinal, content, &clock);
            }
            Item::Shape(sh) => {
                let uuid = ids.uuid();
                let clock = ids.note_clock();
                let content = shape_content(
                    &uuid,
                    sh.kind,
                    sh.x,
                    sh.y,
                    sh.w,
                    sh.h,
                    &sh.points,
                    sh.rotation,
                    &sh.fill,
                    &sh.stroke,
                    sh.width,
                    sh.dash,
                    sh.radius,
                    &clock,
                    ordinal,
                );
                emit_pair(&mut out, ids, &mut ordinal, content, &clock);
            }
            Item::Path(p) => {
                if p.points.len() < 2 {
                    continue;
                }
                let stroke = Stroke {
                    points: p.points.clone(),
                    width: p.width,
                    rgba: p.rgba,
                    dash: None,
                    parented: false,
                };
                let uuid = ids.uuid();
                let clock = ids.note_clock();
                let content = stroke_content(&uuid, &stroke, &clock, ordinal);
                emit_pair(&mut out, ids, &mut ordinal, content, &clock);
            }
            Item::FillPath(fp) => {
                for contour in &fp.contours {
                    if contour.len() < 2 {
                        continue;
                    }
                    let stroke = Stroke {
                        points: contour.clone(),
                        width: 1.0,
                        rgba: fp.rgba,
                        dash: None,
                        parented: false,
                    };
                    let uuid = ids.uuid();
                    let clock = ids.note_clock();
                    let content = stroke_content(&uuid, &stroke, &clock, ordinal);
                    emit_pair(&mut out, ids, &mut ordinal, content, &clock);
                }
            }
            Item::Connector(c) => {
                let stroke = Stroke {
                    points: vec![[c.anchor[0], c.anchor[1]], [c.anchor[0], c.anchor[1]]],
                    width: c.width,
                    rgba: c.rgba,
                    dash: None,
                    parented: false,
                };
                let uuid = ids.uuid();
                let clock = ids.note_clock();
                let content = stroke_content(&uuid, &stroke, &clock, ordinal);
                emit_pair(&mut out, ids, &mut ordinal, content, &clock);
            }
            Item::Sticky(st) => {
                let uuid = ids.uuid();
                let clock = ids.note_clock();
                let rgba = [st.rgb[0], st.rgb[1], st.rgb[2], 1.0];
                let content = sticky_content(&uuid, st.x, st.y, st.w, st.h, &rgba, &clock, ordinal);
                emit_pair(&mut out, ids, &mut ordinal, content, &clock);
            }
            Item::Text(t) => {
                let uuid = ids.uuid();
                let clock = ids.note_clock();
                let content = text_content(&uuid, t, &clock, ordinal);
                emit_pair(&mut out, ids, &mut ordinal, content, &clock);
            }
            // Backgrounds and PDF backgrounds are handled via events, not page records.
            Item::Background(_) | Item::PdfBackground(_) => {}
        }
    }
    out
}

#[derive(Clone, Debug)]
struct PageTemplate {
    attachment_key: String,
    pdf_page: Option<u64>,
    width: f32,
    height: f32,
}

fn blank_key(width: f32, height: f32) -> String {
    format!(
        "__oblyx_blank_pdf_{:08X}_{:08X}",
        width.to_bits(),
        height.to_bits()
    )
}

fn pdf_num(v: f32) -> String {
    let mut s = format!("{v:.2}");
    while s.contains('.') && s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    if s == "-0" { "0".into() } else { s }
}

/// Build a small, valid one-page blank PDF. Width and height are PDF points.
fn blank_pdf(width: f32, height: f32) -> Vec<u8> {
    let w = pdf_num(if width.is_finite() && width > 1.0 {
        width
    } else {
        595.0
    });
    let h = pdf_num(if height.is_finite() && height > 1.0 {
        height
    } else {
        842.0
    });
    let bodies = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Resources << >> /Contents 4 0 R >>"
        ),
        "<< /Length 3 >>\nstream\nq Q\nendstream".to_string(),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = [0usize; 5];
    for (idx, body) in bodies.iter().enumerate() {
        let n = idx + 1;
        offsets[n] = out.len();
        out.extend_from_slice(format!("{n} 0 obj\n{body}\nendobj\n").as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(b"xref\n0 5\n");
    out.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets.iter().skip(1) {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
    );
    out
}

fn page_template(page: &Page, doc: &Document) -> PageTemplate {
    let explicit = page.items.iter().find_map(|item| match item {
        Item::PdfBackground(bg) => Some((bg.attachment.clone(), Some(bg.pdf_page))),
        _ => None,
    });
    let configured = doc
        .page_cfg()
        .get(&page.uuid)
        .map(|cfg| (cfg.attachment.clone(), cfg.pdf_page));
    let (attachment_key, pdf_page) = explicit
        .or(configured)
        .unwrap_or_else(|| (blank_key(page.width, page.height), Some(1)));
    PageTemplate {
        attachment_key,
        pdf_page,
        width: page.width,
        height: page.height,
    }
}

/// Collect attachment keys actually referenced by images, backgrounds and
/// page-template events, in first-use order.
fn used_attachments(pages: &[Page], templates: &[PageTemplate]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut push = |key: &str| {
        if seen.insert(key.to_string()) {
            out.push(key.to_string());
        }
    };
    for page in pages {
        for item in &page.items {
            let key = match item {
                Item::Image(img) => Some(&img.attachment),
                Item::PdfBackground(bg) => Some(&bg.attachment),
                _ => None,
            };
            if let Some(key) = key {
                push(key);
            }
        }
    }
    for template in templates {
        push(&template.attachment_key);
    }
    out
}

struct AttachmentPlan {
    key: String,
    uuid: String,
    size: usize,
}

fn attachment_format(bytes: &[u8]) -> u64 {
    if bytes.starts_with(b"\x89PNG\r\n\x1A\n") {
        0
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        1
    } else if bytes.starts_with(b"%PDF-") {
        3
    } else if bytes.starts_with(b"GIF8") {
        5
    } else {
        0
    }
}

fn clock_wrap2(ids: &mut IdGen) -> Vec<u8> {
    let clock = ids.event_clock();
    let mut out = Vec::new();
    write_bytes_field(&mut out, 2, &clock);
    out
}

fn clock_wrap12(ids: &mut IdGen) -> Vec<u8> {
    let clock = ids.event_clock();
    let mut out = Vec::new();
    write_varint_field(&mut out, 1, 1);
    write_bytes_field(&mut out, 2, &clock);
    out
}

fn write_time_f64(out: &mut Vec<u8>, field: u32, ms: u64) {
    write_fixed64_field(out, field, (ms as f64).to_bits());
}

fn event_record(outer_uuid: &str, field: u32, inner: &[u8]) -> Vec<u8> {
    let mut rec = Vec::new();
    write_bytes_field(&mut rec, 1, outer_uuid.as_bytes());
    write_bytes_field(&mut rec, field, inner);
    rec
}

fn document_event(ids: &mut IdGen, doc_uuid: &str, now: u64) -> Vec<u8> {
    let mut title = Vec::new();
    write_bytes_field(&mut title, 1, b"Document");
    write_bytes_field(&mut title, 2, &ids.event_clock());

    let shared_uuid = ids.uuid();
    let mut shared = Vec::new();
    write_bytes_field(&mut shared, 1, shared_uuid.as_bytes());
    write_bytes_field(&mut shared, 2, &ids.event_clock());

    let mut shared2 = Vec::new();
    write_bytes_field(&mut shared2, 1, shared_uuid.as_bytes());
    write_bytes_field(&mut shared2, 2, &ids.event_clock());

    let mut pref = Vec::new();
    write_bytes_field(&mut pref, 1, b"P");
    write_bytes_field(&mut pref, 2, &ids.event_clock());

    let mut inner = Vec::new();
    write_bytes_field(&mut inner, 1, doc_uuid.as_bytes());
    write_bytes_field(&mut inner, 2, &title);
    write_bytes_field(&mut inner, 3, &shared);
    write_bytes_field(&mut inner, 6, &pref);
    write_bytes_field(&mut inner, 7, &shared2);
    write_bytes_field(&mut inner, 9, b"auto");
    write_time_f64(&mut inner, 10, now);
    write_bytes_field(&mut inner, 11, ids.uuid().as_bytes());
    write_varint_field(&mut inner, 13, DOC_ID);
    write_varint_field(&mut inner, 14, now.saturating_sub(1));
    write_bytes_field(&mut inner, 17, b"");
    write_bytes_field(&mut inner, 18, b"");
    write_bytes_field(&mut inner, 19, &clock_wrap2(ids));
    write_varint_field(&mut inner, 20, SCHEMA_VERSION);
    event_record(doc_uuid, 30, &inner)
}

fn attachment_event(
    ids: &mut IdGen,
    doc_uuid: &str,
    attachment: &AttachmentPlan,
    now: u64,
) -> Vec<u8> {
    let mut stable = Vec::new();
    write_varint_field(&mut stable, 1, 1);
    write_varint_field(&mut stable, 2, 1);

    let mut inner = Vec::new();
    write_bytes_field(&mut inner, 1, attachment.uuid.as_bytes());
    write_bytes_field(&mut inner, 2, attachment.uuid.as_bytes());
    write_varint_field(&mut inner, 5, attachment.size as u64);
    write_bytes_field(&mut inner, 6, doc_uuid.as_bytes());
    write_time_f64(&mut inner, 10, now);
    write_bytes_field(&mut inner, 11, ids.uuid().as_bytes());
    write_bytes_field(&mut inner, 12, &stable);
    write_varint_field(&mut inner, 14, DOC_ID);
    write_varint_field(&mut inner, 15, now.saturating_sub(1));
    write_varint_field(&mut inner, 16, SCHEMA_VERSION);
    event_record(&attachment.uuid, 6, &inner)
}

fn template_event(
    ids: &mut IdGen,
    doc_uuid: &str,
    cfg_uuid: &str,
    attachment_uuid: &str,
    template: &PageTemplate,
    now: u64,
) -> Vec<u8> {
    let mut dims = Vec::new();
    write_f32_field(&mut dims, 1, template.width);
    write_f32_field(&mut dims, 2, template.height);

    let mut inner = Vec::new();
    write_bytes_field(&mut inner, 1, doc_uuid.as_bytes());
    write_bytes_field(&mut inner, 2, cfg_uuid.as_bytes());
    write_bytes_field(&mut inner, 4, attachment_uuid.as_bytes());
    if let Some(pdf_page) = template.pdf_page {
        write_varint_field(&mut inner, 5, pdf_page);
    }
    write_varint_field(&mut inner, 6, 1);
    write_bytes_field(&mut inner, 8, &dims);
    write_bytes_field(&mut inner, 9, ids.uuid().as_bytes());
    write_time_f64(&mut inner, 10, now);
    write_bytes_field(&mut inner, 11, ids.uuid().as_bytes());
    write_bytes_field(&mut inner, 12, &clock_wrap2(ids));
    write_bytes_field(&mut inner, 13, &clock_wrap12(ids));
    write_varint_field(&mut inner, 15, DOC_ID);
    write_varint_field(&mut inner, 16, now.saturating_sub(1));
    write_bytes_field(&mut inner, 17, &clock_wrap12(ids));
    write_bytes_field(&mut inner, 19, &clock_wrap2(ids));
    write_varint_field(&mut inner, 21, SCHEMA_VERSION);
    event_record(cfg_uuid, 2, &inner)
}

fn page_binding_event(
    ids: &mut IdGen,
    doc_uuid: &str,
    page_prev: &str,
    cfg_uuid: &str,
    page_index: usize,
    now: u64,
) -> Vec<u8> {
    let mut cfg_ref = Vec::new();
    write_bytes_field(&mut cfg_ref, 1, cfg_uuid.as_bytes());
    write_bytes_field(&mut cfg_ref, 2, &ids.event_clock());

    let mut ordering = Vec::new();
    write_bytes_field(
        &mut ordering,
        1,
        format!("4Ka{:04}", page_index + 1).as_bytes(),
    );
    write_bytes_field(&mut ordering, 2, &ids.event_clock());

    let mut inner = Vec::new();
    write_bytes_field(&mut inner, 1, doc_uuid.as_bytes());
    write_bytes_field(&mut inner, 2, page_prev.as_bytes());
    write_bytes_field(&mut inner, 3, &cfg_ref);
    write_bytes_field(&mut inner, 4, &ordering);
    write_time_f64(&mut inner, 10, now);
    write_bytes_field(&mut inner, 11, ids.uuid().as_bytes());
    write_varint_field(&mut inner, 13, DOC_ID);
    write_varint_field(&mut inner, 14, now.saturating_sub(1));
    write_varint_field(&mut inner, 15, SCHEMA_VERSION);
    event_record(page_prev, 54, &inner)
}

fn notes_update_event(ids: &mut IdGen, doc_uuid: &str, page_uuid: &str, now: u64) -> Vec<u8> {
    let mut inner = Vec::new();
    write_bytes_field(&mut inner, 1, page_uuid.as_bytes());
    write_time_f64(&mut inner, 10, now);
    write_bytes_field(&mut inner, 11, ids.uuid().as_bytes());
    write_varint_field(&mut inner, 13, DOC_ID);
    write_varint_field(&mut inner, 14, now.saturating_sub(1));
    write_varint_field(&mut inner, 15, SCHEMA_VERSION);
    write_bytes_field(&mut inner, 16, doc_uuid.as_bytes());
    event_record(page_uuid, 102, &inner)
}

type TemplateKey = (String, Option<u64>, u32, u32);

fn template_key(template: &PageTemplate, att_uuid: &str) -> TemplateKey {
    (
        att_uuid.to_string(),
        template.pdf_page,
        template.width.to_bits(),
        template.height.to_bits(),
    )
}

/// Build the complete schema-24 event lifecycle: document creation,
/// attachment creation, template configuration, page binding, and notes-item
/// update records.
fn build_events(
    templates: &[PageTemplate],
    page_uuids: &[String],
    att_uuid_map: &HashMap<String, String>,
    attachments: &[AttachmentPlan],
    ids: &mut IdGen,
) -> Vec<u8> {
    let mut out = Vec::new();
    let doc_uuid = ids.uuid();
    let mut now = EVENT_TIME_MS;

    let rec = document_event(ids, &doc_uuid, now);
    write_record(&mut out, &rec);
    now += 1;

    for attachment in attachments {
        let rec = attachment_event(ids, &doc_uuid, attachment, now);
        write_record(&mut out, &rec);
        now += 1;
    }

    let mut configs: HashMap<TemplateKey, String> = HashMap::new();
    for ((template, page_uuid), page_index) in templates.iter().zip(page_uuids).zip(0usize..) {
        let att_uuid = att_uuid_map
            .get(&template.attachment_key)
            .expect("template attachment uuid")
            .clone();
        let key = template_key(template, &att_uuid);
        let cfg_uuid = configs.entry(key).or_insert_with(|| {
            let cfg_uuid = ids.uuid();
            let rec = template_event(ids, &doc_uuid, &cfg_uuid, &att_uuid, template, now);
            write_record(&mut out, &rec);
            now += 1;
            cfg_uuid
        });
        let page_prev = decrement_last_byte(page_uuid);
        let rec = page_binding_event(ids, &doc_uuid, &page_prev, cfg_uuid, page_index, now);
        write_record(&mut out, &rec);
        now += 1;
        let rec = notes_update_event(ids, &doc_uuid, page_uuid, now);
        write_record(&mut out, &rec);
        now += 1;
    }
    out
}

/// Decrement the final byte of a UUID string, matching GoodNotes' `uuid_prev`
/// quirk (`…-5E00 → …-5EFF`). Writer-minted page UUIDs end in `01`, so normal
/// output never wraps.
fn decrement_last_byte(uuid: &str) -> String {
    let (head, last) = match uuid.rsplit_once('-') {
        Some(v) => v,
        None => return uuid.to_string(),
    };
    if last.len() < 2 {
        return uuid.to_string();
    }
    let (prefix, byte) = last.split_at(last.len() - 2);
    let b = u8::from_str_radix(byte, 16)
        .map(|v| v.wrapping_sub(1))
        .unwrap_or(0);
    format!("{head}-{prefix}{b:02X}")
}

/// Write a `.goodnotes` archive to `w`.
pub fn write_goodnotes(pages: &[Page], doc: &Document, mut w: impl Write) -> Result<()> {
    let mut ids = IdGen::new();

    // Resolve final page and attachment UUIDs before any record is encoded so
    // every index, event, member name and item reference uses the same value.
    let page_uuids: Vec<String> = pages.iter().map(|_| ids.uuid()).collect();
    let templates: Vec<PageTemplate> = pages.iter().map(|p| page_template(p, doc)).collect();

    let mut synthetic_attachments: HashMap<String, Vec<u8>> = HashMap::new();
    for template in &templates {
        if template.attachment_key.starts_with("__oblyx_blank_pdf_") {
            synthetic_attachments
                .entry(template.attachment_key.clone())
                .or_insert_with(|| {
                    blank_pdf(
                        template.width / GN_DPI_SCALE,
                        template.height / GN_DPI_SCALE,
                    )
                });
        }
    }

    let inline_attachments: HashMap<&str, &[u8]> = pages
        .iter()
        .flat_map(|p| &p.items)
        .filter_map(|item| match item {
            Item::Image(im) => Some((im.attachment.as_str(), im.bytes.as_ref()?.as_slice())),
            _ => None,
        })
        .collect();
    let attachment_bytes = |key: &str| -> Option<&[u8]> {
        synthetic_attachments
            .get(key)
            .map(Vec::as_slice)
            .or_else(|| inline_attachments.get(key).copied())
            .or_else(|| doc.attachments.get(key).map(|b| b.as_slice()))
    };
    let att_keys = used_attachments(pages, &templates);
    for key in &att_keys {
        if attachment_bytes(key).is_none() {
            bail!("attachment {key} is referenced but missing from the document");
        }
    }
    let att_uuid_map: HashMap<String, String> = att_keys
        .iter()
        .map(|key| (key.clone(), ids.uuid()))
        .collect();
    let att_format_map: HashMap<String, u64> = att_keys
        .iter()
        .map(|key| {
            (
                key.clone(),
                attachment_format(attachment_bytes(key).unwrap()),
            )
        })
        .collect();
    let attachments: Vec<AttachmentPlan> = att_keys
        .iter()
        .map(|key| {
            let size = attachment_bytes(key).unwrap().len();
            AttachmentPlan {
                key: key.clone(),
                uuid: att_uuid_map[key].clone(),
                size,
            }
        })
        .collect();

    // Encode pages in parallel; each gets an actor-namespaced id generator so
    // item uuids stay globally unique without a shared counter.
    let page_blobs: Vec<Vec<u8>> = crate::par::mapi(pages, |i, p| {
        let mut pids = IdGen::for_page(i);
        encode_page(&mut pids, p, &att_uuid_map, &att_format_map)
    });

    let mut schema = Vec::new();
    write_varint_field(&mut schema, 1, SCHEMA_VERSION);

    let mut index_notes = Vec::new();
    for uuid in &page_uuids {
        let mut rec = Vec::new();
        write_bytes_field(&mut rec, 1, uuid.as_bytes());
        write_bytes_field(&mut rec, 2, format!("notes/{uuid}").as_bytes());
        write_record(&mut index_notes, &rec);
    }

    let mut index_atts = Vec::new();
    for attachment in &attachments {
        let mut rec = Vec::new();
        write_bytes_field(&mut rec, 1, attachment.uuid.as_bytes());
        write_bytes_field(
            &mut rec,
            2,
            format!("attachments/{}", attachment.uuid).as_bytes(),
        );
        write_record(&mut index_atts, &rec);
    }

    let events = build_events(
        &templates,
        &page_uuids,
        &att_uuid_map,
        &attachments,
        &mut ids,
    );

    let deflated =
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut zip = ZipWriter::new(std::io::Cursor::new(Vec::new()));

    // Member order and compression mirror iOS-produced schema-24 archives:
    // notes, attachments, indexes, schema, thumbnail; binary payloads stored.
    for (uuid, blob) in page_uuids.iter().zip(&page_blobs) {
        zip.start_file(format!("notes/{uuid}"), deflated)?;
        zip.write_all(blob)?;
    }

    for attachment in &attachments {
        let bytes = attachment_bytes(&attachment.key).unwrap();
        zip.start_file(format!("attachments/{}", attachment.uuid), stored)?;
        zip.write_all(bytes)?;
    }

    zip.start_file("index.events.pb", deflated)?;
    zip.write_all(&events)?;

    zip.start_file("index.notes.pb", deflated)?;
    zip.write_all(&index_notes)?;

    zip.start_file("index.attachments.pb", deflated)?;
    zip.write_all(&index_atts)?;

    zip.start_file("index.search.pb", deflated)?;
    zip.write_all(b"")?;

    zip.start_file("schema.pb", deflated)?;
    zip.write_all(&schema)?;

    let thumbnail = match pages.first() {
        Some(page) => {
            let scale = THUMBNAIL_WIDTH / page.width.max(1.0);
            crate::render::png::page_to_jpeg(page, doc, scale, 85).unwrap_or_else(|_| tiny_jpg())
        }
        None => tiny_jpg(),
    };
    zip.start_file("thumbnail.jpg", stored)?;
    zip.write_all(&thumbnail)?;

    let cursor = zip.finish().context("finish goodnotes zip")?;
    w.write_all(&cursor.into_inner())?;
    Ok(())
}

/// Convenience wrapper: write a `.goodnotes` archive and return the bytes.
pub fn write_goodnotes_to_vec(pages: &[Page], doc: &Document) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    write_goodnotes(pages, doc, &mut out)?;
    Ok(out)
}

/// A minimal 1×1 white JPEG used as a fallback thumbnail.
fn tiny_jpg() -> Vec<u8> {
    vec![
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0x00, 0x01, //
        0x01, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0xFF, 0xDB, 0x00, 0x43, //
        0x00, 0x08, 0x06, 0x06, 0x07, 0x06, 0x05, 0x08, 0x07, 0x07, 0x07, 0x09, //
        0x09, 0x08, 0x0A, 0x0C, 0x14, 0x0D, 0x0C, 0x0B, 0x0B, 0x0C, 0x19, 0x12, //
        0x13, 0x0F, 0x14, 0x1D, 0x1A, 0x1F, 0x1E, 0x1D, 0x1A, 0x1C, 0x1C, 0x20, //
        0x24, 0x2E, 0x27, 0x20, 0x22, 0x2C, 0x23, 0x1C, 0x1C, 0x28, 0x37, 0x29, //
        0x2C, 0x30, 0x31, 0x34, 0x34, 0x34, 0x1F, 0x27, 0x39, 0x3D, 0x38, 0x32, //
        0x3C, 0x2E, 0x33, 0x34, 0x32, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x01, //
        0x00, 0x01, 0x01, 0x01, 0x11, 0x00, 0xFF, 0xC4, 0x00, 0x14, 0x00, 0x01, //
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
        0x00, 0x00, 0x00, 0x03, 0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01, 0x00, 0x00, //
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
        0x00, 0x00, 0x00, 0x00, 0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, //
        0x3F, 0x00, 0x7F, 0xFF, 0xD9,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::{Item, Page, Stroke};

    #[test]
    fn uuid_format_is_valid() {
        let mut g = IdGen::new();
        let u = g.uuid();
        assert_eq!(u.len(), 36);
        assert_eq!(u.chars().filter(|c| *c == '-').count(), 4);
        assert!(u.chars().all(|c| c.is_ascii_hexdigit() || c == '-'));
    }

    #[test]
    fn decrement_last_byte_wraps() {
        assert_eq!(decrement_last_byte("AAAA-0001"), "AAAA-0000");
        assert_eq!(decrement_last_byte("AAAA-0000"), "AAAA-00FF");
        assert_eq!(decrement_last_byte("AAAA-5E00"), "AAAA-5EFF");
        assert_eq!(decrement_last_byte("AAAA-01"), "AAAA-00");
        assert_eq!(decrement_last_byte("AAAA-0"), "AAAA-0");
    }

    #[test]
    fn blank_pdf_is_parseable() {
        let bytes = blank_pdf(595.0, 842.0);
        assert!(bytes.starts_with(b"%PDF-"));
        let pdf = lopdf::Document::load_mem(&bytes).unwrap();
        assert_eq!(pdf.get_pages().len(), 1);
    }

    #[test]
    fn empty_document_writes() {
        let doc = Document::empty();
        let pages = vec![Page {
            uuid: "test".into(),
            items: vec![],
            width: 612.0,
            height: 792.0,
        }];
        let mut out = Vec::new();
        write_goodnotes(&pages, &doc, &mut out).unwrap();
        assert!(out.len() > 100);
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(out)).unwrap();
        assert!(z.by_name("schema.pb").is_ok());
        assert!(z.by_name("index.notes.pb").is_ok());
    }

    #[test]
    fn stroke_round_trips_through_reader() {
        let doc = Document::empty();
        let stroke = Stroke {
            points: vec![[10.0, 20.0], [30.0, 40.0], [50.0, 60.0]],
            width: 2.0,
            rgba: [1.0, 0.0, 0.0, 1.0],
            dash: None,
            parented: false,
        };
        let pages = vec![Page {
            uuid: "p0".into(),
            items: vec![Item::Stroke(stroke)],
            width: 612.0,
            height: 792.0,
        }];
        let mut out = Vec::new();
        write_goodnotes(&pages, &doc, &mut out).unwrap();

        let reopened = Document::from_bytes(out).unwrap();
        assert_eq!(reopened.pages.len(), 1);
        let decoded = reopened.decode_page(&reopened.pages[0], false).unwrap();
        let strokes: Vec<_> = decoded
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Stroke(s) => Some(s),
                _ => None,
            })
            .collect();
        assert_eq!(strokes.len(), 1);
        assert!((strokes[0].width - 2.0).abs() < 0.01);
        assert_eq!(strokes[0].points.len(), 3);
        assert!((strokes[0].points[0][0] - 10.0).abs() < 0.01);
        assert!((strokes[0].points[2][1] - 60.0).abs() < 0.01);
    }
}
