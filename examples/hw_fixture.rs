// Write a synthetic filled handwriting-template notebook for the wasm harness:
//   cargo run --example hw_fixture -- web/hw-fixture.goodnotes
use std::env;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use oblyx::doc::{Document, Item, PAGE_H, PAGE_W, Page, Stroke};
use oblyx::handwrite::{TemplateSpec, template_spec_v1};

fn ink(points: Vec<[f32; 2]>, width: f32) -> Item {
    Item::Stroke(Stroke {
        points,
        width,
        rgba: [0.05, 0.05, 0.08, 1.0],
        dash: None,
        parented: false,
    })
}

fn fake_weight(ch: char) -> f32 {
    match ch {
        ' ' => 1.55,
        'i' | 'l' | 'j' | '.' | ',' | '\'' | ':' | ';' | '!' => 0.7,
        'm' | 'w' | 'M' | 'W' => 1.3,
        c if c.is_ascii_uppercase() || c.is_ascii_digit() => 1.15,
        _ => 1.0,
    }
}

// Draw deterministic fake handwriting exactly inside the template geometry.
// Every prompted non-space character receives simple body ink; i/j receive
// delayed dots and t receives a delayed cross.
fn fake_filled_pages(spec: &TemplateSpec) -> Vec<Page> {
    let page_count = spec.lines.iter().map(|l| l.page).max().unwrap_or(0);
    let mut pages: Vec<Page> = (1..=page_count)
        .map(|n| Page {
            uuid: format!("fake-{n}"),
            items: Vec::new(),
            width: spec.page_width,
            height: spec.page_height,
        })
        .collect();

    for line in &spec.lines {
        let total_weight: f32 = line.prompt.chars().map(fake_weight).sum();
        let usable = (line.x1 - line.x0 - 20.0).max(1.0);
        let unit = usable / total_weight.max(1.0);
        let mut x = line.x0 + 10.0;
        let page = &mut pages[(line.page - 1) as usize];
        for ch in line.prompt.chars() {
            let w = unit * fake_weight(ch);
            if ch.is_whitespace() {
                x += w;
                continue;
            }
            let phase = (ch as u32 % 5) as f32 * 0.04;
            let xh = line.x_height;
            let y = line.baseline;
            page.items.push(ink(
                vec![
                    [x + w * 0.08, y],
                    [x + w * 0.24, y - xh * (0.52 + phase)],
                    [x + w * 0.43, y - xh * 0.16],
                    [x + w * 0.66, y - xh * (0.72 - phase)],
                    [x + w * 0.88, y - xh * 0.08],
                ],
                1.9,
            ));
            if matches!(ch, 'i' | 'j') {
                let cx = x + w * 0.46;
                page.items
                    .push(ink(vec![[cx, y - xh - 4.8], [cx + 0.8, y - xh - 4.2]], 1.5));
            }
            if ch == 't' {
                let cy = y - xh * 0.86;
                page.items
                    .push(ink(vec![[x + w * 0.12, cy], [x + w * 0.82, cy - 0.3]], 1.4));
            }
            x += w;
        }
    }

    // Written GoodNotes notebooks decode onto the fixed PAGE_W × PAGE_H
    // canvas. Extraction scales that canvas independently into template-spec
    // coordinates, so write the inverse transform. This makes the fixture a
    // valid synthetic input for the current extraction contract even though
    // real PDF-background placement is a separate, more complicated problem.
    let sx = spec.page_width / PAGE_W;
    let sy = spec.page_height / PAGE_H;
    let width_scale = 2.0 / (sx + sy);
    for page in &mut pages {
        page.width = PAGE_W;
        page.height = PAGE_H;
        for item in &mut page.items {
            if let Item::Stroke(stroke) = item {
                for point in &mut stroke.points {
                    point[0] /= sx;
                    point[1] /= sy;
                }
                stroke.width *= width_scale;
            }
        }
    }
    pages
}

fn main() -> Result<()> {
    let out = env::args()
        .nth(1)
        .unwrap_or_else(|| "web/hw-fixture.goodnotes".to_string());
    let spec = template_spec_v1();
    let pages = fake_filled_pages(&spec);
    let doc = Document::empty();
    let bytes = oblyx::goodnotes_write::write_goodnotes_to_vec(&pages, &doc)?;
    if let Some(parent) = Path::new(&out).parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    fs::write(&out, &bytes).with_context(|| format!("write {out}"))?;
    println!("wrote {out} ({} bytes, {} pages)", bytes.len(), pages.len());
    Ok(())
}
