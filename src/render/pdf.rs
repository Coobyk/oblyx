use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::io::{Cursor, Write as _};

use crate::doc::{Document, Item, Page, PdfBgEl, ShapeEl, ShapeKind};
use crate::pdfinput;
use lopdf::{Document as PdfDoc, ObjectId};

/// A4 portrait width in points — the fixed PDF MediaBox width.
const A4_W: f32 = 595.28;

/// Content-stream marker left by [`page_content`] where a background Form
/// XObject belongs; [`embed_pdf_backgrounds`] replaces each one in turn.
const PDF_BG_MARKER: &str = "%<oblyx:pdf-background>%\n";
use crate::geom;
use crate::render::png::decode_rgba_image;

enum Obj {
    Text(String),
    Stream(String, Vec<u8>),
}

fn gs_key(alpha: f32) -> u16 {
    ((alpha * 1000.0).round() as u16).clamp(1, 949)
}

fn stroke_gs_key(alpha: f32) -> u16 {
    5000 + gs_key(alpha)
}

fn num(out: &mut String, v: f32) {
    if v.is_finite() {
        let _ = write!(out, "{v}");
    } else {
        out.push('0');
    }
}

fn pdf_escape(s: &str, out: &mut String) {
    out.push('(');
    for ch in s.chars() {
        match ch {
            '(' | ')' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            ch if (ch as u32) < 128 => out.push(ch),
            ch if (ch as u32) <= 255 => {
                let _ = write!(out, "\\{:03o}", ch as u32);
            }
            _ => out.push('?'),
        }
    }
    out.push(')');
}

fn encode_jpeg_rgb(w: u32, h: u32, rgb: &[u8]) -> Option<Vec<u8>> {
    let w16 = u16::try_from(w).ok()?;
    let h16 = u16::try_from(h).ok()?;
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, 90)
        .encode(rgb, w16, h16, jpeg_encoder::ColorType::Rgb)
        .ok()?;
    Some(out)
}

struct PdfImage {
    w: u32,
    h: u32,
    gray: bool,
    data: Vec<u8>,
    // Transparent rasters (e.g. a clipped tape overlay) need a separate
    // PDF soft mask so they don't cover the worksheet with a white box.
    mask: Option<Vec<u8>>,
}

fn flate(data: &[u8]) -> Option<Vec<u8>> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(data).ok()?;
    encoder.finish().ok()
}

fn prepare_image(bytes: &[u8]) -> Option<PdfImage> {
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        let mut dec = jpeg_decoder::Decoder::new(Cursor::new(bytes));
        dec.read_info().ok()?;
        let info = dec.info()?;
        let (w, h) = (u32::from(info.width), u32::from(info.height));
        let data = match info.pixel_format {
            jpeg_decoder::PixelFormat::L8 | jpeg_decoder::PixelFormat::RGB24 => bytes.to_vec(),
            _ => {
                let raw = dec.decode().ok()?;
                let mut rgb = Vec::with_capacity((w * h * 3) as usize);
                for px in raw.as_chunks::<4>().0 {
                    let k = px[3] as u32;
                    rgb.push((px[0] as u32 * k / 255) as u8);
                    rgb.push((px[1] as u32 * k / 255) as u8);
                    rgb.push((px[2] as u32 * k / 255) as u8);
                }
                encode_jpeg_rgb(w, h, &rgb)?
            }
        };
        return Some(PdfImage {
            w,
            h,
            gray: info.pixel_format == jpeg_decoder::PixelFormat::L8,
            data,
            mask: None,
        });
    }
    let (w, h, rgba) = decode_rgba_image(bytes)?;
    let transparent = rgba.as_chunks::<4>().0.iter().any(|px| px[3] != 255);
    let mut rgb = Vec::with_capacity(rgba.len() / 4 * 3);
    let mut alpha = Vec::with_capacity(if transparent { rgba.len() / 4 } else { 0 });
    for px in rgba.as_chunks::<4>().0 {
        rgb.extend_from_slice(&px[..3]);
        if transparent {
            alpha.push(px[3]);
        }
    }
    let (data, mask) = if transparent {
        (flate(&rgb)?, Some(flate(&alpha)?))
    } else {
        (encode_jpeg_rgb(w, h, &rgb)?, None)
    };
    Some(PdfImage {
        w,
        h,
        gray: false,
        data,
        mask,
    })
}

