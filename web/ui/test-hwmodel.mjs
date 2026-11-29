import assert from "node:assert/strict"
import {
  buildAdjustedExtraction,
  boundariesOf,
  createAdjustedExtraction,
  guideLevels,
  makeLineTransform,
  moveBoundary,
  nudgeLine,
  normalizeExtraction,
  segmentsShareBoundaries,
  specLineFor,
  toSynthParams,
  toggleSegmentExcluded,
} from "./hwmodel.js"
import { MockHwEngine, buildMockTemplatePdf, createMockExtraction, createMockTemplateSpec } from "./hwengine.js"

const spec = createMockTemplateSpec()
assert.equal(spec.lines.length, 9)
assert.equal(spec.page_width, 612)
assert.equal(spec.page_height, 792)
assert.ok(spec.lines.every((line) => line.prompt.length > 0))

const extraction = createMockExtraction(spec)
assert.equal(extraction.spec.id, spec.id)
assert.equal(extraction.lines.length, spec.lines.length)
for (const line of extraction.lines) {
  assert.equal(segmentsShareBoundaries(line.segments), true, `${line.lineId} boundaries are shared`)
  const specLine = spec.lines.find((candidate) => candidate.id === line.lineId)
  assert.equal(line.segments.length, specLine.prompt.length)
  assert.equal(line.segments[0].char_index, 0)
  assert.ok(line.strokes.length > 0)
  assert.ok(line.strokes.every((stroke) => stroke.points.length >= 2))
}

const line = extraction.lines[0]
const before = boundariesOf(line.segments)
const moved = moveBoundary(line.segments, 2, before[2] + 2)
const after = boundariesOf(moved)
assert.equal(segmentsShareBoundaries(moved), true)
assert.equal(after[2], before[2] + 2)
assert.equal(moved[1].x1, moved[2].x0)
assert.equal(moved[0].x0, before[0])

const clamped = moveBoundary(line.segments, 2, before[1] - 20)
assert.ok(boundariesOf(clamped)[2] >= before[1] + 0.5)
const leftMoved = moveBoundary(line.segments, 0, before[0] - 3)
assert.equal(boundariesOf(leftMoved)[0], before[0] - 3)
const rightMoved = moveBoundary(line.segments, before.length - 1, before[before.length - 1] + 4)
assert.equal(boundariesOf(rightMoved)[before.length - 1], before[before.length - 1] + 4)

const drifted = JSON.parse(JSON.stringify(extraction))
drifted.lines[0].segments[1].x0 += 5
assert.equal(segmentsShareBoundaries(normalizeExtraction(drifted).lines[0].segments), true)

const adjusted = createAdjustedExtraction(extraction)
const toggled = toggleSegmentExcluded(adjusted.lines[0], 1)
assert.equal(toggled.segments[1].excluded, true)
assert.equal(adjusted.lines[0].segments[1].excluded, false)
const nudged = nudgeLine(toggled, 0.5, -0.25)
assert.equal(nudged.dx, 0.5)
assert.equal(nudged.dy, -0.25)
adjusted.lines[0] = nudged
const output = buildAdjustedExtraction(adjusted)
assert.equal(output.lines[0].dx, 0.5)
// The editor uses positive-y-up; the Rust wire uses positive-y-down.
assert.equal(output.lines[0].dy, 0.25)
assert.equal(output.lines[0].segments[1].excluded, true)
assert.equal(extraction.lines[0].segments[0].excluded, false)
assert.equal("spec" in output, false)
assert.deepEqual(Object.keys(output).sort(), ["lines", "page_height", "page_width", "template_id", "version", "warnings"])
assert.deepEqual(Object.keys(output.lines[0]).sort(), [
  "ascender", "baseline", "descender", "dx", "dy", "lineId", "page", "prompt",
  "segments", "strokes", "warnings", "words", "x0", "x1", "x_height",
])
assert.deepEqual(Object.keys(output.lines[0].segments[0]).sort(), ["ch", "char_index", "excluded", "extra_strokes", "x0", "x1"])
assert.deepEqual(Object.keys(output.lines[0].strokes[0]).sort(), ["normalized", "normalized_width", "points", "width"])
assert.equal(output.lines[0].strokes[0].normalized[0][1], -adjusted.lines[0].strokes[0].points[0][1])

const specLine = specLineFor(adjusted.spec, output.lines[0])
const guides = guideLevels(specLine)
assert.equal(guides.baseline, 0)
assert.ok(guides.xHeight > 0)
assert.ok(guides.ascender > guides.xHeight)
assert.ok(guides.descender < 0)
const transform = makeLineTransform(adjusted.lines[0], specLine, 3, 18)
const x0 = transform.projectX(25)
const y0 = transform.projectY(6)
assert.equal(transform.invertX(x0), 25)
assert.equal(transform.invertY(y0), 6)
assert.ok(transform.width > 500)
assert.ok(transform.height > 50)

const pdf = new Uint8Array(buildMockTemplatePdf(spec))
assert.equal(new TextDecoder().decode(pdf.slice(0, 8)), "%PDF-1.4")
assert.ok(pdf.length > 1000)

const engine = new MockHwEngine()
const template = await engine.getTemplate()
assert.equal(template.spec.id, spec.id)
const sample = await engine.extract(null, template.spec)
assert.equal(sample.lines.length, template.spec.lines.length)
const customSpec = { ...template.spec, lines: [template.spec.lines[0]] }
const customSample = await engine.extract(null, customSpec)
assert.equal(customSample.lines.length, 1)
const profile = await engine.compile(buildAdjustedExtraction(createAdjustedExtraction(sample)))
assert.ok(profile.byteLength > 1000)
const preview = await engine.preview("the quick brown fox", JSON.stringify({ fontSize: 24, color: "#111111", width: 1 }))
assert.ok(preview.svg.startsWith("<svg"))
assert.deepEqual(preview.missing, [])
const missingPreview = await engine.preview("abc~", JSON.stringify({ fontSize: 24 }))
assert.deepEqual(missingPreview.missing, ["~"])

const synthParams = toSynthParams({ fontSize: 24, color: "#112233", width: 1.4, jitter: 0.2 })
assert.equal(synthParams.font_size, 24)
assert.equal(synthParams.width_scale, 1.4)
assert.equal(synthParams.jitter, 0.2)
assert.deepEqual(synthParams.ink_color.map((n) => Math.round(n * 255)), [17, 34, 51, 255])

console.log("hwmodel smoke checks passed")
