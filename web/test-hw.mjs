// End-to-end node harness for the handwriting wasm ABI, no browser required.
// Generate the filled notebook fixture first when it is missing:
//   cargo run --example hw_fixture -- web/hw-fixture.goodnotes
// Then, after bash web/build.sh:
//   node web/test-hw.mjs
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { resolve } from "node:path";
import {
  buildAdjustedExtraction,
  createAdjustedExtraction,
  toSynthParams,
} from "./ui/hwmodel.js";

const root = resolve(import.meta.dirname, "..");
const wasmPath = process.argv[2] ?? resolve(import.meta.dirname, "www/oblyx_web.wasm");
const fixturePath = process.argv[3] ?? resolve(import.meta.dirname, "hw-fixture.goodnotes");

if (!existsSync(fixturePath)) {
  console.error(`missing fixture: ${fixturePath}`);
  console.error("generate it with: cargo run --example hw_fixture -- web/hw-fixture.goodnotes");
  process.exit(2);
}

const wasmBytes = await readFile(wasmPath);
const { instance } = await WebAssembly.instantiate(wasmBytes, {
  oblyx: {
    progress() { },
  },
});
const E = instance.exports;
const enc = new TextEncoder();
const dec = new TextDecoder();

for (const name of [
  "oblyx_hw_template",
  "oblyx_hw_extract",
  "oblyx_hw_compile",
  "oblyx_hw_preview",
  "oblyx_hw_export",
]) {
  assert.equal(typeof E[name], "function", `missing wasm export ${name}`);
}

function outBytes() {
  const p = E.oblyx_out_ptr() >>> 0;
  const n = E.oblyx_out_len() >>> 0;
  const bytes = new Uint8Array(E.memory.buffer, p, n).slice();
  E.oblyx_out_clear();
  return bytes;
}

function withInput(bytes, fn) {
  const p = E.oblyx_alloc(bytes.length) >>> 0;
  new Uint8Array(E.memory.buffer, p, bytes.length).set(bytes);
  return fn(p, bytes.length);
}

function callInput(fn, bytes, label) {
  const rc = withInput(bytes, (p, n) => fn(p, n));
  const out = outBytes();
  if (rc !== 0) throw new Error(`${label}: ${dec.decode(out)}`);
  return out;
}

function callNoInput(fn, label) {
  const rc = fn();
  const out = outBytes();
  if (rc !== 0) throw new Error(`${label}: ${dec.decode(out)}`);
  return out;
}

function callJson(fn, value, label) {
  return callInput(fn, enc.encode(JSON.stringify(value)), label);
}

function expectFailure(fn, pattern, label) {
  let message = "";
  try {
    fn();
  } catch (error) {
    message = error instanceof Error ? error.message : String(error);
  }
  assert.match(message, pattern, `${label} should fail with ${pattern}; got ${message || "success"}`);
}

// Error paths before any notebook/profile exists.
expectFailure(
  () => callInput(E.oblyx_hw_extract, enc.encode("{}"), "extract"),
  /no document/,
  "extract without open notebook",
);
expectFailure(
  () => callInput(E.oblyx_hw_compile, enc.encode("not json"), "compile"),
  /compilation failed|parse adjusted/,
  "compile invalid JSON",
);
expectFailure(
  () => callJson(E.oblyx_hw_preview, { text: "abc", params: {} }, "preview"),
  /no compiled handwriting profile/,
  "preview without profile",
);
expectFailure(
  () => callJson(E.oblyx_hw_export, { text: "abc", params: {}, format: "pdf" }, "export"),
  /no compiled handwriting profile/,
  "export without profile",
);

// Template generation: single JSON envelope with object spec + base64 PDF.
const templateBytes = callNoInput(E.oblyx_hw_template, "template");
const envelope = JSON.parse(dec.decode(templateBytes));
assert.equal(typeof envelope.spec, "object");
assert.equal(typeof envelope.pdf_base64, "string");
const pdf = Buffer.from(envelope.pdf_base64, "base64");
assert.equal(pdf.subarray(0, 5).toString("latin1"), "%PDF-");
assert.ok(pdf.length > 1000, "template PDF should not be empty");
const spec = envelope.spec;
assert.equal(spec.version, 1);
assert.equal(spec.lines.length, 36);
assert.equal(Math.max(...spec.lines.map((line) => line.page)), 4);
assert.ok(spec.lines.every((line) => line.x_height > 0 && line.ascender > 0 && line.descender > 0));
assert.ok(spec.lines.every((line) => ["sentence", "letters", "digits", "symbols"].includes(line.kind)));