struct Ctx {
    img_obj: HashMap<String, Option<usize>>,
    gs_obj: HashMap<u16, usize>,
}

fn poly_ops(pts: &[[f32; 2]], close: bool, ph: f32, out: &mut String) {
    let Some(first) = pts.first() else {
        return;
    };
    num(out, first[0]);
    out.push(' ');
    num(out, ph - first[1]);
    out.push_str(" m\n");
    for p in &pts[1..] {
        num(out, p[0]);
        out.push(' ');
        num(out, ph - p[1]);
        out.push_str(" l\n");
    }
    if close {
        out.push_str("h\n");
    }
}

fn ellipse_ops(sh: &ShapeEl, ph: f32, out: &mut String) {
    let (cx, cy, rx, ry) = (sh.x, sh.y, sh.w, sh.h);
    let (cs, sn) = (sh.rotation.cos(), sh.rotation.sin());
    let map = |x: f32, y: f32| -> [f32; 2] { [cx + x * cs - y * sn, cy + x * sn + y * cs] };
    const K: f32 = 0.552_284_7;
    const Q: f32 = std::f32::consts::FRAC_PI_2;
    let start = map(rx, 0.0);
    num(out, start[0]);
    out.push(' ');
    num(out, ph - start[1]);
    out.push_str(" m\n");
    let mut a0 = 0.0f32;
    for _ in 0..4 {
        let a1 = a0 + Q;
        let (c0, s0) = (a0.cos(), a0.sin());
        let (c1, s1) = (a1.cos(), a1.sin());
        let c1p = map(rx * c0 - K * rx * s0, ry * s0 + K * ry * c0);
        let c2p = map(rx * c1 + K * rx * s1, ry * s1 - K * ry * c1);
        let p1 = map(rx * c1, ry * s1);
        num(out, c1p[0]);
        out.push(' ');
        num(out, ph - c1p[1]);
        out.push(' ');
        num(out, c2p[0]);
        out.push(' ');
        num(out, ph - c2p[1]);
        out.push(' ');
        num(out, p1[0]);
        out.push(' ');
        num(out, ph - p1[1]);
        out.push_str(" c\n");
        a0 = a1;
    }
    out.push_str("h\n");
}

fn round_rect_ops(sh: &ShapeEl, ph: f32, out: &mut String) {
    let r = sh.radius.min(sh.w * 0.5).min(sh.h * 0.5);
    let (cs, sn) = (sh.rotation.cos(), sh.rotation.sin());
    let map = |x: f32, y: f32| -> [f32; 2] {
        let (dx, dy) = (x - sh.x, y - sh.y);
        [sh.x + dx * cs - dy * sn, sh.y + dx * sn + dy * cs]
    };
    const K: f32 = 0.552_284_7;
    let (x, y, w, h) = (sh.x, sh.y, sh.w, sh.h);
    let pt = map(x + r, y);
    num(out, pt[0]);
    out.push(' ');
    num(out, ph - pt[1]);
    out.push_str(" m\n");
    let line = |ax: f32, ay: f32, out: &mut String| {
        let p = map(ax, ay);
        num(out, p[0]);
        out.push(' ');
        num(out, ph - p[1]);
        out.push_str(" l\n");
    };
    let curve = |p1: [f32; 2], p2: [f32; 2], p3: [f32; 2], out: &mut String| {
        let a = map(p1[0], p1[1]);
        let b = map(p2[0], p2[1]);
        let c = map(p3[0], p3[1]);
        for q in [a, b, c] {
            num(out, q[0]);
            out.push(' ');
            num(out, ph - q[1]);
            out.push(' ');
        }
        out.push_str("c\n");
    };
    line(x + w - r, y, out);
    curve(
        [x + w - r + K * r, y],
        [x + w, y + r - K * r],
        [x + w, y + r],
        out,
    );
    line(x + w, y + h - r, out);
    curve(
        [x + w, y + h - r + K * r],
        [x + w - r + K * r, y + h],
        [x + w - r, y + h],
        out,
    );
    line(x + r, y + h, out);
    curve(
        [x + r - K * r, y + h],
        [x, y + h - r + K * r],
        [x, y + h - r],
        out,
    );
    line(x, y + r, out);
    curve([x, y + r - K * r], [x + r - K * r, y], [x + r, y], out);
    out.push_str("h\n");
}

