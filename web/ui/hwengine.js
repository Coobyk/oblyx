import {
  buildAdjustedExtraction,
  createAdjustedExtraction,
  normalizeExtraction,
  normalizeSpec,
  numberOr,
  parseJsonValue,
  toSynthParams,
} from "./hwmodel.js"

const templatePrompts = [
  ["the quick brown fox jumps", "sentence"],
  ["over the lazy dog", "sentence"],
  ["abcdefghijklmnopqrstuvwxyz", "letters"],
  ["ABCDEFGHIJKLMNOPQRSTUVWXYZ", "letters"],
  ["0123456789", "digits"],
  ["Pack my box with five dozen", "sentence"],
  ["liquor jugs; bright vixens", "symbols"],
  ["Sphinx of black quartz, judge", "symbols"],
  ["it's a semi-realistic test!", "symbols"],
]

export function createMockTemplateSpec() {
  return normalizeSpec({
    version: 1,
    id: "oblyx-handwriting-calibration-v1",
    page_width: 612,
    page_height: 792,
    lines: templatePrompts.map(([prompt, kind], index) => {
      const baseline = 690 - index * 72
      return {
        id: `l${String(index + 1).padStart(2, "0")}`,
        page: 1,
        x0: 54,
        x1: 558,
        baseline,
        x_height: 10,
        ascender: 18,
        descender: 7,
        prompt,
        kind,
      }
    }),
  })
}

function pdfEscape(text) {
  return text.replaceAll("\\", "\\\\").replaceAll("(", "\\(").replaceAll(")", "\\)")
}

