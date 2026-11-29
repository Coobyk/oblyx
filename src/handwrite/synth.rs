use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::doc::{Item, Page, Stroke};
use crate::handwrite::profile::{GlyphEntry, NormalizedStroke, Profile};
use crate::handwrite::text::{compose_latin_nfc, is_lowercase_word};

const OVERLAP_EM: f32 = 0.08;
const PLACEHOLDER_WIDTH_EM: f32 = 0.62;
const SPACE_WIDTH_EM: f32 = 0.62;

/// Synthesis parameters. `font_size` is the rendered x-height in points (the
/// profile normalization unit), not a traditional full font em size.
/// `line_spacing` is a multiplier of `font_size` between baselines.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SynthParams {
    pub font_size: f32,
    pub ink_color: [f32; 4],
    /// Multiplier for the captured pen width (not horizontal glyph scaling).
    pub width_scale: f32,
    pub line_spacing: f32,
    pub page_width: f32,
    pub page_height: f32,
    pub margin_x: f32,
    pub margin_y: f32,
    pub seed: u64,
    /// Deterministic variation amount: 0 is mechanically regular, 1 is the
    /// full built-in jitter amplitude.
    pub jitter: f32,
}

impl Default for SynthParams {
    fn default() -> Self {
        Self {
            font_size: 22.0,
            ink_color: [0.08, 0.09, 0.12, 1.0],
            width_scale: 1.0,
            line_spacing: 2.15,
            page_width: 612.0,
            page_height: 792.0,
            margin_x: 54.0,
            margin_y: 54.0,
            seed: 1,
            jitter: 0.35,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SynthOutput {
    pub pages: Vec<Page>,
    /// Unique missing characters, in first-use order.
    pub missing: Vec<String>,
}

#[derive(Clone, Copy)]
struct XorShift64 {
    state: u64,
}

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self {
            state: seed ^ 0x9e37_79b9_7f4a_7c15,
        }
        .nonzero()
    }

    fn nonzero(mut self) -> Self {
        if self.state == 0 {
            self.state = 0x2545_f491_4f6c_dd1d;
        }
        self
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    fn unit(&mut self) -> f32 {
        (self.next_u64() >> 11) as f32 / (1u64 << 53) as f32
    }

    fn symmetric(&mut self) -> f32 {
        self.unit() * 2.0 - 1.0
    }
}

#[derive(Clone, Copy)]
struct Placement {
    origin_x: f32,
    baseline: f32,
    scale: f32,
    angle: f32,
    scale_factor: f32,
    baseline_shift: f32,
}

fn sanitize(params: &SynthParams) -> SynthParams {
    let mut out = params.clone();
    let default = SynthParams::default();
    if !(out.font_size.is_finite() && out.font_size > 0.0) {
        out.font_size = default.font_size;
    }
    if !(out.width_scale.is_finite() && out.width_scale > 0.0) {
        out.width_scale = default.width_scale;
    }
    if !(out.line_spacing.is_finite() && out.line_spacing > 0.0) {
        out.line_spacing = default.line_spacing;
    }
    if !(out.page_width.is_finite() && out.page_width > 0.0) {
        out.page_width = default.page_width;
    }
    if !(out.page_height.is_finite() && out.page_height > 0.0) {
        out.page_height = default.page_height;
    }
    if !out.margin_x.is_finite() {
        out.margin_x = default.margin_x;
    }
    if !out.margin_y.is_finite() {
        out.margin_y = default.margin_y;
    }
    out.jitter = if out.jitter.is_finite() {
        out.jitter.clamp(0.0, 1.0)
    } else {
        default.jitter
    };
    for c in &mut out.ink_color {
        *c = if c.is_finite() {
            c.clamp(0.0, 1.0)
        } else {
            0.0
        };
    }
    out
}

fn advance_width(width: f32) -> f32 {
    (width - OVERLAP_EM).max(width * 0.72)
}

fn glyph_entry(profile: &Profile, ch: char) -> Option<&GlyphEntry> {
    profile
        .glyphs
        .iter()
        .find(|g| g.ch.starts_with(ch) && g.ch.chars().count() == 1)
}

fn valid_width(width: f32) -> Option<f32> {
    (width.is_finite() && width > 0.0).then_some(width)
}

fn choose_variant_index(
    rng: &mut XorShift64,
    last_variant: &mut HashMap<char, usize>,
    len: usize,
    ch: char,
) -> usize {
    if len <= 1 {
        return 0;
    }
    let mut idx = (rng.next_u64() % len as u64) as usize;
    if last_variant.get(&ch) == Some(&idx) {
        idx = (idx + 1) % len;
    }
    last_variant.insert(ch, idx);
    idx
}

fn transform_point(p: [f32; 2], placement: Placement) -> [f32; 2] {
    let scale = placement.scale * placement.scale_factor;
    let dx = p[0] * scale;
    let dy = p[1] * scale;
    let (sin, cos) = placement.angle.sin_cos();
    [
        placement.origin_x + dx * cos - dy * sin,
        placement.baseline + placement.baseline_shift + dx * sin + dy * cos,
    ]
}

fn emit_normalized_strokes(
    items: &mut Vec<Item>,
    strokes: &[NormalizedStroke],
    placement: Placement,
    color: [f32; 4],
    width_scale: f32,
    fallback_width_em: f32,
) {
    for st in strokes {
        if st.points.is_empty() {
            continue;
        }
        let mut points: Vec<[f32; 2]> = st
            .points
            .iter()
            .filter(|p| p[0].is_finite() && p[1].is_finite())
            .map(|p| transform_point(*p, placement))
            .collect();
        if points.is_empty() {
            continue;
        }
        if points.len() == 1 {
            let p = points[0];
            points.push([p[0] + 0.08, p[1] + 0.02]);
        }
        let width_em = if st.width.is_finite() && st.width > 0.0 {
            st.width
        } else {
            fallback_width_em.max(0.01)
        };
        items.push(Item::Stroke(Stroke {
            points,
            width: (width_em * placement.scale * width_scale).max(0.2),
            rgba: color,
            dash: None,
            parented: false,
        }));
    }
}

fn push_placeholder(items: &mut Vec<Item>, x: f32, baseline: f32, scale: f32, color: [f32; 4]) {
    let w = PLACEHOLDER_WIDTH_EM * scale * 0.82;
    let h = scale;
    let mut c = color;
    c[3] = (c[3] * 0.55).max(0.25);
    items.push(Item::Stroke(Stroke {
        points: vec![
            [x, baseline],
            [x, baseline - h],
            [x + w, baseline - h],
            [x + w, baseline],
            [x, baseline],
        ],
        width: (scale * 0.07).max(1.0),
        rgba: c,
        dash: Some([2.0, 2.0]),
        parented: false,
    }));
}

struct Synthesizer<'a> {
    profile: &'a Profile,
    params: SynthParams,
    rng: XorShift64,
    variant_rng: XorShift64,
    missing: Vec<String>,
    last_variant: HashMap<char, usize>,
}

impl<'a> Synthesizer<'a> {
    fn new(profile: &'a Profile, params: SynthParams) -> Self {
        let seed = params.seed;
        Self {
            profile,
            params,
            rng: XorShift64::new(seed),
            variant_rng: XorShift64::new(seed ^ 0x6a09_e667_f3bc_c909),
            missing: Vec::new(),
            last_variant: HashMap::new(),
        }
    }