fn shape_ops(sh: &ShapeEl, ph: f32) -> String {
    let mut s = String::new();
    match sh.kind {
        ShapeKind::Rect => {
            if sh.radius > 0.01 {
                round_rect_ops(sh, ph, &mut s);
            } else {
                let (cs, sn) = (sh.rotation.cos(), sh.rotation.sin());
                let corners = [
                    [sh.x, sh.y],
                    [sh.x + sh.w, sh.y],
                    [sh.x + sh.w, sh.y + sh.h],
                    [sh.x, sh.y + sh.h],
                ];
                let pts: Vec<[f32; 2]> = corners
                    .iter()
                    .map(|p| {
                        let (dx, dy) = (p[0] - sh.x, p[1] - sh.y);
                        [sh.x + dx * cs - dy * sn, sh.y + dx * sn + dy * cs]
                    })
                    .collect();
                poly_ops(&pts, true, ph, &mut s);
            }
        }
        ShapeKind::Ellipse => ellipse_ops(sh, ph, &mut s),
        ShapeKind::Polygon => poly_ops(&sh.points, true, ph, &mut s),
        ShapeKind::Triangle | ShapeKind::Diamond => {
            let pts: Vec<[f32; 2]> = if matches!(sh.kind, ShapeKind::Triangle) {
                vec![
                    [sh.x + sh.w * 0.5, sh.y],
                    [sh.x + sh.w, sh.y + sh.h],
                    [sh.x, sh.y + sh.h],
                ]
            } else {
                vec![
                    [sh.x + sh.w * 0.5, sh.y],
                    [sh.x + sh.w, sh.y + sh.h * 0.5],
                    [sh.x + sh.w * 0.5, sh.y + sh.h],
                    [sh.x, sh.y + sh.h * 0.5],
                ]
            };
            let (cs, sn) = (sh.rotation.cos(), sh.rotation.sin());
            let rot: Vec<[f32; 2]> = pts
                .iter()
                .map(|p| {
                    let (dx, dy) = (p[0] - sh.x, p[1] - sh.y);
                    [sh.x + dx * cs - dy * sn, sh.y + dx * sn + dy * cs]
                })
                .collect();
            poly_ops(&rot, true, ph, &mut s);
        }
    }
    s
}

fn gs_emitted(out: &mut String, alpha: f32, ctx: &Ctx) {
    if alpha < 0.95 && ctx.gs_obj.contains_key(&gs_key(alpha)) {
        let _ = writeln!(out, "/GS{} gs", gs_key(alpha));
    }
}

