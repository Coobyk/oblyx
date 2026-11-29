import { fontAssetsForLanguages, languageEntry, normalizeLanguageList } from "./hwlanguages.js"
import {
  buildAdjustedExtraction,
  buildWireLine,
  createAdjustedExtraction,
  normalizeExtraction,
  normalizeSpec,
  normalizeTemplateOptions,
  numberOr,
  parseJsonValue,
  proposeSegmentsForTranscript,
  toSynthParams,
  wordSpansFor,
} from "./hwmodel.js"

function corpusParagraphs(languages, pages) {
  const selected = normalizeLanguageList(languages)
  const paragraphs = []
  for (let index = 0; index < pages; index++) {
    const code = selected[index % selected.length]
    const entry = languageEntry(code) ?? languageEntry("en")
    const samples = entry.mockParagraphs.length ? entry.mockParagraphs : languageEntry("en").mockParagraphs
    paragraphs.push(samples[Math.floor(index / selected.length) % samples.length])
  }
  return paragraphs
}

function noise(seed, index) {
  const x = Math.sin(seed * 12.9898 + index * 78.233) * 43758.5453
  return x - Math.floor(x)
}

function hashText(text) {
  let hash = 2166136261
  for (let i = 0; i < text.length; i++) hash = Math.imul(hash ^ text.charCodeAt(i), 16777619)
  return hash >>> 0
}

function round2(value) {
  return Math.round(value * 100) / 100
}

function shuffleCopy(values) {
  const copy = [...values]
  for (let i = copy.length - 1; i > 0; i--) {
    const j = Math.floor(Math.random() * (i + 1))
    ;[copy[i], copy[j]] = [copy[j], copy[i]]
  }
  return copy
}

function chunkLongParagraph(text, maxLength = 270) {
  return wrapText(text, maxLength)
}

function customParagraphs(text) {
  const blankSplit = String(text ?? "").split(/\n\s*\n/).map((part) => part.trim()).filter(Boolean)
  const parts = blankSplit.length ? blankSplit : [String(text ?? "").trim()].filter(Boolean)
  return parts.flatMap((part) => part.length > 320 ? chunkLongParagraph(part) : [part]).slice(0, 8)
}

export function createMockTemplateSpec(rawOptions = {}) {
  const options = normalizeTemplateOptions(rawOptions)
  const custom = options.text_source === "custom" ? customParagraphs(options.custom_text) : []
  const texts = custom.length ? custom : corpusParagraphs(options.languages, options.pages)
  const marginX = 54
  const width = 612 - marginX * 2
  const blocks = texts.map((text, index) => {
    const printedLines = wrapText(text, 88).slice(0, 5)
    return {
      id: `p${index + 1}-block`,
      page: index + 1,
      text,
      corpus_index: index,
      x: marginX,
      y: 52,
      width,
      height: printedLines.length * 11 + 5,
      printed_lines: printedLines,
    }
  })
  return normalizeSpec({
    version: 2,
    id: "natural-capture-v2",
    page_width: 612,
    page_height: 792,
    options,
    blocks,
    instruction: "Copy each paragraph naturally below it, in your normal handwriting — don't try to be neat.",
  })
}

function pdfEscape(text) {
  return String(text)
    .replace(/[^\x20-\x7E]/g, "?")
    .replaceAll("\\", "\\\\")
    .replaceAll("(", "\\(")
    .replaceAll(")", "\\)")
}

function wrapText(text, maxChars) {
  const words = String(text ?? "").split(/\s+/).filter(Boolean)
  const lines = []
  let current = ""
  const lengthOf = (value) => [...value].length
  const pushCurrent = () => {
    if (current) lines.push(current)
    current = ""
  }
  for (const word of words) {
    const chars = [...word]
    if (chars.length > maxChars) {
      pushCurrent()
      for (let start = 0; start < chars.length; start += maxChars) {
        lines.push(chars.slice(start, start + maxChars).join(""))
      }
      continue
    }
    if (current && lengthOf(current) + chars.length + 1 > maxChars) {
      pushCurrent()
      current = word
    } else {
      current = current ? `${current} ${word}` : word
    }
  }
  pushCurrent()
  return lines
}

