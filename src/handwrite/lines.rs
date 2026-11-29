//! Template-independent ink line detection.
//!
//! The detector deliberately uses the ink itself rather than any printed page
//! geometry. It first finds dominant slightly-sloped baseline tracks with a
//! small Hough-style vote over lower stroke turning points, then assigns the
//! remaining ink (including i-dots and t-crosses) to the nearest plausible
//! writing zone with horizontal-overlap constraints. Reported line geometry is
//! in the source page's point coordinate system.

use std::collections::{HashMap, HashSet};

use crate::doc::{Item, Page};
use crate::handwrite::extract::{ExtractedLine, InkStroke, LineBBox};

const MAX_LINE_SLOPE_DEG: f32 = 4.5;
const SLOPE_STEP_DEG: f32 = 0.25;

#[derive(Debug, Clone)]
struct StrokeFeature {
    points: Vec<[f32; 2]>,
    width: f32,
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
    cx: f32,
    cy: f32,
    len: f32,
}

impl StrokeFeature {
    fn height(&self) -> f32 {
        self.max_y - self.min_y
    }

    fn width_x(&self) -> f32 {
        self.max_x - self.min_x
    }
}

#[derive(Debug, Clone, Copy)]
struct BottomSample {
    stroke: usize,
    x: f32,
    y: f32,
    weight: f32,
}

#[derive(Debug, Clone)]
struct BaselineFit {
    slope: f32,
    intercept: f32,
    support: f32,
    x0: f32,
    x1: f32,
    core: HashSet<usize>,
}

#[derive(Debug)]
pub(crate) struct LineDetection {
    pub lines: Vec<ExtractedLine>,
    pub warnings: Vec<String>,
}

fn polyline_len(points: &[[f32; 2]]) -> f32 {
    points
        .windows(2)
        .map(|p| (p[1][0] - p[0][0]).hypot(p[1][1] - p[0][1]))
        .sum()
}

fn collect_features(page: &Page) -> Vec<StrokeFeature> {
    let mut out = Vec::new();
    for item in &page.items {
        let Item::Stroke(st) = item else {
            continue;
        };
        let points: Vec<[f32; 2]> = st
            .points
            .iter()
            .copied()
            .filter(|p| p[0].is_finite() && p[1].is_finite())
            .collect();
        if points.is_empty() {
            continue;
        }
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        let mut sum_x = 0.0;
        let mut sum_y = 0.0;
        for p in &points {
            min_x = min_x.min(p[0]);
            min_y = min_y.min(p[1]);
            max_x = max_x.max(p[0]);
            max_y = max_y.max(p[1]);
            sum_x += p[0];
            sum_y += p[1];
        }
        let n = points.len() as f32;
        out.push(StrokeFeature {
            len: polyline_len(&points),
            points,
            width: if st.width.is_finite() && st.width > 0.0 {
                st.width
            } else {
                1.5
            },
            min_x,
            min_y,
            max_x,
            max_y,
            cx: sum_x / n,
            cy: sum_y / n,
        });
    }
    out
}

fn weighted_percentile(mut values: Vec<(f32, f32)>, quantile: f32) -> Option<f32> {
    values.retain(|(v, w)| v.is_finite() && w.is_finite() && *w > 0.0);
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.0.total_cmp(&b.0));
    let total: f32 = values.iter().map(|(_, w)| w).sum();
    if total <= 0.0 {
        return None;
    }
    let target = total * quantile.clamp(0.0, 1.0);
    let mut acc = 0.0;
    for (v, w) in values {
        acc += w;
        if acc >= target {
            return Some(v);
        }
    }
    None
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

