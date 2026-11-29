// End-to-end node harness for the v2 handwriting wasm ABI, no browser required.
// It regenerates the synthetic freeform fixture, then drives the real wasm:
//   bash web/build.sh
//   node web/test-hw.mjs
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { existsSync } from "node:fs"
import { readFile } from "node:fs/promises"
import { resolve } from "node:path"
import {
  buildAdjustedExtraction,
  createAdjustedExtraction,
  toSynthParams,
} from "./ui/hwmodel.js"

const root = resolve(import.meta.dirname, "..")
const wasmPath = process.argv[2] ?? resolve(import.meta.dirname, "www/oblyx_web.wasm")
const fixturePath = process.argv[3] ?? resolve(import.meta.dirname, "hw-fixture.goodnotes")

if (!existsSync(wasmPath)) {
  console.error(`missing wasm build: ${wasmPath}`)
  console.error("build it with: bash web/build.sh")
  process.exit(2)
}

const fixtureBuild = spawnSync(
  "cargo",
  ["run", "--example", "hw_fixture", "--", fixturePath],
  { cwd: root, encoding: "utf8" },
)
if (fixtureBuild.status !== 0) {
  process.stderr.write(fixtureBuild.stdout)
  process.stderr.write(fixtureBuild.stderr)
  throw new Error("could not regenerate the handwriting fixture")
}

const wasmBytes = await readFile(wasmPath)
const { instance } = await WebAssembly.instantiate(wasmBytes, {
  oblyx: {
    progress() { },
  },
})
const E = instance.exports
const enc = new TextEncoder()
const dec = new TextDecoder()

for (const name of [
  "oblyx_hw_template",
  "oblyx_hw_extract",
  "oblyx_hw_segment",
  "oblyx_hw_compile",
  "oblyx_hw_preview",
  "oblyx_hw_export",
]) {
  assert.equal(typeof E[name], "function", `missing wasm export ${name}`)
}

function outBytes() {
  const p = E.oblyx_out_ptr() >>> 0
  const n = E.oblyx_out_len() >>> 0
  const bytes = new Uint8Array(E.memory.buffer, p, n).slice()
  E.oblyx_out_clear()
  return bytes
}

function withInput(bytes, fn) {
  const p = E.oblyx_alloc(bytes.length) >>> 0
  new Uint8Array(E.memory.buffer, p, bytes.length).set(bytes)
  return fn(p, bytes.length)
}

function callInput(fn, bytes, label) {
  const rc = withInput(bytes, (p, n) => fn(p, n))
  const out = outBytes()
  if (rc !== 0) throw new Error(`${label}: ${dec.decode(out)}`)
  return out
}

function callJson(fn, value, label) {
  return callInput(fn, enc.encode(JSON.stringify(value)), label)
}

function expectFailure(fn, pattern, label) {
  let message = ""
  try {
    fn()
  } catch (error) {
    message = error instanceof Error ? error.message : String(error)
  }
  assert.match(message, pattern, `${label} should fail with ${pattern}; got ${message || "success"}`)
}

// Error paths before any notebook/profile exists.
expectFailure(
  () => callInput(E.oblyx_hw_template, enc.encode("{"), "template"),
  /parse template options/,
  "template invalid options JSON",
)
expectFailure(
  () => callJson(E.oblyx_hw_extract, null, "extract"),
  /no document/,
  "extract without open notebook",
)
expectFailure(
  () => callInput(E.oblyx_hw_compile, enc.encode("not json"), "compile"),
  /compilation failed|parse adjusted/,
  "compile invalid JSON",
)
expectFailure(
  () => callJson(E.oblyx_hw_preview, { text: "abc", params: {} }, "preview"),
  /no compiled handwriting profile/,
  "preview without profile",
)
expectFailure(
  () => callJson(E.oblyx_hw_export, { text: "abc", params: {}, format: "pdf" }, "export"),
  /no compiled handwriting profile/,
  "export without profile",
)