    fn fallback_pen_em(&self) -> f32 {
        let mean = self.profile.metrics.pen_width.mean;
        if mean.is_finite() && mean > 0.0 {
            mean
        } else {
            0.09
        }
    }

    fn word_fragment(&self, word: &str) -> Option<&crate::handwrite::profile::WordFragment> {
        if !is_lowercase_word(word) {
            return None;
        }
        self.profile.words.iter().find(|w| w.word == word)
    }

    fn measure_word(&self, word: &str) -> f32 {
        if let Some(fragment) = self.word_fragment(word)
            && fragment.width.is_finite()
            && fragment.width > 0.0
        {
            return fragment.width;
        }
        let mut variant_rng = self.variant_rng;
        let mut last_variant = self.last_variant.clone();
        let widths: Vec<f32> = word
            .chars()
            .map(|ch| {
                let Some(entry) = glyph_entry(self.profile, ch) else {
                    return PLACEHOLDER_WIDTH_EM;
                };
                if entry.variants.is_empty() {
                    return PLACEHOLDER_WIDTH_EM;
                }
                let idx = choose_variant_index(
                    &mut variant_rng,
                    &mut last_variant,
                    entry.variants.len(),
                    ch,
                );
                valid_width(entry.variants[idx].width).unwrap_or(PLACEHOLDER_WIDTH_EM)
            })
            .collect();
        if widths.is_empty() {
            return 0.0;
        }
        let mut total = widths[widths.len() - 1];
        for w in &widths[..widths.len() - 1] {
            total += advance_width(*w);
        }
        total.max(0.05)
    }

    fn choose_variant(&mut self, len: usize, ch: char) -> usize {
        choose_variant_index(&mut self.variant_rng, &mut self.last_variant, len, ch)
    }