fn page_content(page: &Page, ctx: &Ctx) -> String {
    let (pw, ph) = (page.width, page.height);
    // Content is authored in page space; scale width onto A4 so PDF output
    // keeps the historical A4 MediaBox (GoodNotes: 595.28/1091.35 ≈ 0.5455).
    let scale = A4_W / pw;
    let mut s = String::with_capacity(64 * 1024);
    let _ = write!(s, "q\n{scale} 0 0 {scale} 0 0 cm\n");
    s.push_str("q\n1 1 1 rg\n0 0 ");
    num(&mut s, pw);
    s.push(' ');
    num(&mut s, ph);
    s.push_str(" re\nf\nQ\n");

    for item in &page.items {
        match item {
            Item::Stroke(st) => {
                if st.points.len() < 2 {
                    continue;
                }
                let width = if st.width.is_finite() && st.width > 0.0 {
                    st.width
                } else {
                    1.5
                };
                let alpha = st.rgba[3];
                s.push_str("q\n");
                if alpha < 0.95 && ctx.gs_obj.contains_key(&stroke_gs_key(alpha)) {
                    let _ = writeln!(s, "/GS{} gs", stroke_gs_key(alpha));
                }
                for &c in &st.rgba[..3] {
                    num(&mut s, c.clamp(0.0, 1.0));
                    s.push(' ');
                }
                s.push_str("RG\n");
                num(&mut s, width);
                s.push_str(" w\n1 J\n1 j\n");
                if let Some(d) = st.dash {
                    s.push('[');
                    num(&mut s, d[0]);
                    s.push(' ');
                    num(&mut s, d[1]);
                    s.push_str("] 0 d\n");
                }
                let first = &st.points[0];
                num(&mut s, first[0]);
                s.push(' ');
                num(&mut s, ph - first[1]);
                s.push_str(" m\n");
                for seg in geom::smooth(&st.points, geom::MAX_GAP) {
                    match seg {
                        geom::Seg::Line(p) => {
                            num(&mut s, p[0]);
                            s.push(' ');
                            num(&mut s, ph - p[1]);
                            s.push_str(" l\n");
                        }
                        geom::Seg::Curve(c1, c2, p) => {
                            num(&mut s, c1[0]);
                            s.push(' ');
                            num(&mut s, ph - c1[1]);
                            s.push(' ');
                            num(&mut s, c2[0]);
                            s.push(' ');
                            num(&mut s, ph - c2[1]);
                            s.push(' ');
                            num(&mut s, p[0]);
                            s.push(' ');
                            num(&mut s, ph - p[1]);
                            s.push_str(" c\n");
                        }
                    }
                }
                s.push_str("S\nQ\n");
            }
            Item::PdfBackground(_) => {
                // Placeholder for embed_pdf_backgrounds: the background Form
                // XObject is spliced in here so it keeps this z-order relative
                // to the paper rectangles and the ink.
                s.push_str(PDF_BG_MARKER);
            }
            Item::Image(im) => {
                let Some(&Some(obj)) = ctx.img_obj.get(&im.attachment) else {
                    continue;
                };
                s.push_str("q\n");
                let (sin, cos) = im.rotation.sin_cos();
                let matrix = [
                    im.w * cos,
                    -im.w * sin,
                    im.h * sin,
                    im.h * cos,
                    im.x - im.h * sin,
                    ph - im.y - im.h * cos,
                ];
                for (i, value) in matrix.into_iter().enumerate() {
                    if i != 0 {
                        s.push(' ');
                    }
                    num(&mut s, value);
                }
                let _ = write!(s, " cm\n/Im{obj} Do\nQ\n");
            }
            Item::Sticky(st) => {
                s.push_str("q\n");
                for &c in &st.rgb {
                    num(&mut s, c.clamp(0.0, 1.0));
                    s.push(' ');
                }
                s.push_str("rg\n");
                num(&mut s, st.x);
                s.push(' ');
                num(&mut s, ph - st.y - st.h);
                s.push(' ');
                num(&mut s, st.w);
                s.push(' ');
                num(&mut s, st.h);
                s.push_str(" re\nf\nQ\n");
            }
            Item::Text(t) => {
                s.push_str("q\n");
                for &c in &t.rgb {
                    num(&mut s, c);
                    s.push(' ');
                }
                s.push_str("rg\nBT\n");
                s.push_str(if t.bold { "/F2 " } else { "/F1 " });
                num(&mut s, t.size);
                s.push_str(" Tf\n");
                num(&mut s, t.x);
                s.push(' ');
                num(&mut s, ph - t.y);
                s.push_str(" Td\n");
                pdf_escape(&t.text, &mut s);
                s.push_str("\nTj\nET\nQ\n");
            }
            Item::Background(bg) => {
                for (x, y, w, h, rgb) in &bg.rects {
                    s.push_str("q\n");
                    for &c in rgb.iter().take(3) {
                        num(&mut s, c.clamp(0.0, 1.0));
                        s.push(' ');
                    }
                    s.push_str("rg\n");
                    num(&mut s, *x);
                    s.push(' ');
                    num(&mut s, ph - y - h);
                    s.push(' ');
                    num(&mut s, *w);
                    s.push(' ');
                    num(&mut s, *h);
                    s.push_str(" re\nf\nQ\n");
                }
            }
            Item::Shape(sh) => {
                let ops = shape_ops(sh, ph);
                if sh.fill[3] >= 0.004 {
                    s.push_str("q\n");
                    gs_emitted(&mut s, sh.fill[3], ctx);
                    for &c in &sh.fill[..3] {
                        num(&mut s, c.clamp(0.0, 1.0));
                        s.push(' ');
                    }
                    s.push_str("rg\n");
                    s.push_str(&ops);
                    s.push_str("f\nQ\n");
                }
                if sh.stroke[3] >= 0.004 && sh.width > 0.0 {
                    s.push_str("q\n");
                    gs_emitted(&mut s, sh.stroke[3], ctx);
                    for &c in &sh.stroke[..3] {
                        num(&mut s, c.clamp(0.0, 1.0));
                        s.push(' ');
                    }
                    s.push_str("RG\n");
                    num(&mut s, sh.width);
                    s.push_str(" w\n");
                    if let Some(d) = sh.dash {
                        s.push_str("1 J\n");
                        s.push('[');
                        num(&mut s, d[0]);
                        s.push(' ');
                        num(&mut s, d[1]);
                        s.push_str("] 0 d\n");
                    }
                    s.push_str(&ops);
                    s.push_str("S\nQ\n");
                }
            }
            Item::Path(p) => {
                if p.points.len() >= 2 && p.width > 0.0 {
                    s.push_str("q\n");
                    gs_emitted(&mut s, p.rgba[3], ctx);
                    for &c in &p.rgba[..3] {
                        num(&mut s, c.clamp(0.0, 1.0));
                        s.push(' ');
                    }
                    s.push_str("RG\n");
                    num(&mut s, p.width);
                    s.push_str(" w\n1 J\n1 j\n");
                    poly_ops(&p.points, false, ph, &mut s);
                    s.push_str("S\nQ\n");
                }
                if let Some(head) = p.head {
                    s.push_str("q\n");
                    for &c in &p.rgba[..3] {
                        num(&mut s, c.clamp(0.0, 1.0));
                        s.push(' ');
                    }
                    s.push_str("rg\n");
                    poly_ops(&head, true, ph, &mut s);
                    s.push_str("f\nQ\n");
                }
            }
            Item::FillPath(fp) => {
                if fp.rgba[3] >= 0.004 {
                    s.push_str("q\n");
                    gs_emitted(&mut s, fp.rgba[3], ctx);
                    for &c in &fp.rgba[..3] {
                        num(&mut s, c.clamp(0.0, 1.0));
                        s.push(' ');
                    }
                    s.push_str("rg\n");
                    for &c in &fp.rgba[..3] {
                        num(&mut s, c.clamp(0.0, 1.0));
                        s.push(' ');
                    }
                    s.push_str("RG\n2 w\n1 J\n1 j\n");
                    for c in &fp.contours {
                        poly_ops(c, true, ph, &mut s);
                    }
                    s.push_str("B\nQ\n");
                }
            }
            Item::Connector(_) => {}
        }
    }
    s.push_str("Q\n");
    s
}