// Open the synthetic filled notebook and extract through the real decoder.
const fixture = new Uint8Array(await readFile(fixturePath));
assert.equal(fixture[0], 0x50, "fixture should be a zip-based .goodnotes file");
assert.equal(fixture[1], 0x4b);
const openMeta = JSON.parse(dec.decode(callInput(E.oblyx_open, fixture, "open fixture")));
assert.equal(openMeta.pages, 4);

const extraction = JSON.parse(dec.decode(callJson(E.oblyx_hw_extract, spec, "extract")));
assert.equal(extraction.version, spec.version);
assert.equal(extraction.template_id, spec.id);
assert.equal(extraction.lines.length, spec.lines.length);
assert.ok(extraction.lines.every((line) => line.strokes.length > 0), "every fixture line should have ink");
assert.ok(extraction.lines.every((line) => line.segments.length === [...line.prompt].length));
assert.ok(extraction.lines.some((line) => line.segments.some((segment) => segment.ch === " ")));
assert.ok(extraction.lines.some((line) => line.segments.some((segment) => segment.extra_strokes.length > 0)));
assert.ok(extraction.lines.every((line) => line.words.every((word) => (
  line.prompt.slice(word.char_start, word.char_end) === word.word
))), "word char_end must be exclusive and match the prompt slice");
assert.ok(extraction.lines[0].strokes.every((stroke) => (
  Array.isArray(stroke.points) && Array.isArray(stroke.normalized)
    && Number.isFinite(stroke.width) && Number.isFinite(stroke.normalized_width)
)));
assert.ok(extraction.lines[0].strokes.some((stroke) => stroke.normalized.some((point) => point[1] < 0)),
  "ink above the baseline is negative in Rust's positive-y-down normalized coordinates");

// Pass through the same normalization layer the browser editor uses, make a
// minimal positive-y-up nudge there, and compile the resulting Rust wire JSON.
const adjusted = createAdjustedExtraction(extraction);
assert.ok(adjusted.lines[0].strokes.some((stroke) => stroke.points.some((point) => point[1] > 0)),
  "the editor model flips above-baseline ink to positive-y-up");
adjusted.lines[0] = { ...adjusted.lines[0], dy: adjusted.lines[0].dy + 0.15 };
const adjustedWire = buildAdjustedExtraction(adjusted);
assert.equal("spec" in adjustedWire, false);
assert.equal(adjustedWire.lines[0].dy, -0.15);
assert.ok(adjustedWire.lines[0].strokes.some((stroke) => stroke.normalized.some((point) => point[1] < 0)),
  "the Rust wire flips above-baseline ink back to negative y");

const profileBytes = callJson(E.oblyx_hw_compile, adjustedWire, "compile");
const profile = JSON.parse(dec.decode(profileBytes));
assert.equal(profile.version, 1);
assert.match(profile.id, /^oblyxfont-v1-/);
assert.ok(profile.glyphs.length > 20, "fixture should compile many glyphs");
assert.ok(profile.metrics.mean_x_height > 0);
assert.ok(profile.metrics.pen_width.mean > 0);

const params = toSynthParams({
  fontSize: 24,
  color: "#14181f",
  width: 1,
  jitter: 0.2,
  seed: 7,
});
assert.equal(params.font_size, 24);
assert.equal(params.width_scale, 1);
const text = "the quick brown fox jumps over the lazy dog";
const preview = JSON.parse(dec.decode(callJson(E.oblyx_hw_preview, { text, params }, "preview")));
assert.ok(preview.svg.startsWith("<svg"), "preview should be an SVG document");
assert.ok(preview.svg.includes("<path"), "preview should contain ink paths");
assert.deepEqual(preview.missing, []);

const exportChecks = {
  pdf: (bytes) => bytes[0] === 0x25 && bytes[1] === 0x50, // %P
  svg: (bytes) => dec.decode(bytes.slice(0, 32)).includes("<svg"),
  goodnotes: (bytes) => bytes[0] === 0x50 && bytes[1] === 0x4b,
  ntb: (bytes) => bytes[0] === 0x50 && bytes[1] === 0x4b,
};
for (const [format, valid] of Object.entries(exportChecks)) {
  const bytes = callJson(E.oblyx_hw_export, { text, params, format }, `export ${format}`);
  assert.ok(bytes.length > 200, `${format} export should not be empty`);
  assert.ok(valid(bytes), `${format} export has the wrong file signature`);
  console.log(`${format}: ${bytes.length} bytes`);
}

console.log(`handwriting wasm end-to-end passed (${extraction.lines.length} lines, ${profile.glyphs.length} glyphs)`);
