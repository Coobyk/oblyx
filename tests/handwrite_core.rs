use anyhow::Result;
use oblyx::doc::{Document, Item, Page, Stroke};
use oblyx::handwrite::{
    ExtractionResult, Profile, SynthParams, compile_profile, extract_json, preview_svg, synthesize,
    template_pdf, template_spec_v1,
};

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

/// Draw deterministic fake handwriting exactly inside the template geometry.
/// The squiggles are deliberately simple, but every prompted non-space char
/// gets ink; i/j receive delayed dots and t receives a delayed cross.
fn fake_filled_pages(spec: &oblyx::handwrite::TemplateSpec) -> Vec<Page> {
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
    pages
}

#[test]
fn template_pdf_api_returns_pdf_and_spec_json() -> Result<()> {
    let (pdf, spec_json) = template_pdf()?;
    assert!(pdf.starts_with(b"%PDF-"));
    let spec: oblyx::handwrite::TemplateSpec = serde_json::from_str(&spec_json)?;
    assert_eq!(spec, template_spec_v1());
    Ok(())
}

#[test]
fn fake_notebook_end_to_end_extract_compile_and_synthesize() -> Result<()> {
    let spec = template_spec_v1();
    let spec_json = serde_json::to_string(&spec)?;
    let pages = fake_filled_pages(&spec);
    let doc = Document::empty();

    let extraction_json = extract_json(&spec_json, &doc, &pages)?;
    let extraction: ExtractionResult = serde_json::from_str(&extraction_json)?;
    assert_eq!(extraction.lines.len(), spec.lines.len());
    assert!(
        extraction.lines.iter().all(|line| !line.strokes.is_empty()),
        "every fake-written template line should receive ink"
    );
    let first = &extraction.lines[0];
    assert_eq!(first.segments.len(), first.prompt.chars().count());
    assert!(first.words.iter().any(|w| w.word == "the"));
    assert!(
        extraction
            .lines
            .iter()
            .flat_map(|l| &l.segments)
            .any(|s| !s.extra_strokes.is_empty()),
        "i-dots or t-crosses should be classified as delayed ink"
    );

    let profile_json = compile_profile(&extraction_json)?;
    let profile: Profile = serde_json::from_str(&profile_json)?;
    assert!(profile.id.starts_with("oblyxfont-v1-"));
    for ch in "thequickbrownfox".chars() {
        assert!(
            profile.glyphs.iter().any(|g| g.ch == ch.to_string()),
            "missing glyph {ch}"
        );
    }
    assert!(profile.words.iter().any(|w| w.word == "the"));
    assert!(profile.metrics.mean_x_height > 0.0);
    assert!(profile.metrics.pen_width.mean > 0.0);

    let text = "the quick brown fox jumps over the lazy dog";
    let params = SynthParams {
        seed: 19,
        jitter: 0.2,
        ..SynthParams::default()
    };
    let output = synthesize(text, &profile, &params);
    assert!(!output.pages.is_empty());
    assert!(output.missing.is_empty(), "missing: {:?}", output.missing);
    assert!(
        output
            .pages
            .iter()
            .flat_map(|p| &p.items)
            .any(|i| matches!(i, Item::Stroke(_))),
        "synthesis should emit vector strokes"
    );

    let params_json = serde_json::to_string(&params)?;
    let preview_json = preview_svg(&profile_json, text, &params_json)?;
    let preview: serde_json::Value = serde_json::from_str(&preview_json)?;
    let svg = preview["svg"].as_str().unwrap_or_default();
    assert!(svg.contains("<svg"));
    assert!(svg.contains("<path"));
    assert_eq!(preview["missing"], serde_json::json!([]));
    Ok(())
}

#[test]
fn synthesis_reports_missing_without_losing_other_ink() -> Result<()> {
    let spec = template_spec_v1();
    let spec_json = serde_json::to_string(&spec)?;
    let pages = fake_filled_pages(&spec);
    let doc = Document::empty();
    let extraction_json = extract_json(&spec_json, &doc, &pages)?;
    let profile_json = compile_profile(&extraction_json)?;
    let profile: Profile = serde_json::from_str(&profile_json)?;
    let output = synthesize("the \u{2665} quick", &profile, &SynthParams::default());
    assert_eq!(output.missing, vec!["\u{2665}"]);
    assert!(output.pages.iter().flat_map(|p| &p.items).count() > 3);
    Ok(())
}
