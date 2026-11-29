use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::doc::{Document, Page};
use crate::handwrite::lines::detect_lines;
use crate::handwrite::segment;
use crate::handwrite::template::{TEMPLATE_VERSION, TemplateSpec};

/// JSON extraction payload. Coordinates in [`InkStroke::normalized`] are
/// two-element `[x, y]` arrays in source-page points, with the line's left
/// baseline point `(bbox.x0, baseline)` as the origin. Positive y is downward
/// along the baseline normal, so x-height ink is normally negative; positive x
/// follows the possibly slightly sloped baseline left-to-right.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExtractionResult {
    #[serde(default)]
    pub version: u32,
    /// Capture-template id when a v2 spec was supplied, otherwise empty for
    /// freeform notebook extraction.
    #[serde(default)]
    pub template_id: String,
    /// Width/height of the first extracted page (or the template page size
    /// when a spec is present). Individual pages may differ in freeform input.
    #[serde(default)]
    pub page_width: f32,
    #[serde(default)]
    pub page_height: f32,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub lines: Vec<ExtractedLine>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct LineBBox {
    /// Axis-aligned ink bounds in source-page coordinates, y downward.
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl LineBBox {
    pub fn width(self) -> f32 {
        self.x1 - self.x0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExtractedLine {
    /// JSON name is `lineId` for the web editor; `line_id` is accepted as an
    /// input alias for hand-written fixtures.
    #[serde(rename = "lineId", alias = "line_id")]
    pub line_id: String,
    /// 1-based source notebook page.
    pub page: u32,
    pub bbox: LineBBox,
    /// Baseline y coordinate at `bbox.x0`, in source-page coordinates.
    #[serde(default)]
    pub baseline: f32,
    /// Estimated body height of lowercase letters in points. See lines.rs for
    /// the deliberately robust percentile heuristic used in v2.
    #[serde(default)]
    pub x_height: f32,
    /// Estimated distances from baseline to ascender/descender extremes.
    #[serde(default)]
    pub ascender: f32,
    #[serde(default)]
    pub descender: f32,
    /// Baseline angle in radians. Positive values descend left-to-right in the
    /// page's y-down coordinate system.
    #[serde(default)]
    pub slope: f32,
    /// Optional user nudge in normalized line coordinates, applied while
    /// compiling the profile.
    #[serde(default)]
    pub dx: f32,
    #[serde(default)]
    pub dy: f32,
    #[serde(default)]
    pub strokes: Vec<InkStroke>,
    /// Ground-truth text for this ink line. It is pre-filled from a capture
    /// template when available and edited by the user for freeform notes. For
    /// evolutionary compatibility, old `prompt` input is accepted as an alias.
    #[serde(default, alias = "prompt")]
    pub transcript: String,
    /// Proposed character segmentation. This is JSON `null` until
    /// `segment_line_json` (or the editor) has run with a known transcript.
    #[serde(default)]
    pub segments: Option<Vec<Segment>>,
    /// Whitespace-delimited transcript words, filled together with segments.
    #[serde(default)]
    pub words: Vec<WordSpan>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// One ink stroke. `points` are the original finite page coordinates;
/// `normalized` uses the line-local coordinate system documented on
/// [`ExtractionResult`]. `normalized_width` is in the same source-page point
/// units (v2 performs no template scaling).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InkStroke {
    pub points: Vec<[f32; 2]>,
    pub normalized: Vec<[f32; 2]>,
    pub width: f32,
    pub normalized_width: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Segment {
    /// One Unicode scalar value from the transcript, encoded as a JSON string.
    pub ch: String,
    /// Character index in the transcript (not a byte index).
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

/// A whitespace-delimited transcript word. `char_end` is exclusive.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WordSpan {
    pub word: String,
    pub char_start: usize,
    pub char_end: usize,
}

fn distribute_block_text(text: &str, widths: &[f32]) -> Vec<String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    if widths.is_empty() || words.is_empty() {
        return Vec::new();
    }
    if widths.len() == 1 {
        return vec![words.join(" ")];
    }

    // Inclusive-ish character positions: the trailing space is part of each
    // word's visual advance. The final target is exact, so no text is lost.
    let mut positions = Vec::with_capacity(words.len());
    let mut acc = 0usize;
    for word in &words {
        acc += word.chars().count() + 1;
        positions.push(acc);
    }
    let total_chars = acc as f32;
    let clean_widths: Vec<f32> = widths.iter().map(|w| w.max(1.0)).collect();
    let total_width: f32 = clean_widths.iter().sum();

    let mut out = Vec::with_capacity(widths.len());
    let mut start = 0usize;
    let mut width_acc = 0.0;
    for (line_idx, clean_width) in clean_widths.iter().enumerate() {
        if line_idx + 1 == widths.len() {
            out.push(words[start..].join(" "));
            break;
        }
        width_acc += clean_width;
        let target = total_chars * width_acc / total_width;
        let mut end = start;
        while end < words.len() && (positions[end] as f32) <= target {
            end += 1;
        }
        // Keep the distribution monotonic and avoid starving later lines when
        // there are enough words. Imperfect word allocation is expected: the
        // editor is the correction surface.
        let remaining_lines_after = widths.len() - line_idx - 1;
        if end == start && words.len() - start > remaining_lines_after {
            end = start + 1;
        }
        if words.len() - end < remaining_lines_after {
            end = words.len().saturating_sub(remaining_lines_after).max(start);
        }
        out.push(words[start..end].join(" "));
        start = end;
    }
    while out.len() < widths.len() {
        out.push(String::new());
    }
    out
}

fn prefill_transcripts(lines: &mut [ExtractedLine], spec: &TemplateSpec) {
    for block in &spec.blocks {
        let mut indexes: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.page == block.page && !line.strokes.is_empty())
            .map(|(idx, _)| idx)
            .collect();
        if indexes.is_empty() {
            continue;
        }
        // Extraction output is already sorted top-to-bottom per page, but sort
        // again defensively because line ids are not a geometry guarantee.
        indexes.sort_by(|&a, &b| lines[a].baseline.total_cmp(&lines[b].baseline));
        let widths: Vec<f32> = indexes.iter().map(|&idx| lines[idx].bbox.width()).collect();
        let pieces = distribute_block_text(&block.text, &widths);
        for (idx, piece) in indexes.into_iter().zip(pieces) {
            lines[idx].transcript = piece;
        }
    }
}

fn parse_optional_spec(spec_json: &str) -> Result<Option<TemplateSpec>> {
    let trimmed = spec_json.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return Ok(None);
    }
    let spec: TemplateSpec = serde_json::from_str(trimmed).context("parse template spec JSON")?;
    if spec.version != TEMPLATE_VERSION {
        bail!(
            "unsupported template spec version {}; expected v{} natural-capture spec",
            spec.version,
            TEMPLATE_VERSION
        );
    }
    Ok(Some(spec))
}

/// Extract template-independent line ink from decoded notebook pages.
///
/// Notebook pages are used in order and page numbers are 1-based. Only
/// `Item::Stroke` participates; PDF backgrounds, printed reference text,
/// shapes and images are intentionally ignored. The `Document` argument is
/// part of the stable boundary API for future attachment-aware heuristics.
pub fn extract(spec: Option<&TemplateSpec>, _doc: &Document, pages: &[Page]) -> ExtractionResult {
    let mut warnings = Vec::new();
    let mut lines = Vec::new();
    for (page_idx, page) in pages.iter().enumerate() {
        let page_no = page_idx as u32 + 1;
        let detected = detect_lines(page, page_no);
        warnings.extend(detected.warnings);
        lines.extend(detected.lines);
    }

    if let Some(spec) = spec {
        prefill_transcripts(&mut lines, spec);
    }

    let first_width = pages.first().map(|p| p.width).unwrap_or(0.0);
    let first_height = pages.first().map(|p| p.height).unwrap_or(0.0);
    ExtractionResult {
        version: 2,
        template_id: spec.map(|s| s.id.clone()).unwrap_or_default(),
        page_width: spec.map(|s| s.page_width).unwrap_or(first_width),
        page_height: spec.map(|s| s.page_height).unwrap_or(first_height),
        warnings,
        lines,
    }
}

/// JSON extraction boundary. `spec_json` may be empty or `null` for freeform
/// notebook input; otherwise it must be the v2 spec returned by
/// `template_pdf`.
pub fn extract_json(spec_json: &str, doc: &Document, pages: &[Page]) -> Result<String> {
    let spec = parse_optional_spec(spec_json)?;
    let extracted = extract(spec.as_ref(), doc, pages);
    serde_json::to_string(&extracted).context("serialize extraction JSON")
}

#[derive(Deserialize)]
struct SegmentLineRequest {
    line: ExtractedLine,
    transcript: Option<String>,
}

/// Segment one extraction line on demand.
///
/// Preferred input shape:
/// `{"line": <one extraction line object>, "transcript": "ground truth"}`.
/// The `transcript` member may be omitted when the line object already carries
/// it. For convenience a bare extraction line object is also accepted.
///
/// Output is the line object itself (not an envelope), with `transcript`,
/// `words` and non-null `segments` filled. Segment x coordinates use the same
/// normalized line coordinates as the input strokes.
pub fn segment_line_json(line_json: &str) -> Result<String> {
    let value: serde_json::Value =
        serde_json::from_str(line_json).context("parse segment-line request JSON")?;
    let (mut line, transcript) = if value.get("line").is_some() {
        let request: SegmentLineRequest =
            serde_json::from_value(value).context("parse segment-line request")?;
        let transcript = request
            .transcript
            .unwrap_or_else(|| request.line.transcript.clone());
        (request.line, transcript)
    } else {
        let line: ExtractedLine =
            serde_json::from_value(value).context("parse extraction line JSON")?;
        let transcript = line.transcript.clone();
        (line, transcript)
    };
    if transcript.trim().is_empty() {
        bail!(
            "line {} needs a non-empty transcript before segmentation",
            line.line_id
        );
    }
    line.transcript = transcript;
    segment::segment_line(&mut line);
    serde_json::to_string(&line).context("serialize segmented line JSON")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_text_distribution_is_proportional_and_lossless() {
        let text = "one two three four five six seven eight nine ten";
        let parts = distribute_block_text(text, &[2.0, 1.0, 1.0]);
        assert_eq!(parts.len(), 3);
        assert_eq!(parts.join(" "), text);
        assert!(parts[0].split_whitespace().count() > parts[1].split_whitespace().count());
    }

    #[test]
    fn segment_line_request_json_shape() {
        let line = ExtractedLine {
            line_id: "l".into(),
            page: 1,
            bbox: LineBBox {
                x0: 0.0,
                y0: 0.0,
                x1: 10.0,
                y1: 10.0,
            },
            baseline: 10.0,
            x_height: 10.0,
            ascender: 14.0,
            descender: 4.0,
            slope: 0.0,
            dx: 0.0,
            dy: 0.0,
            strokes: vec![InkStroke {
                points: vec![[0.0, 0.0], [20.0, -10.0]],
                normalized: vec![[0.0, 0.0], [20.0, -10.0]],
                width: 2.0,
                normalized_width: 2.0,
            }],
            transcript: String::new(),
            segments: None,
            words: Vec::new(),
            warnings: Vec::new(),
        };
        let request = serde_json::json!({"line": line, "transcript": "hi"});
        let out = segment_line_json(&request.to_string()).unwrap();
        let segmented: ExtractedLine = serde_json::from_str(&out).unwrap();
        assert_eq!(segmented.transcript, "hi");
        assert_eq!(segmented.segments.as_ref().map(Vec::len), Some(2));
        assert_eq!(segmented.words.len(), 1);
    }
}
