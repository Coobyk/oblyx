//! Synthetic-only fixture. The notebook that exposed this bug is private.
use oblyx::bv4::compress_bv4;
use oblyx::doc::{Document, Item, PageSource};
use oblyx::pbw::{sub_msg, write_bytes_field, write_f32_field, write_record};
use oblyx::render::{pdf, png, svg};
use oblyx::tpl::VECTOR_FORMAT;

const TILE: &str = "00000000-0000-4000-8000-000000000005";
const OBJECT: &str = "00000000-0000-4000-8000-000000000007";

fn tape_records() -> Vec<u8> {
    fn u16_array(buf: &mut Vec<u8>, array: &[u16]) {
        buf.extend((array.len() as u32).to_le_bytes());
        buf.extend(array.iter().flat_map(|x| x.to_le_bytes()));
    }
    fn point_array(buf: &mut Vec<u8>, array: &[f32]) {
        buf.extend((array.len() as u32).to_le_bytes());
        buf.extend(array.iter().flat_map(|x| x.to_le_bytes()));
    }
    let mut tpl = b"tpl\0\0\0\0\0".to_vec();
    tpl.extend(VECTOR_FORMAT.as_bytes());
    tpl.push(0);
    tpl.extend(2u16.to_le_bytes());
    u16_array(&mut tpl, &[4, 5]);
    point_array(&mut tpl, &[20., 20., 10., 0.]);
    point_array(&mut tpl, &[]);
    // One outlined patch, with command 6 metadata in two positions.
    u16_array(&mut tpl, &[6]);
    u16_array(&mut tpl, &[0, 6, 2, 2, 6, 2]);
    point_array(&mut tpl, &[20., 20.]);
    point_array(&mut tpl, &[]);
    point_array(
        &mut tpl,
        &[
            30., 15., 60., 15., 80., 20., 75., 24., 70., 45., 65., 50., 50., 48., 25., 58., 20.,
            50.,
        ],
    );
    point_array(&mut tpl, &[]);
    u16_array(&mut tpl, &[1, 1]);
    let len = tpl.len() as u32;
    tpl[4..8].copy_from_slice(&len.to_le_bytes());

    let mut content = Vec::new();
    sub_msg(7, |stroke| {
        write_bytes_field(stroke, 1, OBJECT.as_bytes());
        write_bytes_field(stroke, 2, &compress_bv4(&tpl));
        sub_msg(4, |rgba| {
            write_f32_field(rgba, 1, 0.5);
            write_f32_field(rgba, 2, 0.25);
            write_f32_field(rgba, 3, 0.125);
            write_f32_field(rgba, 4, 1.0);
        })(stroke);
        sub_msg(
            20,
            sub_msg(2, |texture| {
                write_bytes_field(texture, 1, TILE.as_bytes());
                sub_msg(3, |origin| {
                    write_f32_field(origin, 1, 20.0);
                    write_f32_field(origin, 2, 20.0);
                })(texture);
                write_f32_field(texture, 4, 10.0);
            }),
        )(stroke);
    })(&mut content);
    let mut records = Vec::new();
    write_record(&mut records, &content);
    records
}

fn sample() -> (Document, PageSource) {
    let mut doc = Document::empty();
    let mut tile = tiny_skia::Pixmap::new(4, 4).unwrap();
    for (i, pixel) in tile.pixels_mut().iter_mut().enumerate() {
        *pixel = if i % 4 < 2 {
            tiny_skia::ColorU8::from_rgba(220, 40, 35, 255)
        } else {
            tiny_skia::ColorU8::from_rgba(40, 75, 235, 255)
        }
        .premultiply();
    }
    doc.insert_attachment(TILE, tile.encode_png().unwrap());
    (
        doc,
        PageSource {
            uuid: OBJECT.to_owned(),
            data: tape_records(),
        },
    )
}

#[test]
fn textured_tape_repeats_inside_its_outline_and_preserves_alpha() -> anyhow::Result<()> {
    let (doc, src) = sample();
    let mut page = doc.decode_page(&src, false)?;
    page.width = 100.;
    page.height = 70.;
    let [Item::Image(im)] = &page.items[..] else {
        panic!("expected one tape overlay")
    };
    let overlay = tiny_skia::Pixmap::decode_png(im.bytes.as_ref().unwrap())?;
    assert_eq!(
        overlay.pixel(0, 0).unwrap().alpha(),
        0,
        "outline corners stay transparent"
    );
    let png = tiny_skia::Pixmap::decode_png(&png::page_to_png(&page, &doc, 1.)?)?;
    let at = |x| png.pixel(x, 32).unwrap();
    assert!(at(25).red() > at(25).blue());
    assert!(at(35).blue() > at(35).red());
    assert_eq!(at(25), at(45), "repeat uses the encoded tile width");
    assert_eq!(at(10).red(), 255);
    assert!(svg::page_to_svg(&page, &doc, 100.).contains("data:image/png;base64,"));
    let pdf = pdf::document_to_pdf(std::slice::from_ref(&page), &doc);
    assert!(
        lopdf::Document::load_mem(&pdf)?
            .objects
            .values()
            .any(|o| { o.as_stream().is_ok_and(|s| s.dict.has(b"SMask")) })
    );

    let archive =
        oblyx::goodnotes_write::write_goodnotes_to_vec(std::slice::from_ref(&page), &doc)?;
    let roundtrip = Document::from_bytes(archive)?;
    let page_again = roundtrip.decode_page(&roundtrip.pages[0], false)?;
    assert!(page_again.items.iter().any(
        |i| matches!(i, Item::Image(im) if roundtrip.attachments.contains_key(&im.attachment))
    ));
    let ntb = oblyx::ntb_write::write_ntb_to_vec(&[page], &doc, "Synthetic tape")?;
    let ntb = oblyx::ntb::parse_bytes(&ntb)?;
    assert!(
        ntb.blocks
            .iter()
            .any(|b| b.kind == 1 && b.asset_hash.is_some())
    );
    assert!(
        ntb.assets
            .iter()
            .any(|(_, data)| data.starts_with(b"\x89PNG"))
    );
    Ok(())
}

#[test]
fn missing_texture_keeps_an_opaque_silhouette() -> anyhow::Result<()> {
    let (_, src) = sample();
    let doc = Document::empty();
    let mut page = doc.decode_page(&src, false)?;
    page.width = 100.;
    page.height = 70.;
    let pix = tiny_skia::Pixmap::decode_png(&png::page_to_png(&page, &doc, 1.)?)?;
    let inside = pix.pixel(40, 32).unwrap();
    assert_eq!([inside.red(), inside.green(), inside.blue()], [128, 64, 32]);
    assert_eq!(pix.pixel(10, 32).unwrap().red(), 255);
    Ok(())
}
