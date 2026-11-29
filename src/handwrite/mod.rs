//! Core handwriting calibration, extraction, profile compilation and
//! synthesis. Everything in this module is pure Rust and wasm-compatible: the
//! JSON functions below are the stable boundary used by the web layer.

pub mod extract;
pub mod profile;
pub mod segment;
pub mod synth;
pub mod template;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::doc::{Document, Page};
use crate::render::svg::page_to_svg;

pub use extract::{ExtractedLine, ExtractionResult, InkStroke, Segment, WordSpan};
pub use profile::{AdjustedExtraction, GlyphEntry, GlyphVariant, NormalizedStroke, Profile};
pub use synth::{SynthOutput, SynthParams, synthesize};
pub use template::{LineKind, TemplateLine, TemplateSpec, template_spec_v1};

/// Generate the fixed v1 calibration template. Returns PDF bytes and the
/// template specification JSON whose geometry extraction later relies on.
pub fn template_pdf() -> Result<(Vec<u8>, String)> {
    template::template_pdf_and_spec()
}

/// Extract line-grouped normalized ink and proposed segmentation from decoded
/// notebook pages. `spec_json` is the second value returned by [`template_pdf`].
pub fn extract_json(spec_json: &str, doc: &Document, pages: &[Page]) -> Result<String> {
    let spec: TemplateSpec = serde_json::from_str(spec_json).context("parse template spec JSON")?;
    let extracted = extract::extract(&spec, doc, pages);
    serde_json::to_string(&extracted).context("serialize extraction JSON")
}

/// Compile user-adjusted extraction JSON into `.oblyxfont` profile JSON.
pub fn compile_profile(adjusted_json: &str) -> Result<String> {
    let adjusted: AdjustedExtraction =
        serde_json::from_str(adjusted_json).context("parse adjusted extraction JSON")?;
    let id = profile::profile_id(adjusted_json);
    let compiled = profile::compile_adjusted(&adjusted, &id)?;
    serde_json::to_string(&compiled).context("serialize handwriting profile JSON")
}

#[derive(Serialize)]
struct PreviewJson {
    svg: String,
    missing: Vec<String>,
}

/// Render a one-page SVG preview of synthesized text. Layout still uses full
/// pagination internally; the preview contains the first page.
pub fn preview_svg(profile_json: &str, text: &str, params_json: &str) -> Result<String> {
    let profile: Profile = serde_json::from_str(profile_json).context("parse profile JSON")?;
    let params: SynthParams = if params_json.trim().is_empty() {
        SynthParams::default()
    } else {
        serde_json::from_str(params_json).context("parse synthesis params JSON")?
    };
    let output = synthesize(text, &profile, &params);
    let doc = Document::empty();
    let page = output
        .pages
        .first()
        .context("synthesis produced no pages")?;
    let svg = page_to_svg(page, &doc, 144.0);
    serde_json::to_string(&PreviewJson {
        svg,
        missing: output.missing,
    })
    .context("serialize preview JSON")
}