function templatePageCommands(spec, paragraph) {
  const width = spec.page_width
  const height = spec.page_height
  const py = (yDown) => round2(height - yDown)
  const commands = [
    "0 0 0 rg",
    `BT /F1 15 Tf 48 ${py(34)} Td (oblyx natural handwriting copy sheet) Tj ET`,
    "0.42 0.45 0.52 rg",
    `BT /F1 8 Tf 48 ${py(49)} Td (Copy this paragraph below in your normal handwriting. Do not try to be neat.) Tj ET`,
  ]

  const printed = paragraph.printed_lines.length ? paragraph.printed_lines : wrapText(paragraph.text, 88).slice(0, 5)
  printed.forEach((line, index) => {
    commands.push(`BT /F1 8.5 Tf ${paragraph.x} ${py(paragraph.y + 12 + index * 11)} Td (${pdfEscape(line)}) Tj ET`)
  })

  const spacing = spec.paper.spacing_pt
  const top = spec.paper.margin_top
  const bottom = height - spec.paper.margin_bottom
  commands.push("0.76 0.81 0.88 RG", "0.65 w")
  for (let y = top; y <= bottom; y += spacing) {
    commands.push(`40 ${py(y)} m ${width - 40} ${py(y)} l S`)
  }
  if (spec.paper.style === "grid") {
    for (let x = 40; x <= width - 40; x += spacing) {
      commands.push(`${x} ${py(top)} m ${x} ${py(bottom)} l S`)
    }
  }
  commands.push(
    "0.45 0.47 0.52 rg",
    `BT /F1 8 Tf 48 ${py(height - 28)} Td (Write naturally anywhere below the paragraph, then export this notebook.) Tj ET`,
  )
  return commands.join("\n")
}