pub fn document_to_pdf(pages: &[Page], doc: &Document) -> Vec<u8> {
    document_to_pdf_with(pages, doc, |_| {})
}

pub fn document_to_pdf_with(
    pages: &[Page],
    doc: &Document,
    on_page: impl Fn(usize) + Sync,
) -> Vec<u8> {
    let mut img_order: Vec<&String> = Vec::new();
    let mut inline: HashMap<&str, &[u8]> = HashMap::new();
    let mut img_seen: BTreeSet<&str> = BTreeSet::new();
    let mut gs_keys: BTreeSet<u16> = BTreeSet::new();

    for page in pages {
        for item in &page.items {
            match item {
                Item::Image(im) => {
                    if img_seen.insert(im.attachment.as_str()) {
                        if let Some(b) = &im.bytes {
                            inline.insert(im.attachment.as_str(), b.as_slice());
                        }
                        img_order.push(&im.attachment);
                    }
                }
                Item::Stroke(st) if st.rgba[3] < 0.95 => {
                    gs_keys.insert(stroke_gs_key(st.rgba[3]));
                }
                Item::Shape(sh) => {
                    if sh.fill[3] < 0.95 {
                        gs_keys.insert(gs_key(sh.fill[3]));
                    }
                    if sh.stroke[3] < 0.95 {
                        gs_keys.insert(gs_key(sh.stroke[3]));
                    }
                }
                Item::Path(p) if p.rgba[3] < 0.95 => {
                    gs_keys.insert(gs_key(p.rgba[3]));
                }
                Item::FillPath(fp) if fp.rgba[3] < 0.95 => {
                    gs_keys.insert(gs_key(fp.rgba[3]));
                }
                _ => {}
            }
        }
    }

    // Decode/re-encode attachment images in parallel.
    let prepared_images = crate::par::map(&img_order, |att| {
        inline
            .get(att.as_str())
            .copied()
            .or_else(|| doc.attachments.get(att.as_str()).map(|b| b.as_slice()))
            .and_then(prepare_image)
    });

    let mut img_obj: HashMap<String, Option<usize>> = HashMap::new();
    let mut img_blobs = Vec::new();
    let mut next_obj = 5usize;
    for (att, prepared) in img_order.iter().zip(prepared_images) {
        match prepared {
            Some(image) => {
                img_obj.insert(att.to_string(), Some(next_obj));
                let mask_obj = image.mask.as_ref().map(|_| next_obj + 1);
                img_blobs.push((next_obj, image, mask_obj));
                next_obj += if mask_obj.is_some() { 2 } else { 1 };
            }
            None => {
                crate::vlog!(1, "asset {att}: image decode failed, embedding skipped");
                img_obj.insert(att.to_string(), None);
            }
        }
    }

    let mut gs_obj: HashMap<u16, usize> = HashMap::new();
    for k in &gs_keys {
        gs_obj.insert(*k, next_obj);
        next_obj += 1;
    }

    let bold_obj = next_obj;
    next_obj += 1;

    let base = next_obj;
    let total = base + pages.len() * 2;

    let ctx = Ctx { img_obj, gs_obj };
    let done = std::sync::atomic::AtomicUsize::new(0);
    let contents: Vec<String> = crate::par::map(pages, |p| {
        let content = page_content(p, &ctx);
        on_page(done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1);
        content
    });

    let mut objs: Vec<Obj> = (0..total).map(|_| Obj::Text(String::new())).collect();
    objs[1] = Obj::Text("<< /Type /Catalog /Pages 2 0 R >>".into());
    let mut kids = String::new();
    for i in 0..pages.len() {
        let _ = write!(kids, "{} 0 R ", base + i * 2);
    }
    objs[2] = Obj::Text(format!(
        "<< /Type /Pages /Kids [{kids}] /Count {} >>",
        pages.len()
    ));
    objs[3] = Obj::Text(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
    );
    objs[bold_obj] = Obj::Text(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>"
            .into(),
    );

    let mut res = format!("<< /Font << /F1 3 0 R /F2 {bold_obj} 0 R >> /XObject <<");
    for (obj, ..) in &img_blobs {
        let _ = write!(res, " /Im{obj} {obj} 0 R");
    }
    res.push_str(" >> /ExtGState <<");
    let mut gs_entries: Vec<(u16, usize)> = ctx.gs_obj.iter().map(|(k, v)| (*k, *v)).collect();
    gs_entries.sort_unstable();
    for (k, obj) in &gs_entries {
        let _ = write!(res, " /GS{k} {obj} 0 R");
    }
    res.push_str(" >> >>");
    objs[4] = Obj::Text(res);

    for (obj, image, mask_obj) in img_blobs {
        let PdfImage {
            w,
            h,
            gray,
            data,
            mask,
        } = image;
        let cs = if gray { "DeviceGray" } else { "DeviceRGB" };
        let (filter, smask) = if let Some((mask_id, alpha)) = mask_obj.zip(mask) {
            let dict = format!(
                "<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray \
                 /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>",
                alpha.len()
            );
            objs[mask_id] = Obj::Stream(dict, alpha);
            ("FlateDecode", format!(" /SMask {mask_id} 0 R"))
        } else {
            ("DCTDecode", String::new())
        };
        let dict = format!(
            "<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /{cs} \
             /BitsPerComponent 8 /Filter /{filter}{smask} /Length {} >>",
            data.len()
        );
        objs[obj] = Obj::Stream(dict, data);
    }

    for (k, obj) in &gs_entries {
        if *k >= 5000 {
            let a = (*k - 5000) as f32 / 1000.0;
            objs[*obj] = Obj::Text(format!(
                "<< /Type /ExtGState /ca {a} /CA {a} /BM /Multiply >>"
            ));
        } else {
            let a = *k as f32 / 1000.0;
            objs[*obj] = Obj::Text(format!("<< /Type /ExtGState /ca {a} /CA {a} >>"));
        }
    }

    for (i, content) in contents.iter().enumerate() {
        objs[base + i * 2] = Obj::Text(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595.28 841.89] \
             /Resources 4 0 R /Contents {} 0 R >>",
            base + i * 2 + 1
        ));
        objs[base + i * 2 + 1] = Obj::Stream(
            format!("<< /Length {} >>", content.len()),
            content.clone().into_bytes(),
        );
    }

    let mut out: Vec<u8> = Vec::with_capacity(1 << 20);
    out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets: Vec<u64> = vec![0; total];
    for i in 1..total {
        offsets[i] = out.len() as u64;
        out.extend_from_slice(format!("{i} 0 obj\n").as_bytes());
        match &objs[i] {
            Obj::Text(t) => out.extend_from_slice(t.as_bytes()),
            Obj::Stream(dict, data) => {
                out.extend_from_slice(dict.as_bytes());
                out.extend_from_slice(b"\nstream\n");
                out.extend_from_slice(data);
                out.extend_from_slice(b"\nendstream");
            }
        }
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref_pos = out.len();
    out.extend_from_slice(format!("xref\n0 {total}\n0000000000 65535 f \n").as_bytes());
    for &off in &offsets[1..total] {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {total} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n")
            .as_bytes(),
    );
    embed_pdf_backgrounds(out, pages, doc)
}

