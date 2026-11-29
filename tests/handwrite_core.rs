use anyhow::Result;
use oblyx::doc::{Document, Item, Page, Stroke};
use oblyx::handwrite::{
    ExtractionResult, Profile, SynthParams, TemplateSpec, compile_profile, extract_json,
    preview_svg, segment_line_json, synthesize, template_pdf,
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

fn advance(ch: char, xh: f32) -> f32 {
    match ch {
        'i' | 'l' | 'j' | '.' | ',' | '\'' | ':' | ';' | '!' => xh * 0.42,
        'm' | 'w' | 'M' | 'W' => xh * 1.0,
        c if c.is_uppercase() || c.is_numeric() => xh * 0.78,
        _ => xh * 0.68,
    }
}

fn parse_pdf_literal_strings(pdf: &[u8]) -> Vec<Vec<u8>> {
    let mut strings = Vec::new();
    let mut i = 0;
    while i < pdf.len() {
        if pdf[i] != b'(' {
            i += 1;
            continue;
        }
        i += 1;
        let mut depth = 1usize;
        let mut current = Vec::new();
        while i < pdf.len() && depth > 0 {
            match pdf[i] {
                b'\\' if i + 1 < pdf.len() => {
                    i += 1;
                    let escaped = pdf[i];
                    if (b'0'..=b'7').contains(&escaped) {
                        let mut value = u16::from(escaped - b'0');
                        let mut digits = 1;
                        while digits < 3 && i + 1 < pdf.len() && (b'0'..=b'7').contains(&pdf[i + 1])
                        {
                            i += 1;
                            value = value * 8 + u16::from(pdf[i] - b'0');
                            digits += 1;
                        }
                        current.push(value as u8);
                    } else {
                        current.push(match escaped {
                            b'n' => b'\n',
                            b'r' => b'\r',
                            b't' => b'\t',
                            b'b' => 0x08,
                            b'f' => 0x0c,
                            other => other,
                        });
                    }
                }
                b'(' => {
                    depth += 1;
                    current.push(pdf[i]);
                }
                b')' => {
                    depth -= 1;
                    if depth > 0 {
                        current.push(pdf[i]);
                    }
                }
                byte => current.push(byte),
            }
            i += 1;
        }
        strings.push(current);
    }
    strings
}

/// Draw deterministic natural-ish prose ink: one continuous squiggle per word,
/// plus delayed i/j dots and t crosses. Every non-space character touches or
/// crosses the fitted baseline often enough to exercise template-independent
/// line detection without depending on printed geometry.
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
            let high = if ch.is_uppercase() || ch.is_numeric() || "bdfhklt".contains(ch) {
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

fn prose_pages() -> (Vec<Page>, Vec<String>) {
    let transcripts = vec![
        "the quick brown fox jumps over".to_string(),
        "a lazy dog near the riverbank".to_string(),
        "Pack my box with five dozen".to_string(),
        "liquor jugs on Tuesday, June 12.".to_string(),
    ];
    let specs = [
        (1usize, 180.0, 0.0, transcripts[0].as_str()),
        (1, 224.0, 0.012, transcripts[1].as_str()),
        (2, 170.0, -0.01, transcripts[2].as_str()),
        (2, 218.0, 0.0, transcripts[3].as_str()),
    ];
    let mut pages: Vec<Page> = (1..=2)
        .map(|n| Page {
            uuid: format!("fake-{n}"),
            items: Vec::new(),
            width: 612.0,
            height: 792.0,
        })
        .collect();
    for (page_no, baseline, slope, text) in specs {
        write_prose_line(
            &mut pages[page_no - 1].items,
            76.0,
            baseline,
            slope,
            13.0,
            text,
        );
    }
    (pages, transcripts)
}

fn segment_extracted_lines(
    extraction: &mut ExtractionResult,
    transcripts: &[String],
) -> Result<()> {
    assert_eq!(extraction.lines.len(), transcripts.len());
    let mut segmented = Vec::new();
    for (line, transcript) in extraction.lines.iter().zip(transcripts) {
        let request = serde_json::json!({"line": line, "transcript": transcript});
        let json = segment_line_json(&request.to_string())?;
        segmented.push(serde_json::from_str(&json)?);
    }
    extraction.lines = segmented;
    Ok(())
}

fn compile_fake_profile() -> Result<(String, Profile)> {
    let (pages, transcripts) = prose_pages();
    let doc = Document::empty();
    let extraction_json = extract_json("", &doc, &pages)?;
    let mut extraction: ExtractionResult = serde_json::from_str(&extraction_json)?;
    segment_extracted_lines(&mut extraction, &transcripts)?;
    let adjusted_json = serde_json::to_string(&extraction)?;
    let profile_json = compile_profile(&adjusted_json)?;
    let profile: Profile = serde_json::from_str(&profile_json)?;
    Ok((profile_json, profile))
}

#[test]
fn template_pdf_api_returns_v2_pdf_and_spec_json() -> Result<()> {
    let (pdf, spec_json) = template_pdf("")?;
    assert!(pdf.starts_with(b"%PDF-"));
    let pdf_text = String::from_utf8_lossy(&pdf);
    assert!(pdf_text.contains("/MediaBox [0 0 612 792]"));
    let spec: TemplateSpec = serde_json::from_str(&spec_json)?;
    assert_eq!(spec.version, 2);
    assert_eq!(spec.blocks.len(), spec.pages.len());
    assert!(!spec.blocks.is_empty());
    assert!(spec.instruction.contains("Copy each paragraph naturally"));
    assert!(spec.blocks.iter().all(|b| !b.text.is_empty()));
    Ok(())
}

#[test]
fn custom_template_pdf_encodes_cp1252_and_preserves_unicode_spec() -> Result<()> {
    let text = "ä ö ü Ä Ö Ü ß à â ç é è ê ë î ï ô ù û ü ÿ œ æ — français";
    let options = serde_json::json!({
        "pages": 1,
        "text_source": "custom",
        "custom_text": text,
    });
    let (pdf, spec_json) = template_pdf(&options.to_string())?;
    let spec: TemplateSpec = serde_json::from_str(&spec_json)?;
    assert_eq!(spec.blocks[0].text, text);
    assert!(
        spec_json.contains(text),
        "spec JSON lost exact Unicode text"
    );
    assert_eq!(spec.blocks[0].printed_lines.join(" "), text);

    let pdf_text = String::from_utf8_lossy(&pdf);
    let literals = parse_pdf_literal_strings(&pdf);
    assert!(pdf_text.contains("/WinAnsiEncoding"));
    for (ch, byte) in [
        ('ä', 0xe4u8),
        ('ö', 0xf6),
        ('ü', 0xfc),
        ('Ä', 0xc4),
        ('Ö', 0xd6),
        ('Ü', 0xdc),
        ('ß', 0xdf),
        ('ç', 0xe7),
        ('é', 0xe9),
        ('à', 0xe0),
        ('œ', 0x9c),
        ('æ', 0xe6),
        ('—', 0x97),
    ] {
        let escape = format!("\\{byte:03o}");
        assert!(
            pdf_text.contains(&escape),
            "PDF is missing cp1252 escape {escape} for {ch}"
        );
        assert!(
            literals.iter().any(|literal| literal.contains(&byte)),
            "parsed PDF literal is missing cp1252 byte 0x{byte:02x} for {ch}"
        );
    }
    assert!(
        !pdf.windows(2).any(|w| w == "ä".as_bytes()),
        "PDF contains raw UTF-8 instead of a WinAnsi-encoded literal"
    );
    Ok(())
}

#[test]
fn freeform_notebook_end_to_end_extract_segment_compile_and_synthesize() -> Result<()> {
    let (pages, transcripts) = prose_pages();
    let doc = Document::empty();
    let extraction_json = extract_json("", &doc, &pages)?;
    let mut extraction: ExtractionResult = serde_json::from_str(&extraction_json)?;
    assert_eq!(extraction.version, 2);
    assert_eq!(
        extraction.lines.len(),
        transcripts.len(),
        "{extraction_json}"
    );
    assert!(extraction.lines.iter().all(|line| line.segments.is_none()));
    assert!(
        extraction
            .lines
            .iter()
            .all(|line| line.transcript.is_empty())
    );
    assert!(extraction.lines.iter().any(|line| line.slope.abs() > 0.004));
    assert!(
        extraction
            .lines
            .iter()
            .all(|line| line.x_height.is_finite() && line.x_height > 3.0)
    );

    segment_extracted_lines(&mut extraction, &transcripts)?;
    for (line, transcript) in extraction.lines.iter().zip(&transcripts) {
        assert_eq!(line.transcript, *transcript);
        assert_eq!(
            line.segments.as_ref().map(Vec::len),
            Some(transcript.chars().count())
        );
        assert!(!line.words.is_empty());
    }
    assert!(
        extraction
            .lines
            .iter()
            .flat_map(|l| l.segments.as_ref().into_iter().flatten())
            .any(|s| !s.extra_strokes.is_empty()),
        "i-dots or t-crosses should be classified as delayed ink"
    );

    let adjusted_json = serde_json::to_string(&extraction)?;
    let profile_json = compile_profile(&adjusted_json)?;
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

    let text = "the quick brown fox jumps over a lazy dog";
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
fn accented_freeform_end_to_end_extract_compile_and_synthesize() -> Result<()> {
    let transcripts = vec![
        "aüöß schöne Grüße Äpfel".to_string(),
        "français élève à cœur".to_string(),
    ];
    let nfd_transcripts = vec![
        "au\u{308}o\u{308}ß scho\u{308}ne Gru\u{308}ße A\u{308}pfel".to_string(),
        "franc\u{327}ais e\u{301}le\u{300}ve a\u{300} cœur".to_string(),
    ];
    let mut page = Page {
        uuid: "accented".into(),
        items: Vec::new(),
        width: 612.0,
        height: 792.0,
    };
    write_prose_line(&mut page.items, 76.0, 180.0, 0.0, 13.0, &transcripts[0]);
    write_prose_line(&mut page.items, 76.0, 236.0, 0.008, 13.0, &transcripts[1]);

    let doc = Document::empty();
    let extraction_json = extract_json("", &doc, std::slice::from_ref(&page))?;
    let mut extraction: ExtractionResult = serde_json::from_str(&extraction_json)?;
    assert_eq!(
        extraction.lines.len(),
        transcripts.len(),
        "{extraction_json}"
    );
    segment_extracted_lines(&mut extraction, &nfd_transcripts)?;
    for (line, transcript) in extraction.lines.iter().zip(&transcripts) {
        assert_eq!(
            line.transcript,
            transcript.as_str(),
            "NFD transcript was not composed"
        );
        assert_eq!(
            line.segments.as_ref().map(Vec::len),
            Some(transcript.chars().count()),
            "Unicode scalar segmentation mismatch for {transcript}"
        );
        assert_eq!(
            line.segments
                .as_ref()
                .into_iter()
                .flatten()
                .map(|s| s.ch.as_str())
                .collect::<String>(),
            transcript.as_str()
        );
    }

    let profile_json = compile_profile(&serde_json::to_string(&extraction)?)?;
    let profile: Profile = serde_json::from_str(&profile_json)?;
    for ch in "üößçéàœÄ".chars() {
        assert!(
            profile.glyphs.iter().any(|g| g.ch == ch.to_string()),
            "missing accented glyph {ch}"
        );
    }
    for word in ["schöne", "français", "élève", "cœur"] {
        assert!(
            profile.words.iter().any(|w| w.word == word),
            "missing harvested word {word}"
        );
    }

    let params = SynthParams {
        seed: 23,
        jitter: 0.2,
        ..SynthParams::default()
    };
    let output = synthesize("üößçéàœÄ", &profile, &params);
    assert!(output.missing.is_empty(), "missing: {:?}", output.missing);
    let nfd_output = synthesize("u\u{308}o\u{308} scho\u{308}ne", &profile, &params);
    assert!(
        nfd_output.missing.is_empty(),
        "NFD input should compose to harvested NFC glyphs: {:?}",
        nfd_output.missing
    );
    Ok(())
}

#[test]
fn spec_prefills_page_block_transcripts_without_segmenting() -> Result<()> {
    let options = serde_json::json!({"pages": 1, "seed": serde_json::Value::Null});
    let (_pdf, spec_json) = template_pdf(&options.to_string())?;
    let spec: TemplateSpec = serde_json::from_str(&spec_json)?;
    let words: Vec<&str> = spec.blocks[0].text.split_whitespace().collect();
    let mut page = Page {
        uuid: "spec-page".into(),
        items: Vec::new(),
        width: 612.0,
        height: 792.0,
    };
    write_prose_line(
        &mut page.items,
        72.0,
        180.0,
        0.0,
        13.0,
        &words[..8].join(" "),
    );
    write_prose_line(
        &mut page.items,
        72.0,
        224.0,
        0.0,
        13.0,
        &words[8..16].join(" "),
    );
    write_prose_line(
        &mut page.items,
        72.0,
        270.0,
        0.0,
        13.0,
        &words[16..24].join(" "),
    );
    let doc = Document::empty();
    let extraction_json = extract_json(&spec_json, &doc, &[page])?;
    let extraction: ExtractionResult = serde_json::from_str(&extraction_json)?;
    assert_eq!(extraction.template_id, spec.id);
    assert_eq!(extraction.lines.len(), 3, "{extraction_json}");
    let joined = extraction
        .lines
        .iter()
        .map(|l| l.transcript.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(joined, spec.blocks[0].text);
    assert!(extraction.lines.iter().all(|l| l.segments.is_none()));
    Ok(())
}

#[test]
fn compile_requires_segments_once_transcript_exists() -> Result<()> {
    let (pages, _transcripts) = prose_pages();
    let doc = Document::empty();
    let extraction_json = extract_json("", &doc, &pages)?;
    let mut extraction: ExtractionResult = serde_json::from_str(&extraction_json)?;
    extraction.lines[0].transcript = "unsegmented".into();
    let err = compile_profile(&serde_json::to_string(&extraction)?).unwrap_err();
    assert!(err.to_string().contains("no segments"), "{err:#}");
    Ok(())
}

#[test]
fn synthesis_reports_missing_without_losing_other_ink() -> Result<()> {
    let (_profile_json, profile) = compile_fake_profile()?;
    let output = synthesize("the \u{2665} quick", &profile, &SynthParams::default());
    assert_eq!(output.missing, vec!["\u{2665}"]);
    assert!(output.pages.iter().flat_map(|p| &p.items).count() > 3);
    Ok(())
}