// A small multi-page placeholder PDF. It is intentionally simple, but valid:
// enough for the mock workflow and harmless to replace with the Rust output.
export function buildMockTemplatePdf(specInput) {
  const spec = normalizeSpec(specInput)
  const pages = spec.blocks
  const fontObject = 3 + pages.length * 2
  const objects = [
    "<< /Type /Catalog /Pages 2 0 R >>",
    `<< /Type /Pages /Kids [${pages.map((_, index) => `${3 + index * 2} 0 R`).join(" ")}] /Count ${pages.length} >>`,
  ]
  pages.forEach((paragraph, index) => {
    const pageObject = 3 + index * 2
    const contentObject = pageObject + 1
    const stream = templatePageCommands(spec, paragraph)
    objects.push(
      `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 ${spec.page_width} ${spec.page_height}] /Resources << /Font << /F1 ${fontObject} 0 R >> >> /Contents ${contentObject} 0 R >>`,
      `<< /Length ${stream.length} >>\nstream\n${stream}\nendstream`,
    )
  })
  objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")

  let pdf = "%PDF-1.4\n"
  const offsets = [0]
  objects.forEach((object, index) => {
    offsets.push(pdf.length)
    pdf += `${index + 1} 0 obj\n${object}\nendobj\n`
  })
  const xref = pdf.length
  pdf += `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`
  for (const offset of offsets.slice(1)) pdf += `${String(offset).padStart(10, "0")} 00000 n \n`
  pdf += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`
  return new TextEncoder().encode(pdf).buffer
}

function charWidth(ch, seed) {
  if (/\s/u.test(ch)) return 11
  if (/[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}\uFF00-\uFFEF]/u.test(ch)) return 19 + noise(seed, 1) * 4
  if (/[iltfj.,;:'!|]/.test(ch)) return 8 + noise(seed, 1) * 3
  if (/[mwMW]/.test(ch)) return 19 + noise(seed, 2) * 3
  if (/[A-Z]/.test(ch)) return 15 + noise(seed, 3) * 4
  if (/[0-9]/.test(ch)) return 14 + noise(seed, 4) * 3
  return 12 + noise(seed, 5) * 5
}

function glyphHeight(ch) {
  if (/[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}\uFF00-\uFFEF]/u.test(ch)) return 16
  if (/[A-Z0-9]/.test(ch)) return 16
  if (/[bdfhklt]/.test(ch)) return 16
  if (/[?'"]/.test(ch)) return 14
  if (/[.,;:!]/.test(ch)) return 7
  if (ch === "-") return 3
  return 9.5
}

function bodyStroke(ch, x0, x1, seed) {
  const width = x1 - x0
  const height = glyphHeight(ch)
  const samples = Math.max(6, Math.round(width * 0.8))
  const phase = noise(seed, 8) * Math.PI * 2
  const wobble = 0.5 + noise(seed, 9) * 0.8
  const points = []

  if (ch === ".") {
    return [{ points: [[x0 + width * 0.45, 0.4], [x0 + width * 0.55, 0.8], [x0 + width * 0.45, 1.1]], width: 1.5 }]
  }
  if (ch === "-") {
    return [{ points: [[x0 + 1.5, 4.5], [x1 - 1.5, 4.7]], width: 1.25 }]
  }
  if (ch === "'" || ch === "\"") {
    return [{ points: [[x0 + width * 0.45, 14], [x0 + width * 0.55, 9.5]], width: 1.3 }]
  }

  const descender = /[gjpqy]/.test(ch)
  for (let i = 0; i <= samples; i++) {
    const t = i / samples
    const x = x0 + 1.3 + t * Math.max(1, width - 2.6) + (noise(seed, i + 20) - 0.5) * 0.8
    let y = Math.sin(Math.PI * t) * height
    y += Math.sin(t * Math.PI * 2.4 + phase) * wobble
    if (descender) y -= Math.sin(Math.PI * t) * Math.sin(Math.PI * t * 1.7) * 13
    if (/[,;]/.test(ch)) y -= t * t * 5
    if (ch === "?" || ch === "!") y = (1 - t) * height + Math.sin(t * Math.PI * 3 + phase) * 0.8
    points.push([round2(x), round2(y)])
  }
  const strokes = [{ points, width: round2(1.1 + noise(seed, 10) * 0.55) }]
  if (/[it]/.test(ch)) {
    const cx = x0 + width * (0.42 + noise(seed, 11) * 0.2)
    if (ch === "i") {
      // Real delayed dots drift sideways; avoid placing every mock dot exactly
      // over its stem so boundary adjustment remains meaningful.
      const dotOffset = (noise(seed, 12) - 0.5) * 3.2
      strokes.push({ points: [[cx + dotOffset, 12.7], [cx + dotOffset + 0.4, 13.2]], width: 1.4 })
    } else {
      strokes.push({ points: [[x0 + 1, 8.5], [x1 - 1, 8.9]], width: 1.15 })
    }
  }
  if (ch === "?" || ch === "!") {
    const cx = x0 + width * 0.45
    strokes.push({ points: [[cx, 0.2], [cx + 0.35, 0.65]], width: 1.4 })
  }
  return strokes
}

function inkStrokesForText(text, seed) {
  const strokes = []
  let cursor = 0
  const chars = [...text]
  for (let i = 0; i < chars.length; i++) {
    const ch = chars[i]
    const width = charWidth(ch, seed + i * 31)
    const x0 = cursor
    const x1 = cursor + width
    if (ch !== " ") {
      const pieces = bodyStroke(ch, x0, x1, seed + i * 97)
      strokes.push(...pieces)
      const next = chars[i + 1]
      if (next && next !== " ") {
        const nextWidth = charWidth(next, seed + (i + 1) * 31)
        strokes.push({
          points: [
            [round2(x1 - 1.5), round2(0.8 + noise(seed, i + 400))],
            [round2(x1 + nextWidth / 2), round2(-0.9 - noise(seed, i + 401))],
            [round2(x1 + nextWidth + 1.3), round2(0.6 + noise(seed, i + 402))],
          ],
          width: 1.05,
        })
      }
    }
    cursor = x1
  }
  return { strokes, width: cursor }
}

function wireInkLine({ lineId, page, text, transcript, x0, baseline, slope, xHeight, seed, canonicalStrokes, warnings = [] }) {
  const generated = canonicalStrokes ? { strokes: canonicalStrokes } : inkStrokesForText(text, seed)
  const strokes = generated.strokes.map((piece, strokeIndex) => {
    const jittered = piece.points.map(([x, y]) => [
      x + (noise(seed + strokeIndex, 200) - 0.5) * 0.35,
      y + (noise(seed + strokeIndex, 300) - 0.5) * 0.45,
    ])
    return {
      points: jittered.map(([x, y]) => [
        round2(x0 + x),
        round2(baseline - y + slope * x),
      ]),
      normalized: jittered.map(([x, y]) => [round2(x), round2(-y)]),
      width: round2(piece.width),
      normalized_width: round2(piece.width),
    }
  })

  let minX = x0
  let maxX = x0 + 120
  let minY = baseline - xHeight * 2
  let maxY = baseline + xHeight
  for (const stroke of strokes) {
    for (const [x, y] of stroke.points) {
      minX = Math.min(minX, x)
      maxX = Math.max(maxX, x)
      minY = Math.min(minY, y)
      maxY = Math.max(maxY, y)
    }
  }

  return {
    lineId,
    page,
    bbox: {
      x0: round2(minX - 4),
      y0: round2(minY - 4),
      x1: round2(maxX + 4),
      y1: round2(maxY + 4),
    },
    baseline: round2(baseline),
    x_height: round2(xHeight),
    slope: round2(slope),
    strokes,
    transcript,
    segments: null,
    warnings,
  }
}

function splitWritingLines(text, maxChars = 36) {
  return wrapText(text, maxChars)
}

function mockTemplateLines(spec) {
  const lines = []
  for (const paragraph of spec.blocks) {
    const chunks = splitWritingLines(paragraph.text, 35)
    const copyTop = paragraph.y + paragraph.height + 34
    const copyBottom = spec.page_height - spec.paper.margin_bottom - 10
    const usable = Math.max(3, Math.floor((copyBottom - copyTop - 24) / 39))
    chunks.slice(0, usable).forEach((chunk, index) => {
      const seed = hashText(`${paragraph.id}:${index}:${chunk}`)
      const baseline = copyTop + 25 + index * 39 + (noise(seed, 21) - 0.5) * 4
      lines.push(wireInkLine({
        lineId: `p${paragraph.page}-l${String(index + 1).padStart(2, "0")}`,
        page: paragraph.page,
        text: chunk,
        transcript: chunk,
        x0: 43 + noise(seed, 22) * 15,
        baseline,
        slope: (noise(seed, 23) - 0.5) * 0.026,
        xHeight: 8.4 + noise(seed, 24) * 1.6,
        seed,
        warnings: index === 2 && paragraph.page === 1 ? ["Mock warning: positional transcript prefill is approximate."] : [],
      }))
    })
  }
  return lines
}

function doodleCanonicalStrokes() {
  return [
    { points: [[4, 2], [34, 4], [36, -20], [8, -23], [4, 2]], width: 1.25 },
    { points: [[44, -2], [78, -18], [91, 3], [65, 8], [44, -2]], width: 1.15 },
    { points: [[96, -4], [124, -4], [116, 4], [124, -4], [116, -12]], width: 1.2 },
    { points: [[15, -32], [18, -28], [24, -35], [31, -27]], width: 1.1 },
  ]
}

function mockFreeformLines() {
  const pages = [
    [
      "Ideas for Saturday market",
      "lemons rye bread plum jam",
      "ask Nina about the small labels",
      "prices 3 5 8 cash or card",
      "remember the blue cloth",
    ],
    [
      "lecture notes",
      "quartz crystals split light oddly",
      "compare mass velocity and drag",
      "question why the graph jumps",
      "read pages 41 to 46 tonight",
    ],
  ]
  const lines = []
  pages.forEach((texts, pageIndex) => {
    texts.forEach((text, index) => {
      const seed = hashText(`freeform:${pageIndex + 1}:${index}:${text}`)
      lines.push(wireInkLine({
        lineId: `p${pageIndex + 1}-l${String(index + 1).padStart(2, "0")}`,
        page: pageIndex + 1,
        text,
        transcript: "",
        x0: 42 + noise(seed, 30) * 24,
        baseline: 92 + index * 61 + (noise(seed, 31) - 0.5) * 7,
        slope: (noise(seed, 32) - 0.5) * 0.04,
        xHeight: 7.8 + noise(seed, 33) * 2.2,
        seed,
      }))
    })
  })
  const seed = hashText("freeform:doodle")
  lines.splice(4, 0, wireInkLine({
    lineId: "p1-l03a",
    page: 1,
    text: "",
    transcript: "",
    x0: 320,
    baseline: 294,
    slope: -0.01,
    xHeight: 8.5,
    seed,
    canonicalStrokes: doodleCanonicalStrokes(),
    warnings: ["Mock warning: this looks like a diagram rather than text; consider skipping it."],
  }))
  return lines.sort((a, b) => a.page - b.page || a.baseline - b.baseline)
}

export function createMockExtraction(spec = null) {
  const templateSpec = spec ? normalizeSpec(spec) : null
  return normalizeExtraction({
    version: 2,
    template_id: templateSpec?.id ?? "",
    page_width: templateSpec?.page_width ?? 612,
    page_height: templateSpec?.page_height ?? 792,
    warnings: [],
    lines: templateSpec ? mockTemplateLines(templateSpec) : mockFreeformLines(),
  }, { spec: templateSpec })
}

export function createMockFreeformExtraction() {
  return createMockExtraction(null)
}

function bytesOf(value) {
  if (value instanceof ArrayBuffer) return value
  if (ArrayBuffer.isView(value)) {
    if (value.byteOffset === 0 && value.byteLength === value.buffer.byteLength) return value.buffer
    return value.slice().buffer
  }
  return new ArrayBuffer(0)
}

function jsonBytes(value) {
  return new TextEncoder().encode(JSON.stringify(value)).buffer
}

function xmlEscape(value) {
  return String(value).replaceAll("&", "&amp;").replaceAll("\"", "&quot;").replaceAll("<", "&lt;").replaceAll(">", "&gt;")
}

function extractGlyph(line, segment) {
  if (!Array.isArray(line.segments)) return null
  const scale = 9.5 / Math.max(2, numberOr(line.x_height, 9.5))
  const x0 = segment.x0 * scale
  const x1 = segment.x1 * scale
  const strokes = []
  for (const stroke of line.strokes) {
    const corrected = stroke.points.map(([x, y]) => [(x + numberOr(line.dx)) * scale, (y + numberOr(line.dy)) * scale])
    const overlaps = corrected.some(([x]) => x >= x0 - 1.2 && x <= x1 + 1.2)
    if (!overlaps) continue
    const points = corrected.map(([x, y]) => [round2(x - x0), round2(y)])
    if (points.length === 1) points.push([points[0][0] + 0.2, points[0][1] + 0.2])
    if (points.length > 1) strokes.push({ points, width: stroke.width * scale })
  }
  if (!strokes.length) return null
  return { width: Math.max(1, x1 - x0), strokes }
}

function glyphMap(adjusted) {
  const map = new Map()
  for (const line of adjusted.lines) {
    if (line.skipped || !Array.isArray(line.segments)) continue
    for (const segment of line.segments) {
      if (segment.excluded || !segment.ch || segment.ch === " " || map.has(segment.ch)) continue
      const glyph = extractGlyph(line, segment)
      if (glyph) map.set(segment.ch, glyph)
    }
  }
  return map
}

function pathData(points, x0, baseline, scale) {
  return points.map(([x, y], index) => {
    const command = index === 0 ? "M" : "L"
    return `${command}${round2(x0 + x * scale)} ${round2(baseline - y * scale)}`
  }).join(" ")
}

function mockPreviewSvg(adjusted, text, params) {
  const glyphs = glyphMap(adjusted)
  const fontSize = Math.max(8, Math.min(96, numberOr(params.fontSize, 30)))
  const inkWidth = Math.max(0.2, Math.min(4, numberOr(params.width, 1)))
  const color = xmlEscape(params.color || "#20242c")
  const scale = fontSize / 12
  const pageWidth = 780
  const margin = 24
  const lineHeight = fontSize * 1.9
  const missing = new Set()
  const paths = []
  let x = margin
  let row = 0
  let maxRow = 0

  const newline = () => {
    row++
    maxRow = Math.max(maxRow, row)
    x = margin
  }

  for (const ch of text) {
    if (ch === "\n") {
      newline()
      continue
    }
    if (ch === "\r") continue
    if (ch === " ") {
      x += fontSize * 0.55
      if (x > pageWidth - margin) newline()
      continue
    }
    const glyph = glyphs.get(ch)
    if (!glyph) {
      missing.add(ch)
      x += fontSize * 0.45
      continue
    }
    const advance = glyph.width * scale + fontSize * 0.07
    if (x + advance > pageWidth - margin) newline()
    const baseline = margin + fontSize * 1.22 + row * lineHeight
    for (const stroke of glyph.strokes) {
      paths.push(`<path d="${pathData(stroke.points, x, baseline, scale)}" fill="none" stroke="${color}" stroke-width="${round2(stroke.width * scale * inkWidth)}" stroke-linecap="round" stroke-linejoin="round"/>`)
    }
    x += advance
  }

  const height = Math.max(96, margin * 2 + fontSize * 1.4 + maxRow * lineHeight)
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="${pageWidth}" height="${round2(height)}" viewBox="0 0 ${pageWidth} ${round2(height)}"><rect width="100%" height="100%" fill="#fffdf8"/>${paths.join("")}</svg>`
  return { svg, missing: [...missing].sort() }
}