/// Estimate the vertical ink scale in points. This is not yet x-height: it is
/// a coarse tolerance scale derived from lower-to-middle stroke bounding-box
/// heights, weighted by ink length so dots, punctuation, ascenders and
/// descenders do not dominate. Continuous cursive words often include both
/// ascenders and descenders in one bounding box, so this intentionally uses
/// the lower middle of the distribution rather than the tall tail.
fn estimate_scale(features: &[StrokeFeature]) -> f32 {
    let heights: Vec<(f32, f32)> = features
        .iter()
        .map(|f| (f.height().max(0.2), (f.len.sqrt() * f.width).max(1.0)))
        .collect();
    let Some(coarse_mid) = weighted_percentile(heights.clone(), 0.5) else {
        return 10.0;
    };
    // Stroke-height distributions usually have several bands: fragments and
    // x-height bodies low down, ascenders higher, descender combinations at
    // the tail. Choose the first substantial histogram mode above dot/cross
    // size rather than a fixed percentile, then discount it slightly because
    // the first mode is often body+ascender ink in continuous words. Under-
    // estimating this tolerance scale is safer than merging adjacent lines.
    let bin_width = (coarse_mid / 14.0).clamp(0.65, 1.8);
    let mut bins: HashMap<i32, f32> = HashMap::new();
    let mut positions: HashMap<i32, Vec<(f32, f32)>> = HashMap::new();
    for (height, weight) in heights {
        if !height.is_finite() || !weight.is_finite() || weight <= 0.0 {
            continue;
        }
        let bin = (height / bin_width).round() as i32;
        *bins.entry(bin).or_default() += weight;
        positions.entry(bin).or_default().push((height, weight));
    }
    let neighborhood = |bin: i32| {
        bins.get(&bin).copied().unwrap_or(0.0)
            + bins.get(&(bin - 1)).copied().unwrap_or(0.0) * 0.45
            + bins.get(&(bin + 1)).copied().unwrap_or(0.0) * 0.45
    };
    let max_density = bins.keys().map(|&b| neighborhood(b)).fold(0.0, f32::max);
    let mut keys: Vec<i32> = bins.keys().copied().collect();
    keys.sort_unstable();
    let mut chosen_bin = None;
    for &bin in &keys {
        let center = bin as f32 * bin_width;
        if center < 3.8 {
            continue;
        }
        let density = neighborhood(bin);
        let left = neighborhood(bin - 1);
        let right = neighborhood(bin + 1);
        if density >= max_density * 0.24 && density >= left * 0.82 && density >= right * 0.82 {
            chosen_bin = Some(bin);
            break;
        }
    }
    if chosen_bin.is_none() {
        chosen_bin = keys
            .iter()
            .copied()
            .find(|&bin| bin as f32 * bin_width >= 3.8 && neighborhood(bin) >= max_density * 0.24);
    }
    let mode = chosen_bin.and_then(|bin| {
        let mut weighted = 0.0;
        let mut total = 0.0;
        for b in [bin - 1, bin, bin + 1] {
            if let Some(entries) = positions.get(&b) {
                for &(v, w) in entries {
                    weighted += v * w;
                    total += w;
                }
            }
        }
        (total > 0.0).then_some(weighted / total)
    });
    mode.unwrap_or(coarse_mid)
        .mul_add(0.85, 0.0)
        .clamp(4.0, 30.0)
}

/// Samples along lower turning points. Unlike a bounding-box-only method this
/// still finds baseline contact points inside continuous cursive words whose
/// bounding box bottom is a descender.
fn bottom_samples(features: &[StrokeFeature], scale: f32) -> Vec<BottomSample> {
    let mut out = Vec::new();
    for (stroke_idx, f) in features.iter().enumerate() {
        if f.points.is_empty() {
            continue;
        }
        // Tiny dots and short horizontal crossbars are delayed ink, not
        // baseline evidence. Longer low strokes remain as low-weight noise.
        if f.height() < scale * 0.12 && f.len < scale * 2.0 {
            continue;
        }
        let mut indexes = Vec::new();
        if f.points.len() <= 2 {
            indexes.extend(0..f.points.len());
        } else {
            indexes.push(0);
            for i in 1..f.points.len() - 1 {
                let y = f.points[i][1];
                let py = f.points[i - 1][1];
                let ny = f.points[i + 1][1];
                // In page coordinates positive y is down, so baseline contact
                // is usually a local maximum rather than a minimum.
                if y >= py - 0.15 && y >= ny - 0.15 && (y > py + 0.15 || y > ny + 0.15) {
                    indexes.push(i);
                }
            }
            indexes.push(f.points.len() - 1);
            if let Some((bottom_idx, _)) = f
                .points
                .iter()
                .enumerate()
                .max_by(|(_, a), (_, b)| a[1].total_cmp(&b[1]))
                && !indexes.contains(&bottom_idx)
            {
                indexes.push(bottom_idx);
            }
        }
        indexes.sort_unstable();
        indexes.dedup();
        // Pathological digitization can produce thousands of extrema. Cap the
        // per-stroke vote count; long strokes still keep proportionally more
        // total weight through `len` below.
        if indexes.len() > 24 {
            let stride = indexes.len() as f32 / 24.0;
            indexes = (0..24)
                .filter_map(|i| indexes.get((i as f32 * stride).floor() as usize).copied())
                .collect();
            indexes.sort_unstable();
            indexes.dedup();
        }
        if indexes.is_empty() {
            continue;
        }
        let weight = (f.len * f.width).max(1.0) / indexes.len() as f32;
        for idx in indexes {
            let p = f.points[idx];
            out.push(BottomSample {
                stroke: stroke_idx,
                x: p[0],
                y: p[1],
                weight,
            });
        }
    }
    out
}

