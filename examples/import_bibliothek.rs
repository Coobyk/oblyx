// Convert the reference handschrift-bibliothek JSON into an .oblyxfont profile:
//   cargo run --example import_bibliothek -- handschrift-bibliothek-v7.json out.oblyxfont
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use oblyx::handwrite::profile::{
    GlyphEntry, GlyphVariant, NormalizedStroke, PROFILE_VERSION, PenWidthStats, Profile,
    ProfileMetrics, WordFragment, computed_join_directions, curate_variants, profile_id,
};
use oblyx::handwrite::{VariantQaConfig, VariantQaReport};
use serde::Deserialize;

// The bibliothek's `w` is the ink width. The reference writer adds roughly
// 3.5/16 em after each letter, while oblyx synthesis subtracts its cursive
// overlap from the stored advance; adding 0.30 em here reproduces that proven
// spacing inside oblyx's advance-width model.
const IMPORTED_ADVANCE_PAD_EM: f32 = 0.30;

#[derive(Debug, Deserialize)]
struct Bibliothek {
    version: u32,
    #[serde(default)]
    #[allow(dead_code)]
    note: String,
    chars: BTreeMap<String, Vec<LibraryVariant>>,
}

#[derive(Debug, Deserialize)]
struct LibraryVariant {
    w: f32,
    thick: f32,
    #[serde(default)]
    src: Option<String>,
    strokes: Vec<Vec<[f32; 3]>>,
}

struct Options {
    input: String,
    output: String,
    x_height: f32,
    qa: VariantQaConfig,
}

fn usage() -> ! {
    eprintln!(
        "usage: import_bibliothek <input.json> [output.oblyxfont] [--x-height N] [--max-variants N] [--dedupe-distance D] [--outlier-min-distance D] [--outlier-mad-factor F] [--no-qa]"
    );
    std::process::exit(2)
}

fn parse_args() -> Result<Options> {
    let mut positional = Vec::new();
    let mut x_height = 16.0;
    let mut qa = VariantQaConfig::default();
    let mut args = env::args().skip(1).peekable();
    while let Some(arg) = args.next() {
        let mut number_arg = |name: &str, parse: fn(&str) -> Option<f32>| -> Result<f32> {
            let Some(value) = args.next() else {
                bail!("{name} needs a value");
            };
            parse(&value).with_context(|| format!("invalid numeric value for {name}: {value}"))
        };
        match arg.as_str() {
            "--x-height" => x_height = number_arg("--x-height", |v| v.parse::<f32>().ok())?,
            "--max-variants" => {
                let value = args.next().context("--max-variants needs a value")?;
                qa.max_variants = value
                    .parse::<usize>()
                    .with_context(|| format!("invalid --max-variants value: {value}"))?;
            }
            "--dedupe-distance" => {
                qa.dedupe_distance = number_arg("--dedupe-distance", |v| v.parse::<f32>().ok())?
            }
            "--outlier-min-distance" => {
                qa.outlier_min_distance =
                    number_arg("--outlier-min-distance", |v| v.parse::<f32>().ok())?
            }
            "--outlier-mad-factor" => {
                qa.outlier_mad_factor =
                    number_arg("--outlier-mad-factor", |v| v.parse::<f32>().ok())?
            }
            "--no-qa" => qa.enabled = false,
            "--help" | "-h" => usage(),
            _ if arg.starts_with('-') => bail!("unknown option {arg}"),
            _ => positional.push(arg),
        }
    }
    if positional.is_empty() || positional.len() > 2 {
        usage();
    }
    if !(x_height.is_finite() && x_height > 1.0) {
        bail!("--x-height must be a positive source-unit length");
    }
    let input = positional[0].clone();
    let output = positional.get(1).cloned().unwrap_or_else(|| {
        let path = Path::new(&input);
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("handschrift-bibliothek");
        format!("{stem}.oblyxfont")
    });
    Ok(Options {
        input,
        output,
        x_height,
        qa,
    })
}

