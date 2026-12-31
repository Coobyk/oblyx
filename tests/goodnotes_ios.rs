use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};

use anyhow::{Context, Result, bail};
use oblyx::bv4::decompress_bv4;
use oblyx::doc::{
    ConnectorEl, Document, FillPathEl, GN_DPI_SCALE, ImageEl, Item, Page, PathEl, PdfBgEl, ShapeEl,
    ShapeKind, Sticky, Stroke, TextBox,
};
use oblyx::pb::{bytes_of, parse, records, varint_of};
use oblyx::tpl::{STROKE_FORMAT, decode_tpl};

fn zip_entries(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>, zip::CompressionMethod)>> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).context("open goodnotes zip")?;
    let mut out = Vec::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry.name().to_string();
        let method = entry.compression();
        let mut data = Vec::new();
        entry.read_to_end(&mut data)?;
        out.push((name, data, method));
    }
    Ok(out)
}

fn entry_map(entries: &[(String, Vec<u8>, zip::CompressionMethod)]) -> HashMap<&str, &[u8]> {
    entries
        .iter()
        .map(|(name, data, _)| (name.as_str(), data.as_slice()))
        .collect()
}

fn index_entries(raw: &[u8]) -> Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    for rec in records(raw)? {
        let fields = parse(rec)?;
        let (Some(uuid), Some(path)) = (bytes_of(&fields, 1), bytes_of(&fields, 2)) else {
            bail!("index record missing uuid/path");
        };
        out.push((
            String::from_utf8(uuid.to_vec())?,
            String::from_utf8(path.to_vec())?,
        ));
    }
    Ok(out)
}

fn valid_uuid(uuid: &str) -> bool {
    uuid.len() == 36
        && uuid.chars().filter(|c| *c == '-').count() == 4
        && uuid
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '-')
}

fn uuid_prev(uuid: &str) -> String {
    let (head, last) = uuid.rsplit_once('-').unwrap();
    let (prefix, byte) = last.split_at(last.len() - 2);
    let b = u8::from_str_radix(byte, 16).unwrap().wrapping_sub(1);
    format!("{head}-{prefix}{b:02X}")
}

fn jpeg_dimensions(jpeg: &[u8]) -> Option<(u16, u16)> {
    if !jpeg.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut pos = 2;
    while pos + 9 < jpeg.len() {
        if jpeg[pos] != 0xFF {
            pos += 1;
            continue;
        }
        let marker = jpeg[pos + 1];
        pos += 2;
        if marker == 0xD8 || marker == 0xD9 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if pos + 2 > jpeg.len() {
            return None;
        }
        let len = u16::from_be_bytes([jpeg[pos], jpeg[pos + 1]]) as usize;
        if len < 2 || pos + len > jpeg.len() {
            return None;
        }
        if (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            let height = u16::from_be_bytes([jpeg[pos + 3], jpeg[pos + 4]]);
            let width = u16::from_be_bytes([jpeg[pos + 5], jpeg[pos + 6]]);
            return Some((width, height));
        }
        pos += len;
    }
    None
}

fn make_stroke(x0: f32, y0: f32) -> Stroke {
    Stroke {
        points: vec![[x0, y0], [x0 + 35.0, y0 + 8.0], [x0 + 80.0, y0 - 4.0]],
        width: 2.25,
        rgba: [0.1, 0.2, 0.8, 1.0],
        dash: None,
        parented: false,
    }
}

fn assert_container_layout(
    entries: &[(String, Vec<u8>, zip::CompressionMethod)],
    page_count: usize,
) -> Result<()> {
    assert_eq!(entries.len(), page_count + 7);
    for (i, (name, _, method)) in entries.iter().enumerate() {
        if i < page_count {
            assert!(
                name.starts_with("notes/"),
                "entry {i} should be a note: {name}"
            );
            assert_eq!(*method, zip::CompressionMethod::Deflated);
        } else if i == page_count {
            assert!(
                name.starts_with("attachments/"),
                "entry {i} should be an attachment: {name}"
            );
            assert_eq!(*method, zip::CompressionMethod::Stored);
        }
    }
    let tail: Vec<&str> = entries[page_count + 1..]
        .iter()
        .map(|(name, _, _)| name.as_str())
        .collect();
    assert_eq!(
        tail,
        [
            "index.events.pb",
            "index.notes.pb",
            "index.attachments.pb",
            "index.search.pb",
            "schema.pb",
            "thumbnail.jpg"
        ]
    );
    for (name, _, method) in entries.iter().skip(page_count + 1) {
        let expected = if name == "thumbnail.jpg" {
            zip::CompressionMethod::Stored
        } else {
            zip::CompressionMethod::Deflated
        };
        assert_eq!(*method, expected, "wrong compression for {name}");
    }
    assert!(!entries.iter().any(|(n, _, _)| n == "document.info.pb"));
    assert!(!entries.iter().any(|(n, _, _)| n.starts_with("search/")));
    Ok(())
}

