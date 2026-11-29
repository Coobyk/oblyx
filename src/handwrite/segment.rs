use crate::handwrite::extract::{ExtractedLine, InkStroke, Segment, WordSpan};
use crate::handwrite::text::compose_latin_nfc;

const DENSITY_BIN: f32 = 1.0;
const DENSITY_PAD: f32 = 1.5;
const MIN_SEGMENT_GAP: f32 = 1.5;

fn char_weight(ch: char) -> f32 {
    match ch {
        ' ' => 1.7,
        'i' | 'l' | 'j' | 'I' | 'ì' | 'í' | 'î' | 'ï' | 'Ì' | 'Í' | 'Î' | 'Ï' | '.' | ','
        | '\'' | ':' | ';' | '!' | '|' => 0.65,
        'm' | 'w' | 'M' | 'W' | 'æ' | 'œ' | 'Æ' | 'Œ' => 1.35,
        c if c.is_uppercase() || c.is_numeric() => 1.15,
        _ => 1.0,
    }
}

/// Split a prompt into whitespace-delimited words. `char_end` is exclusive
/// and all indices are Unicode scalar-value indices, matching `Segment`.
pub fn words_for_prompt(prompt: &str) -> Vec<WordSpan> {
    let mut out = Vec::new();
    let mut start = None;
    let mut word = String::new();
    for (idx, ch) in prompt.chars().enumerate() {
        if ch.is_whitespace() {
            if let Some(s) = start.take() {
                out.push(WordSpan {
                    word: std::mem::take(&mut word),
                    char_start: s,
                    char_end: idx,
                });
            }
        } else {
            if start.is_none() {
                start = Some(idx);
            }
            word.push(ch);
        }
    }
    if let Some(s) = start {
        out.push(WordSpan {
            word,
            char_start: s,
            char_end: prompt.chars().count(),
        });
    }
    out
}

fn ink_extent(strokes: &[InkStroke]) -> Option<(f32, f32)> {
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    for st in strokes {
        for p in &st.normalized {
            if p[0].is_finite() && p[1].is_finite() {
                min_x = min_x.min(p[0]);
                max_x = max_x.max(p[0]);
            }
        }
    }
    (min_x.is_finite() && max_x.is_finite() && max_x > min_x).then_some((min_x, max_x))
}

fn proportional_boundaries(prompt: &str, x0: f32, x1: f32, x_height: f32) -> Vec<f32> {
    let chars: Vec<char> = prompt.chars().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    let weights: Vec<f32> = chars.iter().map(|c| char_weight(*c)).collect();
    let total: f32 = weights.iter().sum();
    let (x0, x1) = if x1 > x0 {
        (x0, x1)
    } else {
        (0.0, total * x_height.max(1.0) * 0.55)
    };
    let mut out = Vec::with_capacity(chars.len() + 1);
    out.push(x0);
    let mut acc = 0.0;
    for w in &weights[..weights.len().saturating_sub(1)] {
        acc += w;
        out.push(x0 + (x1 - x0) * acc / total);
    }
    out.push(x1);
    out
}

fn sample_density(strokes: &[InkStroke], min_x: f32, max_x: f32) -> (Vec<f32>, f32) {
    let origin = min_x - DENSITY_PAD;
    let width = (max_x - min_x + DENSITY_PAD * 2.0).max(DENSITY_BIN);
    let bins = (width / DENSITY_BIN).ceil() as usize + 1;
    let mut density = vec![0.0f32; bins];
    for st in strokes {
        let weight = st.normalized_width.max(0.5);
        if st.normalized.len() == 1 {
            let x = st.normalized[0][0];
            let idx = ((x - origin) / DENSITY_BIN).floor() as isize;
            if idx >= 0 && (idx as usize) < density.len() {
                density[idx as usize] += weight;
            }
            continue;
        }
        for pair in st.normalized.windows(2) {
            let [a, b] = pair else { continue };
            let len = (b[0] - a[0]).hypot(b[1] - a[1]);
            if !len.is_finite() {
                continue;
            }
            let steps = (len / 0.6).ceil().max(1.0) as usize;
            for step in 0..=steps {
                let t = step as f32 / steps as f32;
                let x = a[0] + (b[0] - a[0]) * t;
                if !x.is_finite() {
                    continue;
                }
                let idx = ((x - origin) / DENSITY_BIN).floor() as isize;
                if idx >= 0 && (idx as usize) < density.len() {
                    density[idx as usize] += weight;
                }
            }
        }
    }
    let mut smooth = density.clone();
    for i in 0..density.len() {
        let prev = if i > 0 { density[i - 1] } else { density[i] };
        let next = if i + 1 < density.len() {
            density[i + 1]
        } else {
            density[i]
        };
        smooth[i] = (prev + density[i] * 2.0 + next) * 0.25;
    }
    (smooth, origin)
}

fn density_index(x: f32, origin: f32) -> isize {
    ((x - origin) / DENSITY_BIN).round() as isize
}

