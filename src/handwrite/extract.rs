use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::doc::{Document, Item, Page};
use crate::handwrite::segment;
use crate::handwrite::template::{TemplateLine, TemplateSpec};

const H_MARGIN: f32 = 14.0;
const V_MARGIN: f32 = 8.0;
const MIN_ASSIGN_FRACTION: f32 = 0.45;
const NONUNIFORM_SCALE_TOLERANCE: f32 = 0.02;

/// JSON extraction payload. Coordinates in [`InkStroke::normalized`] are
/// two-element `[x, y]` arrays in template-spec points, with the template
/// line's `(x0, baseline)` as the origin. Positive y is downward, so x-height
/// ink is normally negative.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExtractionResult {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub template_id: String,
    #[serde(default)]
    pub page_width: f32,
    #[serde(default)]
    pub page_height: f32,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub lines: Vec<ExtractedLine>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExtractedLine {
    /// JSON name is `lineId` for the web editor; `line_id` is accepted as an
    /// input alias for hand-written fixtures.
    #[serde(rename = "lineId", alias = "line_id")]
    pub line_id: String,
    pub page: u32,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub x0: f32,
    #[serde(default)]
    pub x1: f32,
    #[serde(default)]
    pub baseline: f32,
    #[serde(default)]
    pub x_height: f32,
    #[serde(default)]
    pub ascender: f32,
    #[serde(default)]
    pub descender: f32,
    /// Optional user nudge in normalized line coordinates, applied while
    /// compiling the profile.
    #[serde(default)]
    pub dx: f32,
    #[serde(default)]
    pub dy: f32,
    #[serde(default)]
    pub strokes: Vec<InkStroke>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub segments: Vec<Segment>,
    #[serde(default)]
    pub words: Vec<WordSpan>,
}

impl ExtractedLine {
    fn from_template(line: &TemplateLine) -> Self {
        Self {
            line_id: line.id.clone(),
            page: line.page,
            prompt: line.prompt.clone(),
            x0: line.x0,
            x1: line.x1,
            baseline: line.baseline,
            x_height: line.x_height,
            ascender: line.ascender,
            descender: line.descender,
            dx: 0.0,
            dy: 0.0,
            strokes: Vec::new(),
            warnings: Vec::new(),
            segments: Vec::new(),
            words: Vec::new(),
        }
    }
}

/// One ink stroke. `points` are the original page coordinates; `normalized`
/// uses the line-local coordinate system documented on [`ExtractionResult`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InkStroke {
    pub points: Vec<[f32; 2]>,
    pub normalized: Vec<[f32; 2]>,
    pub width: f32,
    pub normalized_width: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Segment {
    /// One Unicode scalar value from the prompt, encoded as a JSON string.
    pub ch: String,
    /// Character index in the prompt (not a byte index).
    pub char_index: usize,
    /// Boundary x positions in line-local normalized coordinates.
    pub x0: f32,
    pub x1: f32,
    /// Indices into the line's `strokes` array for delayed secondary ink such
    /// as i-dots and t-crosses.
    #[serde(default)]
    pub extra_strokes: Vec<usize>,
    /// User-editable exclusion flag. It is false in extractor output.
    #[serde(default)]
    pub excluded: bool,
}

/// A whitespace-delimited prompt word. `char_end` is exclusive.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WordSpan {
    pub word: String,
    pub char_start: usize,
    pub char_end: usize,
}

fn finite_points(points: &[[f32; 2]]) -> impl Iterator<Item = &[f32; 2]> {
    points
        .iter()
        .filter(|p| p[0].is_finite() && p[1].is_finite())
}

fn inside_fraction(points: &[[f32; 2]], line: &TemplateLine) -> f32 {
    let mut total = 0usize;
    let mut inside = 0usize;
    let top = line.baseline - line.ascender - V_MARGIN;
    let bottom = line.baseline + line.descender + V_MARGIN;
    let left = line.x0 - H_MARGIN;
    let right = line.x1 + H_MARGIN;
    for p in finite_points(points) {
        total += 1;
        if p[0] >= left && p[0] <= right && p[1] >= top && p[1] <= bottom {
            inside += 1;
        }
    }
    if total == 0 {
        0.0
    } else {
        inside as f32 / total as f32
    }
}

fn page_scale(
    page: &Page,
    spec: &TemplateSpec,
    page_no: u32,
    warnings: &mut Vec<String>,
) -> (f32, f32) {
    let sx = if page.width.is_finite() && page.width > 0.0 && spec.page_width > 0.0 {
        spec.page_width / page.width
    } else {
        warnings.push(format!(
            "page {page_no}: invalid page width {}; using unscaled x coordinates",
            page.width
        ));
        1.0
    };
    let sy = if page.height.is_finite() && page.height > 0.0 && spec.page_height > 0.0 {
        spec.page_height / page.height
    } else {
        warnings.push(format!(
            "page {page_no}: invalid page height {}; using unscaled y coordinates",
            page.height
        ));
        1.0
    };
    if sx.is_finite() && sy.is_finite() && (sx / sy - 1.0).abs() > NONUNIFORM_SCALE_TOLERANCE {
        warnings.push(format!(
            "page {page_no}: non-uniform scale x={sx:.5}, y={sy:.5}; using independent axes"
        ));
    }
    (sx, sy)
}