function normalizeSingleLine(value) {
  const parsed = parseJsonValue(value, "line JSON") ?? {}
  return normalizeExtraction({ version: 2, lines: [parsed] }).lines[0]
}

export class MockHwEngine {
  constructor() {
    this.kind = "mock"
    this.supportsSample = true
    this.supportsExport = false
    this.template = null
    this.templateKey = ""
    this.adjusted = null
  }

  async getTemplate(options = {}) {
    const normalizedOptions = normalizeTemplateOptions(options)
    const key = JSON.stringify(normalizedOptions)
    if (!this.template || this.templateKey !== key) {
      const spec = createMockTemplateSpec(normalizedOptions)
      this.template = { pdfBuffer: buildMockTemplatePdf(spec), spec }
      this.templateKey = key
    }
    return this.template
  }

  async extract(file, specOverride) {
    await new Promise((resolve) => setTimeout(resolve, 180))
    if (specOverride === undefined) {
      const { spec } = await this.getTemplate()
      return createMockExtraction(spec)
    }
    return createMockExtraction(specOverride ? normalizeSpec(specOverride) : null)
  }

  async segmentLine(lineJson) {
    await new Promise((resolve) => setTimeout(resolve, 90))
    const line = normalizeSingleLine(lineJson)
    const transcript = line.transcript.trim()
    if (!transcript) throw new Error("Type the line transcript before proposing splits.")
    const segmented = {
      ...line,
      transcript,
      segments: proposeSegmentsForTranscript(line, transcript),
      words: wordSpansFor(transcript),
    }
    return normalizeSingleLine(buildWireLine(segmented))
  }

