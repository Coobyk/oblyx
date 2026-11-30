use std::collections::{BTreeMap, HashSet};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::handwrite::extract::{ExtractedLine, ExtractionResult, Segment};
use crate::handwrite::segment::words_for_prompt;
use crate::handwrite::text::is_lowercase_word;
use crate::par;

/// User-adjusted extractor output. It intentionally has the same JSON shape
/// as [`ExtractionResult`]; the editor changes boundary x positions, line
/// nudges and per-segment `excluded` flags in-place.
pub type AdjustedExtraction = ExtractionResult;

pub const PROFILE_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Profile {
    pub version: u32,
    pub id: String,
    #[serde(default)]
    pub glyphs: Vec<GlyphEntry>,
    #[serde(default)]
    pub words: Vec<WordFragment>,
    #[serde(default)]
    pub metrics: ProfileMetrics,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GlyphEntry {
    /// One Unicode scalar value as a string.
    pub ch: String,
    #[serde(default)]
    pub variants: Vec<GlyphVariant>,
}

/// A glyph variant. Coordinates are baseline-relative and normalized by the
/// source line's x-height, so one unit is one x-height ("em" for this v0
/// format). `width` is the measured advance in the same units.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GlyphVariant {
    #[serde(default)]
    pub strokes: Vec<NormalizedStroke>,
    pub width: f32,
    #[serde(default)]
    pub source_line: String,
    #[serde(default)]
    pub source_char_index: usize,
    /// Normalized pen direction at the start of the variant's primary stroke,
    /// in baseline-relative glyph coordinates. Optional for compatibility with
    /// v1 profiles; synthesis falls back to deriving it from the strokes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_dir: Option<[f32; 2]>,
    /// Normalized pen direction at the end of the variant's primary stroke.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_dir: Option<[f32; 2]>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NormalizedStroke {
    pub points: Vec<[f32; 2]>,
    pub width: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WordFragment {
    /// Lowercase alphabetic word key.
    pub word: String,
    #[serde(default)]
    pub strokes: Vec<NormalizedStroke>,
    pub width: f32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Default)]
pub struct ProfileMetrics {
    pub mean_x_height: f32,
    pub mean_ascender: f32,
    pub mean_descender: f32,
    /// Estimated forward slant in radians. Positive values lean right when
    /// moving upward. This deliberately cheap v0 estimate uses long,
    /// mostly-vertical polyline segments.
    pub slant: f32,
    pub pen_width: PenWidthStats,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Default)]
pub struct PenWidthStats {
    pub min: f32,
    pub mean: f32,
    pub max: f32,
}

/// Quality-control knobs for harvested glyph variants. Distances are symmetric
/// chamfer distances in normalized x-height units. The defaults intentionally
/// err on the side of keeping real handwriting variation: only variants far
/// outside the cluster are rejected, exact repetitions are deduplicated, and
/// large pools are reduced deterministically by farthest-point sampling.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct VariantQaConfig {
    pub enabled: bool,
    pub max_variants: usize,
    pub cloud_points: usize,
    /// Below this distance two variants are treated as near-identical.
    pub dedupe_distance: f32,
    /// Absolute floor for the adaptive outlier threshold.
    pub outlier_min_distance: f32,
    /// Multiplier for the median absolute deviation around the cluster medoid.
    pub outlier_mad_factor: f32,
    /// Deterministic reference-sample size used for medoid estimation.
    pub reference_variants: usize,
}

impl Default for VariantQaConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_variants: 50,
            cloud_points: 32,
            dedupe_distance: 0.025,
            outlier_min_distance: 0.24,
            outlier_mad_factor: 2.4,
            reference_variants: 48,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VariantQaReport {
    pub input: usize,
    pub output: usize,
    pub outliers: usize,
    pub duplicates: usize,
    pub capped: usize,
}

#[derive(Clone)]
struct PreparedStroke {
    points: Vec<[f32; 2]>,
    width: f32,
}

#[derive(Clone)]
struct InkPiece {
    points: Vec<[f32; 2]>,
    width: f32,
}

fn prepare_strokes(line: &ExtractedLine) -> Vec<PreparedStroke> {
    let dx = if line.dx.is_finite() { line.dx } else { 0.0 };
    let dy = if line.dy.is_finite() { line.dy } else { 0.0 };
    line.strokes
        .iter()
        .map(|st| PreparedStroke {
            points: st
                .normalized
                .iter()
                .filter(|p| p[0].is_finite() && p[1].is_finite())
                .map(|p| [p[0] + dx, p[1] + dy])
                .filter(|p| p[0].is_finite() && p[1].is_finite())
                .collect(),
            width: if st.normalized_width.is_finite() && st.normalized_width > 0.0 {
                st.normalized_width
            } else {
                1.5
            },
        })
        .collect()
}

fn inside_x(x: f32, x0: f32, x1: f32) -> bool {
    x >= x0 && x <= x1
}