    fn mark_missing(&mut self, ch: char) {
        let s = ch.to_string();
        if !self.missing.contains(&s) {
            self.missing.push(s);
        }
    }

    fn glyph_jitter(&mut self) -> (f32, f32, f32) {
        let j = self.params.jitter;
        if j <= 0.0 {
            return (0.0, 0.0, 1.0);
        }
        (
            self.rng.symmetric() * 2.1f32.to_radians() * j,
            self.rng.symmetric() * 0.055 * self.params.font_size * j,
            1.0 + self.rng.symmetric() * 0.025 * j,
        )
    }

    fn draw_word(&mut self, items: &mut Vec<Item>, word: &str, x: f32, baseline: f32) {
        let scale = self.params.font_size;
        let color = self.params.ink_color;
        let fragment = self.word_fragment(word).map(|f| f.strokes.clone());
        if let Some(strokes) = fragment {
            let (_, baseline_shift, scale_factor) = self.glyph_jitter();
            let placement = Placement {
                origin_x: x,
                baseline,
                scale,
                angle: 0.0,
                scale_factor,
                baseline_shift,
            };
            emit_normalized_strokes(
                items,
                &strokes,
                placement,
                color,
                self.params.width_scale,
                self.fallback_pen_em(),
            );
            return;
        }

        let chars: Vec<char> = word.chars().collect();
        let mut pen = x;
        for (idx, ch) in chars.iter().copied().enumerate() {
            let Some(entry) = glyph_entry(self.profile, ch) else {
                push_placeholder(items, pen, baseline, scale, color);
                self.mark_missing(ch);
                if idx + 1 < chars.len() {
                    pen += advance_width(PLACEHOLDER_WIDTH_EM) * scale;
                }
                continue;
            };
            if entry.variants.is_empty() {
                push_placeholder(items, pen, baseline, scale, color);
                self.mark_missing(ch);
                if idx + 1 < chars.len() {
                    pen += advance_width(PLACEHOLDER_WIDTH_EM) * scale;
                }
                continue;
            }
            let variant_len = entry.variants.len();
            let variant_idx = self.choose_variant(variant_len, ch);
            let Some(entry) = glyph_entry(self.profile, ch) else {
                continue;
            };
            let variant = &entry.variants[variant_idx];
            let variant_width = valid_width(variant.width).unwrap_or(PLACEHOLDER_WIDTH_EM);
            let (angle, baseline_shift, scale_factor) = self.glyph_jitter();
            let placement = Placement {
                origin_x: pen,
                baseline,
                scale,
                angle,
                scale_factor,
                baseline_shift,
            };
            emit_normalized_strokes(
                items,
                &variant.strokes,
                placement,
                color,
                self.params.width_scale,
                self.fallback_pen_em(),
            );
            if idx + 1 < chars.len() {
                pen += advance_width(variant_width) * scale;
            }
        }
    }
}

fn new_page(index: usize, width: f32, height: f32) -> Page {
    Page {
        uuid: format!("handwrite-{index}"),
        items: Vec::new(),
        width,
        height,
    }
}

/// Render `text` as vector handwriting pages in the shared document model.
pub fn synthesize(text: &str, profile: &Profile, params: &SynthParams) -> SynthOutput {
    let params = sanitize(params);
    let mut synth = Synthesizer::new(profile, params.clone());
    let text = compose_latin_nfc(text);
    let scale = params.font_size;
    let ascender_ratio = if profile.metrics.mean_x_height > 0.0 {
        (profile.metrics.mean_ascender / profile.metrics.mean_x_height).max(1.0)
    } else {
        1.45
    };
    let descender_ratio = if profile.metrics.mean_x_height > 0.0 {
        (profile.metrics.mean_descender / profile.metrics.mean_x_height).max(0.25)
    } else {
        0.6
    };
    let left = params.margin_x;
    let right = (params.page_width - params.margin_x).max(left + scale);
    let line_step = scale * params.line_spacing.max(1.05);
    let first_baseline = params.margin_y + scale * ascender_ratio;
    let bottom_baseline = params.page_height - params.margin_y - scale * descender_ratio;
    let space_width = SPACE_WIDTH_EM * scale;

    let mut pages = vec![new_page(1, params.page_width, params.page_height)];
    let mut baseline = first_baseline;
    let mut x = left;
    for (paragraph_idx, paragraph) in text.split('\n').enumerate() {
        if paragraph_idx > 0 {
            x = left;
            baseline += line_step;
            if baseline > bottom_baseline {
                pages.push(new_page(
                    pages.len() + 1,
                    params.page_width,
                    params.page_height,
                ));
                baseline = first_baseline;
            }
        }
        for word in paragraph.split_whitespace() {
            let width = synth.measure_word(word) * scale;
            if x > left && x + width > right {
                x = left;
                baseline += line_step;
                if baseline > bottom_baseline {
                    pages.push(new_page(
                        pages.len() + 1,
                        params.page_width,
                        params.page_height,
                    ));
                    baseline = first_baseline;
                }
            }
            let Some(page) = pages.last_mut() else {
                continue;
            };
            synth.draw_word(&mut page.items, word, x, baseline);
            x += width + space_width;
        }
    }

    SynthOutput {
        pages,
        missing: synth.missing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handwrite::profile::{GlyphVariant, PenWidthStats, ProfileMetrics, WordFragment};

    fn norm(points: &[[f32; 2]]) -> NormalizedStroke {
        NormalizedStroke {
            points: points.to_vec(),
            width: 0.08,
        }
    }

    fn fixture_profile() -> Profile {
        let glyphs = ["a", "b", "t", "z"]
            .into_iter()
            .map(|ch| GlyphEntry {
                ch: ch.into(),
                variants: vec![
                    GlyphVariant {
                        strokes: vec![norm(&[[0.0, 0.0], [0.35, -0.8], [0.7, 0.0]])],
                        width: 0.8,
                        source_line: "l".into(),
                        source_char_index: 0,
                    },
                    GlyphVariant {
                        strokes: vec![norm(&[[0.0, 0.0], [0.45, -0.7], [0.7, 0.0]])],
                        width: 0.8,
                        source_line: "l".into(),
                        source_char_index: 1,
                    },
                ],
            })
            .collect();
        Profile {
            version: 1,
            id: "test".into(),
            glyphs,
            words: vec![WordFragment {
                word: "ab".into(),
                strokes: vec![norm(&[[0.0, 0.0], [1.2, -0.7]])],
                width: 1.35,
            }],
            metrics: ProfileMetrics {
                mean_x_height: 17.0,
                mean_ascender: 25.0,
                mean_descender: 10.0,
                slant: 0.0,
                pen_width: PenWidthStats {
                    min: 0.08,
                    mean: 0.08,
                    max: 0.08,
                },
            },
        }
    }

    fn stroke_count(output: &SynthOutput) -> usize {
        output
            .pages
            .iter()
            .flat_map(|p| &p.items)
            .filter(|i| matches!(i, Item::Stroke(_)))
            .count()
    }

    #[test]
    fn synthesis_is_seeded_and_produces_strokes() {
        let profile = fixture_profile();
        let params = SynthParams {
            seed: 42,
            ..SynthParams::default()
        };
        let a = synthesize("tab abba", &profile, &params);
        let b = synthesize("tab abba", &profile, &params);
        assert!(stroke_count(&a) > 0);
        assert_eq!(a.pages.len(), b.pages.len());
        assert_eq!(stroke_count(&a), stroke_count(&b));
        assert!(a.missing.is_empty());
    }

    #[test]
    fn measured_word_matches_selected_variant_advances() {
        let mut profile = fixture_profile();
        let a = profile.glyphs.iter_mut().find(|g| g.ch == "a").unwrap();
        a.variants[0].width = 0.5;
        a.variants[1].width = 1.0;
        let mut synth = Synthesizer::new(&profile, SynthParams::default());
        let measured = synth.measure_word("aa");
        let first = synth.choose_variant(2, 'a');
        let second = synth.choose_variant(2, 'a');
        let a = profile.glyphs.iter().find(|g| g.ch == "a").unwrap();
        let expected = advance_width(a.variants[first].width) + a.variants[second].width;
        assert!(
            (measured - expected).abs() < 1e-5,
            "{measured} != {expected}"
        );
    }

    #[test]
    fn variant_selection_avoids_immediate_repeat() {
        let profile = fixture_profile();
        let mut synth = Synthesizer::new(&profile, SynthParams::default());
        let first = synth.choose_variant(2, 'a');
        let second = synth.choose_variant(2, 'a');
        assert_ne!(first, second);
    }

    #[test]
    fn missing_character_gets_placeholder_and_is_reported_once() {
        let profile = fixture_profile();
        let output = synthesize("qqq", &profile, &SynthParams::default());
        assert_eq!(output.missing, vec!["q"]);
        assert!(stroke_count(&output) >= 3);
    }

    #[test]
    fn whole_word_fragment_is_preferred() {
        let profile = fixture_profile();
        let output = synthesize("ab", &profile, &SynthParams::default());
        assert_eq!(stroke_count(&output), 1);
    }
}