/// Extract template-line ink from decoded notebook pages.
///
/// Notebook pages are mapped to template pages in order (`TemplateLine::page`
/// is 1-based). Only [`Item::Stroke`] participates; PDF backgrounds, text,
/// shapes and images are intentionally ignored. The `Document` argument is
/// part of the stable boundary API for future attachment-aware heuristics.
pub fn extract(spec: &TemplateSpec, _doc: &Document, pages: &[Page]) -> ExtractionResult {
    let mut warnings = Vec::new();
    let mut by_page: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (idx, line) in spec.lines.iter().enumerate() {
        by_page.entry(line.page).or_default().push(idx);
    }

    let max_template_page = by_page.keys().max().copied().unwrap_or(0);
    if pages.len() as u32 > max_template_page {
        warnings.push(format!(
            "notebook has {} page(s), template has {max_template_page}; extra pages ignored",
            pages.len()
        ));
    }

    let mut lines: Vec<ExtractedLine> = spec
        .lines
        .iter()
        .map(ExtractedLine::from_template)
        .collect();
    for (page_no, line_indexes) in &by_page {
        if *page_no == 0 {
            warnings.push("template line uses page 0; template pages are 1-based".to_string());
            continue;
        }
        let Some(page) = pages.get((*page_no - 1) as usize) else {
            warnings.push(format!(
                "template page {page_no} is missing from the notebook ({} page(s))",
                pages.len()
            ));
            continue;
        };
        let (sx, sy) = page_scale(page, spec, *page_no, &mut warnings);
        let mut unassigned = 0usize;
        for item in &page.items {
            let Item::Stroke(st) = item else {
                continue;
            };
            let scaled: Vec<[f32; 2]> = finite_points(&st.points)
                .map(|p| [p[0] * sx, p[1] * sy])
                .collect();
            if scaled.is_empty() {
                continue;
            }
            let mut best: Option<(usize, f32)> = None;
            for &line_idx in line_indexes {
                let frac = inside_fraction(&scaled, &spec.lines[line_idx]);
                if best.is_none_or(|(_, best_frac)| frac > best_frac) {
                    best = Some((line_idx, frac));
                }
            }
            let Some((line_idx, frac)) = best else {
                continue;
            };
            if frac < MIN_ASSIGN_FRACTION {
                unassigned += 1;
                continue;
            }
            let template_line = &spec.lines[line_idx];
            let normalized: Vec<[f32; 2]> = scaled
                .iter()
                .map(|p| [p[0] - template_line.x0, p[1] - template_line.baseline])
                .collect();
            lines[line_idx].strokes.push(InkStroke {
                points: st.points.clone(),
                normalized,
                width: st.width,
                normalized_width: st.width * (sx + sy) * 0.5,
            });
        }
        if unassigned > 0 {
            warnings.push(format!(
                "page {page_no}: {unassigned} stroke(s) did not fall inside a template line band"
            ));
        }
    }

    for line in &mut lines {
        segment::segment_line(line);
        if line.strokes.is_empty() {
            line.warnings
                .push("no ink assigned to this line".to_string());
        }
    }

    ExtractionResult {
        version: spec.version,
        template_id: spec.id.clone(),
        page_width: spec.page_width,
        page_height: spec.page_height,
        warnings,
        lines,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::{Stroke, TextBox};
    use crate::handwrite::template::template_spec_v1;

    #[test]
    fn extraction_roundtrips_json() {
        let spec = template_spec_v1();
        let line = &spec.lines[0];
        let page = Page {
            uuid: "p1".into(),
            width: spec.page_width,
            height: spec.page_height,
            items: vec![Item::Stroke(Stroke {
                points: vec![
                    [line.x0 + 4.0, line.baseline - 3.0],
                    [line.x0 + 20.0, line.baseline - 7.0],
                ],
                width: 2.0,
                rgba: [0.0, 0.0, 0.0, 1.0],
                dash: None,
                parented: false,
            })],
        };
        let doc = Document::empty();
        let result = extract(&spec, &doc, &[page]);
        assert_eq!(result.lines[0].strokes.len(), 1);
        assert_eq!(result.lines[0].strokes[0].normalized[0], [4.0, -3.0]);
        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains("\"lineId\""));
        let back: ExtractionResult = serde_json::from_str(&json).unwrap();
        assert_eq!(back, result);
    }

    #[test]
    fn groups_by_line_and_ignores_non_strokes() {
        let spec = template_spec_v1();
        let first = &spec.lines[0];
        let second = &spec.lines[1];
        let make_stroke = |line: &crate::handwrite::template::TemplateLine, x: f32| {
            Item::Stroke(Stroke {
                points: vec![
                    [line.x0 + x, line.baseline - 4.0],
                    [line.x0 + x + 8.0, line.baseline - 8.0],
                ],
                width: 2.0,
                rgba: [0.0, 0.0, 0.0, 1.0],
                dash: None,
                parented: false,
            })
        };
        let page = Page {
            uuid: "p1".into(),
            width: spec.page_width,
            height: spec.page_height,
            items: vec![
                make_stroke(first, 5.0),
                make_stroke(second, 9.0),
                Item::Text(TextBox {
                    x: first.x0,
                    y: first.baseline,
                    size: 9.0,
                    text: "not ink".into(),
                    font: None,
                    rgb: [0.0, 0.0, 0.0],
                    bold: false,
                }),
            ],
        };
        let doc = Document::empty();
        let result = extract(&spec, &doc, &[page]);
        assert_eq!(result.lines[0].strokes.len(), 1);
        assert_eq!(result.lines[1].strokes.len(), 1);
        assert_eq!(result.lines[0].strokes[0].normalized[0][0], 5.0);
        assert_eq!(result.lines[1].strokes[0].normalized[0][0], 9.0);
    }

    #[test]
    fn nonuniform_scale_warns() {
        let spec = template_spec_v1();
        let page = Page {
            uuid: "p1".into(),
            width: spec.page_width * 2.0,
            height: spec.page_height,
            items: Vec::new(),
        };
        let doc = Document::empty();
        let result = extract(&spec, &doc, &[page]);
        assert!(
            result
                .warnings
                .iter()
                .any(|w| w.contains("non-uniform scale"))
        );
    }
}