// Template generation takes the v2 options object. Custom text replaces the
// corpus; blank lines in the input become separate reference blocks/pages.
const firstCustom = "Alpha capture text belongs on the first custom page."
const secondCustom = "Beta capture text belongs on the second custom page, with 123 digits."
const templateOptions = {
  paper: "grid",
  spacing: "wide",
  page_size: "letter",
  pages: 4,
  seed: 11,
  text_source: "custom",
  custom_text: `${firstCustom}\n\n${secondCustom}`,
}
const templateBytes = callJson(E.oblyx_hw_template, templateOptions, "template")
const envelope = JSON.parse(dec.decode(templateBytes))
assert.equal(typeof envelope.spec, "object")
assert.equal(typeof envelope.pdf_base64, "string")
const pdf = Buffer.from(envelope.pdf_base64, "base64")
assert.equal(pdf.subarray(0, 5).toString("latin1"), "%PDF-")
assert.ok(pdf.length > 1000, "template PDF should not be empty")
const pdfText = pdf.toString("latin1")
assert.match(pdfText, /\/MediaBox \[0 0 612 792\]/, "letter template must use exact letter dimensions")
assert.equal((pdfText.match(/\/MediaBox/g) ?? []).length, 2)

const spec = envelope.spec
assert.equal(spec.version, 2)
assert.equal(spec.id, "natural-capture-v2")
assert.equal(spec.page_width, 612)
assert.equal(spec.page_height, 792)
assert.equal(spec.paper.style, "grid")
assert.equal(spec.paper.spacing_mm, 8.5)
assert.equal(spec.options.text_source, "custom")
assert.equal(spec.options.custom_text, templateOptions.custom_text)
assert.equal(spec.pages.length, 2)
assert.deepEqual(spec.blocks.map((block) => block.text), [firstCustom, secondCustom])
assert.deepEqual(spec.blocks.map((block) => block.corpus_index), [0, 1])
assert.ok(spec.blocks.every((block) => block.printed_lines.length > 0))

// Open the regenerated synthetic freeform notebook and extract without a spec.
const fixture = new Uint8Array(await readFile(fixturePath))
assert.equal(fixture[0], 0x50, "fixture should be a zip-based .goodnotes file")
assert.equal(fixture[1], 0x4b)
const openMeta = JSON.parse(dec.decode(callInput(E.oblyx_open, fixture, "open fixture")))
assert.equal(openMeta.pages, 2)

const extraction = JSON.parse(dec.decode(callJson(E.oblyx_hw_extract, null, "freeform extract")))
const emptySpecExtraction = JSON.parse(dec.decode(callInput(E.oblyx_hw_extract, enc.encode(""), "freeform extract with empty spec")))
assert.equal(emptySpecExtraction.lines.length, extraction.lines.length)
assert.equal(extraction.version, 2)
assert.equal(extraction.template_id, "")
assert.equal(extraction.lines.length, 8, `expected 8 fixture lines, got ${extraction.lines.length}`)
assert.ok(extraction.lines.every((line) => line.transcript === ""), "freeform transcripts start empty")
assert.ok(extraction.lines.every((line) => line.segments === null), "freeform lines start unsegmented")
assert.ok(extraction.lines.every((line) => line.strokes.length > 0), "every fixture line should have ink")
assert.ok(extraction.lines.every((line) => line.x_height > 0 && line.ascender > 0 && line.descender >= 0))
assert.ok(extraction.lines[0].strokes.every((stroke) => (
  Array.isArray(stroke.points) && Array.isArray(stroke.normalized)
  && Number.isFinite(stroke.width) && Number.isFinite(stroke.normalized_width)
)))
assert.ok(
  extraction.lines[0].strokes.some((stroke) => stroke.normalized.some((point) => point[1] < 0)),
  "ink above the baseline is negative in Rust's positive-y-down normalized coordinates",
)