  async compile(adjustedJson) {
    const wire = buildAdjustedExtraction(parseJsonValue(adjustedJson, "adjusted extraction"))
    this.adjusted = normalizeExtraction(wire)
    return jsonBytes({
      format: "oblyxfont",
      version: 2,
      mock: true,
      created_by: "oblyx mock engine",
      adjusted: wire,
    })
  }

  async preview(text, paramsJson) {
    const params = parseJsonValue(paramsJson, "preview params") ?? {}
    let adjusted = this.adjusted
    if (!adjusted) {
      const extraction = createAdjustedExtraction(await this.extract(null, null))
      extraction.lines = extraction.lines.map((line) => line.transcript ? line : {
        ...line,
        transcript: "the quick brown fox jumps over the lazy dog",
        segments: null,
      })
      extraction.lines = extraction.lines.map((line) => ({
        ...line,
        segments: proposeSegmentsForTranscript(line, line.transcript),
      }))
      adjusted = extraction
    }
    return mockPreviewSvg(adjusted, String(text ?? ""), params)
  }

  async export() {
    throw new Error("Test export is only available with the wasm engine.")
  }
}

// Drop-in worker implementation for the integration pass. It intentionally
// mirrors the app's existing one-request-at-a-time worker protocol.
export class WasmHwEngine {
  constructor() {
    this.kind = "wasm"
    this.supportsSample = false
    this.supportsExport = true
    this.worker = null
    this.waiter = null
    this.readyPromise = null
    this.queue = Promise.resolve()
  }