fn weighted_least_squares(
    samples: &[BottomSample],
    indexes: &[usize],
    fallback_slope: f32,
) -> (f32, f32) {
    let mut sw = 0.0;
    let mut sx = 0.0;
    let mut sy = 0.0;
    let mut sxx = 0.0;
    let mut sxy = 0.0;
    for &idx in indexes {
        let s = samples[idx];
        let w = s.weight.max(0.01);
        sw += w;
        sx += w * s.x;
        sy += w * s.y;
        sxx += w * s.x * s.x;
        sxy += w * s.x * s.y;
    }
    let denom = sw * sxx - sx * sx;
    let slope = if denom.abs() > 1e-5 && sw > 0.0 {
        ((sw * sxy - sx * sy) / denom).clamp(-0.12, 0.12)
    } else {
        fallback_slope
    };
    let intercept = if sw > 0.0 {
        (sy - slope * sx) / sw
    } else {
        0.0
    };
    (slope, intercept)
}

fn evaluate_candidate(
    samples: &[BottomSample],
    available: &[bool],
    slope_guess: f32,
    intercept_guess: f32,
    tolerance: f32,
    scale: f32,
) -> Option<BaselineFit> {
    let residual = |s: &BottomSample, slope: f32, intercept: f32| s.y - (intercept + slope * s.x);
    let mut slope = slope_guess;
    let mut intercept = intercept_guess;
    let mut inliers: Vec<usize>;
    for iteration in 0..3 {
        let limit = if iteration == 0 {
            tolerance * 1.5
        } else {
            tolerance
        };
        inliers = samples
            .iter()
            .enumerate()
            .filter(|(_, s)| available[s.stroke] && residual(s, slope, intercept).abs() <= limit)
            .map(|(idx, _)| idx)
            .collect();
        if inliers.len() < 2 {
            return None;
        }
        let fit = weighted_least_squares(samples, &inliers, slope);
        slope = fit.0;
        intercept = fit.1;
    }
    inliers = samples
        .iter()
        .enumerate()
        .filter(|(_, s)| available[s.stroke] && residual(s, slope, intercept).abs() <= tolerance)
        .map(|(idx, _)| idx)
        .collect();
    if inliers.len() < 2 {
        return None;
    }

    let mut support = 0.0;
    let mut x0 = f32::INFINITY;
    let mut x1 = f32::NEG_INFINITY;
    let mut core = HashSet::new();
    for &idx in &inliers {
        let s = samples[idx];
        support += s.weight;
        x0 = x0.min(s.x);
        x1 = x1.max(s.x);
        core.insert(s.stroke);
    }
    if !x0.is_finite() || !x1.is_finite() {
        return None;
    }
    // A real line is either several pieces of ink or one horizontally extended
    // continuous stroke. This rejects tiny accidental alignments of dots while
    // retaining short words.
    if support < (scale * 1.1).max(7.0) || (core.len() < 2 && x1 - x0 < scale * 1.5) {
        return None;
    }
    Some(BaselineFit {
        slope,
        intercept,
        support,
        x0,
        x1,
        core,
    })
}

fn find_hough_candidate(
    samples: &[BottomSample],
    available: &[bool],
    scale: f32,
) -> Option<BaselineFit> {
    let tolerance = (scale * 0.36).clamp(2.2, 7.0);
    let bin_width = (scale * 0.18).clamp(1.2, 3.4);
    let slope_steps = ((MAX_LINE_SLOPE_DEG * 2.0) / SLOPE_STEP_DEG).round() as i32;
    let mut votes: HashMap<(i32, i32), f32> = HashMap::new();
    for s in samples {
        if !available[s.stroke] {
            continue;
        }
        for step in 0..=slope_steps {
            let deg = -MAX_LINE_SLOPE_DEG + step as f32 * SLOPE_STEP_DEG;
            let slope = deg.to_radians().tan();
            let intercept = s.y - slope * s.x;
            let bin = (intercept / bin_width).round() as i32;
            *votes.entry((step, bin)).or_default() += s.weight;
        }
    }
    let mut ranked: Vec<((i32, i32), f32)> = votes.into_iter().collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));

    let mut best: Option<BaselineFit> = None;
    for ((step, bin), _) in ranked.into_iter().take(28) {
        let deg = -MAX_LINE_SLOPE_DEG + step as f32 * SLOPE_STEP_DEG;
        let slope = deg.to_radians().tan();
        let intercept = bin as f32 * bin_width;
        let Some(candidate) =
            evaluate_candidate(samples, available, slope, intercept, tolerance, scale)
        else {
            continue;
        };
        if best.as_ref().is_none_or(|b| {
            candidate.support * (candidate.x1 - candidate.x0).sqrt()
                > b.support * (b.x1 - b.x0).sqrt()
        }) {
            best = Some(candidate);
        }
    }
    best
}

fn overlap(a0: f32, a1: f32, b0: f32, b1: f32) -> f32 {
    (a1.min(b1) - a0.max(b0)).max(0.0)
}