fn is_local_min(density: &[f32], idx: usize) -> bool {
    if idx == 0 || idx + 1 >= density.len() {
        return false;
    }
    let v = density[idx];
    let mut left = idx;
    while left > 0 && density[left - 1] == v {
        left -= 1;
    }
    let mut right = idx;
    while right + 1 < density.len() && density[right + 1] == v {
        right += 1;
    }
    if left == 0 && right + 1 == density.len() {
        return false;
    }
    let left_wall = left == 0 || density[left - 1] > v;
    let right_wall = right + 1 == density.len() || density[right + 1] > v;
    left_wall && right_wall && idx == (left + right) / 2
}

fn snap_one(
    x: f32,
    lower: f32,
    upper: f32,
    density: &[f32],
    origin: f32,
    window_bins: isize,
) -> f32 {
    if density.len() < 3 || lower >= upper {
        return x;
    }
    let center = density_index(x, origin);
    let mut best: Option<(isize, f32)> = None;
    for offset in 0..=window_bins {
        for idx in [center - offset, center + offset] {
            if idx <= 0 || idx as usize >= density.len() - 1 {
                continue;
            }
            let u = idx as usize;
            let bx = origin + idx as f32 * DENSITY_BIN;
            if bx < lower || bx > upper || !is_local_min(density, u) {
                continue;
            }
            let candidate = (idx, density[u]);
            if best.is_none_or(|(bi, bd)| offset < (bi - center).abs() || density[u] < bd) {
                best = Some(candidate);
            }
        }
        if best.is_some() {
            break;
        }
    }
    if let Some((idx, _)) = best {
        return origin + idx as f32 * DENSITY_BIN;
    }

    let lo = density_index(lower, origin).max(1) as usize;
    let hi = (density_index(upper, origin) as usize).min(density.len() - 2);
    if lo > hi {
        return x;
    }
    let mut min_idx = lo;
    for idx in lo..=hi {
        if density[idx] < density[min_idx] {
            min_idx = idx;
        }
    }
    origin + min_idx as f32 * DENSITY_BIN
}

fn snap_boundaries(
    mut boundaries: Vec<f32>,
    density: &[f32],
    origin: f32,
    x_height: f32,
) -> Vec<f32> {
    if boundaries.len() < 3 {
        return boundaries;
    }
    let window_bins = ((x_height * 0.45).max(4.0) / DENSITY_BIN).ceil() as isize;
    for i in 1..boundaries.len() - 1 {
        let lower = boundaries[i - 1] + MIN_SEGMENT_GAP;
        let upper = boundaries[i + 1] - MIN_SEGMENT_GAP;
        let snapped = snap_one(boundaries[i], lower, upper, density, origin, window_bins);
        if snapped.is_finite() {
            boundaries[i] = snapped;
        }
    }
    for i in 1..boundaries.len() {
        if boundaries[i] < boundaries[i - 1] + MIN_SEGMENT_GAP {
            boundaries[i] = boundaries[i - 1] + MIN_SEGMENT_GAP;
        }
    }
    for i in (0..boundaries.len() - 1).rev() {
        if boundaries[i] > boundaries[i + 1] - MIN_SEGMENT_GAP {
            boundaries[i] = boundaries[i + 1] - MIN_SEGMENT_GAP;
        }
    }
    boundaries
}

fn bbox(points: &[[f32; 2]]) -> Option<(f32, f32, f32, f32)> {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for p in points {
        if p[0].is_finite() && p[1].is_finite() {
            min_x = min_x.min(p[0]);
            min_y = min_y.min(p[1]);
            max_x = max_x.max(p[0]);
            max_y = max_y.max(p[1]);
        }
    }
    (min_x.is_finite() && max_x.is_finite()).then_some((min_x, min_y, max_x, max_y))
}

fn is_delayed_stroke(points: &[[f32; 2]], x_height: f32, ascender: f32) -> bool {
    let Some((min_x, min_y, max_x, max_y)) = bbox(points) else {
        return false;
    };
    let w = max_x - min_x;
    let h = max_y - min_y;
    let cy = (min_y + max_y) * 0.5;
    let dot = w <= x_height * 0.8
        && h <= x_height * 0.6
        && max_y < -x_height * 0.95
        && points.len() <= 24;
    let cross = w >= x_height * 0.35
        && w <= x_height * 1.45
        && h <= x_height * 0.35
        && w >= h.max(0.1) * 2.0
        && cy >= -ascender * 1.08
        && cy <= -x_height * 0.35;
    dot || cross
}

fn attach_delayed_strokes(
    segments: &mut [Segment],
    strokes: &[InkStroke],
    x_height: f32,
    ascender: f32,
) {
    for (stroke_idx, st) in strokes.iter().enumerate() {
        if !is_delayed_stroke(&st.normalized, x_height, ascender) {
            continue;
        }
        let Some((min_x, _, max_x, _)) = bbox(&st.normalized) else {
            continue;
        };
        let cx = (min_x + max_x) * 0.5;
        let Some(seg_idx) = segments.iter().position(|s| {
            cx >= s.x0 && cx <= s.x1 && s.ch.chars().next().is_some_and(|c| !c.is_whitespace())
        }) else {
            continue;
        };
        if !segments[seg_idx].extra_strokes.contains(&stroke_idx) {
            segments[seg_idx].extra_strokes.push(stroke_idx);
        }
    }
    for seg in segments {
        seg.extra_strokes.sort_unstable();
        seg.extra_strokes.dedup();
    }
}

