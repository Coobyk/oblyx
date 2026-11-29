use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::doc::{Document, Item, Page, Stroke, TextBox};
use crate::render::pdf::document_to_pdf;

pub const TEMPLATE_VERSION: u32 = 1;
pub const TEMPLATE_ID: &str = "calibration-v1";
pub const TEMPLATE_PAGE_W: f32 = 612.0;
pub const TEMPLATE_PAGE_H: f32 = 792.0;

const MARGIN_X: f32 = 54.0;
const FIRST_BASELINE: f32 = 116.0;
const LINE_STEP: f32 = 72.0;
const LINES_PER_PAGE: usize = 9;
const X_HEIGHT: f32 = 17.0;
const ASCENDER: f32 = 25.0;
const DESCENDER: f32 = 11.0;

/// Fixed v1 calibration prompts. The line geometry is derived deterministically
/// from this constant plus the constants above.
const V1_PAGES: &[&[&str]] = &[
    &[
        "the quick brown fox jumps over the lazy dog",
        "the end of the line is near the other side",
        "he ran in the rain and came in again",
        "to the top of the hill and back to the den",
        "when the wind blows we wander the woods",
        "there is more than one way to turn around",
        "and the band played on under the round moon",
        "you can see the sea and the sand at noon",
        "pack my box with five dozen liquor jugs",
    ],
    &[
        "the cat sat on the mat and ate the ham",
        "he she we they them then there their this",
        "in inside sing ring thing doing going seeing",
        "er her ever never over under after better",
        "an and hand sand land band stand grand",
        "re are were here there more before sure",
        "on one only once upon stone bone tone",
        "at ate late mate water feather leather",
        "nd end lend send spend friend around ground",
    ],
    &[
        "the quick brown fox jumps over the lazy dog",
        "how vexingly quick daft zebras jump",
        "A B C D E F G H I J K L M",
        "N O P Q R S T U V W X Y Z",
        "The quick brown fox jumps over the lazy dog",
        "Aa Bb Cc Dd Ee Ff Gg Hh Ii Jj Kk Ll Mm",
        "Nn Oo Pp Qq Rr Ss Tt Uu Vv Ww Xx Yy Zz",
        "the and of to in is you that it he for",
        "a b c d e f g h i j k l m",
    ],
    &[
        "n o p q r s t u v w x y z",
        "0 1 2 3 4 5 6 7 8 9",
        "1 2 3 4 5 6 7 8 9 0",
        ". , ; : ' \" ! ? ( ) -",
        "& @ # $ % + = / \\ _",
        "the quick brown fox jumps over the lazy dog",
        "the and of to in is you that it he for",
        "writing letters gives the pen a steady rhythm",
        "the quick brown fox jumps over the lazy dog",
    ],
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TemplateSpec {
    pub version: u32,
    pub id: String,
    pub page_width: f32,
    pub page_height: f32,
    pub lines: Vec<TemplateLine>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TemplateLine {
    pub id: String,
    /// 1-based template page number.
    pub page: u32,
    pub x0: f32,
    pub x1: f32,
    /// Baseline y coordinate in points, measured from the top of the page to
    /// match oblyx's document coordinate system.
    pub baseline: f32,
    pub x_height: f32,
    pub ascender: f32,
    pub descender: f32,
    pub prompt: String,
    pub kind: LineKind,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LineKind {
    Sentence,
    Letters,
    Digits,
    Symbols,
}

fn kind_for(prompt: &str) -> LineKind {
    if prompt.chars().any(|c| c.is_ascii_digit()) {
        LineKind::Digits
    } else if prompt.chars().any(|c| {
        matches!(
            c,
            '.' | ','
                | ';'
                | ':'
                | '!'
                | '?'
                | '&'
                | '@'
                | '#'
                | '$'
                | '%'
                | '+'
                | '='
                | '/'
                | '\\'
                | '_'
                | '('
                | ')'
        )
    }) {
        LineKind::Symbols
    } else if prompt.split_whitespace().all(|w| w.chars().count() <= 2) {
        LineKind::Letters
    } else {
        LineKind::Sentence
    }
}

pub fn template_spec_v1() -> TemplateSpec {
    let mut lines = Vec::new();
    for (page_idx, prompts) in V1_PAGES.iter().enumerate() {
        assert_eq!(prompts.len(), LINES_PER_PAGE);
        for (line_idx, prompt) in prompts.iter().enumerate() {
            lines.push(TemplateLine {
                id: format!("p{}-l{:02}", page_idx + 1, line_idx + 1),
                page: page_idx as u32 + 1,
                x0: MARGIN_X,
                x1: TEMPLATE_PAGE_W - MARGIN_X,
                baseline: FIRST_BASELINE + line_idx as f32 * LINE_STEP,
                x_height: X_HEIGHT,
                ascender: ASCENDER,
                descender: DESCENDER,
                prompt: (*prompt).to_string(),
                kind: kind_for(prompt),
            });
        }
    }
    TemplateSpec {
        version: TEMPLATE_VERSION,
        id: TEMPLATE_ID.to_string(),
        page_width: TEMPLATE_PAGE_W,
        page_height: TEMPLATE_PAGE_H,
        lines,
    }
}

fn guide(x0: f32, y: f32, x1: f32, width: f32, dash: Option<[f32; 2]>) -> Item {
    Item::Stroke(Stroke {
        points: vec![[x0, y], [x1, y]],
        width,
        rgba: [0.78, 0.81, 0.85, 1.0],
        dash,
        parented: false,
    })
}

/// Build the printable calibration template in the shared document model.
///
/// The returned `Document` is empty except for attachment bookkeeping (the
/// template has no attachments); the pages contain the guide strokes, prompt
/// text, and footer labels.
pub fn template_document(spec: &TemplateSpec) -> (Document, Vec<Page>) {
    let page_count = spec.lines.iter().map(|l| l.page).max().unwrap_or(0);
    let mut pages: Vec<Page> = (1..=page_count)
        .map(|page| Page {
            uuid: format!("template-page-{page}"),
            items: Vec::new(),
            width: spec.page_width,
            height: spec.page_height,
        })
        .collect();

    for line in &spec.lines {
        let Some(page) = pages.get_mut(line.page.saturating_sub(1) as usize) else {
            continue;
        };
        let x_height_y = line.baseline - line.x_height;
        let ascender_y = line.baseline - line.ascender;
        let descender_y = line.baseline + line.descender;
        page.items
            .push(guide(line.x0, line.baseline, line.x1, 0.65, None));
        page.items
            .push(guide(line.x0, x_height_y, line.x1, 0.45, Some([2.0, 3.0])));
        page.items
            .push(guide(line.x0, ascender_y, line.x1, 0.4, Some([1.5, 3.5])));
        page.items
            .push(guide(line.x0, descender_y, line.x1, 0.4, Some([1.5, 3.5])));
        page.items.push(Item::Text(TextBox {
            x: line.x0,
            y: ascender_y - 8.0,
            size: 8.0,
            text: line.prompt.clone(),
            font: None,
            rgb: [0.43, 0.45, 0.49],
            bold: false,
        }));
    }

    for page in &mut pages {
        page.items.push(Item::Text(TextBox {
            x: MARGIN_X,
            y: spec.page_height - 18.0,
            size: 6.5,
            text: format!("oblyx-template:v{}:{}", spec.version, spec.id),
            font: None,
            rgb: [0.62, 0.64, 0.68],
            bold: false,
        }));
    }
    (Document::empty(), pages)
}

pub fn render_template_pdf(spec: &TemplateSpec) -> Vec<u8> {
    let (doc, pages) = template_document(spec);
    document_to_pdf(&pages, &doc)
}

pub fn template_pdf_and_spec() -> Result<(Vec<u8>, String)> {
    let spec = template_spec_v1();
    let pdf = render_template_pdf(&spec);
    Ok((pdf, serde_json::to_string(&spec)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_spec_is_deterministic_and_complete() {
        let a = template_spec_v1();
        let b = template_spec_v1();
        assert_eq!(a, b);
        assert_eq!(a.version, 1);
        assert_eq!(a.lines.len(), V1_PAGES.len() * LINES_PER_PAGE);
        assert!(a.lines.iter().any(|l| l.kind == LineKind::Digits));
        assert!(a.lines.iter().any(|l| l.kind == LineKind::Symbols));
        assert!(a.lines.iter().any(|l| l.prompt.contains('A')));
        let joined = a
            .lines
            .iter()
            .map(|l| l.prompt.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        for ch in b"abcdefghijklmnopqrstuvwxyz" {
            assert!(
                joined.contains(*ch as char),
                "missing lowercase {}",
                *ch as char
            );
        }
    }

    #[test]
    fn template_document_has_guides_prompts_and_footer() {
        let spec = template_spec_v1();
        let (_doc, pages) = template_document(&spec);
        assert_eq!(pages.len(), 4);
        assert_eq!(pages[0].width, 612.0);
        let strokes = pages[0]
            .items
            .iter()
            .filter(|i| matches!(i, Item::Stroke(_)))
            .count();
        assert_eq!(strokes, LINES_PER_PAGE * 4);
        let texts: Vec<_> = pages[0]
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Text(t) => Some(t.text.as_str()),
                _ => None,
            })
            .collect();
        assert!(texts.contains(&"the quick brown fox jumps over the lazy dog"));
        assert!(texts.iter().any(|t| t.starts_with("oblyx-template:v1:")));
    }

    #[test]
    fn template_pdf_is_pdf() {
        let spec = template_spec_v1();
        let pdf = render_template_pdf(&spec);
        assert!(pdf.starts_with(b"%PDF-"));
        assert!(pdf.len() > 1000);
    }
}