  ensureWorker() {
    if (this.readyPromise) return this.readyPromise
    this.worker = new Worker("/worker.js")
    this.readyPromise = new Promise((resolve, reject) => {
      let ready = false
      this.worker.onmessage = (event) => {
        const message = event.data
        if (!ready && message.type === "ready") {
          ready = true
          resolve()
          return
        }
        if (!ready && message.type === "error") {
          reject(new Error(message.message || "handwriting worker failed to start"))
          return
        }
        if (message.type === "progress" || !this.waiter) return
        if (message.type === "error") {
          const waiter = this.waiter
          this.waiter = null
          waiter.reject(new Error(message.message || "handwriting worker failed"))
        } else if (message.type === this.waiter.responseType) {
          const waiter = this.waiter
          this.waiter = null
          waiter.resolve(message)
        }
      }
      this.worker.onerror = (event) => {
        const error = new Error(event.message || "handwriting worker crashed")
        if (!ready) reject(error)
        if (this.waiter) {
          const waiter = this.waiter
          this.waiter = null
          waiter.reject(error)
        }
      }
    })
    return this.readyPromise
  }

  request(type, responseType, message = {}, transfer = []) {
    const run = async () => {
      await this.ensureWorker()
      const response = new Promise((resolve, reject) => {
        this.waiter = { responseType, resolve, reject }
      })
      this.worker.postMessage({ type, ...message }, transfer)
      return response
    }
    const result = this.queue.then(run)
    this.queue = result.catch(() => { })
    return result
  }

