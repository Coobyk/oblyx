import assert from "node:assert/strict"
import {
  adjustLineMetrics,
  buildAdjustedExtraction,
  boundariesOf,
  createAdjustedExtraction,
  guideLevels,
  makeLineTransform,
  moveBoundary,
  normalizeExtraction,
  nudgeLine,
  proposeSegmentsForTranscript,
  segmentsShareBoundaries,
  setLineSkipped,
  setLineTranscript,
  toSynthParams,
  toggleSegmentExcluded,
} from "./hwmodel.js"
import {
  MockHwEngine,
  buildMockTemplatePdf,
  createMockFreeformExtraction,
  createMockExtraction,
  createMockTemplateSpec,
} from "./hwengine.js"

const customText = "The quick brown fox jumps over the lazy dog. Pack my box with five dozen liquor jugs, then count 0123456789 carefully.\n\nSphinx of black quartz, judge my vow! Bright vixens leap while zipped bags fly."
const options = {
  paper: "grid",
  spacing: "wide",
  text_source: "custom",
  custom_text: customText,
}
const spec = createMockTemplateSpec(options)
assert.equal(spec.version, 2)
assert.equal(spec.paper.style, "grid")
assert.equal(spec.options.spacing, "wide")
assert.equal(spec.paper.spacing_mm, 8.5)
assert.equal(spec.blocks.length, 2)
assert.ok(spec.blocks.every((block) => block.text.length > 0))
assert.ok(spec.blocks.every((block) => block.printed_lines.length > 0))
assert.equal(spec.pages.length, 2)

const extraction = createMockExtraction(spec)
assert.equal(extraction.version, 2)
assert.equal(extraction.spec.id, spec.id)
assert.ok(extraction.lines.length >= 6)
for (const line of extraction.lines) {
  assert.equal(line.segments, null, `${line.lineId} starts unsegmented`)
  assert.ok(line.transcript.length > 0, `${line.lineId} has positional transcript prefill`)
  assert.ok(line.bbox.x1 > line.bbox.x0)
  assert.ok(line.bbox.y1 > line.bbox.y0)
  assert.ok(line.x_height > 0)
  assert.ok(line.strokes.length > 0)
  assert.ok(line.strokes.every((stroke) => stroke.points.length >= 2))
}

// The wire format keeps normalized y positive downward; normalization flips it
// once into the editor's positive-up frame and preserves segments:null.
const wireFixture = {
  version: 2,
  lines: [{
    lineId: "p1-l01",
    page: 1,
    bbox: { x0: 40, y0: 150, x1: 220, y1: 178 },
    baseline: 170,
    x_height: 8,
    slope: 0.01,
    dx: 0,
    dy: -0.5,
    transcript: "hi",
    strokes: [{
      points: [[42, 162], [50, 160]],
      normalized: [[2, -8], [10, -10]],
      width: 1.4,
      normalized_width: 1.2,
    }],
    warnings: [],
    segments: null,
  }],
}
const normalizedFixture = normalizeExtraction(wireFixture)
assert.equal(normalizedFixture.lines[0].segments, null)
assert.equal(normalizedFixture.lines[0].transcript, "hi")
assert.deepEqual(normalizedFixture.lines[0].strokes[0].points[0], [2, 8])
assert.equal(normalizedFixture.lines[0].dy, 0.5)

const freeform = createMockFreeformExtraction()
assert.ok(freeform.lines.length >= 8)
assert.ok(freeform.lines.every((line) => line.segments === null))
assert.ok(freeform.lines.every((line) => line.transcript === ""))
assert.ok(freeform.lines.some((line) => Math.abs(line.slope) > 0.005))

const adjusted = createAdjustedExtraction(extraction)
const first = adjusted.lines[0]
const transcribed = setLineTranscript(first, `${first.transcript}!`)
assert.equal(transcribed.segments, null)
assert.equal(transcribed.words.at(-1).word.endsWith("!"), true)
assert.notEqual(transcribed.transcript, first.transcript)

// Metric adjustment corrects the baseline estimate by re-normalizing canonical
// stroke coordinates; x-height is clamped as a positive scale metric.
const metricBase = adjusted.lines[0]
const metricY = metricBase.strokes[0].points[0][1]
const metricAdjusted = adjustLineMetrics(metricBase, { baselineDelta: 1.25, xHeightDelta: 0.75 })
assert.equal(metricAdjusted.baseline, metricBase.baseline + 1.25)
assert.equal(metricAdjusted.x_height, metricBase.x_height + 0.75)
assert.equal(metricAdjusted.strokes[0].points[0][1], metricY + 1.25)
assert.equal(adjustLineMetrics(metricBase, { xHeightDelta: -100 }).x_height, 2)

const engine = new MockHwEngine()
const segmented = await engine.segmentLine(adjusted.lines[0])
assert.ok(Array.isArray(segmented.segments))
assert.equal(segmented.segments.length, [...adjusted.lines[0].transcript].length)
assert.equal(segmentsShareBoundaries(segmented.segments), true)
adjusted.lines[0] = segmented