fn validate_events(
    events_raw: &[u8],
    page_uuids: &[String],
    attachment_uuids: &HashSet<String>,
    expected_pages: usize,
    expected_attachment_events: usize,
) -> Result<()> {
    let mut document_events = 0;
    let mut attachment_events = 0;
    let mut template_events = 0;
    let mut page_events = 0;
    let mut notes_events = 0;
    let mut ordering = Vec::new();
    let page_prevs: HashSet<String> = page_uuids.iter().map(|u| uuid_prev(u)).collect();
    let pages: HashSet<&str> = page_uuids.iter().map(String::as_str).collect();

    for rec in records(events_raw)? {
        let outer = parse(rec)?;
        let outer_uuid = bytes_of(&outer, 1)
            .map(|u| String::from_utf8(u.to_vec()).unwrap())
            .unwrap_or_default();
        if let Some(inner_raw) = bytes_of(&outer, 30) {
            document_events += 1;
            let inner = parse(inner_raw)?;
            assert_eq!(varint_of(&inner, 20), Some(24));
            assert_eq!(bytes_of(&inner, 9), Some(b"auto".as_slice()));
        }
        if let Some(inner_raw) = bytes_of(&outer, 6) {
            attachment_events += 1;
            let inner = parse(inner_raw)?;
            assert_eq!(varint_of(&inner, 16), Some(24));
            assert!(attachment_uuids.contains(&outer_uuid));
            assert_eq!(bytes_of(&inner, 1), Some(outer_uuid.as_bytes()));
            assert_eq!(bytes_of(&inner, 2), Some(outer_uuid.as_bytes()));
        }
        if let Some(inner_raw) = bytes_of(&outer, 2) {
            template_events += 1;
            let inner = parse(inner_raw)?;
            assert_eq!(varint_of(&inner, 21), Some(24));
            let att = bytes_of(&inner, 4)
                .map(|u| String::from_utf8(u.to_vec()).unwrap())
                .unwrap_or_default();
            assert!(
                attachment_uuids.contains(&att),
                "template references missing attachment {att}"
            );
        }
        if let Some(inner_raw) = bytes_of(&outer, 54) {
            page_events += 1;
            let inner = parse(inner_raw)?;
            assert_eq!(varint_of(&inner, 15), Some(24));
            assert!(
                page_prevs.contains(&outer_uuid),
                "binding outer uuid is not page-1"
            );
            let bound = bytes_of(&inner, 2)
                .map(|u| String::from_utf8(u.to_vec()).unwrap())
                .unwrap_or_default();
            assert_eq!(bound, outer_uuid);
            let order_msg = bytes_of(&inner, 4).and_then(|m| parse(m).ok()).unwrap();
            let rank = String::from_utf8(bytes_of(&order_msg, 1).unwrap().to_vec())?;
            ordering.push(rank);
        }
        if let Some(inner_raw) = bytes_of(&outer, 102) {
            notes_events += 1;
            let inner = parse(inner_raw)?;
            assert_eq!(varint_of(&inner, 15), Some(24));
            assert!(pages.contains(outer_uuid.as_str()));
            let page = bytes_of(&inner, 1)
                .map(|u| String::from_utf8(u.to_vec()).unwrap())
                .unwrap_or_default();
            assert_eq!(page, outer_uuid);
        }
    }

    assert_eq!(document_events, 1);
    assert_eq!(attachment_events, expected_attachment_events);
    assert!(template_events >= 1);
    assert_eq!(page_events, expected_pages);
    assert_eq!(notes_events, expected_pages);
    assert_eq!(ordering.len(), expected_pages);
    for (i, rank) in ordering.iter().enumerate() {
        assert_eq!(rank, &format!("4Ka{:04}", i + 1));
    }
    Ok(())
}