/// Propose v0 character boundaries for one line. Boundary coordinates use the
/// same line-local normalized system as [`InkStroke::normalized`].
pub fn propose_segments(
    strokes: &[InkStroke],
    prompt: &str,
    x_height: f32,
    ascender: f32,
) -> (Vec<Segment>, Vec<WordSpan>) {
    let chars: Vec<char> = prompt.chars().collect();
    let words = words_for_prompt(prompt);
    if chars.is_empty() {
        return (Vec::new(), words);
    }
    let (min_x, max_x) = ink_extent(strokes).unwrap_or((0.0, 0.0));
    let mut boundaries = proportional_boundaries(prompt, min_x, max_x, x_height);
    if let Some((min_x, max_x)) = ink_extent(strokes) {
        let (density, origin) = sample_density(strokes, min_x, max_x);
        boundaries = snap_boundaries(boundaries, &density, origin, x_height);
    }
    let mut segments: Vec<Segment> = chars
        .iter()
        .enumerate()
        .map(|(idx, ch)| Segment {
            ch: ch.to_string(),
            char_index: idx,
            x0: boundaries[idx],
            x1: boundaries[idx + 1],
            extra_strokes: Vec::new(),
            excluded: false,
        })
        .collect();
    attach_delayed_strokes(&mut segments, strokes, x_height, ascender);
    (segments, words)
}

pub fn segment_line(line: &mut ExtractedLine) {
    line.transcript = compose_latin_nfc(&line.transcript);
    if line.transcript.trim().is_empty() {
        line.segments = None;
        line.words.clear();
        return;
    }
    let (segments, words) = propose_segments(
        &line.strokes,
        &line.transcript,
        line.x_height.max(1.0),
        line.ascender.max(line.x_height),
    );
    line.segments = Some(segments);
    line.words = words;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke(points: &[[f32; 2]]) -> InkStroke {
        InkStroke {
            points: points.to_vec(),
            normalized: points.to_vec(),
            width: 2.0,
            normalized_width: 2.0,
        }
    }

    #[test]
    fn unicode_width_weights_follow_their_base_width_class() {
        assert_eq!(char_weight('Ü'), char_weight('U'));
        assert_eq!(char_weight('É'), char_weight('E'));
        assert_eq!(char_weight('ï'), char_weight('i'));
        assert_eq!(char_weight('Ï'), char_weight('I'));
        assert_eq!(char_weight('œ'), char_weight('w'));
    }

    #[test]
    fn proportional_split_weights_spaces_wider() {
        let b = proportional_boundaries("a b", 0.0, 34.0, 17.0);
        assert_eq!(b.len(), 4);
        let a = b[1] - b[0];
        let space = b[2] - b[1];
        let last = b[3] - b[2];
        assert!(space > a);
        assert!(space > last);
        assert!((a - last).abs() < 0.01);
    }

    #[test]
    fn boundary_snaps_to_ink_density_gap() {
        // Two broad ink blobs at 0..10 and 20..30, with a real gap around 15.
        let strokes = vec![
            stroke(&[[0.0, 0.0], [10.0, -10.0]]),
            stroke(&[[20.0, -10.0], [30.0, 0.0]]),
        ];
        let (density, origin) = sample_density(&strokes, 0.0, 30.0);
        let snapped = snap_boundaries(vec![0.0, 13.0, 30.0], &density, origin, 17.0);
        assert!((snapped[1] - 15.0).abs() <= 1.5, "{}", snapped[1]);
        let idx = density_index(snapped[1], origin) as usize;
        let center = density_index(13.0, origin) as usize;
        assert!(density[idx] <= density[center]);
    }

    #[test]
    fn delayed_dot_and_cross_are_attached() {
        let mut main = Vec::new();
        for x in [2.0, 12.0, 22.0] {
            main.push(stroke(&[[x, 0.0], [x + 5.0, -12.0]]));
        }
        main.push(stroke(&[[13.0, -19.0], [13.8, -18.4]])); // i dot
        main.push(stroke(&[[1.0, -13.0], [8.0, -13.2]])); // t cross
        let (segments, _) = propose_segments(&main, "tit", 17.0, 25.0);
        assert_eq!(segments.len(), 3);
        assert!(segments.iter().any(|s| s.extra_strokes.contains(&3)));
        assert!(segments.iter().any(|s| s.extra_strokes.contains(&4)));
    }

    #[test]
    fn words_use_exclusive_character_indices() {
        let words = words_for_prompt("the quick  brown");
        assert_eq!(words.len(), 3);
        assert_eq!(words[0].word, "the");
        assert_eq!((words[0].char_start, words[0].char_end), (0, 3));
        assert_eq!((words[1].char_start, words[1].char_end), (4, 9));
        assert_eq!((words[2].char_start, words[2].char_end), (11, 16));
    }
}