fn too_close_to_existing(candidate: &BaselineFit, accepted: &[BaselineFit], scale: f32) -> bool {
    for other in accepted {
        let ov = overlap(candidate.x0, candidate.x1, other.x0, other.x1);
        if ov < scale * 0.5 {
            continue;
        }
        let x = candidate.x0.max(other.x0) + ov * 0.5;
        let ya = candidate.intercept + candidate.slope * x;
        let yb = other.intercept + other.slope * x;
        // Component ink (t-crosses, dot rows, descender floors) is parallel to
        // and close to a real baseline. Genuine adjacent writing lines are
        // normally farther apart than this scale-relative floor.
        if (ya - yb).abs() < scale * 1.12 {
            return true;
        }
    }
    false
}

fn detect_baselines(features: &[StrokeFeature], scale: f32) -> Vec<BaselineFit> {
    let samples = bottom_samples(features, scale);
    if samples.is_empty() {
        return Vec::new();
    }
    let mut available = vec![true; features.len()];
    let mut accepted = Vec::new();
    for _ in 0..96 {
        let Some(candidate) = find_hough_candidate(&samples, &available, scale) else {
            break;
        };
        if too_close_to_existing(&candidate, &accepted, scale) {
            // The candidate is usually a parallel component band. Remove its
            // inlier strokes as well, otherwise the same band is rediscovered
            // forever; true close lines are recovered by their own baseline
            // contact points in later iterations.
            for &idx in &candidate.core {
                available[idx] = false;
            }
            if accepted.len() > 12 {
                break;
            }
            continue;
        }
        for &idx in &candidate.core {
            available[idx] = false;
        }
        accepted.push(candidate);
    }
    accepted
}

fn cluster_baseline_fit(features: &[StrokeFeature], cluster: &[usize], scale: f32) -> BaselineFit {
    let samples: Vec<BottomSample> = cluster
        .iter()
        .map(|&idx| {
            let f = &features[idx];
            BottomSample {
                stroke: idx,
                x: f.cx,
                y: f.max_y,
                weight: (f.len * f.width).max(1.0),
            }
        })
        .collect();
    let all: Vec<usize> = (0..samples.len()).collect();
    let (slope, intercept0) = if samples.len() >= 2 {
        weighted_least_squares(&samples, &all, 0.0)
    } else {
        (0.0, samples.first().map(|sample| sample.y).unwrap_or(0.0))
    };
    let residuals: Vec<f32> = samples
        .iter()
        .map(|sample| sample.y - (intercept0 + slope * sample.x))
        .collect();
    let intercept = intercept0 + median(residuals).unwrap_or(0.0);
    let mut x0 = f32::INFINITY;
    let mut x1 = f32::NEG_INFINITY;
    let mut support = 0.0;
    for &idx in cluster {
        x0 = x0.min(features[idx].min_x);
        x1 = x1.max(features[idx].max_x);
        support += features[idx].len.max(scale * 0.2);
    }
    BaselineFit {
        slope,
        intercept,
        support,
        x0,
        x1,
        core: HashSet::new(),
    }
}