fn median_positive(mut values: Vec<f32>) -> Option<f32> {
    values.retain(|v| v.is_finite() && *v > 0.0);
    if values.is_empty() {
        return None;
    }
    values.sort_by(f32::total_cmp);
    Some(values[values.len() / 2])
}

fn percentile_positive(mut values: Vec<f32>, percentile: f32, fallback: f32) -> f32 {
    values.retain(|v| v.is_finite() && *v >= 0.0);
    if values.is_empty() {
        return fallback;
    }
    values.sort_by(f32::total_cmp);
    let idx = ((values.len() - 1) as f32 * percentile.clamp(0.0, 1.0)).round() as usize;
    values[idx].max(fallback * 0.25)
}

fn normalized_strokes(
    raw: &[Vec<[f32; 3]>],
    fallback_width: f32,
    x_height: f32,
) -> Vec<NormalizedStroke> {
    raw.iter()
        .filter_map(|stroke| {
            if stroke.is_empty() {
                return None;
            }
            let widths = median_positive(stroke.iter().map(|p| p[2]).collect())
                .unwrap_or(fallback_width)
                .max(0.05);
            let points: Vec<[f32; 2]> = stroke
                .iter()
                .filter(|p| p[0].is_finite() && p[1].is_finite())
                .map(|p| [p[0] / x_height, p[1] / x_height])
                .collect();
            (!points.is_empty()).then_some(NormalizedStroke {
                points,
                width: (widths / x_height).max(0.01),
            })
        })
        .collect()
}

#[derive(Default)]
struct MetricsAcc {
    ascender_ratios: Vec<f32>,
    descender_ratios: Vec<f32>,
    pen_widths: Vec<f32>,
}

impl MetricsAcc {
    fn observe(&mut self, strokes: &[NormalizedStroke]) {
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for stroke in strokes {
            if stroke.width.is_finite() && stroke.width > 0.0 {
                self.pen_widths.push(stroke.width);
            }
            for p in &stroke.points {
                min_y = min_y.min(p[1]);
                max_y = max_y.max(p[1]);
            }
        }
        if min_y.is_finite() && min_y < 0.0 {
            self.ascender_ratios.push(-min_y);
        }
        if max_y.is_finite() && max_y > 0.0 {
            self.descender_ratios.push(max_y);
        }
    }

    fn finish(self, x_height: f32) -> ProfileMetrics {
        let mut pen_widths = self.pen_widths;
        pen_widths.retain(|v| v.is_finite() && *v > 0.0);
        pen_widths.sort_by(f32::total_cmp);
        let pen = if pen_widths.is_empty() {
            PenWidthStats {
                min: 0.08,
                mean: 0.08,
                max: 0.08,
            }
        } else {
            PenWidthStats {
                min: pen_widths.first().copied().unwrap_or(0.08),
                mean: pen_widths.iter().sum::<f32>() / pen_widths.len() as f32,
                max: pen_widths.last().copied().unwrap_or(0.08),
            }
        };
        ProfileMetrics {
            mean_x_height: x_height,
            mean_ascender: percentile_positive(self.ascender_ratios, 0.82, 1.5) * x_height,
            mean_descender: percentile_positive(self.descender_ratios, 0.82, 0.42) * x_height,
            slant: 0.0,
            pen_width: pen,
        }
    }
}

fn convert_variant(
    raw: &LibraryVariant,
    source_index: usize,
    x_height: f32,
    metrics: &mut MetricsAcc,
) -> Option<GlyphVariant> {
    let strokes = normalized_strokes(&raw.strokes, raw.thick, x_height);
    if strokes.is_empty() || !(raw.w.is_finite() && raw.w > 0.0) {
        return None;
    }
    metrics.observe(&strokes);
    let (entry_dir, exit_dir) = computed_join_directions(&strokes);
    Some(GlyphVariant {
        strokes,
        width: (raw.w / x_height + IMPORTED_ADVANCE_PAD_EM).max(0.05),
        source_line: raw.src.clone().unwrap_or_else(|| "bibliothek".into()),
        source_char_index: source_index,
        entry_dir,
        exit_dir,
    })
}

