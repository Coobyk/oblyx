// Write a synthetic freeform handwriting notebook for the wasm harness:
//   cargo run --example hw_fixture -- web/hw-fixture.goodnotes
// The fixture is intentionally template-independent: continuous prose-like
// squiggles are written on ordinary blank pages, with slight slopes, descenders,
// i-dots and t-crosses.
use std::env;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use oblyx::doc::{Document, Item, PAGE_H, PAGE_W, Page, Stroke};

fn ink(points: Vec<[f32; 2]>, width: f32) -> Item {
    Item::Stroke(Stroke {
        points,
        width,
        rgba: [0.05, 0.05, 0.08, 1.0],
        dash: None,
        parented: false,
    })
}

fn advance(ch: char, xh: f32) -> f32 {
    match ch {
        'i' | 'l' | 'j' | '.' | ',' | '\'' | ':' | ';' | '!' => xh * 0.42,
        'm' | 'w' | 'M' | 'W' => xh * 1.0,
        c if c.is_ascii_uppercase() || c.is_ascii_digit() => xh * 0.78,
        _ => xh * 0.68,
    }
}

fn write_prose_line(
    items: &mut Vec<Item>,
    x0: f32,
    baseline: f32,
    slope: f32,
    xh: f32,
    text: &str,
) {
    let y = |x: f32, rel: f32| baseline + slope * x + rel;
    let mut x = x0;
    for word in text.split_whitespace() {
        let mut pts = vec![[x, y(x, 0.0)]];
        let mut pen = x;
        for ch in word.chars() {
            let adv = advance(ch, xh);
            let high = if ch.is_ascii_uppercase() || ch.is_ascii_digit() || "bdfhklt".contains(ch) {
                -xh * 1.22
            } else if matches!(ch, '.' | ',' | '\'' | ':' | ';' | '!') {
                -xh * 0.28
            } else {
                -xh * 0.78
            };
            pts.push([pen + adv * 0.2, y(pen + adv * 0.2, high * 0.72)]);
            pts.push([pen + adv * 0.45, y(pen + adv * 0.45, high)]);
            pts.push([pen + adv * 0.62, y(pen + adv * 0.62, -xh * 0.2)]);
            if "gjpqy".contains(ch) {
                pts.push([pen + adv * 0.76, y(pen + adv * 0.76, xh * 0.52)]);
                pts.push([pen + adv * 0.92, y(pen + adv * 0.92, -xh * 0.1)]);
            }
            pen += adv;
            pts.push([pen, y(pen, 0.0)]);
            if matches!(ch, 'i' | 'j') {
                items.push(ink(
                    vec![
                        [pen - adv * 0.44, y(pen - adv * 0.44, -xh * 1.27)],
                        [pen - adv * 0.38, y(pen - adv * 0.38, -xh * 1.25)],
                    ],
                    1.45,
                ));
            }
            if ch == 't' {
                items.push(ink(
                    vec![
                        [pen - adv * 0.72, y(pen - adv * 0.72, -xh * 0.82)],
                        [pen - adv * 0.16, y(pen - adv * 0.16, -xh * 0.84)],
                    ],
                    1.35,
                ));
            }
        }
        items.push(ink(pts, 1.9));
        x = pen + xh * 0.62;
    }
}

fn fake_freeform_pages() -> Vec<Page> {
    let lines = [
        "the quick brown fox jumps over",
        "a lazy dog near the riverbank",
        "Pack my box with five dozen",
        "liquor jugs on Tuesday, June 12.",
        "Bright vixens jump while dozy",
        "fowl quack near the old pump.",
        "We measured 34 notebooks before",
        "breakfast, then hiked by the lake.",
    ];
    let mut pages: Vec<Page> = (1..=2)
        .map(|n| Page {
            uuid: format!("fake-{n}"),
            items: Vec::new(),
            width: PAGE_W,
            height: PAGE_H,
        })
        .collect();
    for (i, text) in lines.iter().enumerate() {
        let page = i / 4;
        let row = i % 4;
        let baseline = 170.0 + row as f32 * 52.0;
        let slope = match row {
            1 => 0.012,
            2 => -0.01,
            _ => 0.0,
        };
        write_prose_line(&mut pages[page].items, 76.0, baseline, slope, 13.0, text);
    }
    pages
}

fn main() -> Result<()> {
    let out = env::args()
        .nth(1)
        .unwrap_or_else(|| "web/hw-fixture.goodnotes".to_string());
    let pages = fake_freeform_pages();
    let doc = Document::empty();
    let bytes = oblyx::goodnotes_write::write_goodnotes_to_vec(&pages, &doc)?;
    if let Some(parent) = Path::new(&out).parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    fs::write(&out, &bytes).with_context(|| format!("write {out}"))?;
    println!(
        "wrote {out} ({} bytes, {} freeform pages)",
        bytes.len(),
        pages.len()
    );
    Ok(())
}