fn assign_strokes(
    features: &[StrokeFeature],
    candidates: &mut Vec<BaselineFit>,
    scale: f32,
) -> (Vec<Vec<usize>>, Vec<usize>) {
    let mut assignments: Vec<Vec<usize>> = candidates
        .iter()
        .map(|c| c.core.iter().copied().collect())
        .collect();
    let mut assigned: HashSet<usize> = assignments.iter().flatten().copied().collect();
    let mut spans: Vec<(f32, f32)> = candidates.iter().map(|c| (c.x0, c.x1)).collect();

    for _pass in 0..2 {
        for (idx, f) in features.iter().enumerate() {
            if assigned.contains(&idx) {
                continue;
            }
            let mut best: Option<(usize, f32)> = None;
            for (line_idx, candidate) in candidates.iter().enumerate() {
                let (span0, span1) = spans[line_idx];
                let margin = scale * 0.8;
                let ov = overlap(f.min_x, f.max_x, span0 - margin, span1 + margin);
                let gap = if ov > 0.0 {
                    0.0
                } else {
                    (f.min_x - span1).max(span0 - f.max_x).max(0.0)
                };
                if gap > scale * 1.2 {
                    continue;
                }
                let base = candidate.intercept + candidate.slope * f.cx;
                // Most ink mass in a line sits a little under half an
                // x-height above the baseline. This center-distance cost is
                // deliberately forgiving because individual ascender,
                // descender and punctuation strokes have biased centroids.
                let expected_center = -scale * 0.42;
                let vertical = ((f.cy - base) - expected_center).abs() / scale;
                let horizontal = gap / (scale * 1.5);
                let cost = vertical + horizontal;
                if best.is_none_or(|(_, best_cost)| cost < best_cost) {
                    best = Some((line_idx, cost));
                }
            }
            let small_delayed = f.width_x() < scale * 1.15 && f.height() < scale * 0.75;
            let threshold = if small_delayed { 1.85 } else { 1.12 };
            if let Some((line_idx, cost)) = best
                && cost <= threshold
            {
                if small_delayed {
                    let (span0, span1) = spans[line_idx];
                    let direct_overlap = overlap(f.min_x, f.max_x, span0, span1);
                    if direct_overlap <= 0.0 {
                        continue;
                    }
                }
                assignments[line_idx].push(idx);
                assigned.insert(idx);
                spans[line_idx].0 = spans[line_idx].0.min(f.min_x);
                spans[line_idx].1 = spans[line_idx].1.max(f.max_x);
            }
        }
    }

    let mut unassigned: Vec<usize> = (0..features.len())
        .filter(|idx| !assigned.contains(idx))
        .collect();
    // Very short lines can legitimately fall below the Hough support floor.
    // Cluster what remains by vertical center, but only accept horizontally or
    // metrically substantial clusters; isolated dots never become lines.
    let mut extras: Vec<(Vec<usize>, BaselineFit)> = Vec::new();
    unassigned.sort_by(|&a, &b| features[a].cy.total_cmp(&features[b].cy));
    let mut clusters: Vec<Vec<usize>> = Vec::new();
    for idx in unassigned.drain(..) {
        let cy = features[idx].cy;
        let mut best: Option<(usize, f32)> = None;
        for (ci, cluster) in clusters.iter().enumerate() {
            let mean = cluster.iter().map(|&i| features[i].cy).sum::<f32>() / cluster.len() as f32;
            let d = (cy - mean).abs();
            if best.is_none_or(|(_, bd)| d < bd) {
                best = Some((ci, d));
            }
        }
        if let Some((ci, d)) = best
            && d <= scale * 0.72
        {
            clusters[ci].push(idx);
        } else {
            clusters.push(vec![idx]);
        }
    }
    for cluster in clusters {
        let mut x0 = f32::INFINITY;
        let mut x1 = f32::NEG_INFINITY;
        let mut ink = 0.0;
        for &idx in &cluster {
            x0 = x0.min(features[idx].min_x);
            x1 = x1.max(features[idx].max_x);
            ink += features[idx].len;
        }
        if x1 - x0 < scale * 1.5 && ink < scale * 4.0 {
            continue;
        }
        // A fallback row must contain at least one body-sized piece of ink.
        // Rows made only of dots/crosses are delayed marks near an existing
        // line, never evidence for a new text line of their own.
        if !cluster
            .iter()
            .any(|&i| features[i].height() > scale * 0.55 && features[i].len > scale * 0.8)
        {
            continue;
        }
        // Do not make a duplicate row immediately beside an accepted line.
        let cy = cluster.iter().map(|&i| features[i].cy).sum::<f32>() / cluster.len() as f32;
        let cx = (x0 + x1) * 0.5;
        if candidates.iter().any(|c| {
            overlap(x0, x1, c.x0, c.x1) > scale
                && (cy - (c.intercept + c.slope * cx)).abs() < scale * 1.25
        }) {
            continue;
        }
        let fit = cluster_baseline_fit(features, &cluster, scale);
        extras.push((cluster, fit));
    }
    for (extra, fit) in extras {
        candidates.push(fit);
        assignments.push(extra);
    }

    // Anything in a fallback cluster has now been appended. Residual noise is
    // reported by the caller as unassigned rather than forced into a line.
    let assigned_after: HashSet<usize> = assignments.iter().flatten().copied().collect();
    let residual = (0..features.len())
        .filter(|idx| !assigned_after.contains(idx))
        .collect();
    for line in &mut assignments {
        line.sort_unstable();
        line.dedup();
    }
    (assignments, residual)
}

fn normalize_point(p: [f32; 2], origin: [f32; 2], slope: f32) -> [f32; 2] {
    let cos = 1.0 / (1.0 + slope * slope).sqrt();
    let sin = slope * cos;
    let dx = p[0] - origin[0];
    let dy = p[1] - origin[1];
    [dx * cos + dy * sin, -dx * sin + dy * cos]
}

fn y_extent(points: &[[f32; 2]]) -> Option<(f32, f32)> {
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for p in points {
        min_y = min_y.min(p[1]);
        max_y = max_y.max(p[1]);
    }
    (min_y.is_finite() && max_y.is_finite()).then_some((min_y, max_y))
}