  async getTemplate(options = {}) {
    const normalized = normalizeTemplateOptions(options)
    const optionsJson = JSON.stringify(normalized)
    const fonts = fontAssetsForLanguages(normalized.languages)
    // Worker protocol addition: hw_fonts_ensure carries the selected languages
    // plus concrete same-directory font assets and receives hw_fonts_ready.
    // hw_template also carries `fonts` so the worker can enforce the ordering
    // even when a future caller invokes template generation directly.
    await this.request("hw_fonts_ensure", "hw_fonts_ready", {
      languages: normalized.languages,
      fonts,
    })
    const message = await this.request("hw_template", "hw_template_ready", { optionsJson, fonts })
    return {
      pdfBuffer: bytesOf(message.pdfBuffer),
      spec: normalizeSpec(parseJsonValue(message.specJson, "template spec")),
    }
  }

  async extract(file, spec) {
    if (!file) throw new Error("Choose a .ntb or .goodnotes notebook first.")
    const bytes = await file.arrayBuffer()
    await this.request("open", "opened", { buffer: bytes }, [bytes])
    const message = await this.request("hw_extract", "hw_extracted", {
      specJson: spec ? JSON.stringify(spec) : null,
    })
    return normalizeExtraction(parseJsonValue(message.resultJson, "extraction result"), { spec })
  }

  async segmentLine(line) {
    const parsed = parseJsonValue(line, "line JSON") ?? {}
    const wireLine = Array.isArray(parsed?.strokes?.[0]?.normalized) ? parsed : buildWireLine(parsed)
    const message = await this.request("hw_segment", "hw_segmented", { lineJson: JSON.stringify(wireLine) })
    return normalizeSingleLine(parseJsonValue(message.lineJson, "segmented line"))
  }

  async compile(adjustedJson) {
    const adjusted = parseJsonValue(adjustedJson, "adjusted extraction")
    const message = await this.request("hw_compile", "hw_compiled", { adjustedJson: JSON.stringify(adjusted) })
    return bytesOf(message.profileBuffer)
  }

  async preview(text, paramsJson) {
    const params = parseJsonValue(paramsJson, "preview params") ?? {}
    const message = await this.request("hw_preview", "hw_previewed", {
      text: String(text ?? ""),
      paramsJson: JSON.stringify(toSynthParams(params)),
    })
    return { svg: String(message.svg ?? ""), missing: Array.isArray(message.missing) ? message.missing : [] }
  }

  async export(text, paramsJson, format) {
    const params = parseJsonValue(paramsJson, "export params") ?? {}
    const message = await this.request("hw_export", "done", {
      text: String(text ?? ""),
      paramsJson: JSON.stringify(toSynthParams(params)),
      format,
    })
    return bytesOf(message.buffer)
  }
}

export function createHwEngine(search = globalThis.location?.search ?? "") {
  const engine = new URLSearchParams(search).get("engine")
  return engine === "wasm" ? new WasmHwEngine() : new MockHwEngine()
}