fn main() -> Result<()> {
    let options = parse_args()?;
    let input_json =
        fs::read_to_string(&options.input).with_context(|| format!("read {}", options.input))?;
    let library: Bibliothek =
        serde_json::from_str(&input_json).with_context(|| format!("parse {}", options.input))?;

    let mut glyphs = Vec::new();
    let mut words = Vec::new();
    let mut metrics = MetricsAcc::default();
    let mut qa_total = VariantQaReport::default();
    let mut input_variants = 0usize;
    let mut invalid_variants = 0usize;
    let mut multi_char_fragments = 0usize;
    let mut skipped_labels = Vec::new();
    let mut counts: Vec<(String, usize)> = Vec::new();

    for (label, raw_variants) in &library.chars {
        let label_len = label.chars().count();
        if label_len != 1 {
            if !label.is_empty()
                && label
                    .chars()
                    .all(|ch| ch.is_alphabetic() && ch.is_lowercase())
            {
                if let Some(raw) = raw_variants.first()
                    && let Some(variant) = convert_variant(raw, 0, options.x_height, &mut metrics)
                {
                    words.push(WordFragment {
                        word: label.clone(),
                        strokes: variant.strokes,
                        width: variant.width,
                    });
                    multi_char_fragments += 1;
                }
            } else {
                skipped_labels.push(label.clone());
            }
            continue;
        }

        input_variants += raw_variants.len();
        let converted: Vec<GlyphVariant> = raw_variants
            .iter()
            .enumerate()
            .filter_map(|(idx, raw)| convert_variant(raw, idx, options.x_height, &mut metrics))
            .collect();
        invalid_variants += raw_variants.len().saturating_sub(converted.len());
        let (variants, report) = curate_variants(converted, options.qa);
        qa_total.input += report.input;
        qa_total.output += report.output;
        qa_total.outliers += report.outliers;
        qa_total.duplicates += report.duplicates;
        qa_total.capped += report.capped;
        counts.push((label.clone(), variants.len()));
        if !variants.is_empty() {
            glyphs.push(GlyphEntry {
                ch: label.clone(),
                variants,
            });
        }
    }

    if glyphs.is_empty() {
        bail!("library conversion produced no glyphs");
    }

    let profile = Profile {
        version: PROFILE_VERSION,
        id: format!(
            "{}-bibliothek-v{}",
            profile_id(&input_json),
            library.version
        ),
        glyphs,
        words,
        metrics: metrics.finish(options.x_height),
    };
    let output_json =
        serde_json::to_string(&profile).context("serialize converted .oblyxfont profile")?;
    let reparsed: Profile =
        serde_json::from_str(&output_json).context("round-trip parse converted profile")?;
    if reparsed.glyphs.len() != profile.glyphs.len() {
        bail!("converted profile did not round-trip through Profile parsing");
    }
    if let Some(parent) = Path::new(&options.output).parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    fs::write(&options.output, &output_json)
        .with_context(|| format!("write {}", options.output))?;

    let output_variants: usize = profile.glyphs.iter().map(|g| g.variants.len()).sum();
    println!(
        "wrote {} ({} bytes): {} chars, {} variants, {} multi-char fragments",
        options.output,
        output_json.len(),
        profile.glyphs.len(),
        output_variants,
        multi_char_fragments
    );
    println!(
        "qa: input {}, kept {}, outliers {}, duplicates {}, capped {}, invalid {}",
        qa_total.input.max(input_variants),
        output_variants,
        qa_total.outliers,
        qa_total.duplicates,
        qa_total.capped,
        invalid_variants
    );
    println!("counts per character:");
    for (label, count) in counts {
        println!("  {label}: {count}");
    }
    if !skipped_labels.is_empty() {
        println!(
            "skipped non-word multi-char labels: {}",
            skipped_labels.join(", ")
        );
    }
    Ok(())
}