fn weighted_mode(values: &[(f32, f32)], bin_width: f32) -> Option<f32> {
    if values.is_empty() || !(bin_width.is_finite() && bin_width > 0.0) {
        return None;
    }
    let mut bins: HashMap<i32, f32> = HashMap::new();
    let mut positions: HashMap<i32, Vec<(f32, f32)>> = HashMap::new();
    for &(v, w) in values {
        if !v.is_finite() || !w.is_finite() || w <= 0.0 {
            continue;
        }
        let bin = (v / bin_width).round() as i32;
        *bins.entry(bin).or_default() += w;
        positions.entry(bin).or_default().push((v, w));
    }
    let mut best: Option<(i32, f32)> = None;
    for (&bin, &weight) in &bins {
        let neighborhood = weight
            + bins.get(&(bin - 1)).copied().unwrap_or(0.0) * 0.55
            + bins.get(&(bin + 1)).copied().unwrap_or(0.0) * 0.55;
        if best.is_none_or(|(_, bw)| neighborhood > bw) {
            best = Some((bin, neighborhood));
        }
    }
    let (bin, _) = best?;
    let mut weighted = 0.0;
    let mut total = 0.0;
    for b in [bin - 1, bin, bin + 1] {
        if let Some(entries) = positions.get(&b) {
            for &(v, w) in entries {
                weighted += v * w;
                total += w;
            }
        }
    }
    (total > 0.0).then_some(weighted / total)
}

fn refine_baseline_fit(
    indexes: &[usize],
    features: &[StrokeFeature],
    mut slope: f32,
    mut intercept: f32,
    scale: f32,
) -> (f32, f32) {
    let tolerance = (scale * 0.34).clamp(2.2, 6.5);
    let member: HashSet<usize> = indexes.iter().copied().collect();
    let source_samples = bottom_samples(features, scale);
    for _ in 0..3 {
        let samples: Vec<BottomSample> = source_samples
            .iter()
            .copied()
            .filter(|s| {
                member.contains(&s.stroke) && (s.y - (intercept + slope * s.x)).abs() <= tolerance
            })
            .collect();
        if samples.len() < 2 {
            break;
        }
        let all: Vec<usize> = (0..samples.len()).collect();
        let fit = weighted_least_squares(&samples, &all, slope);
        // Baseline contact is a mode, not a mean. Keep the slope from least
        // squares but recenter the intercept on the median residual to reduce
        // descender pull.
        let residuals: Vec<f32> = samples
            .iter()
            .map(|s| s.y - (fit.1 + fit.0 * s.x))
            .collect();
        let center = median(residuals).unwrap_or(0.0);
        slope = fit.0;
        intercept = fit.1 + center;
    }
    (slope, intercept)
}

fn build_line(
    page: u32,
    serial: usize,
    mut indexes: Vec<usize>,
    features: &[StrokeFeature],
    fit: &BaselineFit,
    scale: f32,
) -> Option<ExtractedLine> {
    if indexes.is_empty() {
        return None;
    }
    let (slope, mut intercept) =
        refine_baseline_fit(&indexes, features, fit.slope, fit.intercept, scale);

    // Correct residual baseline offset using the densest band of stroke bottom
    // edges. This is intentionally a mode-like statistic: the descender floor
    // is sparse and must not define the baseline.
    let member: HashSet<usize> = indexes.iter().copied().collect();
    let cos0 = 1.0 / (1.0 + slope * slope).sqrt();
    let sin0 = slope * cos0;
    let bottom_edges: Vec<(f32, f32)> = bottom_samples(features, scale)
        .iter()
        .filter(|s| member.contains(&s.stroke))
        .map(|s| {
            let dy = s.y - intercept;
            (-s.x * sin0 + dy * cos0, s.weight)
        })
        .collect();
    if let Some(offset) = weighted_mode(&bottom_edges, (scale * 0.12).clamp(0.55, 1.8))
        && offset.abs() < scale * 0.5
    {
        let cos = 1.0 / (1.0 + slope * slope).sqrt();
        intercept += offset / cos.max(0.8);
    }

    // Ink bounds in source page coordinates.
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for &idx in &indexes {
        let f = &features[idx];
        min_x = min_x.min(f.min_x);
        min_y = min_y.min(f.min_y);
        max_x = max_x.max(f.max_x);
        max_y = max_y.max(f.max_y);
    }
    if !(min_x.is_finite() && max_x.is_finite()) {
        return None;
    }
    let origin = [min_x, intercept + slope * min_x];

    // Sort strokes in reading order by their normalized left edge. Ties retain
    // discovery order, which is deterministic for a fixed page item order.
    let mut prepared: Vec<(usize, InkStroke, f32)> = indexes
        .drain(..)
        .map(|idx| {
            let f = &features[idx];
            let normalized: Vec<[f32; 2]> = f
                .points
                .iter()
                .map(|p| normalize_point(*p, origin, slope))
                .collect();
            let left = normalized
                .iter()
                .map(|p| p[0])
                .fold(f32::INFINITY, f32::min);
            (
                idx,
                InkStroke {
                    points: f.points.clone(),
                    normalized,
                    width: f.width,
                    normalized_width: f.width,
                },
                left,
            )
        })
        .collect();
    prepared.sort_by(|a, b| a.2.total_cmp(&b.2));

    // X-height heuristic (v2): inspect strokes whose bottoms are plausibly in
    // the baseline/descender zone, measure how far their ink extends above the
    // baseline, weight by horizontal extent, and take a middle percentile.
    // Fragmented small strokes pull low while ascenders and capitals pull high;
    // the percentile plus scale clamp is deliberately robust rather than exact.
    let mut body_heights: Vec<(f32, f32)> = Vec::new();
    let mut descender_values: Vec<(f32, f32)> = Vec::new();
    let mut all_tops: Vec<(f32, f32)> = Vec::new();
    for (idx, stroke, _) in &prepared {
        let Some((top, bottom)) = y_extent(&stroke.normalized) else {
            continue;
        };
        let feature = &features[*idx];
        let weight = (feature.width_x().max(feature.len * 0.2) * feature.width).max(1.0);
        let height = -top;
        if height > scale * 0.2 && bottom < scale * 0.75 {
            body_heights.push((height, weight));
            all_tops.push((height, weight));
        }
        if bottom > 0.0 {
            descender_values.push((bottom, weight));
        }
    }
    let x_height_raw = weighted_percentile(body_heights, 0.56).unwrap_or(scale);
    let x_height = x_height_raw.clamp(scale * 0.48, scale * 1.75).max(2.0);
    let ascender = weighted_percentile(all_tops, 0.82)
        .unwrap_or(x_height * 1.32)
        .clamp(x_height * 1.02, x_height * 2.35);
    let descender = weighted_percentile(descender_values, 0.88)
        .unwrap_or(x_height * 0.24)
        .clamp(x_height * 0.08, x_height * 1.15);

    let strokes = prepared.into_iter().map(|(_, stroke, _)| stroke).collect();
    Some(ExtractedLine {
        line_id: format!("p{page}-l{serial:02}"),
        page,
        bbox: LineBBox {
            x0: min_x,
            y0: min_y,
            x1: max_x,
            y1: max_y,
        },
        baseline: origin[1],
        x_height,
        ascender,
        descender,
        slope: slope.atan(),
        dx: 0.0,
        dy: 0.0,
        strokes,
        transcript: String::new(),
        segments: None,
        words: Vec::new(),
        warnings: Vec::new(),
    })
}