// Segment every line on demand. Alternating calls cover the preferred request
// envelope and the bare line shape sent by WasmHwEngine.
const fixtureTranscripts = [
  "the quick brown fox jumps over",
  "a lazy dog near the riverbank",
  "Pack my box with five dozen",
  "liquor jugs on Tuesday, June 12.",
  "Bright vixens jump while dozy",
  "fowl quack near the old pump.",
  "We measured 34 notebooks before",
  "breakfast, then hiked by the lake.",
]
const segmentedLines = []
for (const [index, line] of extraction.lines.entries()) {
  const transcript = fixtureTranscripts[index]
  assert.equal(typeof transcript, "string", `missing fixture transcript for line ${index}`)
  const bareLine = { ...line, transcript }
  const request = index % 2 === 0 ? { line: bareLine, transcript } : bareLine
  const segmented = JSON.parse(dec.decode(callJson(E.oblyx_hw_segment, request, `segment line ${index + 1}`)))
  assert.equal(segmented.lineId, line.lineId)
  assert.equal(segmented.transcript, transcript)
  assert.equal(segmented.segments.length, [...transcript].length)
  assert.ok(segmented.words.length > 0)
  assert.ok(segmented.segments.every((segment, segmentIndex) => (
    segment.char_index === segmentIndex
    && Number.isFinite(segment.x0)
    && Number.isFinite(segment.x1)
    && segment.x1 >= segment.x0
  )))
  assert.ok(segmented.words.every((word) => (
    transcript.slice(word.char_start, word.char_end) === word.word
  )), "word char_end must be exclusive and match the transcript slice")
  segmentedLines.push(segmented)
}
assert.ok(
  segmentedLines.some((line) => line.segments.some((segment) => segment.extra_strokes.length > 0)),
  "fixture i-dots or t-crosses should be classified as delayed ink",
)

// Pass the segmented wire extraction through the same hwmodel normalization
// layer the browser editor uses, make a small positive-y-up nudge there, and
// compile the resulting Rust wire JSON.
const segmentedExtraction = { ...extraction, lines: segmentedLines }
const adjusted = createAdjustedExtraction(segmentedExtraction)
assert.ok(
  adjusted.lines[0].strokes.some((stroke) => stroke.points.some((point) => point[1] > 0)),
  "the editor model flips above-baseline ink to positive-y-up",
)
adjusted.lines[0] = { ...adjusted.lines[0], dy: adjusted.lines[0].dy + 0.15 }
const adjustedWire = buildAdjustedExtraction(adjusted)
assert.equal("spec" in adjustedWire, false)
assert.equal(adjustedWire.lines.length, segmentedLines.length)
assert.equal(adjustedWire.lines[0].dy, -0.15)
assert.ok(
  adjustedWire.lines[0].strokes.some((stroke) => stroke.normalized.some((point) => point[1] < 0)),
  "the Rust wire flips above-baseline ink back to negative y",
)
assert.ok(adjustedWire.lines.every((line) => (
  Array.isArray(line.segments) && line.segments.length === [...line.transcript].length
)))

const profileBytes = callJson(E.oblyx_hw_compile, adjustedWire, "compile")
const profile = JSON.parse(dec.decode(profileBytes))
assert.equal(profile.version, 1)
assert.match(profile.id, /^oblyxfont-v1-/)
assert.ok(profile.glyphs.length > 20, `fixture should compile many glyphs, got ${profile.glyphs.length}`)
assert.ok(profile.metrics.mean_x_height > 0)
assert.ok(profile.metrics.pen_width.mean > 0)

const params = toSynthParams({
  fontSize: 24,
  color: "#14181f",
  width: 1,
  jitter: 0.2,
  seed: 7,
})
assert.equal(params.font_size, 24)
assert.equal(params.width_scale, 1)
const text = "the quick brown fox jumps over the lazy dog"
const preview = JSON.parse(dec.decode(callJson(E.oblyx_hw_preview, { text, params }, "preview")))
assert.ok(preview.svg.startsWith("<svg"), "preview should be an SVG document")
assert.ok(preview.svg.includes("<path"), "preview should contain ink paths")
assert.deepEqual(preview.missing, [])

const exportChecks = {
  pdf: (bytes) => bytes[0] === 0x25 && bytes[1] === 0x50, // %P
  svg: (bytes) => dec.decode(bytes.slice(0, 64)).includes("<svg"),
  goodnotes: (bytes) => bytes[0] === 0x50 && bytes[1] === 0x4b,
  ntb: (bytes) => bytes[0] === 0x50 && bytes[1] === 0x4b,
}
for (const [format, valid] of Object.entries(exportChecks)) {
  const bytes = callJson(E.oblyx_hw_export, { text, params, format }, `export ${format}`)
  assert.ok(bytes.length > 200, `${format} export should not be empty`)
  assert.ok(valid(bytes), `${format} export has the wrong file signature`)
  console.log(`${format}: ${bytes.length} bytes`)
}

console.log(`handwriting wasm v2 end-to-end passed (${extraction.lines.length} lines, ${profile.glyphs.length} glyphs)`)