/// Import each [`Item::PdfBackground`] as a Form XObject and draw it under the
/// ink, inside the existing page-space scale transform.
///
/// This keeps notebook backgrounds vector in PDF output: the original page
/// content is copied instead of a JPEG of it, and no rasterization is needed
/// anywhere along the PDF path.
fn embed_pdf_backgrounds(bytes: Vec<u8>, pages: &[Page], doc: &Document) -> Vec<u8> {
    let has_bg = pages
        .iter()
        .any(|p| p.items.iter().any(|i| matches!(i, Item::PdfBackground(_))));
    if !has_bg {
        return bytes;
    }
    let Ok(mut out) = PdfDoc::load_mem(&bytes) else {
        crate::vlog!(
            1,
            "pdf backgrounds: could not re-open ink PDF for embedding"
        );
        return bytes;
    };

    let out_pages = out.get_pages();

    // Load every distinct background attachment (usually one) and its page
    // map once — `get_pages` walks the page tree, so doing it per import is
    // O(pages²). Parsing runs in parallel across attachments.
    let mut att_names: Vec<String> = Vec::new();
    for page in pages {
        for item in &page.items {
            if let Item::PdfBackground(bg) = item
                && !att_names.iter().any(|a| a == &bg.attachment)
            {
                att_names.push(bg.attachment.clone());
            }
        }
    }
    let loaded = crate::par::map(&att_names, |name| {
        doc.attachments
            .get(name)
            .and_then(|att| {
                if let Some(lp) = pdfinput::load_pdf_full(att) {
                    Some(lp)
                } else {
                    crate::vlog!(1, "pdf background {name}: failed to parse PDF");
                    None
                }
            })
            .map(std::sync::Arc::new)
    });
    let srcs: HashMap<&str, std::sync::Arc<pdfinput::LoadedPdf>> = att_names
        .iter()
        .zip(loaded)
        .filter_map(|(name, lp)| lp.map(|lp| (name.as_str(), lp)))
        .collect();

    // Extract each distinct (attachment, page) form in parallel: page object
    // id, bbox, compressed content stream, rotation. The `dst`-mutating part
    // (resource copying + object insertion) merges sequentially below.
    let mut work: Vec<(&str, u64)> = Vec::new();
    let mut work_seen: BTreeSet<(&str, u64)> = BTreeSet::new();
    for page in pages {
        for item in &page.items {
            if let Item::PdfBackground(bg) = item
                && work_seen.insert((bg.attachment.as_str(), bg.pdf_page))
            {
                work.push((bg.attachment.as_str(), bg.pdf_page));
            }
        }
    }
    let preps: Vec<Option<pdfinput::FormPrep>> = crate::par::map(&work, |(att, pg)| {
        srcs.get(att)
            .and_then(|lp| pdfinput::prep_form(lp.as_ref(), *pg as u32))
    });

    // Merge sequentially. `id_maps` is shared per attachment, so resources
    // common to many pages (fonts, images) are copied into `out` only once.
    let mut form_cache: HashMap<(String, u64), (ObjectId, [f32; 4])> = HashMap::new();
    let mut id_maps: HashMap<&str, HashMap<ObjectId, ObjectId>> = HashMap::new();
    for ((att, pg), prep) in work.iter().zip(preps) {
        let Some(prep) = prep else {
            crate::vlog!(1, "pdf background {att}:{pg}: import failed");
            continue;
        };
        let lp = srcs.get(att).expect("prep implies src loaded");
        let map = id_maps.entry(att).or_default();
        if let Some(imported) = pdfinput::finish_form(lp.as_ref(), prep, &mut out, map) {
            form_cache.insert((att.to_string(), *pg), imported);
        }
    }

    for (page_idx, page) in pages.iter().enumerate() {
        let bgs: Vec<&PdfBgEl> = page
            .items
            .iter()
            .filter_map(|i| match i {
                Item::PdfBackground(bg) => Some(bg),
                _ => None,
            })
            .collect();
        if bgs.is_empty() {
            continue;
        }
        let page_no = (page_idx + 1) as u32;
        let Some(&page_id) = out_pages.get(&page_no) else {
            continue;
        };

        let mut draws: Vec<String> = Vec::new();
        for bg in bgs {
            // One entry per marker, even when the import fails, so the
            // remaining backgrounds stay aligned with their markers.
            let mut draw = String::new();
            let key = (bg.attachment.clone(), bg.pdf_page);
            let Some(&(form_id, bbox)) = form_cache.get(&key) else {
                draws.push(draw);
                continue;
            };

            let name = format!("PBg{}", form_id.0);
            if let Err(e) = out.add_xobject(page_id, name.as_bytes(), form_id) {
                crate::vlog!(1, "pdf background: add_xobject failed: {e}");
                draws.push(draw);
                continue;
            }

            let bw = (bbox[2] - bbox[0]).max(1.0);
            let bh = (bbox[3] - bbox[1]).max(1.0);
            draw.push_str("q\n");
            num(&mut draw, bg.w / bw);
            draw.push_str(" 0 0 ");
            num(&mut draw, bg.h / bh);
            draw.push(' ');
            num(&mut draw, bg.x);
            draw.push(' ');
            num(&mut draw, page.height - bg.y - bg.h);
            let _ = write!(draw, " cm\n/{name} Do\nQ\n");
            draws.push(draw);
        }

        if draws.iter().all(|d| d.is_empty()) {
            continue;
        }
        let content = out.get_page_content(page_id);
        let content_str = String::from_utf8_lossy(&content);
        let new_content = place_backgrounds(&content_str, &draws);
        if let Err(e) = out.change_page_content(page_id, new_content.into_bytes()) {
            crate::vlog!(1, "pdf background: change_page_content failed: {e}");
        }
    }

    let mut buf = Vec::new();
    match out.save_to(&mut buf) {
        Ok(()) => buf,
        Err(e) => {
            crate::vlog!(1, "pdf backgrounds: save failed: {e}");
            bytes
        }
    }
}