fn validate_stroke_pairs(
    page_blob: &[u8],
    expected_strokes: usize,
    attachment_uuids: &HashSet<String>,
) -> Result<usize> {
    let recs = records(page_blob)?;
    assert_eq!(recs.len() % 2, 0);
    let mut strokes = 0;
    for (pair_idx, pair) in recs.chunks(2).enumerate() {
        let ordinal = (pair_idx + 1) as u64;
        let wrapper = parse(pair[0])?;
        assert_eq!(varint_of(&wrapper, 9), Some(ordinal));
        assert_eq!(varint_of(&wrapper, 14), Some(5381));
        assert_eq!(varint_of(&wrapper, 16), Some(24));
        let wrapper_clock = bytes_of(&wrapper, 2).context("wrapper clock")?;

        let content = parse(pair[1])?;
        if let Some(inner_raw) = bytes_of(&content, 7) {
            strokes += 1;
            let inner = parse(inner_raw)?;
            assert_eq!(bytes_of(&inner, 15), Some(wrapper_clock));
            assert_eq!(bytes_of(&inner, 6), Some(b"".as_slice()));
            assert_eq!(bytes_of(&inner, 9), Some(b"".as_slice()));
            assert_eq!(bytes_of(&inner, 20), Some(b"".as_slice()));
            assert_eq!(varint_of(&inner, 21), Some(24));

            let zindex = parse(bytes_of(&inner, 7).context("stroke zindex")?)?;
            let zinner = parse(bytes_of(&zindex, 1).context("nested zindex")?)?;
            assert_eq!(varint_of(&zinner, 1), Some(ordinal));
            assert!(varint_of(&zinner, 2).is_some());

            let blob = bytes_of(&inner, 2).context("stroke blob")?;
            assert!(blob.starts_with(b"bv41"), "stroke blob is not bv41");
            assert!(blob.ends_with(b"bv4$"), "stroke blob is not terminated");
            let tpl = decompress_bv4(blob)?;
            let (fmt, values) = decode_tpl(&tpl)?;
            assert_eq!(fmt, STROKE_FORMAT);
            assert_eq!(values[0].as_u32(), 2, "TPL version");
            assert_eq!(values[5].as_u32(), 1, "round line cap");
        } else if let Some(inner_raw) = bytes_of(&content, 1) {
            let inner = parse(inner_raw)?;
            assert_eq!(bytes_of(&inner, 15), Some(wrapper_clock));
            assert!(bytes_of(&inner, 3).is_some(), "image missing actualRect");
            assert!(varint_of(&inner, 6).is_some(), "image missing format");
            assert_eq!(varint_of(&inner, 18), Some(24));
            let zindex = parse(bytes_of(&inner, 5).context("image zindex")?)?;
            let zinner = parse(bytes_of(&zindex, 1).context("nested image zindex")?)?;
            assert_eq!(varint_of(&zinner, 1), Some(ordinal));
            let att = bytes_of(&inner, 4)
                .map(|u| String::from_utf8(u.to_vec()).unwrap())
                .unwrap_or_default();
            assert!(
                attachment_uuids.contains(&att),
                "image references missing attachment {att}"
            );
        }
    }
    assert_eq!(strokes, expected_strokes);
    Ok(strokes)
}

fn assert_roundtrip_strokes(bytes: Vec<u8>, expected: &[usize]) -> Result<Document> {
    let doc = Document::from_bytes(bytes)?;
    assert_eq!(doc.schema, 24);
    assert_eq!(doc.pages.len(), expected.len());
    for (page, count) in doc.pages.iter().zip(expected) {
        let decoded = doc.decode_page(page, false)?;
        let strokes = decoded
            .items
            .iter()
            .filter(|item| matches!(item, Item::Stroke(_)))
            .count();
        assert_eq!(&strokes, count);
    }
    Ok(doc)
}

