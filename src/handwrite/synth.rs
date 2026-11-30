use serde::{Deserialize, Serialize};

use crate::doc::{Item, Page, Stroke};
use crate::handwrite::profile::{
    GlyphEntry, GlyphVariant, NormalizedStroke, Profile, variant_endpoints, variant_entry_dir,
    variant_exit_dir,
};
use crate::handwrite::text::{compose_latin_nfc, is_lowercase_word};

const OVERLAP_EM: f32 = 0.08;
const PLACEHOLDER_WIDTH_EM: f32 = 0.62;
const SPACE_WIDTH_EM: f32 = 0.62;
const TAU: f32 = std::f32::consts::TAU;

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
    /// full built-in jitter amplitude. It controls glyph geometry, stroke
    /// micro-warps, spacing noise, and line drift together.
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

    /// Bell-shaped approximation in [-1, 1], adequate for handwriting noise
    /// without pulling in a random-number dependency.
    fn normal(&mut self) -> f32 {
        (self.unit() + self.unit() + self.unit()) / 1.5 - 1.0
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

#[derive(Clone, Copy)]
struct LineShape {
    x_offset: f32,
    baseline_offset: f32,
    drift_amplitude: f32,
    drift_phase: f32,
    drift_cycles: f32,
}

impl LineShape {
    fn baseline_at(self, nominal: f32, x: f32, left: f32, right: f32) -> f32 {
        let span = (right - left).max(1.0);
        nominal
            + self.baseline_offset
            + self.drift_amplitude
                * ((x - left) / span * TAU * self.drift_cycles + self.drift_phase).sin()
    }
}

#[derive(Clone, Copy)]
struct WordDrawContext {
    x: f32,
    nominal_baseline: f32,
    line: LineShape,
    left: f32,
    right: f32,
    size_factor: f32,
}

#[derive(Clone)]
struct PlannedGlyph {
    ch: char,
    variant: Option<usize>,
    advance_after_em: Option<f32>,
    angle: f32,
    baseline_shift: f32,
    scale_factor: f32,
    connect_after: bool,
}

#[derive(Clone)]
struct WordPlan {
    width_em: f32,
    whole_word: bool,
    glyphs: Vec<PlannedGlyph>,
    angle: f32,
    baseline_shift: f32,
    scale_factor: f32,
    sequence: u64,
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

fn glyph_variant(profile: &Profile, ch: char, index: usize) -> Option<&GlyphVariant> {
    glyph_entry(profile, ch)?.variants.get(index)
}

fn valid_width(width: f32) -> Option<f32> {
    (width.is_finite() && width > 0.0).then_some(width)
}

fn normalized_dir(dir: Option<[f32; 2]>) -> Option<[f32; 2]> {
    let v = dir?;
    if !v[0].is_finite() || !v[1].is_finite() {
        return None;
    }
    let len = v[0].hypot(v[1]);
    (len > 1e-5).then_some([v[0] / len, v[1] / len])
}

fn join_dot(a: &GlyphVariant, b: &GlyphVariant) -> Option<f32> {
    let exit = normalized_dir(variant_exit_dir(a).or(a.exit_dir))?;
    let entry = normalized_dir(variant_entry_dir(b).or(b.entry_dir))?;
    Some((exit[0] * entry[0] + exit[1] * entry[1]).clamp(-1.0, 1.0))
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

fn deform_points(points: &[[f32; 2]], rng: &mut XorShift64, amplitude: f32) -> Vec<[f32; 2]> {
    if points.len() < 3 || amplitude <= 0.0 {
        return points.to_vec();
    }
    let n = points.len();
    let mut noise_x: Vec<f32> = (0..n).map(|_| rng.symmetric()).collect();
    let mut noise_y: Vec<f32> = (0..n).map(|_| rng.symmetric()).collect();
    for _ in 0..2 {
        for noise in [&mut noise_x, &mut noise_y] {
            let old = noise.clone();
            for i in 1..n - 1 {
                noise[i] = (old[i - 1] + old[i] * 2.0 + old[i + 1]) * 0.25;
            }
            noise[0] = 0.0;
            noise[n - 1] = 0.0;
        }
    }
    let mut out = Vec::with_capacity(n);
    for (i, p) in points.iter().copied().enumerate() {
        let taper = if i == 0 || i + 1 == n {
            0.0
        } else {
            (std::f32::consts::PI * i as f32 / (n - 1) as f32)
                .sin()
                .max(0.0)
                .powf(0.65)
        };
        out.push([
            p[0] + noise_x[i] * amplitude * taper,
            p[1] + noise_y[i] * amplitude * taper,
        ]);
    }
    if let (Some(first), Some(orig)) = (out.first_mut(), points.first()) {
        *first = *orig;
    }
    if let (Some(last), Some(orig)) = (out.last_mut(), points.last()) {
        *last = *orig;
    }
    out
}

#[derive(Clone, Copy)]
struct InkStyle {
    color: [f32; 4],
    width_scale: f32,
    fallback_width_em: f32,
    warp_seed: u64,
    warp_amount: f32,
}

fn emit_normalized_strokes(
    items: &mut Vec<Item>,
    strokes: &[NormalizedStroke],
    placement: Placement,
    style: InkStyle,
) {
    for (stroke_idx, st) in strokes.iter().enumerate() {
        if st.points.is_empty() {
            continue;
        }
        let clean: Vec<[f32; 2]> = st
            .points
            .iter()
            .copied()
            .filter(|p| p[0].is_finite() && p[1].is_finite())
            .collect();
        if clean.is_empty() {
            continue;
        }
        let mut stroke_rng =
            XorShift64::new(style.warp_seed ^ ((stroke_idx as u64 + 1) * 0x9e37_79b9));
        let warped = deform_points(&clean, &mut stroke_rng, style.warp_amount);
        let mut points: Vec<[f32; 2]> = warped
            .iter()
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
            style.fallback_width_em.max(0.01)
        };
        items.push(Item::Stroke(Stroke {
            points,
            width: (width_em * placement.scale * style.width_scale).max(0.2),
            rgba: style.color,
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

fn emit_connector(
    items: &mut Vec<Item>,
    from: [f32; 2],
    to: [f32; 2],
    scale: f32,
    color: [f32; 4],
    width: f32,
    seed: u64,
) {
    let dx = to[0] - from[0];
    let distance = dx.hypot(to[1] - from[1]);
    if !distance.is_finite() || distance < 0.35 || distance > scale * 0.72 || dx < -scale * 0.12 {
        return;
    }
    let mut rng = XorShift64::new(seed ^ 0x632b_e5ab);
    let lift = (rng.symmetric() * 0.035 - 0.018) * scale;
    let control = [(from[0] + to[0]) * 0.5, (from[1] + to[1]) * 0.5 + lift];
    let mut points = Vec::with_capacity(5);
    for step in 0..5 {
        let t = step as f32 / 4.0;
        let mt = 1.0 - t;
        points.push([
            mt * mt * from[0] + 2.0 * mt * t * control[0] + t * t * to[0],
            mt * mt * from[1] + 2.0 * mt * t * control[1] + t * t * to[1],
        ]);
    }
    items.push(Item::Stroke(Stroke {
        points,
        width: width.max(0.2),
        rgba: color,
        dash: None,
        parented: false,
    }));
}

struct Synthesizer<'a> {
    profile: &'a Profile,
    params: SynthParams,
    rng: XorShift64,
    variant_rng: XorShift64,
    spacing_rng: XorShift64,
    line_rng: XorShift64,
    missing: Vec<String>,
    next_plan_sequence: u64,
}

impl<'a> Synthesizer<'a> {
    fn new(profile: &'a Profile, params: SynthParams) -> Self {
        let seed = params.seed;
        Self {
            profile,
            params,
            rng: XorShift64::new(seed),
            variant_rng: XorShift64::new(seed ^ 0x6a09_e667_f3bc_c909),
            spacing_rng: XorShift64::new(seed ^ 0xbb67_ae85_84ca_a73b),
            line_rng: XorShift64::new(seed ^ 0x3c6e_f372_fe94_f82b),
            missing: Vec::new(),
            next_plan_sequence: 1,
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

    fn ink_style(&self, warp_seed: u64) -> InkStyle {
        InkStyle {
            color: self.params.ink_color,
            width_scale: self.params.width_scale,
            fallback_width_em: self.fallback_pen_em(),
            warp_seed,
            warp_amount: 0.032 * self.params.jitter,
        }
    }

    fn word_fragment(&self, word: &str) -> Option<&crate::handwrite::profile::WordFragment> {
        if !is_lowercase_word(word) {
            return None;
        }
        self.profile.words.iter().find(|w| w.word == word)
    }

    fn glyph_jitter(&mut self) -> (f32, f32, f32) {
        let j = self.params.jitter;
        if j <= 0.0 {
            return (0.0, 0.0, 1.0);
        }
        (
            self.rng.normal() * 2.1f32.to_radians() * j,
            self.rng.normal() * 0.055 * self.params.font_size * j,
            1.0 + self.rng.normal() * 0.025 * j,
        )
    }

    fn noisy_advance(&mut self, width: f32) -> f32 {
        let base = advance_width(width);
        let j = self.params.jitter;
        if j <= 0.0 {
            return base;
        }
        (base * (1.0 + self.spacing_rng.normal() * 0.055 * j)
            + self.spacing_rng.normal() * 0.012 * j)
            .max(width * 0.58)
            .max(0.03)
    }

    fn line_shape(&mut self) -> LineShape {
        let j = self.params.jitter;
        if j <= 0.0 {
            return LineShape {
                x_offset: 0.0,
                baseline_offset: 0.0,
                drift_amplitude: 0.0,
                drift_phase: 0.0,
                drift_cycles: 1.0,
            };
        }
        let size = self.params.font_size;
        let raw_x = self.line_rng.normal().abs() * 0.2 * size * j;
        LineShape {
            x_offset: raw_x,
            baseline_offset: self.line_rng.normal() * 0.05 * size * j,
            drift_amplitude: (0.018 + self.line_rng.unit() * 0.032) * size * j,
            drift_phase: self.line_rng.unit() * TAU,
            drift_cycles: 0.65 + self.line_rng.unit() * 0.75,
        }
    }

    fn transition_score(&self, cha: char, ia: usize, chb: char, ib: usize) -> f32 {
        let mut score = 0.0;
        if let (Some(a), Some(b)) = (
            glyph_variant(self.profile, cha, ia),
            glyph_variant(self.profile, chb, ib),
        ) && let Some(dot) = join_dot(a, b)
        {
            score += dot * 1.35;
        }
        if cha == chb && ia == ib {
            score -= 0.55;
        }
        score
    }

    fn plan_variant_run(
        &mut self,
        chars: &[char],
        start: usize,
        end: usize,
        out: &mut [Option<usize>],
    ) {
        let run_len = end - start;
        let mut node_scores: Vec<Vec<f32>> = Vec::with_capacity(run_len);
        let mut widths = Vec::with_capacity(run_len);
        for &ch in chars.iter().take(end).skip(start) {
            let len = glyph_entry(self.profile, ch)
                .map(|entry| entry.variants.len())
                .unwrap_or(0);
            widths.push(len);
            node_scores.push(
                (0..len)
                    .map(|_| self.variant_rng.unit() * 0.5)
                    .collect::<Vec<_>>(),
            );
        }
        if run_len == 1 {
            out[start] = (widths[0] > 0).then_some(0);
            return;
        }

        let mut dp: Vec<Vec<f32>> = vec![node_scores[0].clone()];
        let mut parents: Vec<Vec<usize>> = vec![vec![0; widths[0]]];
        for rel in 1..run_len {
            let pos = start + rel;
            let len = widths[rel];
            let mut row = vec![f32::NEG_INFINITY; len];
            let mut parent_row = vec![0usize; len];
            for idx in 0..len {
                for (prev, prev_score) in dp[rel - 1].iter().copied().enumerate() {
                    let score =
                        prev_score + self.transition_score(chars[pos - 1], prev, chars[pos], idx);
                    if score > row[idx] {
                        row[idx] = score;
                        parent_row[idx] = prev;
                    }
                }
                row[idx] += node_scores[rel][idx];
            }
            dp.push(row);
            parents.push(parent_row);
        }
        let mut idx = dp[run_len - 1]
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a.total_cmp(b))
            .map(|(idx, _)| idx)
            .unwrap_or(0);
        for rel in (0..run_len).rev() {
            out[start + rel] = Some(idx);
            if rel > 0 {
                idx = parents[rel][idx];
            }
        }
    }

    fn choose_variant_indices(&mut self, chars: &[char]) -> Vec<Option<usize>> {
        let mut out = vec![None; chars.len()];
        let mut pos = 0usize;
        while pos < chars.len() {
            while pos < chars.len()
                && glyph_entry(self.profile, chars[pos])
                    .map(|entry| entry.variants.is_empty())
                    .unwrap_or(true)
            {
                pos += 1;
            }
            if pos >= chars.len() {
                break;
            }
            let start = pos;
            while pos < chars.len()
                && glyph_entry(self.profile, chars[pos])
                    .map(|entry| !entry.variants.is_empty())
                    .unwrap_or(false)
            {
                pos += 1;
            }
            self.plan_variant_run(chars, start, pos, &mut out);
        }
        out
    }

    fn connection_allowed(&self, cha: char, ia: usize, chb: char, ib: usize) -> bool {
        let Some(a) = glyph_variant(self.profile, cha, ia) else {
            return false;
        };
        let Some(b) = glyph_variant(self.profile, chb, ib) else {
            return false;
        };
        let Some(dot) = join_dot(a, b) else {
            return false;
        };
        let exit = normalized_dir(variant_exit_dir(a).or(a.exit_dir));
        dot > 0.48 && exit.is_some_and(|dir| dir[0] > 0.12)
    }

    fn mark_missing(&mut self, ch: char) {
        let s = ch.to_string();
        if !self.missing.contains(&s) {
            self.missing.push(s);
        }
    }

    fn plan_word(&mut self, word: &str) -> WordPlan {
        let sequence = self.next_plan_sequence;
        self.next_plan_sequence += 1;
        let (word_angle, word_baseline_shift, word_scale_factor) = self.glyph_jitter();
        if let Some(fragment) = self.word_fragment(word) {
            return WordPlan {
                width_em: valid_width(fragment.width).unwrap_or(PLACEHOLDER_WIDTH_EM),
                whole_word: true,
                glyphs: Vec::new(),
                angle: word_angle,
                baseline_shift: word_baseline_shift,
                scale_factor: word_scale_factor,
                sequence,
            };
        }

        let chars: Vec<char> = word.chars().collect();
        let variant_indices = self.choose_variant_indices(&chars);
        let mut glyphs = Vec::with_capacity(chars.len());
        let mut total = 0.0;
        for (idx, ch) in chars.iter().copied().enumerate() {
            let variant_idx = variant_indices[idx];
            let width_em = variant_idx
                .and_then(|variant| glyph_variant(self.profile, ch, variant))
                .and_then(|variant| valid_width(variant.width))
                .unwrap_or(PLACEHOLDER_WIDTH_EM);
            if variant_idx.is_none() {
                self.mark_missing(ch);
            }
            let (angle, baseline_shift, scale_factor) = self.glyph_jitter();
            let advance_after_em = (idx + 1 < chars.len()).then(|| self.noisy_advance(width_em));
            total += advance_after_em.unwrap_or(width_em);
            glyphs.push(PlannedGlyph {
                ch,
                variant: variant_idx,
                advance_after_em,
                angle,
                baseline_shift,
                scale_factor,
                connect_after: false,
            });
        }
        for idx in 0..glyphs.len().saturating_sub(1) {
            let connect = match (
                glyphs[idx].variant,
                glyphs.get(idx + 1).and_then(|g| g.variant),
            ) {
                (Some(a), Some(b)) => {
                    self.connection_allowed(glyphs[idx].ch, a, glyphs[idx + 1].ch, b)
                }
                _ => false,
            };
            glyphs[idx].connect_after = connect;
        }
        WordPlan {
            width_em: total.max(0.05),
            whole_word: false,
            glyphs,
            angle: word_angle,
            baseline_shift: word_baseline_shift,
            scale_factor: word_scale_factor,
            sequence,
        }
    }

    fn next_space_width(&mut self) -> f32 {
        let base = SPACE_WIDTH_EM * self.params.font_size;
        let j = self.params.jitter;
        if j <= 0.0 {
            return base;
        }
        (base * (1.0 + self.spacing_rng.normal() * 0.18 * j)).clamp(base * 0.72, base * 1.32)
    }

    fn draw_word(&self, items: &mut Vec<Item>, word: &str, plan: &WordPlan, ctx: WordDrawContext) {
        let scale = self.params.font_size * ctx.size_factor;
        let color = self.params.ink_color;
        if plan.whole_word {
            if let Some(fragment) = self.word_fragment(word) {
                let placement = Placement {
                    origin_x: ctx.x,
                    baseline: ctx.line.baseline_at(
                        ctx.nominal_baseline,
                        ctx.x,
                        ctx.left,
                        ctx.right,
                    ),
                    scale,
                    angle: plan.angle,
                    scale_factor: plan.scale_factor,
                    baseline_shift: plan.baseline_shift * ctx.size_factor,
                };
                let warp_seed =
                    self.params.seed ^ plan.sequence.wrapping_mul(0x0000_0100_0000_01b3);
                emit_normalized_strokes(
                    items,
                    &fragment.strokes,
                    placement,
                    self.ink_style(warp_seed),
                );
            }
            return;
        }

        let mut pen = ctx.x;
        let mut placements = Vec::with_capacity(plan.glyphs.len());
        for (idx, glyph) in plan.glyphs.iter().enumerate() {
            let baseline = ctx
                .line
                .baseline_at(ctx.nominal_baseline, pen, ctx.left, ctx.right);
            let placement = Placement {
                origin_x: pen,
                baseline,
                scale,
                angle: glyph.angle,
                scale_factor: glyph.scale_factor,
                baseline_shift: glyph.baseline_shift * ctx.size_factor,
            };
            placements.push(placement);
            let Some(variant_idx) = glyph.variant else {
                push_placeholder(items, pen, baseline, scale, color);
                if let Some(advance) = glyph.advance_after_em {
                    pen += advance * scale;
                }
                continue;
            };
            let Some(variant) = glyph_variant(self.profile, glyph.ch, variant_idx) else {
                continue;
            };
            let warp_seed = self.params.seed
                ^ plan.sequence.wrapping_mul(0x0000_0100_0000_01b3)
                ^ ((idx as u64 + 1) * 0x85eb_ca6b);
            emit_normalized_strokes(
                items,
                &variant.strokes,
                placement,
                self.ink_style(warp_seed),
            );
            if let Some(advance) = glyph.advance_after_em {
                pen += advance * scale;
            }
        }

        for idx in 0..plan.glyphs.len().saturating_sub(1) {
            if !plan.glyphs[idx].connect_after {
                continue;
            }
            let (Some(a), Some(b)) = (plan.glyphs[idx].variant, plan.glyphs[idx + 1].variant)
            else {
                continue;
            };
            let (Some(va), Some(vb)) = (
                glyph_variant(self.profile, plan.glyphs[idx].ch, a),
                glyph_variant(self.profile, plan.glyphs[idx + 1].ch, b),
            ) else {
                continue;
            };
            let (Some((_, exit_a)), Some((entry_b, _))) =
                (variant_endpoints(va), variant_endpoints(vb))
            else {
                continue;
            };
            let from = transform_point(exit_a, placements[idx]);
            let to = transform_point(entry_b, placements[idx + 1]);
            emit_connector(
                items,
                from,
                to,
                scale,
                color,
                (self.fallback_pen_em() * scale * self.params.width_scale * 0.82).max(0.2),
                self.params.seed ^ plan.sequence.wrapping_mul(0x27d4_eb2f) ^ idx as u64,
            );
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct InkBBox {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

impl InkBBox {
    fn width(self) -> f32 {
        self.x1 - self.x0
    }

    fn height(self) -> f32 {
        self.y1 - self.y0
    }
}

fn items_bbox(items: &[Item]) -> Option<InkBBox> {
    let mut bbox: Option<InkBBox> = None;
    for item in items {
        let Item::Stroke(stroke) = item else {
            continue;
        };
        let pad = (stroke.width * 0.5).max(0.0);
        for p in &stroke.points {
            if !p[0].is_finite() || !p[1].is_finite() {
                continue;
            }
            let next = InkBBox {
                x0: p[0] - pad,
                y0: p[1] - pad,
                x1: p[0] + pad,
                y1: p[1] + pad,
            };
            bbox = Some(match bbox {
                None => next,
                Some(old) => InkBBox {
                    x0: old.x0.min(next.x0),
                    y0: old.y0.min(next.y0),
                    x1: old.x1.max(next.x1),
                    y1: old.y1.max(next.y1),
                },
            });
        }
    }
    bbox
}

fn translate_items(items: &mut [Item], dx: f32, dy: f32) {
    if dx.abs() < 1e-6 && dy.abs() < 1e-6 {
        return;
    }
    for item in items {
        let Item::Stroke(stroke) = item else {
            continue;
        };
        for p in &mut stroke.points {
            p[0] += dx;
            p[1] += dy;
        }
    }
}

fn scale_items(items: &mut [Item], origin: [f32; 2], factor: f32) {
    if !(factor.is_finite() && factor > 0.0) || (factor - 1.0).abs() < 1e-6 {
        return;
    }
    for item in items {
        let Item::Stroke(stroke) = item else {
            continue;
        };
        for p in &mut stroke.points {
            p[0] = origin[0] + (p[0] - origin[0]) * factor;
            p[1] = origin[1] + (p[1] - origin[1]) * factor;
        }
        stroke.width *= factor;
    }
}

struct LayoutState {
    left: f32,
    line_step: f32,
    first_baseline: f32,
    bottom_baseline: f32,
    baseline: f32,
    line_left: f32,
    x: f32,
    line: LineShape,
}

impl LayoutState {
    fn new(
        synth: &mut Synthesizer<'_>,
        left: f32,
        line_step: f32,
        first_baseline: f32,
        bottom_baseline: f32,
    ) -> Self {
        let line = synth.line_shape();
        let line_left = left + line.x_offset.max(0.0);
        Self {
            left,
            line_step,
            first_baseline,
            bottom_baseline,
            baseline: first_baseline,
            line_left,
            x: line_left,
            line,
        }
    }

    fn newline(
        &mut self,
        synth: &mut Synthesizer<'_>,
        pages: &mut Vec<Page>,
        width: f32,
        height: f32,
    ) {
        self.baseline += self.line_step;
        if self.baseline > self.bottom_baseline {
            pages.push(new_page(pages.len() + 1, width, height));
            self.baseline = self.first_baseline;
        }
        self.line = synth.line_shape();
        self.line_left = self.left + self.line.x_offset.max(0.0);
        self.x = self.line_left;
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
    let top_bound = params.margin_y.max(0.0);
    let bottom_bound = (params.page_height - params.margin_y).max(top_bound + scale);
    let available_width = (right - left).max(scale);

    let mut pages = vec![new_page(1, params.page_width, params.page_height)];
    let mut layout = LayoutState::new(&mut synth, left, line_step, first_baseline, bottom_baseline);
    for (paragraph_idx, paragraph) in text.split('\n').enumerate() {
        if paragraph_idx > 0 {
            layout.newline(
                &mut synth,
                &mut pages,
                params.page_width,
                params.page_height,
            );
        }
        for word in paragraph.split_whitespace() {
            let plan = synth.plan_word(word);
            let mut size_factor = 1.0f32;
            let mut shrink_attempts = 0usize;
            loop {
                let mut word_width = plan.width_em * scale * size_factor;
                if word_width > available_width {
                    size_factor *= (available_width / word_width.max(1e-3)) * 0.96;
                    word_width = plan.width_em * scale * size_factor;
                }
                if layout.x > layout.line_left + 0.5 && layout.x + word_width > right {
                    layout.newline(
                        &mut synth,
                        &mut pages,
                        params.page_width,
                        params.page_height,
                    );
                    continue;
                }

                let mut word_items = Vec::new();
                synth.draw_word(
                    &mut word_items,
                    word,
                    &plan,
                    WordDrawContext {
                        x: layout.x,
                        nominal_baseline: layout.baseline,
                        line: layout.line,
                        left,
                        right,
                        size_factor,
                    },
                );
                if let Some(mut bbox) = items_bbox(&word_items) {
                    if bbox.width() > available_width * 1.01 && shrink_attempts < 4 {
                        size_factor *= (available_width / bbox.width().max(1e-3)) * 0.94;
                        shrink_attempts += 1;
                        continue;
                    }
                    if layout.x > layout.line_left + 0.5 && bbox.x1 > right && shrink_attempts == 0
                    {
                        layout.newline(
                            &mut synth,
                            &mut pages,
                            params.page_width,
                            params.page_height,
                        );
                        shrink_attempts += 1;
                        continue;
                    }

                    let mut emergency_scale = 1.0f32;
                    if bbox.width() > available_width {
                        emergency_scale *= available_width / bbox.width().max(1e-3) * 0.98;
                    }
                    let available_height = bottom_bound - top_bound;
                    if bbox.height() > available_height {
                        emergency_scale *= available_height / bbox.height().max(1e-3) * 0.98;
                    }
                    if emergency_scale < 1.0 {
                        scale_items(
                            &mut word_items,
                            [layout.x, layout.baseline],
                            emergency_scale,
                        );
                        if let Some(rescaled) = items_bbox(&word_items) {
                            bbox = rescaled;
                        }
                    }

                    let mut dx = 0.0;
                    let mut dy = 0.0;
                    if bbox.width() <= available_width {
                        if bbox.x0 < left {
                            dx = left - bbox.x0;
                        }
                        if bbox.x1 + dx > right {
                            dx = right - bbox.x1;
                        }
                    }
                    if bbox.height() <= bottom_bound - top_bound {
                        if bbox.y0 < top_bound {
                            dy = top_bound - bbox.y0;
                        }
                        if bbox.y1 + dy > bottom_bound {
                            dy = bottom_bound - bbox.y1;
                        }
                    }
                    translate_items(&mut word_items, dx, dy);
                }

                let Some(page) = pages.last_mut() else {
                    continue;
                };
                page.items.extend(word_items);
                layout.x += word_width + synth.next_space_width();
                break;
            }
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
    use crate::handwrite::profile::{PenWidthStats, ProfileMetrics, WordFragment};

    fn norm(points: &[[f32; 2]]) -> NormalizedStroke {
        NormalizedStroke {
            points: points.to_vec(),
            width: 0.08,
        }
    }

    fn variant(points: &[[f32; 2]], width: f32, char_index: usize) -> GlyphVariant {
        GlyphVariant {
            strokes: vec![norm(points)],
            width,
            source_line: "l".into(),
            source_char_index: char_index,
            entry_dir: None,
            exit_dir: None,
        }
    }

    fn fixture_profile() -> Profile {
        let glyphs = ["a", "b", "t", "z"]
            .into_iter()
            .map(|ch| GlyphEntry {
                ch: ch.into(),
                variants: vec![
                    variant(&[[0.0, 0.0], [0.35, -0.8], [0.7, 0.0]], 0.8, 0),
                    variant(&[[0.0, 0.0], [0.45, -0.7], [0.7, 0.0]], 0.8, 1),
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
        let mut synth = Synthesizer::new(
            &profile,
            SynthParams {
                jitter: 0.0,
                ..SynthParams::default()
            },
        );
        let plan = synth.plan_word("aa");
        let first = plan.glyphs[0].variant.unwrap();
        let second = plan.glyphs[1].variant.unwrap();
        let a = profile.glyphs.iter().find(|g| g.ch == "a").unwrap();
        let expected = advance_width(a.variants[first].width) + a.variants[second].width;
        assert!(
            (plan.width_em - expected).abs() < 1e-5,
            "{} != {expected}",
            plan.width_em
        );
    }

    #[test]
    fn variant_selection_avoids_immediate_repeat() {
        let profile = fixture_profile();
        let mut synth = Synthesizer::new(
            &profile,
            SynthParams {
                jitter: 0.0,
                ..SynthParams::default()
            },
        );
        let plan = synth.plan_word("aa");
        assert_ne!(plan.glyphs[0].variant, plan.glyphs[1].variant);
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

    #[test]
    fn warp_is_smooth_and_pins_endpoints() {
        let points: Vec<[f32; 2]> = (0..12)
            .map(|i| [i as f32 * 0.1, (i as f32 * 0.2).sin()])
            .collect();
        let mut rng = XorShift64::new(9);
        let warped = deform_points(&points, &mut rng, 0.04);
        assert_eq!(warped.first(), points.first());
        assert_eq!(warped.last(), points.last());
        assert!(warped.iter().zip(&points).skip(1).any(|(a, b)| a != b));
    }

    #[test]
    fn line_shape_has_slow_bounded_drift_and_spacing_is_noisy() {
        let profile = fixture_profile();
        let mut synth = Synthesizer::new(
            &profile,
            SynthParams {
                seed: 11,
                jitter: 0.8,
                ..SynthParams::default()
            },
        );
        let line = synth.line_shape();
        assert!(line.x_offset >= 0.0);
        assert!(line.drift_amplitude > 0.0);
        let values: Vec<f32> = (0..12)
            .map(|i| line.baseline_at(100.0, 54.0 + i as f32 * 42.0, 54.0, 558.0))
            .collect();
        let min = values.iter().copied().fold(f32::INFINITY, f32::min);
        let max = values.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        assert!(max - min > 0.01, "line drift is constant: {values:?}");
        assert!(max - min < 3.0, "line drift is too large: {values:?}");

        let advances: Vec<f32> = (0..8).map(|_| synth.noisy_advance(0.8)).collect();
        assert!(
            advances.iter().any(|a| (a - advances[0]).abs() > 1e-5),
            "letter advances should be noisy: {advances:?}"
        );
    }

    #[test]
    fn long_word_is_shrunk_into_writing_area() {
        let mut profile = fixture_profile();
        for glyph in &mut profile.glyphs {
            for variant in &mut glyph.variants {
                variant.width = 2.4;
            }
        }
        let params = SynthParams {
            jitter: 0.0,
            ..SynthParams::default()
        };
        let output = synthesize("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzz", &profile, &params);
        let bbox = items_bbox(&output.pages[0].items).unwrap();
        assert!(bbox.x0 >= params.margin_x - 0.5, "bbox {bbox:?}");
        assert!(
            bbox.x1 <= params.page_width - params.margin_x + 0.5,
            "bbox {bbox:?}"
        );
    }

    #[test]
    fn cursive_direction_influences_variant_choice() {
        let mut right = variant(&[[0.0, 0.0], [0.5, 0.0]], 0.7, 0);
        right.exit_dir = Some([1.0, 0.0]);
        right.entry_dir = Some([1.0, 0.0]);
        let mut up = variant(&[[0.0, 0.0], [0.0, -0.8]], 0.7, 1);
        up.exit_dir = Some([0.0, -1.0]);
        up.entry_dir = Some([0.0, -1.0]);
        let mut next = variant(&[[0.0, 0.0], [0.5, 0.0]], 0.7, 0);
        next.entry_dir = Some([1.0, 0.0]);
        next.exit_dir = Some([1.0, 0.0]);
        let profile = Profile {
            glyphs: vec![
                GlyphEntry {
                    ch: "a".into(),
                    variants: vec![up, right],
                },
                GlyphEntry {
                    ch: "b".into(),
                    variants: vec![next],
                },
            ],
            words: Vec::new(),
            ..fixture_profile()
        };
        let mut synth = Synthesizer::new(
            &profile,
            SynthParams {
                jitter: 0.0,
                ..SynthParams::default()
            },
        );
        let plan = synth.plan_word("ab");
        assert_eq!(plan.glyphs[0].variant, Some(1));
        assert!(plan.glyphs[0].connect_after);
        let output = synthesize(
            "ab",
            &profile,
            &SynthParams {
                jitter: 0.0,
                ..SynthParams::default()
            },
        );
        assert_eq!(stroke_count(&output), 3);
    }
}