/// Splice each background's draw operators in at its [`PDF_BG_MARKER`], so the
/// background keeps the z-order the item list gave it (above the paper
/// rectangles, below the ink). Falls back to painting them under everything if
/// a marker went missing.
fn place_backgrounds(content: &str, draws: &[String]) -> String {
    let extra: usize = draws.iter().map(String::len).sum();
    let mut out = String::with_capacity(content.len() + extra);
    let mut rest = content;
    let mut placed = 0;
    while placed < draws.len() {
        let Some(pos) = rest.find(PDF_BG_MARKER) else {
            break;
        };
        out.push_str(&rest[..pos]);
        out.push_str(&draws[placed]);
        rest = &rest[pos + PDF_BG_MARKER.len()..];
        placed += 1;
    }
    if placed == draws.len() {
        out.push_str(rest);
        return out;
    }
    insert_after_white_fill(content, &draws.concat())
}

/// Insert `prefix` after the white page fill so backgrounds sit under ink but
/// above the blank page paint.
fn insert_after_white_fill(content: &str, prefix: &str) -> String {
    const MARKER: &str = "1 1 1 rg\n";
    const END: &str = "f\nQ\n";
    if let Some(i) = content.find(MARKER)
        && let Some(rel) = content[i..].find(END)
    {
        let at = i + rel + END.len();
        let mut s = String::with_capacity(content.len() + prefix.len());
        s.push_str(&content[..at]);
        s.push_str(prefix);
        s.push_str(&content[at..]);
        return s;
    }
    // Fallback: paint backgrounds at the start of the content stream.
    let mut s = String::with_capacity(content.len() + prefix.len());
    s.push_str(prefix);
    s.push_str(content);
    s
}