#[test]
fn plain_single_and_multi_page_notebooks_match_ios_schema24() -> Result<()> {
    for page_count in [1usize, 2usize] {
        let doc = Document::empty();
        let pages: Vec<Page> = (0..page_count)
            .map(|i| Page {
                uuid: format!("plain-{i}"),
                width: 612.0,
                height: 792.0,
                items: (0..=i)
                    .map(|j| {
                        Item::Stroke(make_stroke(40.0 + j as f32 * 20.0, 80.0 + j as f32 * 30.0))
                    })
                    .collect(),
            })
            .collect();
        let expected_strokes: Vec<usize> = pages
            .iter()
            .map(|p| {
                p.items
                    .iter()
                    .filter(|item| matches!(item, Item::Stroke(_)))
                    .count()
            })
            .collect();
        let bytes = oblyx::goodnotes_write::write_goodnotes_to_vec(&pages, &doc)?;
        let entries = zip_entries(&bytes)?;
        assert_container_layout(&entries, page_count)?;
        let map = entry_map(&entries);

        assert_eq!(map["schema.pb"], &[0x08, 0x18]);
        assert!(map["index.search.pb"].is_empty());
        let thumbnail = map["thumbnail.jpg"];
        assert!(thumbnail.starts_with(&[0xFF, 0xD8]));
        assert!(thumbnail.ends_with(&[0xFF, 0xD9]));
        let (thumb_w, _) = jpeg_dimensions(thumbnail).context("thumbnail dimensions")?;
        assert!(thumb_w >= 100, "thumbnail width {thumb_w}");

        let notes_index = index_entries(map["index.notes.pb"])?;
        let atts_index = index_entries(map["index.attachments.pb"])?;
        assert_eq!(notes_index.len(), page_count);
        assert_eq!(
            atts_index.len(),
            1,
            "plain pages share one blank-paper PDF attachment"
        );
        let page_uuids: Vec<String> = notes_index.iter().map(|(u, _)| u.clone()).collect();
        let attachment_uuids: HashSet<String> = atts_index.iter().map(|(u, _)| u.clone()).collect();
        for (uuid, path) in &notes_index {
            assert!(valid_uuid(uuid));
            assert_eq!(path, &format!("notes/{uuid}"));
            assert!(map.contains_key(path.as_str()));
        }
        for (uuid, path) in &atts_index {
            assert!(valid_uuid(uuid));
            assert_eq!(path, &format!("attachments/{uuid}"));
            assert!(map.contains_key(path.as_str()));
            assert!(map[path.as_str()].starts_with(b"%PDF-"));
        }

        validate_events(
            map["index.events.pb"],
            &page_uuids,
            &attachment_uuids,
            page_count,
            1,
        )?;
        for ((_, path), expected) in notes_index.iter().zip(&expected_strokes) {
            validate_stroke_pairs(map[path.as_str()], *expected, &attachment_uuids)?;
        }
        assert_roundtrip_strokes(bytes, &expected_strokes)?;
    }
    Ok(())
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn pdf_num(v: f32) -> String {
    let mut s = format!("{v:.2}");
    while s.contains('.') && s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    s
}

fn minimal_pdf(width: f32, height: f32) -> Vec<u8> {
    let w = pdf_num(width);
    let h = pdf_num(height);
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

#[test]
fn pdf_background_and_image_attachment_uuids_are_consistent() -> Result<()> {
    let pdf_w = 595.0;
    let pdf_h = 842.0;
    let page_w = pdf_w * GN_DPI_SCALE;
    let page_h = pdf_h * GN_DPI_SCALE;
    let pdf = minimal_pdf(pdf_w, pdf_h);
    let png = unhex(
        "89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000d4944415478da63fcffc0500f000487018084a631210000000049454e44ae426082",
    );

    let mut doc = Document::empty();
    doc.insert_attachment("source-pdf", pdf.clone());
    doc.insert_attachment("image-key", png.clone());
    let page = Page {
        uuid: "pdf-page".into(),
        width: page_w,
        height: page_h,
        items: vec![
            Item::PdfBackground(PdfBgEl {
                attachment: "source-pdf".into(),
                pdf_page: 1,
                x: 0.0,
                y: 0.0,
                w: page_w,
                h: page_h,
                src_w: pdf_w,
                src_h: pdf_h,
            }),
            Item::Image(ImageEl {
                attachment: "image-key".into(),
                x: 100.0,
                y: 120.0,
                w: 200.0,
                h: 100.0,
                rotation: 0.0,
                from_frame: false,
                bytes: None,
            }),
            Item::Stroke(make_stroke(50.0, 70.0)),
        ],
    };
    let bytes = oblyx::goodnotes_write::write_goodnotes_to_vec(&[page], &doc)?;
    let entries = zip_entries(&bytes)?;
    let map = entry_map(&entries);
    let notes_index = index_entries(map["index.notes.pb"])?;
    let atts_index = index_entries(map["index.attachments.pb"])?;
    assert_eq!(atts_index.len(), 2);
    let page_uuids: Vec<String> = notes_index.iter().map(|(u, _)| u.clone()).collect();
    let attachment_uuids: HashSet<String> = atts_index.iter().map(|(u, _)| u.clone()).collect();

    let mut pdf_uuid = None;
    let mut image_uuid = None;
    for (uuid, path) in &atts_index {
        let data = map[path.as_str()];
        if data.starts_with(b"%PDF-") {
            assert_eq!(data, pdf.as_slice());
            pdf_uuid = Some(uuid.clone());
        } else {
            assert_eq!(data, png.as_slice());
            image_uuid = Some(uuid.clone());
        }
    }
    let pdf_uuid = pdf_uuid.context("missing pdf attachment")?;
    let image_uuid = image_uuid.context("missing image attachment")?;

    validate_events(map["index.events.pb"], &page_uuids, &attachment_uuids, 1, 2)?;
    validate_stroke_pairs(map[notes_index[0].1.as_str()], 1, &attachment_uuids)?;

    let events = records(map["index.events.pb"])?;
    let template = events
        .iter()
        .filter_map(|rec| parse(rec).ok())
        .find_map(|fields| bytes_of(&fields, 2).and_then(|m| parse(m).ok()))
        .context("missing template event")?;
    assert_eq!(bytes_of(&template, 4), Some(pdf_uuid.as_bytes()));
    assert_eq!(varint_of(&template, 5), Some(1));

    let reopened = assert_roundtrip_strokes(bytes, &[1])?;
    assert_eq!(reopened.attachments.len(), 2);
    let decoded = reopened.decode_page(&reopened.pages[0], false)?;
    assert!(decoded.items.iter().any(|item| matches!(
        item,
        Item::PdfBackground(bg) if bg.attachment == pdf_uuid && bg.pdf_page == 1
    )));
    assert!(decoded.items.iter().any(|item| matches!(
        item,
        Item::Image(img) if img.attachment == image_uuid
    )));
    Ok(())
}

#[test]
fn mixed_non_stroke_items_have_consistent_envelopes_and_roundtrip() -> Result<()> {
    let doc = Document::empty();
    let shape_defaults = |kind, x, y, w, h| ShapeEl {
        kind,
        x,
        y,
        w,
        h,
        points: Vec::new(),
        rotation: 0.0,
        fill: [0.2, 0.6, 0.9, 0.6],
        stroke: [0.1, 0.2, 0.3, 1.0],
        width: 2.0,
        dash: None,
        radius: 0.0,
        uuid: None,
        from_f9: false,
    };
    let page = Page {
        uuid: "mixed".into(),
        width: 612.0,
        height: 792.0,
        items: vec![
            Item::Shape(shape_defaults(ShapeKind::Rect, 40.0, 40.0, 90.0, 60.0)),
            Item::Shape(shape_defaults(ShapeKind::Ellipse, 240.0, 100.0, 40.0, 30.0)),
            Item::Shape(shape_defaults(ShapeKind::Triangle, 340.0, 40.0, 80.0, 70.0)),
            Item::Shape({
                let mut shape = shape_defaults(ShapeKind::Polygon, 450.0, 40.0, 90.0, 70.0);
                shape.points = vec![[450.0, 40.0], [540.0, 55.0], [510.0, 110.0], [460.0, 100.0]];
                shape
            }),
            Item::Sticky(Sticky {
                x: 60.0,
                y: 180.0,
                w: 120.0,
                h: 90.0,
                rgb: [0.9, 0.8, 0.2],
            }),
            Item::Text(TextBox {
                x: 220.0,
                y: 210.0,
                size: 18.0,
                text: "schema-24 text".into(),
                font: None,
                rgb: [0.1, 0.1, 0.1],
                bold: false,
            }),
            Item::Path(PathEl {
                points: vec![[60.0, 360.0], [140.0, 390.0], [210.0, 370.0]],
                head: None,
                width: 2.0,
                rgba: [0.8, 0.1, 0.1, 1.0],
            }),
            Item::FillPath(FillPathEl {
                contours: vec![vec![
                    [260.0, 350.0],
                    [340.0, 350.0],
                    [300.0, 420.0],
                    [260.0, 350.0],
                ]],
                rgba: [0.1, 0.8, 0.2, 0.5],
            }),
            Item::Connector(ConnectorEl {
                a: "a".into(),
                b: "b".into(),
                anchor: [480.0, 360.0],
                width: 1.5,
                rgba: [0.2, 0.2, 0.8, 1.0],
            }),
        ],
    };

    let bytes = oblyx::goodnotes_write::write_goodnotes_to_vec(&[page], &doc)?;
    let entries = zip_entries(&bytes)?;
    let map = entry_map(&entries);
    let notes_index = index_entries(map["index.notes.pb"])?;
    let atts_index = index_entries(map["index.attachments.pb"])?;
    let attachment_uuids: HashSet<String> = atts_index.iter().map(|(u, _)| u.clone()).collect();
    validate_stroke_pairs(map[notes_index[0].1.as_str()], 3, &attachment_uuids)?;

    let mut wrapper_ordinals = Vec::new();
    for pair in records(map[notes_index[0].1.as_str()])?.chunks(2) {
        let wrapper = parse(pair[0])?;
        let clock = bytes_of(&wrapper, 2).context("wrapper clock")?;
        wrapper_ordinals.push(varint_of(&wrapper, 9).context("wrapper ordinal")?);
        let fields = parse(pair[1])?;
        let content = fields
            .iter()
            .find(|field| matches!(field.num, 1 | 7 | 9 | 20 | 21))
            .context("content record")?;
        let oblyx::pb::Wire::Bytes(inner_raw) = content.wire else {
            bail!("content is not bytes");
        };
        let inner = parse(inner_raw)?;
        let version_clock = bytes_of(&inner, 15).or_else(|| bytes_of(&inner, 3));
        assert_eq!(
            version_clock,
            Some(clock),
            "content clock differs from wrapper"
        );
        let schema = varint_of(&inner, 21)
            .or_else(|| varint_of(&inner, 18))
            .or_else(|| varint_of(&inner, 2));
        assert_eq!(schema, Some(24), "content schema is not 24");
        let has_zindex = bytes_of(&inner, 3).is_some()
            || bytes_of(&inner, 5).is_some()
            || bytes_of(&inner, 7).is_some();
        assert!(has_zindex, "content missing nested NotesZIndex");
    }
    let expected_ordinals: Vec<u64> = (1..=9).collect();
    assert_eq!(wrapper_ordinals, expected_ordinals);

    let reopened = Document::from_bytes(bytes)?;
    let decoded = reopened.decode_page(&reopened.pages[0], false)?;
    assert_eq!(
        decoded
            .items
            .iter()
            .filter(|item| matches!(item, Item::Shape(_)))
            .count(),
        4
    );
    assert!(decoded.items.iter().any(|item| matches!(
        item,
        Item::Shape(shape) if shape.kind == ShapeKind::Ellipse
    )));
    assert!(decoded.items.iter().any(|item| matches!(
        item,
        Item::Shape(shape) if shape.kind == ShapeKind::Polygon
    )));
    assert!(decoded.items.iter().any(|item| matches!(
        item,
        Item::Sticky(sticky) if sticky.w == 120.0 && sticky.h == 90.0
    )));
    assert!(decoded.items.iter().any(|item| matches!(
        item,
        Item::Text(text) if text.text == "schema-24 text"
    )));
    assert_eq!(
        decoded
            .items
            .iter()
            .filter(|item| matches!(item, Item::Stroke(_)))
            .count(),
        3
    );
    Ok(())
}
