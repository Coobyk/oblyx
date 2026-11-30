//! Core handwriting capture, extraction, profile compilation and synthesis.
//! Everything in this module is pure Rust and wasm-compatible: the JSON
//! functions below are the stable boundary used by the web layer.
//!
//! v2 capture is template-independent: ink lines are detected from notebook
//! strokes themselves, and a per-line transcript supplies the ground truth.
//! Normalized extraction coordinates use each line's left baseline point as
//! origin, positive x along the fitted baseline and positive y downward along
//! its normal (so body ink usually has negative y).

pub mod extract;
pub mod lines;
pub mod profile;
pub mod segment;
pub mod synth;
pub mod template;
mod text;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::doc::Document;
use crate::render::svg::page_to_svg;

pub use extract::{
    ExtractedLine, ExtractionResult, InkStroke, LineBBox, Segment, WordSpan, extract_json,
    segment_line_json,
};
pub use profile::{
    AdjustedExtraction, GlyphEntry, GlyphVariant, NormalizedStroke, Profile, VariantQaConfig,
    VariantQaReport, curate_variants,
};
pub use synth::{SynthOutput, SynthParams, synthesize};
pub use template::{
    HAN_FONT_NAME, LATIN_FONT_NAME, PaperSpec, PaperStyle, RulingSpacing, TemplateBlock,
    TemplateFont, TemplateOptions, TemplatePageSize, TemplatePageSpec, TemplateSpec,
    template_spec_v2,
};

/// Generate a v2 natural-paper capture template. `options_json` uses the
/// [`TemplateOptions`] shape; empty or `null` selects defaults. `fonts` is a
/// list of `(font_name, font_bytes)` pairs; font bytes may be gzip-compressed.
/// Returns PDF bytes plus the v2 spec JSON describing paper, pages, reference
/// blocks, and glyph-coverage warnings.
pub fn template_pdf(options_json: &str, fonts: &[TemplateFont<'_>]) -> Result<(Vec<u8>, String)> {
    template::template_pdf_and_spec(options_json, fonts)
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
