use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

use crate::handwrite::text::compose_latin_nfc;

pub const TEMPLATE_VERSION: u32 = 2;
pub const TEMPLATE_ID: &str = "natural-capture-v2";
pub const INSTRUCTION: &str =
    "Copy each paragraph naturally below it, in your normal handwriting — don't try to be neat.";

const MM_TO_PT: f32 = 72.0 / 25.4;
const DEFAULT_PAGES: usize = 4;
const MARGIN_X: f32 = 54.0;
const BLOCK_TOP: f32 = 52.0;
const PRINT_SIZE: f32 = 8.5;
const PRINT_LEADING: f32 = 11.0;
const CUSTOM_CHUNK_MAX_CHARS: usize = 320;
const CUSTOM_MAX_PAGES: usize = 8;

/// Reference prose corpus. Paragraphs are deliberately ordinary rather than
/// prompt-box writing: mixed sentence lengths, punctuation, numbers and case.
/// A few coverage-rich constructions are woven into otherwise natural text.
const CORPUS: &[&str] = &[
    "When the quick brown fox next door jumped over our lazy dog, everyone at the fence laughed and kept walking. It was Tuesday, June 12, and the morning already felt warm.",
    "Before the garage sale, I packed my box with five dozen liquor jugs, three cracked mugs, and a jar of buttons. Maya priced them at $2 each, then changed her mind.",
    "A good notebook travels everywhere: into meetings, onto trains, beside the coffee machine, and back home again. The best pages are usually the messy ones.",
    "On Friday evening we ordered two pizzas, one with mushrooms and one without, because Sam is allergic. Dinner cost 23 dollars, and nobody remembered napkins.",
    "Bright vixens darted through the orchard while black quartz glinted in the path. The guide pointed once, quietly, and told us to judge the light for ourselves.",
    "Please email the final draft by 8:30 tomorrow morning. If the attachment is too large, upload it to the shared folder and send a short note instead.",
    "The museum opens at 10 a.m. on weekdays, but the quietest hour is just before lunch. We saw marble statues, brass keys, faded maps, and a tiny ivory whale.",
    "Zoe keeps a brave little cactus beside her keyboard. She waters it every other Sunday, although the instructions clearly say once a month is enough.",
    "At 6:15 the bus sighed to a stop, half empty and twenty minutes late. A violin case slid across the floor as the driver turned onto King Street.",
    "The recipe calls for 2 cups of flour, 1 teaspoon of salt, 3 eggs, and just enough milk to make the batter pour slowly. Grandmother never measured anything.",
    "Jasper wove six flaxen mats while the brown ducks quacked in the yard. It sounded chaotic, but he insisted the rhythm helped him work faster.",
    "Our winter picnic was ambitious: hot soup, cold oranges, chocolate biscuits, and a thermos of tea. Snow gathered on the bench while we argued about chess.",
    "Mr. Quinn fixed the noisy hinge with a drop of oil and a patient smile. 'Most repairs,' he said, 'are smaller than the worry that comes before them.'",
    "The river gauge read 4.7 meters after the storm. By dawn the water had fallen, leaving silver branches, plastic bottles, and one bright green shoe along the bank.",
    "A quick movement backstage made the audience gasp, but the young magician only adjusted his velvet jacket and began the trick again.",
    "We need eggs, spinach, rice, coffee, paper towels, and printer ink from the market. If peaches are less than $4 a basket, buy enough for pie.",
    "The train timetable changed in March 2025, yet nobody updated the faded poster at the station. Commuters still gather beneath it every morning at seven.",
    "Nadia found a small brass key inside an envelope marked Do Not Open. Naturally, she opened it before breakfast and spent the day wondering which door it fit.",
    "Exercise does not have to be dramatic. A walk around the block, ten careful stretches, or carrying groceries upstairs can be enough on a busy day.",
    "The children's science fair included a paper volcano, a jar of pond water, three handmade rockets, and a surprisingly detailed chart of moon phases.",
];

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum PaperStyle {
    #[default]
    Ruled,
    Grid,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum RulingSpacing {
    Narrow,
    #[default]
    College,
    Wide,
}

impl RulingSpacing {
    pub fn millimeters(self) -> f32 {
        match self {
            Self::Narrow => 6.0,
            Self::College => 7.0,
            Self::Wide => 8.5,
        }
    }

    pub fn points(self) -> f32 {
        self.millimeters() * MM_TO_PT
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TemplatePageSize {
    #[default]
    Letter,
    A4,
}

impl TemplatePageSize {
    pub fn dimensions(self) -> (f32, f32) {
        match self {
            Self::Letter => (612.0, 792.0),
            Self::A4 => (595.28, 841.89),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TemplateTextSource {
    #[default]
    Random,
    Custom,
}

/// v2 capture-template options JSON. Shape:
/// `{"paper":"ruled|grid","spacing":"narrow|college|wide","page_size":"letter|a4","pages":4,"seed":null,"text_source":"random|custom","custom_text":""}`.
/// Missing fields use defaults; camelCase aliases are accepted for `pageSize`,
/// `textSource` and `customText`. `seed` deterministically shuffles corpus
/// paragraph selection. With `text_source:"custom"`, non-empty `custom_text`
/// replaces corpus paragraphs and is chunked into per-page reference blocks.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TemplateOptions {
    pub paper: PaperStyle,
    pub spacing: RulingSpacing,
    #[serde(alias = "pageSize")]
    pub page_size: TemplatePageSize,
    pub pages: usize,
    pub seed: Option<u64>,
    #[serde(alias = "textSource")]
    pub text_source: TemplateTextSource,
    #[serde(alias = "customText")]
    pub custom_text: String,
}

impl Default for TemplateOptions {
    fn default() -> Self {
        Self {
            paper: PaperStyle::Ruled,
            spacing: RulingSpacing::College,
            page_size: TemplatePageSize::Letter,
            pages: DEFAULT_PAGES,
            seed: None,
            text_source: TemplateTextSource::Random,
            custom_text: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PaperSpec {
    pub style: PaperStyle,
    pub spacing_mm: f32,
    pub spacing_pt: f32,
    pub margin_x: f32,
    pub margin_top: f32,
    pub margin_bottom: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TemplatePageSpec {
    /// 1-based page number.
    pub page: u32,
    pub block_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TemplateBlock {
    pub id: String,
    /// 1-based page number. Every ink line detected on this page is initially
    /// assigned a proportional slice of this block's `text`.
    pub page: u32,
    /// Full reference paragraph (not pre-wrapped).
    pub text: String,
    /// Index into the embedded corpus for random text, stable across template
    /// versions. For custom text this is the zero-based custom block ordinal.
    pub corpus_index: usize,
    /// Printed block bounds in page points, y downward.
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// Lines as actually wrapped in the printable PDF.
    #[serde(default)]
    pub printed_lines: Vec<String>,
}

/// v2 template spec. Unlike v1 it contains no per-writing-line boxes; the
/// geometry contract is only page size, ordinary paper ruling, and one
/// reference block per page.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TemplateSpec {
    pub version: u32,
    pub id: String,
    pub page_width: f32,
    pub page_height: f32,
    pub options: TemplateOptions,
    pub paper: PaperSpec,
    pub pages: Vec<TemplatePageSpec>,
    pub blocks: Vec<TemplateBlock>,
    pub instruction: String,
}

#[derive(Clone, Copy)]
struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        let state = seed ^ 0x9e37_79b9_7f4a_7c15;
        Self(if state == 0 {
            0x2545_f491_4f6c_dd1d
        } else {
            state
        })
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

fn corpus_selection(options: &TemplateOptions) -> Vec<usize> {
    let count = options.pages.clamp(1, CORPUS.len());
    let mut indexes: Vec<usize> = (0..CORPUS.len()).collect();
    if let Some(seed) = options.seed {
        let mut rng = XorShift64::new(seed);
        for i in (1..indexes.len()).rev() {
            let j = (rng.next() % (i as u64 + 1)) as usize;
            indexes.swap(i, j);
        }
    }
    indexes.into_iter().take(count).collect()
}

fn flush_custom_paragraph(paragraphs: &mut Vec<String>, current: &mut String) {
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        paragraphs.push(trimmed.to_string());
    }
    current.clear();
}

/// Blank lines are explicit page breaks. Single newlines are ordinary prose
/// whitespace, which keeps pasted text easy to edit in the small UI textarea.
fn custom_paragraphs(text: &str) -> Vec<String> {
    let mut paragraphs = Vec::new();
    let mut current = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            flush_custom_paragraph(&mut paragraphs, &mut current);
        } else {
            if !current.is_empty() {
                current.push(' ');
            }
            current.push_str(trimmed);
        }
    }
    flush_custom_paragraph(&mut paragraphs, &mut current);
    paragraphs
}

fn sentence_pieces(paragraph: &str) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut start = 0usize;
    let mut chars = paragraph.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if !matches!(ch, '.' | '!' | '?') {
            continue;
        }
        let end = idx + ch.len_utf8();
        if matches!(chars.peek(), Some((_, next)) if next.is_whitespace()) {
            let piece = paragraph[start..end].trim();
            if !piece.is_empty() {
                pieces.push(piece.to_string());
            }
            start = end;
        }
    }
    if start < paragraph.len() {
        let piece = paragraph[start..].trim();
        if !piece.is_empty() {
            pieces.push(piece.to_string());
        }
    }
    if pieces.is_empty() && !paragraph.trim().is_empty() {
        pieces.push(paragraph.trim().to_string());
    }
    pieces
}

fn push_chunk(chunks: &mut Vec<String>, current: &mut String) {
    if !current.is_empty() {
        chunks.push(std::mem::take(current));
    }
}

fn append_chunk_piece(chunks: &mut Vec<String>, current: &mut String, piece: &str) {
    let piece_len = piece.chars().count();
    let current_len = current.chars().count();
    if !current.is_empty() && current_len + piece_len + 1 > CUSTOM_CHUNK_MAX_CHARS {
        push_chunk(chunks, current);
    }
    if !current.is_empty() {
        current.push(' ');
    }
    current.push_str(piece);
}

fn word_chunks(text: &str) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        append_chunk_piece(&mut chunks, &mut current, word);
    }
    push_chunk(&mut chunks, &mut current);
    chunks
}

/// Split one pasted paragraph into page-sized reference blocks. Sentence
/// boundaries are preferred; very long sentences fall back to word wrapping.
fn chunk_custom_paragraph(paragraph: &str) -> Vec<String> {
    let normalized = paragraph.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.chars().count() <= CUSTOM_CHUNK_MAX_CHARS {
        return if normalized.is_empty() {
            Vec::new()
        } else {
            vec![normalized]
        };
    }

    let mut chunks = Vec::new();
    let mut current = String::new();
    for sentence in sentence_pieces(&normalized) {
        if sentence.chars().count() > CUSTOM_CHUNK_MAX_CHARS {
            push_chunk(&mut chunks, &mut current);
            chunks.extend(word_chunks(&sentence));
        } else {
            append_chunk_piece(&mut chunks, &mut current, &sentence);
        }
    }
    push_chunk(&mut chunks, &mut current);
    chunks
}

fn custom_text_blocks(options: &TemplateOptions) -> Vec<String> {
    if options.text_source != TemplateTextSource::Custom {
        return Vec::new();
    }
    let custom_text = compose_latin_nfc(&options.custom_text);
    custom_paragraphs(&custom_text)
        .iter()
        .flat_map(|paragraph| chunk_custom_paragraph(paragraph))
        .take(CUSTOM_MAX_PAGES)
        .collect()
}

fn char_print_width(ch: char) -> f32 {
    match ch {
        ' ' => 0.28,
        'i' | 'l' | 'j' | 'ì' | 'í' | 'î' | 'ï' | '.' | ',' | '\'' | ':' | ';' | '!' | '|' => {
            0.24
        }
        'm' | 'w' | 'M' | 'W' | 'æ' | 'œ' | 'Æ' | 'Œ' => 0.78,
        c if c.is_uppercase() || c.is_numeric() => 0.58,
        _ => 0.46,
    }
}

fn print_width(text: &str, size: f32) -> f32 {
    text.chars().map(char_print_width).sum::<f32>() * size
}

fn wrap_block(text: &str, width: f32, size: f32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let candidate = if current.is_empty() {
            word.to_string()
        } else {
            format!("{current} {word}")
        };
        if !current.is_empty() && print_width(&candidate, size) > width {
            lines.push(std::mem::take(&mut current));
            current.push_str(word);
        } else {
            current = candidate;
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Build the v2 spec for already-normalized options.
pub fn template_spec_v2(options: &TemplateOptions) -> TemplateSpec {
    let (page_width, page_height) = options.page_size.dimensions();
    let custom = custom_text_blocks(options);
    let block_texts: Vec<(usize, String)> = if custom.is_empty() {
        corpus_selection(options)
            .into_iter()
            .map(|corpus_index| (corpus_index, CORPUS[corpus_index].to_string()))
            .collect()
    } else {
        custom.into_iter().enumerate().collect()
    };
    let printable_width = page_width - MARGIN_X * 2.0;
    let mut pages = Vec::new();
    let mut blocks = Vec::new();
    for (idx, (corpus_index, text)) in block_texts.into_iter().enumerate() {
        let page = idx as u32 + 1;
        let id = format!("p{page}-block");
        let printed_lines = wrap_block(&text, printable_width, PRINT_SIZE);
        let height = printed_lines.len() as f32 * PRINT_LEADING + 5.0;
        pages.push(TemplatePageSpec {
            page,
            block_id: id.clone(),
        });
        blocks.push(TemplateBlock {
            id,
            page,
            text,
            corpus_index,
            x: MARGIN_X,
            y: BLOCK_TOP,
            width: printable_width,
            height,
            printed_lines,
        });
    }
    TemplateSpec {
        version: TEMPLATE_VERSION,
        id: TEMPLATE_ID.into(),
        page_width,
        page_height,
        options: options.clone(),
        paper: PaperSpec {
            style: options.paper,
            spacing_mm: options.spacing.millimeters(),
            spacing_pt: options.spacing.points(),
            margin_x: MARGIN_X,
            margin_top: 42.0,
            margin_bottom: 42.0,
        },
        pages,
        blocks,
        instruction: INSTRUCTION.into(),
    }
}

pub fn parse_template_options(options_json: &str) -> Result<TemplateOptions> {
    if options_json.trim().is_empty() || options_json.trim() == "null" {
        return Ok(TemplateOptions::default());
    }
    serde_json::from_str(options_json).context("parse template options JSON")
}

fn num(v: f32) -> String {
    if !v.is_finite() {
        return "0".into();
    }
    let mut s = format!("{v:.2}");
    while s.contains('.') && s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    if s == "-0" { "0".into() } else { s }
}

#[derive(Clone, Copy)]
enum PdfTextEncoding {
    WinAnsi,
}

impl PdfTextEncoding {
    fn encode_char_into(self, ch: char, out: &mut Vec<u8>) -> bool {
        match self {
            Self::WinAnsi => {
                if let Some(byte) = winansi_byte(ch) {
                    out.push(byte);
                    true
                } else {
                    false
                }
            }
        }
    }

    fn encode(self, text: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(text.len());
        for ch in compose_latin_nfc(text).chars() {
            if !self.encode_char_into(ch, &mut out) {
                out.push(b'?');
            }
        }
        out
    }
}

fn winansi_byte(ch: char) -> Option<u8> {
    let cp = ch as u32;
    if cp <= 0x7f || (0xa0..=0xff).contains(&cp) {
        return Some(cp as u8);
    }
    Some(match ch {
        '€' => 0x80,
        '‚' => 0x82,
        'ƒ' => 0x83,
        '„' => 0x84,
        '…' => 0x85,
        '†' => 0x86,
        '‡' => 0x87,
        'ˆ' => 0x88,
        '‰' => 0x89,
        'Š' => 0x8a,
        '‹' => 0x8b,
        'Œ' => 0x8c,
        'Ž' => 0x8e,
        '‘' => 0x91,
        '’' => 0x92,
        '“' => 0x93,
        '”' => 0x94,
        '•' => 0x95,
        '–' => 0x96,
        '—' => 0x97,
        '˜' => 0x98,
        '™' => 0x99,
        'š' => 0x9a,
        '›' => 0x9b,
        'œ' => 0x9c,
        'ž' => 0x9e,
        'Ÿ' => 0x9f,
        _ => return None,
    })
}

fn pdf_escape(text: &str) -> String {
    let mut out = String::new();
    for byte in PdfTextEncoding::WinAnsi.encode(text) {
        match byte {
            b'(' | b')' | b'\\' => {
                out.push('\\');
                out.push(byte as char);
            }
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            0x20..=0x7e => out.push(byte as char),
            _ => {
                let _ = write!(out, "\\{byte:03o}");
            }
        }
    }
    out
}

fn text_op(x: f32, y_topdown: f32, size: f32, gray: f32, text: &str, page_h: f32) -> String {
    format!(
        "{} g\nBT /F1 {} Tf 1 0 0 1 {} {} Tm ({}) Tj ET\n",
        num(gray),
        num(size),
        num(x),
        num(page_h - y_topdown),
        pdf_escape(text)
    )
}

fn line_op(x0: f32, y0: f32, x1: f32, y1: f32, page_h: f32) -> String {
    format!(
        "{} {} m {} {} l S\n",
        num(x0),
        num(page_h - y0),
        num(x1),
        num(page_h - y1)
    )
}

fn page_content(spec: &TemplateSpec, page_no: u32) -> String {
    let w = spec.page_width;
    let h = spec.page_height;
    let mut s = String::with_capacity(16 * 1024);
    s.push_str("q\n1 1 1 rg\n0 0 ");
    s.push_str(&num(w));
    s.push(' ');
    s.push_str(&num(h));
    s.push_str(" re f\nQ\n");

    // Ordinary notebook paper across the whole page. The printed block sits on
    // top of this normal ruling; there are no capture boxes.
    s.push_str("0.78 0.85 0.9 RG\n0.45 w\n");
    let left = spec.paper.margin_x;
    let right = w - spec.paper.margin_x;
    let mut y = spec.paper.margin_top;
    while y <= h - spec.paper.margin_bottom {
        s.push_str(&line_op(left, y, right, y, h));
        y += spec.paper.spacing_pt;
    }
    if spec.paper.style == PaperStyle::Grid {
        let mut x = left;
        while x <= right + 0.1 {
            s.push_str(&line_op(
                x,
                spec.paper.margin_top,
                x,
                h - spec.paper.margin_bottom,
                h,
            ));
            x += spec.paper.spacing_pt;
        }
    }

    if page_no == 1 {
        s.push_str(&text_op(left, 32.0, 8.0, 0.36, &spec.instruction, h));
    }
    if let Some(block) = spec.blocks.iter().find(|b| b.page == page_no) {
        let mut ty = block.y + PRINT_SIZE;
        for line in &block.printed_lines {
            s.push_str(&text_op(block.x, ty, PRINT_SIZE, 0.48, line, h));
            ty += PRINT_LEADING;
        }
    }
    s.push_str(&text_op(
        left,
        h - 20.0,
        6.5,
        0.62,
        &format!(
            "oblyx-template:v{}:{}:page {}",
            spec.version, spec.id, page_no
        ),
        h,
    ));
    s
}

fn build_pdf(page_width: f32, page_height: f32, contents: &[String]) -> Vec<u8> {
    let page_count = contents.len();
    let object_count = 3 + page_count * 2;
    let mut objects: Vec<Vec<u8>> = vec![Vec::new(); object_count + 1];
    objects[1] = b"<< /Type /Catalog /Pages 2 0 R >>".to_vec();
    let mut kids = String::new();
    for i in 0..page_count {
        let _ = write!(kids, "{} 0 R ", 4 + i * 2);
    }
    objects[2] = format!("<< /Type /Pages /Kids [{kids}] /Count {page_count} >>").into_bytes();
    objects[3] =
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec();
    for (i, content) in contents.iter().enumerate() {
        let page_obj = 4 + i * 2;
        let content_obj = page_obj + 1;
        objects[page_obj] = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
            num(page_width),
            num(page_height),
            content_obj
        )
        .into_bytes();
        let mut stream = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
        stream.extend_from_slice(content.as_bytes());
        stream.extend_from_slice(b"\nendstream");
        objects[content_obj] = stream;
    }

    let mut out = Vec::with_capacity(64 * 1024);
    out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets = vec![0usize; object_count + 1];
    for i in 1..=object_count {
        offsets[i] = out.len();
        out.extend_from_slice(format!("{i} 0 obj\n").as_bytes());
        out.extend_from_slice(&objects[i]);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", object_count + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets.iter().skip(1) {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            object_count + 1
        )
        .as_bytes(),
    );
    out
}

/// Render a v2 natural-capture template PDF. The PDF is written directly here
/// rather than through `render::pdf` because that renderer intentionally has a
/// fixed A4 MediaBox; template printing needs exact letter/A4 geometry.
pub fn render_template_pdf(spec: &TemplateSpec) -> Vec<u8> {
    let contents: Vec<String> = spec
        .pages
        .iter()
        .map(|p| page_content(spec, p.page))
        .collect();
    build_pdf(spec.page_width, spec.page_height, &contents)
}

pub fn template_pdf_and_spec(options_json: &str) -> Result<(Vec<u8>, String)> {
    let options = parse_template_options(options_json)?;
    let spec = template_spec_v2(&options);
    let pdf = render_template_pdf(&spec);
    Ok((pdf, serde_json::to_string(&spec)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corpus_has_required_size_and_coverage() {
        assert!((15..=25).contains(&CORPUS.len()));
        let joined = CORPUS.join(" ");
        for ch in b"abcdefghijklmnopqrstuvwxyz" {
            assert!(joined.contains(*ch as char), "missing {}", *ch as char);
        }
        assert!(joined.chars().any(|c| c.is_ascii_digit()));
        assert!(
            joined
                .chars()
                .any(|c| matches!(c, '.' | ',' | '\'' | ':' | '$'))
        );
    }

    #[test]
    fn default_spec_has_blocks_not_line_boxes() {
        let spec = template_spec_v2(&TemplateOptions::default());
        assert_eq!(spec.version, 2);
        assert_eq!(spec.pages.len(), DEFAULT_PAGES);
        assert_eq!(spec.blocks.len(), DEFAULT_PAGES);
        assert!(
            spec.blocks
                .iter()
                .all(|b| !b.text.is_empty() && !b.printed_lines.is_empty())
        );
        assert_eq!(spec.instruction, INSTRUCTION);
    }

    #[test]
    fn seeded_selection_is_deterministic_and_shuffleable() {
        let a = template_spec_v2(&TemplateOptions {
            seed: Some(42),
            ..TemplateOptions::default()
        });
        let b = template_spec_v2(&TemplateOptions {
            seed: Some(42),
            ..TemplateOptions::default()
        });
        let c = template_spec_v2(&TemplateOptions {
            seed: Some(43),
            ..TemplateOptions::default()
        });
        assert_eq!(a.blocks, b.blocks);
        assert_ne!(a.blocks, c.blocks);
    }

    #[test]
    fn custom_text_replaces_corpus_and_splits_pages() {
        let first = "My own capture paragraph stays exactly here.";
        let second = (0..14)
            .map(|i| format!("Sentence {i} gives the copier another natural line."))
            .collect::<Vec<_>>()
            .join(" ");
        let spec = template_spec_v2(&TemplateOptions {
            pages: 4,
            text_source: TemplateTextSource::Custom,
            custom_text: format!("{first}\n\n{second}"),
            ..TemplateOptions::default()
        });

        assert!(spec.blocks.len() >= 3);
        assert_eq!(spec.pages.len(), spec.blocks.len());
        assert_eq!(spec.blocks[0].text, first);
        assert_eq!(spec.blocks[0].corpus_index, 0);
        assert_eq!(spec.blocks[1].corpus_index, 1);
        assert!(
            spec.blocks
                .iter()
                .all(|block| !CORPUS.contains(&block.text.as_str()))
        );
        assert!(
            spec.blocks
                .iter()
                .all(|block| block.text.chars().count() <= CUSTOM_CHUNK_MAX_CHARS)
        );
        assert!(
            spec.blocks
                .iter()
                .all(|block| !block.printed_lines.is_empty())
        );
    }

    #[test]
    fn custom_latin_nfd_text_is_composed_before_layout() {
        let spec = template_spec_v2(&TemplateOptions {
            text_source: TemplateTextSource::Custom,
            custom_text: "u\u{308}ber e\u{301}lèves".into(),
            ..TemplateOptions::default()
        });
        assert_eq!(spec.blocks[0].text, "über élèves");
    }

    #[test]
    fn winansi_maps_western_european_text_to_cp1252_bytes() {
        for (ch, byte) in [
            ('ä', 0xe4),
            ('ö', 0xf6),
            ('ü', 0xfc),
            ('Ä', 0xc4),
            ('Ö', 0xd6),
            ('Ü', 0xdc),
            ('ß', 0xdf),
            ('à', 0xe0),
            ('â', 0xe2),
            ('ç', 0xe7),
            ('é', 0xe9),
            ('è', 0xe8),
            ('ê', 0xea),
            ('ë', 0xeb),
            ('î', 0xee),
            ('ï', 0xef),
            ('ô', 0xf4),
            ('ù', 0xf9),
            ('û', 0xfb),
            ('ÿ', 0xff),
            ('œ', 0x9c),
            ('æ', 0xe6),
            ('Œ', 0x8c),
            ('Ÿ', 0x9f),
            ('—', 0x97),
            ('€', 0x80),
        ] {
            assert_eq!(winansi_byte(ch), Some(byte), "{ch}");
        }
        assert_eq!(pdf_escape("äéœçß"), "\\344\\351\\234\\347\\337");
        assert_eq!(pdf_escape("u\u{308}"), "\\374");
    }

    #[test]
    fn winansi_fallback_is_limited_to_uncoverable_characters() {
        assert_eq!(pdf_escape("łřğαж"), "?????");
        assert_eq!(pdf_escape("ok (x) \\ —"), "ok \\(x\\) \\\\ \\227");
    }

    #[test]
    fn print_width_treats_unicode_uppercase_and_ligatures_sensibly() {
        assert_eq!(char_print_width('Ä'), char_print_width('A'));
        assert_eq!(char_print_width('É'), char_print_width('E'));
        assert_eq!(char_print_width('ï'), char_print_width('i'));
        assert_eq!(char_print_width('œ'), char_print_width('w'));
    }

    #[test]
    fn pdf_media_box_matches_requested_page_size() {
        let spec = template_spec_v2(&TemplateOptions {
            page_size: TemplatePageSize::A4,
            ..TemplateOptions::default()
        });
        let pdf = render_template_pdf(&spec);
        assert!(pdf.starts_with(b"%PDF-"));
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("/MediaBox [0 0 595.28 841.89]"));
        assert!(!text.contains("/MediaBox [0 0 612 792]"));
    }
}