const before = boundariesOf(segmented.segments)
const moved = moveBoundary(segmented.segments, 2, before[2] + 2)
const after = boundariesOf(moved)
assert.equal(segmentsShareBoundaries(moved), true)
assert.equal(after[2], before[2] + 2)
assert.equal(moved[1].x1, moved[2].x0)
assert.equal(moved[0].x0, before[0])
const clamped = moveBoundary(segmented.segments, 2, before[1] - 20)
assert.ok(boundariesOf(clamped)[2] >= before[1] + 0.5)

const toggled = toggleSegmentExcluded(adjusted.lines[0], 1)
assert.equal(toggled.segments[1].excluded, true)
assert.equal(adjusted.lines[0].segments[1].excluded, false)
const nudged = nudgeLine(toggled, 0.5, -0.25)
assert.equal(nudged.dx, 0.5)
assert.equal(nudged.dy, -0.25)
adjusted.lines[0] = nudged

// Skipped lines are entirely omitted from the adjusted training payload.
adjusted.lines[1] = setLineSkipped(adjusted.lines[1], true)
const output = buildAdjustedExtraction(adjusted)
assert.equal(output.version, 2)
assert.deepEqual(Object.keys(output).sort(), ["lines", "page_height", "page_width", "template_id", "version", "warnings"])
assert.equal(output.lines.some((line) => line.lineId === adjusted.lines[1].lineId), false)
assert.deepEqual(Object.keys(output.lines[0]).sort(), [
  "ascender", "baseline", "bbox", "descender", "dx", "dy", "lineId", "page", "segments", "slope",
  "strokes", "transcript", "warnings", "words", "x_height",
])
assert.deepEqual(Object.keys(output.lines[0].bbox).sort(), ["x0", "x1", "y0", "y1"])
assert.deepEqual(Object.keys(output.lines[0].strokes[0]).sort(), ["normalized", "normalized_width", "points", "width"])
assert.equal(Array.isArray(output.lines[0].words), true)
assert.equal("spec" in output, false)
assert.equal(output.template_id, spec.id)
assert.equal(output.lines[0].dx, 0.5)
// The editor uses positive-y-up; the Rust wire uses positive-y-down.
assert.equal(output.lines[0].dy, 0.25)
assert.equal(output.lines[0].segments[1].excluded, true)
assert.equal(output.lines[0].strokes[0].normalized[0][1], -adjusted.lines[0].strokes[0].points[0][1])
assert.ok(output.lines.some((line) => line.segments === null), "uncommitted lines keep segments:null")

const roundTripped = normalizeExtraction(output)
assert.equal(roundTripped.lines[0].strokes[0].points[0][1], adjusted.lines[0].strokes[0].points[0][1])
assert.equal(roundTripped.lines[0].dy, adjusted.lines[0].dy)

const proportional = proposeSegmentsForTranscript(roundTripped.lines[1], "abc abc")
assert.equal(proportional.length, 7)
assert.equal(segmentsShareBoundaries(proportional), true)

const guides = guideLevels(adjusted.lines[0])
assert.equal(guides.baseline, 0)
assert.ok(guides.xHeight > 0)
assert.ok(guides.ascender > guides.xHeight)
assert.ok(guides.descender < 0)
const transform = makeLineTransform(adjusted.lines[0], null, 3, 18)
const x0 = transform.projectX(25)
const y0 = transform.projectY(6)
assert.ok(Math.abs(transform.invertX(x0) - 25) < 1e-9)
assert.ok(Math.abs(transform.invertY(y0) - 6) < 1e-9)
assert.ok(transform.width > 500)
assert.ok(transform.height > 50)

const pdf = new Uint8Array(buildMockTemplatePdf(spec))
assert.equal(new TextDecoder().decode(pdf.slice(0, 8)), "%PDF-1.4")
assert.ok(pdf.length > 1000)
assert.match(new TextDecoder().decode(pdf), /\/Count 2/)

const template = await engine.getTemplate(options)
assert.equal(template.spec.paper.style, "grid")
const sample = await engine.extract(null, template.spec)
assert.equal(sample.lines[0].segments, null)
assert.ok(sample.lines[0].transcript.length > 0)
const freeSample = await engine.extract(null, null)
assert.ok(freeSample.lines.every((line) => line.transcript === ""))

for (const [index, line] of sample.lines.entries()) {
  sample.lines[index] = await engine.segmentLine(line)
}
const profile = await engine.compile(buildAdjustedExtraction(createAdjustedExtraction(sample)))
assert.ok(profile.byteLength > 1000)
const preview = await engine.preview("the quick brown fox", JSON.stringify({ fontSize: 24, color: "#111111", width: 1 }))
assert.ok(preview.svg.startsWith("<svg"))
assert.ok(Array.isArray(preview.missing))

const synthParams = toSynthParams({ fontSize: 24, color: "#112233", width: 1.4, jitter: 0.2 })
assert.equal(synthParams.font_size, 24)
assert.equal(synthParams.width_scale, 1.4)
assert.equal(synthParams.jitter, 0.2)
assert.deepEqual(synthParams.ink_color.map((n) => Math.round(n * 255)), [17, 34, 51, 255])

console.log("hwmodel v2 smoke checks passed")