// A small single-page placeholder PDF. It is intentionally simple, but valid:
// enough for the mock workflow and harmless to replace with the Rust output.
export function buildMockTemplatePdf(spec) {
  const commands = ["0.72 w", "0 0 0 rg", "BT /F1 15 Tf 54 752 Td (oblyx handwriting calibration) Tj ET"]
  for (const line of spec.lines) {
    const prompt = pdfEscape(line.prompt)
    const xHeightY = line.baseline + line.x_height
    const ascenderY = line.baseline + line.ascender
    const descenderY = line.baseline - line.descender
    commands.push(
      "0.82 0.84 0.88 RG",
      `1 w ${line.x0} ${ascenderY} m ${line.x1} ${ascenderY} l S`,
      "0.55 0.58 0.64 RG",
      `0.7 w ${line.x0} ${xHeightY} m ${line.x1} ${xHeightY} l S`,
      "0.25 0.28 0.34 RG",
      `1.2 w ${line.x0} ${line.baseline} m ${line.x1} ${line.baseline} l S`,
      "0.82 0.84 0.88 RG",
      `0.7 w ${line.x0} ${descenderY} m ${line.x1} ${descenderY} l S`,
      "0.45 0.47 0.52 rg",
      `BT /F1 8 Tf ${line.x0} ${line.baseline - 20} Td (${prompt}) Tj ET`,
    )
  }
  commands.push(
    "0.45 0.47 0.52 rg",
    "BT /F1 8 Tf 54 42 Td (Write the prompt text in cursive on each baseline, then export the notebook.) Tj ET",
  )
  const stream = commands.join("\n")
  const objects = [
    "<< /Type /Catalog /Pages 2 0 R >>",
    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 ${spec.page_width} ${spec.page_height}] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>`,
    `<< /Length ${stream.length} >>\nstream\n${stream}\nendstream`,
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
  ]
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

function charWidth(ch, seed) {
  if (ch === " ") return 11
  if (/[iltfj.,;:'!|]/.test(ch)) return 8 + noise(seed, 1) * 3
  if (/[mwMW]/.test(ch)) return 19 + noise(seed, 2) * 3
  if (/[A-Z]/.test(ch)) return 15 + noise(seed, 3) * 4
  if (/[0-9]/.test(ch)) return 14 + noise(seed, 4) * 3
  return 12 + noise(seed, 5) * 5
}

function glyphHeight(ch) {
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
    if (ch === "i") strokes.push({ points: [[cx, 12.7], [cx + 0.4, 13.2]], width: 1.4 })
    else strokes.push({ points: [[x0 + 1, 8.5], [x1 - 1, 8.9]], width: 1.15 })
  }
  if (ch === "?" || ch === "!") {
    const cx = x0 + width * 0.45
    strokes.push({ points: [[cx, 0.2], [cx + 0.35, 0.65]], width: 1.4 })
  }
  return strokes
}

function wordsForPrompt(prompt) {
  const words = []
  let start = -1
  for (let i = 0; i <= prompt.length; i++) {
    const end = i === prompt.length || prompt[i] === " "
    if (!end && start < 0) start = i
    if (end && start >= 0) {
      words.push({ word: prompt.slice(start, i), char_start: start, char_end: i })
      start = -1
    }
  }
  return words
}

function makeMockLine(specLine, lineIndex) {
  const prompt = specLine.prompt
  const seed = hashText(`${specLine.id}:${prompt}`)
  const widths = [...prompt].map((ch, index) => charWidth(ch, seed + index * 31))
  const idealEdges = [0]
  for (const width of widths) idealEdges.push(idealEdges[idealEdges.length - 1] + width)
  const edges = [...idealEdges]
  for (let i = 1; i < edges.length - 1; i++) {
    const jitter = (noise(seed, i + 100) - 0.5) * 3.2
    const low = edges[i - 1] + 3
    const high = idealEdges[i + 1] - 3
    edges[i] = Math.min(high, Math.max(low, idealEdges[i] + jitter))
  }

  const strokes = []
  const segments = []
  let strokeCount = 0
  for (let i = 0; i < prompt.length; i++) {
    const ch = prompt[i]
    const idealX0 = idealEdges[i]
    const idealX1 = idealEdges[i + 1]
    if (ch !== " ") {
      const pieces = bodyStroke(ch, idealX0, idealX1, seed + i * 97)
      for (const piece of pieces) {
        strokes.push({
          points: piece.points.map(([x, y]) => [
            round2(x + (noise(seed + lineIndex, strokeCount + 200) - 0.5) * 0.35),
            round2(y + (noise(seed + lineIndex, strokeCount + 300) - 0.5) * 0.45),
          ]),
          width: piece.width,
        })
        strokeCount++
      }
      const next = prompt[i + 1]
      if (next && next !== " ") {
        strokes.push({
          points: [
            [round2(idealX1 - 1.5), round2(0.8 + noise(seed, i + 400))],
            [round2((idealX1 + idealEdges[i + 2]) / 2), round2(-0.9 - noise(seed, i + 401))],
            [round2(idealEdges[i + 2] + 1.3), round2(0.6 + noise(seed, i + 402))],
          ],
          width: 1.05,
        })
        strokeCount++
      }
    }
    segments.push({
      ch,
      char_index: i,
      x0: round2(edges[i]),
      x1: round2(edges[i + 1]),
      extra_strokes: [],
    })
  }

  return {
    lineId: specLine.id,
    page: specLine.page,
    strokes,
    segments,
    words: wordsForPrompt(prompt),
    warnings: lineIndex === 6 ? ["Mock warning: low confidence around punctuation."] : [],
  }
}

export function createMockExtraction(spec = createMockTemplateSpec()) {
  return normalizeExtraction({
    spec,
    lines: spec.lines.map((line, index) => makeMockLine(line, index)),
  })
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
  const strokes = []
  for (const stroke of line.strokes) {
    const corrected = stroke.points.map(([x, y]) => [x + numberOr(line.dx), y + numberOr(line.dy)])
    const overlaps = corrected.some(([x]) => x >= segment.x0 - 1.2 && x <= segment.x1 + 1.2)
    if (!overlaps) continue
    const points = corrected.map(([x, y]) => [round2(x - segment.x0), round2(y)])
    if (points.length === 1) points.push([points[0][0] + 0.2, points[0][1] + 0.2])
    if (points.length > 1) strokes.push({ points, width: stroke.width })
  }
  if (!strokes.length) return null
  return { width: Math.max(1, segment.x1 - segment.x0), strokes }
}

function glyphMap(adjusted) {
  const map = new Map()
  for (const line of adjusted.lines) {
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

export class MockHwEngine {
  constructor() {
    this.kind = "mock"
    this.supportsSample = true
    this.supportsExport = false
    this.template = null
    this.adjusted = null
  }

  async getTemplate() {
    if (!this.template) {
      const spec = createMockTemplateSpec()
      this.template = { pdfBuffer: buildMockTemplatePdf(spec), spec }
    }
    return this.template
  }

  async extract(file, specOverride) {
    await new Promise((resolve) => setTimeout(resolve, 180))
    const { spec } = await this.getTemplate()
    return createMockExtraction(specOverride ?? spec)
  }

  async compile(adjustedJson) {
    const wire = buildAdjustedExtraction(parseJsonValue(adjustedJson, "adjusted extraction"))
    this.adjusted = normalizeExtraction(wire)
    return jsonBytes({
      format: "oblyxfont",
      version: 1,
      mock: true,
      created_by: "oblyx mock engine",
      adjusted: wire,
    })
  }

  async preview(text, paramsJson) {
    const params = parseJsonValue(paramsJson, "preview params") ?? {}
    const adjusted = this.adjusted ?? createAdjustedExtraction(await this.extract())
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

  async getTemplate() {
    const message = await this.request("hw_template", "hw_template_ready")
    return {
      pdfBuffer: bytesOf(message.pdfBuffer),
      spec: normalizeSpec(parseJsonValue(message.specJson, "template spec")),
    }
  }

  async extract(file, spec) {
    if (!file) throw new Error("Choose a filled .ntb or .goodnotes notebook first.")
    const bytes = await file.arrayBuffer()
    await this.request("open", "opened", { buffer: bytes }, [bytes])
    const message = await this.request("hw_extract", "hw_extracted", { specJson: JSON.stringify(spec) })
    return normalizeExtraction(parseJsonValue(message.resultJson, "extraction result"))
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