fn interp(a: [f32; 2], b: [f32; 2], t: f32) -> [f32; 2] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

fn clip_segment_x(a: [f32; 2], b: [f32; 2], x0: f32, x1: f32) -> Option<([f32; 2], [f32; 2])> {
    if ![a[0], a[1], b[0], b[1]].iter().all(|v| v.is_finite()) {
        return None;
    }
    let dx = b[0] - a[0];
    if dx.abs() < 1e-7 {
        return inside_x(a[0], x0, x1).then_some((a, b));
    }
    let ta = (x0 - a[0]) / dx;
    let tb = (x1 - a[0]) / dx;
    let enter = ta.min(tb);
    let exit = ta.max(tb);
    let t0 = enter.max(0.0);
    let t1 = exit.min(1.0);
    if t0 > t1 {
        return None;
    }
    Some((interp(a, b, t0), interp(a, b, t1)))
}

fn close(a: [f32; 2], b: [f32; 2]) -> bool {
    (a[0] - b[0]).abs() < 1e-4 && (a[1] - b[1]).abs() < 1e-4
}

/// Clip a polyline to the vertical slab `x0 <= x <= x1`, interpolating exact
/// crossing points at both boundary planes. A single-point polyline inside
/// the slab is preserved (useful for dot-like ink).
pub(crate) fn clip_polyline_x(points: &[[f32; 2]], x0: f32, x1: f32) -> Vec<Vec<[f32; 2]>> {
    if points.is_empty() || x1 < x0 {
        return Vec::new();
    }
    if points.len() == 1 {
        return if inside_x(points[0][0], x0, x1) {
            vec![vec![points[0]]]
        } else {
            Vec::new()
        };
    }
    let mut out = Vec::new();
    let mut current: Vec<[f32; 2]> = Vec::new();
    for pair in points.windows(2) {
        let Some((a, b)) = clip_segment_x(pair[0], pair[1], x0, x1) else {
            if current.len() > 1 {
                out.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
            continue;
        };
        if close(a, b) {
            continue;
        }
        if current.is_empty() {
            current.push(a);
            current.push(b);
        } else if close(*current.last().unwrap_or(&a), a) {
            if !close(*current.last().unwrap_or(&a), b) {
                current.push(b);
            }
        } else {
            if current.len() > 1 {
                out.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
            current.push(a);
            current.push(b);
        }
    }
    if current.len() > 1 {
        out.push(current);
    }
    out
}

fn normalize_pieces(pieces: Vec<InkPiece>, x_offset: f32, x_height: f32) -> Vec<NormalizedStroke> {
    pieces
        .into_iter()
        .filter_map(|piece| {
            let pts: Vec<[f32; 2]> = piece
                .points
                .into_iter()
                .filter(|p| p[0].is_finite() && p[1].is_finite())
                .map(|p| [(p[0] - x_offset) / x_height, p[1] / x_height])
                .collect();
            if pts.is_empty() {
                None
            } else {
                Some(NormalizedStroke {
                    points: pts,
                    width: (piece.width / x_height).max(0.01),
                })
            }
        })
        .collect()
}

fn collect_segment_pieces(
    prepared: &[PreparedStroke],
    extras: &HashSet<usize>,
    seg: &Segment,
) -> Vec<InkPiece> {
    let mut pieces = Vec::new();
    for (idx, st) in prepared.iter().enumerate() {
        if extras.contains(&idx) {
            continue;
        }
        for pts in clip_polyline_x(&st.points, seg.x0, seg.x1) {
            pieces.push(InkPiece {
                points: pts,
                width: st.width,
            });
        }
    }
    for &idx in &seg.extra_strokes {
        if let Some(st) = prepared.get(idx)
            && !st.points.is_empty()
        {
            pieces.push(InkPiece {
                points: st.points.clone(),
                width: st.width,
            });
        }
    }
    pieces
}

fn extras_in_range(segments: &[Segment], start: usize, end: usize) -> HashSet<usize> {
    let mut out = HashSet::new();
    for seg in segments.iter().take(end).skip(start) {
        out.extend(seg.extra_strokes.iter().copied());
    }
    out
}

fn collect_word_pieces(
    prepared: &[PreparedStroke],
    all_extras: &HashSet<usize>,
    segments: &[Segment],
    start: usize,
    end: usize,
    x0: f32,
    x1: f32,
) -> Vec<InkPiece> {
    let local_extras = extras_in_range(segments, start, end);
    let mut pieces = Vec::new();
    for (idx, st) in prepared.iter().enumerate() {
        if all_extras.contains(&idx) {
            continue;
        }
        for pts in clip_polyline_x(&st.points, x0, x1) {
            pieces.push(InkPiece {
                points: pts,
                width: st.width,
            });
        }
    }
    for &idx in &local_extras {
        if let Some(st) = prepared.get(idx)
            && !st.points.is_empty()
        {
            pieces.push(InkPiece {
                points: st.points.clone(),
                width: st.width,
            });
        }
    }
    pieces
}

fn mean(values: impl Iterator<Item = f32>) -> f32 {
    let mut sum = 0.0;
    let mut n = 0usize;
    for v in values.filter(|v| v.is_finite() && *v > 0.0) {
        sum += v;
        n += 1;
    }
    if n == 0 { 0.0 } else { sum / n as f32 }
}

fn pen_stats(values: Vec<f32>) -> PenWidthStats {
    let values: Vec<f32> = values
        .into_iter()
        .filter(|v| v.is_finite() && *v > 0.0)
        .collect();
    if values.is_empty() {
        return PenWidthStats::default();
    }
    let sum: f32 = values.iter().sum();
    PenWidthStats {
        min: values.iter().copied().fold(f32::INFINITY, f32::min),
        mean: sum / values.len() as f32,
        max: values.iter().copied().fold(f32::NEG_INFINITY, f32::max),
    }
}

fn finite_stroke_points(stroke: &NormalizedStroke) -> Vec<[f32; 2]> {
    stroke
        .points
        .iter()
        .copied()
        .filter(|p| p[0].is_finite() && p[1].is_finite())
        .collect()
}

pub(crate) fn polyline_length(points: &[[f32; 2]]) -> f32 {
    points
        .windows(2)
        .map(|pair| (pair[1][0] - pair[0][0]).hypot(pair[1][1] - pair[0][1]))
        .sum()
}

fn resample_polyline(points: &[[f32; 2]], samples: usize) -> Vec<[f32; 2]> {
    if points.is_empty() || samples == 0 {
        return Vec::new();
    }
    if points.len() == 1 {
        return vec![points[0]; samples.max(1)];
    }
    let mut cumulative = Vec::with_capacity(points.len());
    let mut total = 0.0;
    cumulative.push(0.0);
    for pair in points.windows(2) {
        total += (pair[1][0] - pair[0][0]).hypot(pair[1][1] - pair[0][1]);
        cumulative.push(total);
    }
    if total <= 1e-6 {
        return vec![points[0]; samples.max(1)];
    }
    let samples = samples.max(2);
    let mut out = Vec::with_capacity(samples);
    let mut edge = 0usize;
    for sample in 0..samples {
        let target = total * sample as f32 / (samples - 1) as f32;
        while edge + 1 < cumulative.len() && cumulative[edge + 1] < target {
            edge += 1;
        }
        let next = (edge + 1).min(points.len() - 1);
        let span = (cumulative[next] - cumulative[edge]).max(1e-6);
        let t = ((target - cumulative[edge]) / span).clamp(0.0, 1.0);
        out.push(interp(points[edge], points[next], t));
    }
    out
}

/// Resample all strokes into an arc-length-weighted point cloud. This is the
/// shape representation used by chamfer QA; stroke order and point density in
/// the source capture deliberately do not matter.
pub(crate) fn variant_cloud(strokes: &[NormalizedStroke], cloud_points: usize) -> Vec<[f32; 2]> {
    let cleaned: Vec<Vec<[f32; 2]>> = strokes
        .iter()
        .map(finite_stroke_points)
        .filter(|pts| !pts.is_empty())
        .collect();
    if cleaned.is_empty() || cloud_points == 0 {
        return Vec::new();
    }
    let lengths: Vec<f32> = cleaned.iter().map(|pts| polyline_length(pts)).collect();
    let total: f32 = lengths.iter().sum();
    if total <= 1e-6 {
        return cleaned
            .iter()
            .flat_map(|pts| pts.first().copied())
            .take(cloud_points)
            .collect();
    }
    let mut out = Vec::new();
    for (pts, len) in cleaned.iter().zip(lengths) {
        let share = if len <= 1e-6 {
            1
        } else {
            ((cloud_points as f32) * len / total).round().max(2.0) as usize
        };
        out.extend(resample_polyline(pts, share));
    }
    out
}

pub(crate) fn chamfer_distance(a: &[[f32; 2]], b: &[[f32; 2]]) -> f32 {
    if a.is_empty() || b.is_empty() {
        return f32::INFINITY;
    }
    let mean_nearest = |from: &[[f32; 2]], to: &[[f32; 2]]| {
        let mut sum = 0.0;
        for p in from {
            let mut best_sq = f32::INFINITY;
            for q in to {
                let dx = p[0] - q[0];
                let dy = p[1] - q[1];
                best_sq = best_sq.min(dx * dx + dy * dy);
            }
            sum += best_sq.sqrt();
        }
        sum / from.len() as f32
    };
    0.5 * (mean_nearest(a, b) + mean_nearest(b, a))
}

fn deterministic_reference_indexes(len: usize, count: usize) -> Vec<usize> {
    let count = count.min(len).max(1);
    (0..count).map(|i| i * len / count).collect()
}

fn cloud_distance_matrix(clouds: &[Vec<[f32; 2]>]) -> Vec<f32> {
    let n = clouds.len();
    let rows = par::mapi(clouds, |i, cloud| {
        (i + 1..n)
            .map(|j| (j, chamfer_distance(cloud, &clouds[j])))
            .collect::<Vec<_>>()
    });
    let mut matrix = vec![0.0; n * n];
    for (i, row) in rows.into_iter().enumerate() {
        for (j, distance) in row {
            matrix[i * n + j] = distance;
            matrix[j * n + i] = distance;
        }
    }
    matrix
}

fn matrix_distance(matrix: &[f32], len: usize, a: usize, b: usize) -> f32 {
    matrix[a * len + b]
}

fn medoid_index(matrix: &[f32], len: usize, reference_count: usize) -> usize {
    if len <= 1 {
        return 0;
    }
    let refs = deterministic_reference_indexes(len, reference_count);
    let mut best = 0usize;
    let mut best_score = f32::INFINITY;
    for idx in 0..len {
        let mut distances: Vec<f32> = refs
            .iter()
            .copied()
            .filter(|&r| r != idx)
            .map(|r| matrix_distance(matrix, len, idx, r))
            .collect();
        if distances.is_empty() {
            distances.push(0.0);
        }
        let score = median(distances).unwrap_or(0.0);
        if score < best_score {
            best_score = score;
            best = idx;
        }
    }
    best
}

fn farthest_point_cap(
    variants: Vec<GlyphVariant>,
    matrix: &[f32],
    max_variants: usize,
    reference_count: usize,
) -> (Vec<GlyphVariant>, usize) {
    let len = variants.len();
    if len <= max_variants || max_variants == 0 {
        let capped = len.saturating_sub(max_variants);
        return (variants, capped);
    }
    let seed = medoid_index(matrix, len, reference_count);
    let mut selected = vec![seed];
    let mut min_dist: Vec<f32> = (0..len)
        .map(|idx| matrix_distance(matrix, len, seed, idx))
        .collect();
    while selected.len() < max_variants {
        let mut next = 0usize;
        let mut farthest = -1.0;
        for (idx, dist) in min_dist.iter().copied().enumerate() {
            if !selected.contains(&idx) && dist > farthest {
                farthest = dist;
                next = idx;
            }
        }
        selected.push(next);
        for (idx, dist) in min_dist.iter_mut().enumerate() {
            *dist = (*dist).min(matrix_distance(matrix, len, next, idx));
        }
    }
    selected.sort_unstable();
    let out: Vec<GlyphVariant> = selected
        .into_iter()
        .map(|idx| variants[idx].clone())
        .collect();
    let capped = len.saturating_sub(out.len());
    (out, capped)
}

/// Deduplicate, reject chamfer-distance outliers, and cap one glyph's variant
/// pool. Input order is retained except for the deterministic farthest-point
/// cap, which orders survivors by ascending original index.
pub fn curate_variants(
    variants: Vec<GlyphVariant>,
    config: VariantQaConfig,
) -> (Vec<GlyphVariant>, VariantQaReport) {
    let input = variants.len();
    let mut report = VariantQaReport {
        input,
        output: input,
        ..VariantQaReport::default()
    };
    if !config.enabled || variants.len() <= 1 {
        return (variants, report);
    }
    let cloud_points = config.cloud_points.clamp(8, 96);
    let max_variants = config.max_variants.max(1);
    let reference_count = config.reference_variants.clamp(4, 128);
    let clouds: Vec<Vec<[f32; 2]>> = variants
        .iter()
        .map(|v| variant_cloud(&v.strokes, cloud_points))
        .collect();
    let matrix = cloud_distance_matrix(&clouds);
    let len = variants.len();

    let mut survivor_indexes: Vec<usize> = (0..variants.len()).collect();
    if variants.len() >= 4 {
        let medoid = medoid_index(&matrix, len, reference_count);
        let distances: Vec<f32> = (0..len)
            .map(|idx| matrix_distance(&matrix, len, medoid, idx))
            .collect();
        let center = median(distances.clone()).unwrap_or(0.0);
        let deviations: Vec<f32> = distances.iter().map(|d| (d - center).abs()).collect();
        let mad = median(deviations).unwrap_or(0.0);
        let threshold = (center + config.outlier_mad_factor.max(0.5) * mad)
            .max(config.outlier_min_distance.max(0.0))
            .max(center * 1.35);
        survivor_indexes = distances
            .iter()
            .enumerate()
            .filter_map(|(idx, distance)| (*distance <= threshold || idx == medoid).then_some(idx))
            .collect();
        report.outliers = variants.len().saturating_sub(survivor_indexes.len());
    }

    let mut deduped_indexes: Vec<usize> = Vec::with_capacity(survivor_indexes.len());
    for idx in survivor_indexes {
        let duplicate = deduped_indexes
            .iter()
            .copied()
            .any(|kept| matrix_distance(&matrix, len, idx, kept) < config.dedupe_distance.max(0.0));
        if duplicate {
            report.duplicates += 1;
        } else {
            deduped_indexes.push(idx);
        }
    }

    let reduced_len = deduped_indexes.len();
    let mut reduced_matrix = vec![0.0; reduced_len * reduced_len];
    let mut deduped_variants = Vec::with_capacity(reduced_len);
    for (reduced_a, &a) in deduped_indexes.iter().enumerate() {
        deduped_variants.push(variants[a].clone());
        for (reduced_b, &b) in deduped_indexes.iter().enumerate() {
            reduced_matrix[reduced_a * reduced_len + reduced_b] =
                matrix_distance(&matrix, len, a, b);
        }
    }
    let (mut curated, capped) = farthest_point_cap(
        deduped_variants,
        &reduced_matrix,
        max_variants,
        reference_count,
    );
    report.capped = capped;
    if curated.is_empty()
        && let Some(first) = variants.into_iter().next()
    {
        curated.push(first);
    }
    report.output = curated.len();
    (curated, report)
}

pub(crate) fn primary_stroke(strokes: &[NormalizedStroke]) -> Option<&NormalizedStroke> {
    strokes
        .iter()
        .filter(|st| !st.points.is_empty())
        .max_by(|a, b| {
            polyline_length(&finite_stroke_points(a))
                .total_cmp(&polyline_length(&finite_stroke_points(b)))
        })
}

fn endpoint_direction(points: &[[f32; 2]], at_start: bool) -> Option<[f32; 2]> {
    if points.len() < 2 {
        return None;
    }
    let total = polyline_length(points);
    if total <= 1e-6 {
        return None;
    }
    let probe = total.min(0.18).max(total * 0.2);
    let target = if at_start { probe } else { total - probe };
    let mut cumulative = 0.0;
    let mut anchor = points[0];
    for pair in points.windows(2) {
        let seg = (pair[1][0] - pair[0][0]).hypot(pair[1][1] - pair[0][1]);
        if cumulative + seg >= target {
            let t = if seg > 1e-6 {
                (target - cumulative) / seg
            } else {
                0.0
            };
            anchor = interp(pair[0], pair[1], t.clamp(0.0, 1.0));
            break;
        }
        cumulative += seg;
        anchor = pair[1];
    }
    let (a, b) = if at_start {
        (points[0], anchor)
    } else {
        (anchor, *points.last()?)
    };
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len = dx.hypot(dy);
    (len > 1e-6).then_some([dx / len, dy / len])
}

pub fn computed_join_directions(
    strokes: &[NormalizedStroke],
) -> (Option<[f32; 2]>, Option<[f32; 2]>) {
    let Some(stroke) = primary_stroke(strokes) else {
        return (None, None);
    };
    let points = finite_stroke_points(stroke);
    (
        endpoint_direction(&points, true),
        endpoint_direction(&points, false),
    )
}

pub(crate) fn variant_entry_dir(variant: &GlyphVariant) -> Option<[f32; 2]> {
    variant
        .entry_dir
        .filter(|v| v.iter().all(|x| x.is_finite()))
        .or_else(|| computed_join_directions(&variant.strokes).0)
}

pub(crate) fn variant_exit_dir(variant: &GlyphVariant) -> Option<[f32; 2]> {
    variant
        .exit_dir
        .filter(|v| v.iter().all(|x| x.is_finite()))
        .or_else(|| computed_join_directions(&variant.strokes).1)
}

pub(crate) fn variant_endpoints(variant: &GlyphVariant) -> Option<([f32; 2], [f32; 2])> {
    let stroke = primary_stroke(&variant.strokes)?;
    let points = finite_stroke_points(stroke);
    Some((*points.first()?, *points.last()?))
}

fn estimate_slant(lines: &[ExtractedLine], global_x_height: f32) -> f32 {
    let mut weighted = 0.0;
    let mut weight_total = 0.0;
    for line in lines {
        let (xh, _, _) = robust_line_metrics(line, global_x_height);
        for st in &line.strokes {
            for pair in st.normalized.windows(2) {
                let dx = pair[1][0] - pair[0][0];
                let dy = pair[1][1] - pair[0][1];
                if !dx.is_finite() || !dy.is_finite() {
                    continue;
                }
                let len = dx.hypot(dy);
                if len < xh * 0.35 || dy.abs() < dx.abs() * 1.8 || dy.abs() < 0.1 {
                    continue;
                }
                let ratio = (dx / -dy).clamp(-1.0, 1.0);
                weighted += ratio * len;
                weight_total += len;
            }
        }
    }
    if weight_total <= 0.0 {
        0.0
    } else {
        (weighted / weight_total).atan()
    }
}

fn valid_char_segment(seg: &Segment) -> bool {
    !seg.excluded
        && seg.ch.chars().count() == 1
        && !seg.ch.chars().next().is_none_or(char::is_whitespace)
        && seg.x1 > seg.x0
}

fn median(mut values: Vec<f32>) -> Option<f32> {
    values.retain(|v| v.is_finite());
    if values.is_empty() {
        return None;
    }
    values.sort_by(f32::total_cmp);
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        Some(values[mid])
    } else {
        Some((values[mid - 1] + values[mid]) * 0.5)
    }
}

/// Median x-height across inked lines. It is the stability anchor for v2:
/// one bad automatic line estimate must not rescale the entire profile.
fn global_x_height(lines: &[ExtractedLine]) -> f32 {
    median(
        lines
            .iter()
            .filter(|l| !l.strokes.is_empty())
            .map(|l| l.x_height)
            .filter(|v| v.is_finite() && *v > 1.0 && *v < 120.0)
            .collect(),
    )
    .unwrap_or(12.0)
}

/// Return `(x_height, ascender, descender)` for one line after plausibility
/// rejection and median-relative clamping. Extraction still normalizes glyphs
/// with the line-local estimate; these clamps only stop implausible estimates
/// from exploding or vanishing. Ratios are intentionally generous because real
/// handwriting size varies within a page.
fn robust_line_metrics(line: &ExtractedLine, global_xh: f32) -> (f32, f32, f32) {
    let fallback_xh = if global_xh.is_finite() && global_xh > 1.0 {
        global_xh
    } else {
        12.0
    };
    let raw = if line.x_height.is_finite() && line.x_height > 1.0 && line.x_height < 120.0 {
        line.x_height
    } else {
        fallback_xh
    };
    let xh = if fallback_xh > 0.0 {
        fallback_xh * (raw / fallback_xh).clamp(0.55, 1.75)
    } else {
        raw
    };
    let ascender = if line.ascender.is_finite() && line.ascender > 0.0 {
        line.ascender.clamp(xh * 0.9, xh * 2.4)
    } else {
        xh * 1.35
    };
    let descender = if line.descender.is_finite() && line.descender >= 0.0 {
        line.descender.clamp(0.0, xh * 1.25)
    } else {
        xh * 0.25
    };
    (xh, ascender, descender)
}

/// Compile adjusted extraction data into a portable handwriting profile.
pub fn compile_adjusted(adjusted: &AdjustedExtraction, id: &str) -> Result<Profile> {
    compile_adjusted_with_qa(adjusted, id, VariantQaConfig::default())
}

/// Compile adjusted extraction data with explicit variant quality-control
/// settings. Import tools and tests can tune the thresholds; the normal JSON
/// boundary intentionally keeps the deterministic defaults.
pub fn compile_adjusted_with_qa(
    adjusted: &AdjustedExtraction,
    id: &str,
    qa: VariantQaConfig,
) -> Result<Profile> {
    if adjusted.lines.is_empty() {
        bail!("adjusted extraction contains no lines");
    }
    let mut glyphs: BTreeMap<String, Vec<GlyphVariant>> = BTreeMap::new();
    let mut words: BTreeMap<String, WordFragment> = BTreeMap::new();
    let mut pen_values = Vec::new();
    let global_xh = global_x_height(&adjusted.lines);
    let mut metric_rows = Vec::new();

    for line in &adjusted.lines {
        if line.strokes.is_empty() || line.transcript.trim().is_empty() {
            continue;
        }
        let Some(segments) = line.segments.as_ref() else {
            bail!(
                "line {} has a transcript but no segments; run segment_line_json after setting the transcript",
                line.line_id
            );
        };
        let expected_chars = line.transcript.chars().count();
        if segments.len() != expected_chars {
            bail!(
                "line {} transcript has {} characters but {} segments; re-run segmentation after editing the transcript",
                line.line_id,
                expected_chars,
                segments.len()
            );
        }
        if segments.is_empty() {
            bail!(
                "line {} has no segmentable transcript characters",
                line.line_id
            );
        }

        let (xh, ascender, descender) = robust_line_metrics(line, global_xh);
        metric_rows.push((xh, ascender, descender));
        let prepared = prepare_strokes(line);
        let mut all_extras = HashSet::new();
        for seg in segments {
            all_extras.extend(seg.extra_strokes.iter().copied());
        }
        for st in &prepared {
            pen_values.push(st.width / xh);
        }

        for seg in segments {
            if !valid_char_segment(seg) {
                continue;
            }
            let pieces = collect_segment_pieces(&prepared, &all_extras, seg);
            if pieces.is_empty() {
                continue;
            }
            let strokes = normalize_pieces(pieces, seg.x0, xh);
            if strokes.is_empty() {
                continue;
            }
            let (entry_dir, exit_dir) = computed_join_directions(&strokes);
            glyphs
                .entry(seg.ch.clone())
                .or_default()
                .push(GlyphVariant {
                    strokes,
                    width: ((seg.x1 - seg.x0) / xh).max(0.05),
                    source_line: line.line_id.clone(),
                    source_char_index: seg.char_index,
                    entry_dir,
                    exit_dir,
                });
        }

        let derived_words = if line.words.is_empty() {
            Some(words_for_prompt(&line.transcript))
        } else {
            None
        };
        let word_spans = derived_words.as_ref().unwrap_or(&line.words);
        for word in word_spans {
            if word.char_end <= word.char_start
                || word.char_end > segments.len()
                || !is_lowercase_word(&word.word)
                || words.contains_key(&word.word)
            {
                continue;
            }
            let range = &segments[word.char_start..word.char_end];
            if range.iter().any(|s| {
                s.excluded || !matches!(s.x1.partial_cmp(&s.x0), Some(std::cmp::Ordering::Greater))
            }) {
                continue;
            }
            let x0 = range.first().map(|s| s.x0).unwrap_or(0.0);
            let x1 = range.last().map(|s| s.x1).unwrap_or(x0);
            let pieces = collect_word_pieces(
                &prepared,
                &all_extras,
                segments,
                word.char_start,
                word.char_end,
                x0,
                x1,
            );
            let strokes = normalize_pieces(pieces, x0, xh);
            if strokes.is_empty() {
                continue;
            }
            words.insert(
                word.word.clone(),
                WordFragment {
                    word: word.word.clone(),
                    strokes,
                    width: ((x1 - x0) / xh).max(0.05),
                },
            );
        }
    }

    if glyphs.is_empty() {
        bail!("adjusted extraction produced no usable glyph ink");
    }

    let metrics = ProfileMetrics {
        mean_x_height: mean(metric_rows.iter().map(|row| row.0)),
        mean_ascender: mean(metric_rows.iter().map(|row| row.1)),
        mean_descender: mean(metric_rows.iter().map(|row| row.2)),
        slant: estimate_slant(&adjusted.lines, global_xh),
        pen_width: pen_stats(pen_values),
    };

    let glyphs = glyphs
        .into_iter()
        .filter_map(|(ch, variants)| {
            let (variants, _) = curate_variants(variants, qa);
            (!variants.is_empty()).then_some(GlyphEntry { ch, variants })
        })
        .collect();

    Ok(Profile {
        version: PROFILE_VERSION,
        id: id.to_string(),
        glyphs,
        words: words.into_values().collect(),
        metrics,
    })
}

/// Deterministic, dependency-free profile id derived from the adjusted JSON.
pub fn profile_id(seed: &str) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for b in seed.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("oblyxfont-v{PROFILE_VERSION}-{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handwrite::extract::{InkStroke, LineBBox, WordSpan};

    #[test]
    fn polyline_clipping_interpolates_boundaries() {
        let pts = [[0.0, 0.0], [10.0, 10.0]];
        let out = clip_polyline_x(&pts, 2.0, 5.0);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].first().copied(), Some([2.0, 2.0]));
        assert_eq!(out[0].last().copied(), Some([5.0, 5.0]));
    }

    #[test]
    fn polyline_clipping_splits_reentry() {
        let pts = [
            [-2.0, 0.0],
            [2.0, 0.0],
            [6.0, 0.0],
            [8.0, 5.0],
            [2.0, 0.0],
            [-2.0, 0.0],
        ];
        let out = clip_polyline_x(&pts, 0.0, 4.0);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].first().copied(), Some([0.0, 0.0]));
        assert_eq!(out[0].last().map(|p| p[0]), Some(4.0));
        assert_eq!(out[1].first().map(|p| p[0]), Some(4.0));
        assert!(out[1].first().is_some_and(|p| p[1] > 0.0));
        assert_eq!(out[1].last().copied(), Some([0.0, 0.0]));
    }

    fn adjusted_fixture() -> AdjustedExtraction {
        let strokes = vec![
            InkStroke {
                points: vec![[0.0, 0.0], [10.0, -10.0], [20.0, 0.0]],
                normalized: vec![[0.0, 0.0], [10.0, -10.0], [20.0, 0.0]],
                width: 2.0,
                normalized_width: 2.0,
            },
            InkStroke {
                points: vec![[11.0, -20.0]],
                normalized: vec![[11.0, -20.0]],
                width: 1.5,
                normalized_width: 1.5,
            },
        ];
        let segments = vec![
            Segment {
                ch: "t".into(),
                char_index: 0,
                x0: 0.0,
                x1: 10.0,
                extra_strokes: Vec::new(),
                excluded: false,
            },
            Segment {
                ch: "i".into(),
                char_index: 1,
                x0: 10.0,
                x1: 20.0,
                extra_strokes: vec![1],
                excluded: false,
            },
        ];
        ExtractionResult {
            version: 2,
            template_id: "test".into(),
            page_width: 612.0,
            page_height: 792.0,
            warnings: Vec::new(),
            lines: vec![ExtractedLine {
                line_id: "l1".into(),
                page: 1,
                bbox: LineBBox {
                    x0: 0.0,
                    y0: 80.0,
                    x1: 100.0,
                    y1: 105.0,
                },
                transcript: "ti".into(),
                slope: 0.0,
                baseline: 100.0,
                x_height: 10.0,
                ascender: 15.0,
                descender: 5.0,
                dx: 0.0,
                dy: 0.0,
                strokes,
                warnings: Vec::new(),
                segments: Some(segments),
                words: vec![WordSpan {
                    word: "ti".into(),
                    char_start: 0,
                    char_end: 2,
                }],
            }],
        }
    }

    #[test]
    fn compile_splits_glyph_at_boundary_and_includes_extra() {
        let adjusted = adjusted_fixture();
        let profile = compile_adjusted(&adjusted, "test-profile").unwrap();
        let t = profile.glyphs.iter().find(|g| g.ch == "t").unwrap();
        let i = profile.glyphs.iter().find(|g| g.ch == "i").unwrap();
        assert_eq!(t.variants[0].width, 1.0);
        assert_eq!(i.variants[0].width, 1.0);
        let t_max_x = t.variants[0].strokes[0]
            .points
            .iter()
            .map(|p| p[0])
            .fold(f32::NEG_INFINITY, f32::max);
        assert!(t_max_x <= 1.0);
        assert!(i.variants[0].strokes.len() >= 2);
        assert!(profile.words.iter().any(|w| w.word == "ti"));
        assert!(t.variants[0].entry_dir.is_some());
        assert!(t.variants[0].exit_dir.is_some());
    }

    #[test]
    fn line_nudge_is_applied_before_normalization() {
        let mut adjusted = adjusted_fixture();
        adjusted.lines[0].dy = 5.0;
        let profile = compile_adjusted(&adjusted, "test-profile").unwrap();
        let t = profile.glyphs.iter().find(|g| g.ch == "t").unwrap();
        let first_y = t.variants[0].strokes[0].points[0][1];
        assert!((first_y - 0.5).abs() < 1e-5, "{first_y}");
    }

    #[test]
    fn excluded_glyph_is_skipped() {
        let mut adjusted = adjusted_fixture();
        adjusted.lines[0].segments.as_mut().unwrap()[0].excluded = true;
        let profile = compile_adjusted(&adjusted, "test-profile").unwrap();
        assert!(!profile.glyphs.iter().any(|g| g.ch == "t"));
        assert!(profile.glyphs.iter().any(|g| g.ch == "i"));
        assert!(!profile.words.iter().any(|w| w.word == "ti"));
    }

    fn qa_variant(points: &[[f32; 2]], index: usize) -> GlyphVariant {
        GlyphVariant {
            strokes: vec![NormalizedStroke {
                points: points.to_vec(),
                width: 0.08,
            }],
            width: 0.8,
            source_line: "qa".into(),
            source_char_index: index,
            entry_dir: None,
            exit_dir: None,
        }
    }

    #[test]
    fn v1_variant_json_without_join_metadata_still_parses() {
        let json = serde_json::json!({
            "strokes": [{"points": [[0.0, 0.0], [0.5, -0.8]], "width": 0.08}],
            "width": 0.7,
            "source_line": "old",
            "source_char_index": 0
        });
        let variant: GlyphVariant = serde_json::from_value(json).unwrap();
        assert_eq!(variant.entry_dir, None);
        assert_eq!(variant.exit_dir, None);
        let serialized = serde_json::to_value(&variant).unwrap();
        assert!(serialized.get("entry_dir").is_none());
        assert!(serialized.get("exit_dir").is_none());
    }

    #[test]
    fn variant_qa_rejects_outliers_and_deduplicates_near_copies() {
        let base = [[0.0, 0.0], [0.35, -0.02], [0.7, 0.0]];
        let variants = vec![
            qa_variant(&base, 0),
            qa_variant(&[[0.004, 0.002], [0.354, -0.018], [0.704, 0.002]], 1),
            qa_variant(&[[0.0, 0.008], [0.35, -0.012], [0.7, 0.008]], 2),
            qa_variant(&base, 3),
            qa_variant(&[[0.0, 0.0], [0.0, -0.45], [0.0, -0.9]], 4),
        ];
        let (curated, report) = curate_variants(variants, VariantQaConfig::default());
        assert_eq!(report.input, 5);
        assert_eq!(report.outliers, 1, "report {report:?}");
        assert_eq!(report.duplicates, 3, "report {report:?}");
        assert_eq!(curated.len(), 1, "report {report:?}");
    }

    #[test]
    fn variant_qa_caps_large_pools_at_configured_diverse_count() {
        let variants: Vec<GlyphVariant> = (0..64)
            .map(|i| {
                let y = (i % 8) as f32 * 0.03;
                let bend = (i / 8) as f32 * 0.025;
                qa_variant(&[[0.0, y], [0.35, y - bend], [0.7, y + bend * 0.3]], i)
            })
            .collect();
        let config = VariantQaConfig {
            max_variants: 17,
            dedupe_distance: 0.0,
            outlier_min_distance: 99.0,
            ..VariantQaConfig::default()
        };
        let (curated, report) = curate_variants(variants, config);
        assert_eq!(curated.len(), 17);
        assert_eq!(report.capped, 64 - 17);
        assert_eq!(report.outliers, 0);
    }
}