/// Detect text baselines on one page and return normalized line ink.
///
/// `ExtractedLine::baseline` is the y coordinate of the fitted baseline at
/// `bbox.x0` in page coordinates. `slope` is the baseline angle in radians;
/// positive values descend left-to-right in the page's y-down coordinates.
pub(crate) fn detect_lines(page: &Page, page_no: u32) -> LineDetection {
    let features = collect_features(page);
    let mut warnings = Vec::new();
    if features.is_empty() {
        return LineDetection {
            lines: Vec::new(),
            warnings,
        };
    }
    let scale = estimate_scale(&features);
    let mut candidates = detect_baselines(&features, scale);
    if candidates.is_empty() {
        warnings.push(format!(
            "page {page_no}: no confident ink baselines detected"
        ));
        return LineDetection {
            lines: Vec::new(),
            warnings,
        };
    }
    let (assignments, residual) = assign_strokes(&features, &mut candidates, scale);
    if !residual.is_empty() {
        warnings.push(format!(
            "page {page_no}: {} stroke(s) could not be assigned to an ink line",
            residual.len()
        ));
    }

    let mut built = Vec::new();
    for (line_idx, indexes) in assignments.iter().enumerate() {
        let Some(fit) = candidates.get(line_idx).or_else(|| candidates.first()) else {
            continue;
        };
        if let Some(line) = build_line(page_no, 0, indexes.clone(), &features, fit, scale) {
            built.push(line);
        }
    }
    let center_x = page.width.max(1.0) * 0.5;
    built.sort_by(|a, b| {
        let ay = a.baseline + a.slope.tan() * (center_x - a.bbox.x0);
        let by = b.baseline + b.slope.tan() * (center_x - b.bbox.x0);
        ay.total_cmp(&by)
    });
    for (idx, line) in built.iter_mut().enumerate() {
        line.line_id = format!("p{page_no}-l{:02}", idx + 1);
    }
    LineDetection {
        lines: built,
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Stroke;

    fn ink(points: Vec<[f32; 2]>) -> Item {
        Item::Stroke(Stroke {
            points,
            width: 1.8,
            rgba: [0.0, 0.0, 0.0, 1.0],
            dash: None,
            parented: false,
        })
    }

    fn add_word(items: &mut Vec<Item>, x: &mut f32, baseline: f32, slope: f32, word: &str) {
        let xh = 12.0;
        let y = |px: f32, rel: f32| baseline + slope * px + rel;
        let mut pts = Vec::new();
        let start = *x;
        pts.push([start, y(start, 0.0)]);
        let mut pen = start;
        for ch in word.chars() {
            let adv = match ch {
                'i' | 'l' | '.' | ',' => xh * 0.42,
                'm' | 'w' => xh * 1.0,
                _ => xh * 0.68,
            };
            let high = if ch.is_ascii_uppercase() || "bdfhklt".contains(ch) {
                -xh * 1.25
            } else {
                -xh * 0.78
            };
            pts.push([pen + adv * 0.22, y(pen + adv * 0.22, high)]);
            pts.push([pen + adv * 0.52, y(pen + adv * 0.52, -xh * 0.22)]);
            if "gjpqy".contains(ch) {
                pts.push([pen + adv * 0.72, y(pen + adv * 0.72, xh * 0.52)]);
                pts.push([pen + adv * 0.92, y(pen + adv * 0.92, -xh * 0.12)]);
            }
            pen += adv;
            pts.push([pen, y(pen, 0.0)]);
            if matches!(ch, 'i' | 'j') {
                items.push(ink(vec![
                    [pen - adv * 0.45, y(pen - adv * 0.45, -xh * 1.28)],
                    [pen - adv * 0.39, y(pen - adv * 0.39, -xh * 1.26)],
                ]));
            }
            if ch == 't' {
                items.push(ink(vec![
                    [pen - adv * 0.7, y(pen - adv * 0.7, -xh * 0.82)],
                    [pen - adv * 0.15, y(pen - adv * 0.15, -xh * 0.84)],
                ]));
            }
        }
        items.push(ink(pts));
        *x = pen + xh * 0.62;
    }

    fn line_items(baseline: f32, slope: f32, words: &[&str], x0: f32) -> Vec<Item> {
        let mut items = Vec::new();
        let mut x = x0;
        for word in words {
            add_word(&mut items, &mut x, baseline, slope, word);
        }
        items
    }

    fn page_with_lines(specs: &[(f32, f32, &[&str])]) -> Page {
        let mut items = Vec::new();
        for &(baseline, slope, words) in specs {
            items.extend(line_items(baseline, slope, words, 70.0));
        }
        Page {
            uuid: "test".into(),
            items,
            width: 612.0,
            height: 792.0,
        }
    }

    #[test]
    fn detects_multiple_lines_at_varied_spacing() {
        let page = page_with_lines(&[
            (100.0, 0.0, &["the", "quick", "brown", "fox"]),
            (142.0, 0.0, &["jumps", "over", "dogs"]),
            (196.0, 0.0, &["a", "short", "line"]),
        ]);
        let detected = detect_lines(&page, 1);
        assert_eq!(detected.lines.len(), 3, "{:?}", detected.warnings);
        assert!(detected.lines[0].baseline < detected.lines[1].baseline);
        assert!(detected.lines[1].baseline < detected.lines[2].baseline);
        assert!((detected.lines[0].baseline - 100.0).abs() < 3.0);
        assert!((detected.lines[2].baseline - 196.0).abs() < 3.0);
    }

    #[test]
    fn detects_sloped_baselines_and_normalizes_them() {
        let page = page_with_lines(&[
            (110.0, 0.028, &["sloped", "writing", "moves", "downhill"]),
            (158.0, -0.018, &["another", "line", "rises"]),
        ]);
        let detected = detect_lines(&page, 1);
        assert_eq!(detected.lines.len(), 2, "{:?}", detected.warnings);
        assert!(
            detected.lines[0].slope > 0.015,
            "{}",
            detected.lines[0].slope
        );
        assert!(
            detected.lines[1].slope < -0.008,
            "{}",
            detected.lines[1].slope
        );
        let long_bottoms: Vec<f32> = detected.lines[0]
            .strokes
            .iter()
            .filter(|s| s.points.len() > 4)
            .filter_map(|s| y_extent(&s.normalized).map(|(_, b)| b))
            .collect();
        let baseline_contacts = long_bottoms.iter().filter(|b| b.abs() < 2.0).count();
        assert!(
            baseline_contacts >= 2,
            "normalized long-stroke bottoms {long_bottoms:?}"
        );
    }

    #[test]
    fn dots_crosses_and_descenders_stay_with_their_text_line() {
        let page = page_with_lines(&[
            (100.0, 0.0, &["tiny", "jigs", "yet"]),
            (124.0, 0.0, &["quiet", "writing", "tight"]),
        ]);
        let detected = detect_lines(&page, 1);
        assert_eq!(detected.lines.len(), 2, "{:?}", detected.warnings);
        for line in &detected.lines {
            assert!(line.strokes.len() >= 3);
            let left = line.bbox.x0;
            let right = line.bbox.x1;
            assert!(right - left > 80.0);
        }
        assert!(detected.warnings.iter().all(|w| !w.contains("could not")));
    }

    #[test]
    fn detects_short_lines() {
        let page = page_with_lines(&[
            (100.0, 0.0, &["hi"]),
            (132.0, 0.0, &["the", "quick", "brown", "fox", "jumps"]),
        ]);
        let detected = detect_lines(&page, 1);
        assert_eq!(detected.lines.len(), 2, "{:?}", detected.warnings);
        assert!(detected.lines.iter().any(|l| l.bbox.x1 - l.bbox.x0 < 50.0));
    }
}
