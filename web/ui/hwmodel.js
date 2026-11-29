// Pure data and geometry helpers for the handwriting editor. The Rust wire
// schema is authoritative: normalized wire coordinates are line-local with
// positive y downward. The editor's canonical in-memory model keeps positive
// y upward (its original drawing convention); this file is the only sign and
// schema conversion boundary.

export function numberOr(value, fallback = 0) {
  const n = Number(value)
  return Number.isFinite(n) ? n : fallback
}

function integerOr(value, fallback = 0) {
  const n = Number(value)
  return Number.isFinite(n) ? Math.trunc(n) : fallback
}

function stringOr(value, fallback = "") {
  return typeof value === "string" ? value : fallback
}

function positiveOr(value, fallback) {
  const n = numberOr(value, fallback)
  return n > 0 ? n : fallback
}

function copyPoint(point) {
  if (!Array.isArray(point)) return [0, 0]
  return [numberOr(point[0]), numberOr(point[1])]
}

function copyPoints(points) {
  return (Array.isArray(points) ? points : []).map(copyPoint)
}

export function parseJsonValue(value, label = "JSON") {
  if (typeof value !== "string") return value
  try {
    return JSON.parse(value)
  } catch (error) {
    throw new Error(`Invalid ${label}: ${error instanceof Error ? error.message : String(error)}`)
  }
}

// Template metrics are distances, not absolute page positions: x_height,
// ascender, and descender are positive measurements away from the baseline.
// Template pages are 1-based, matching the Rust TemplateSpec.
export function normalizeSpec(raw) {
  const source = parseJsonValue(raw, "template spec") ?? {}
  const lines = Array.isArray(source.lines) ? source.lines : []
  if (!lines.length) throw new Error("Template spec has no lines.")
  return {
    ...source,
    version: integerOr(source.version, 1),
    id: stringOr(source.id, "calibration-v1"),
    page_width: numberOr(source.page_width, 612),
    page_height: numberOr(source.page_height, 792),
    lines: lines.map((line, index) => ({
      ...line,
      id: stringOr(line?.id, `l${String(index + 1).padStart(2, "0")}`),
      page: Math.max(1, integerOr(line?.page, 1)),
      x0: numberOr(line?.x0, 54),
      x1: numberOr(line?.x1, 558),
      baseline: numberOr(line?.baseline, 0),
      x_height: positiveOr(line?.x_height, 17),
      ascender: positiveOr(line?.ascender, 25),
      descender: positiveOr(line?.descender, 11),
      prompt: stringOr(line?.prompt),
      kind: stringOr(line?.kind, "sentence"),
    })),
  }
}

function lineIdOf(raw, index) {
  return stringOr(raw?.lineId ?? raw?.line_id, `l${String(index + 1).padStart(2, "0")}`)
}

function specFromExtraction(source, rawLines) {
  return normalizeSpec(source.spec ?? {
    version: source.version,
    id: source.template_id ?? source.templateId,
    page_width: source.page_width,
    page_height: source.page_height,
    lines: rawLines.map((line, index) => ({
      id: lineIdOf(line, index),
      page: line?.page,
      x0: line?.x0,
      x1: line?.x1,
      baseline: line?.baseline,
      x_height: line?.x_height,
      ascender: line?.ascender,
      descender: line?.descender,
      prompt: line?.prompt,
      kind: line?.kind,
    })),
  })
}

// Rust InkStroke has page-space `points` plus line-local `normalized` points.
// The editor uses the normalized points, flipped to positive-y-up. The original
// page-space values are retained only so buildAdjustedExtraction can emit the
// authoritative wire shape without loss.
function normalizeStroke(raw) {
  const hasWireNormalized = Array.isArray(raw?.normalized)
  const width = hasWireNormalized
    ? positiveOr(raw?.normalized_width, positiveOr(raw?.width, 1.2))
    : positiveOr(raw?.width, 1.2)
  const normalized = copyPoints(hasWireNormalized ? raw.normalized : raw?.points)
  const sourcePoints = copyPoints(Array.isArray(raw?.points) && raw.points.length ? raw.points : normalized)
  return {
    points: normalized.map(([x, y]) => [x, hasWireNormalized ? -y : y]),
    width: Math.max(0.1, width),
    source_points: sourcePoints,
    source_width: positiveOr(raw?.width, width),
  }
}

export function canonicalizeSegments(rawSegments) {
  const segments = (Array.isArray(rawSegments) ? rawSegments : []).map((segment, index) => ({
    ch: stringOr(segment?.ch),
    char_index: integerOr(segment?.char_index, index),
    x0: numberOr(segment?.x0),
    x1: numberOr(segment?.x1),
    extra_strokes: (Array.isArray(segment?.extra_strokes) ? segment.extra_strokes : [])
      .map((strokeIndex) => integerOr(strokeIndex, -1))
      .filter((strokeIndex) => strokeIndex >= 0),
    excluded: Boolean(segment?.excluded),
  }))
  for (let i = 1; i < segments.length; i++) {
    segments[i].x0 = segments[i - 1].x1
  }
  return segments
}

function normalizeWord(raw) {
  const charStart = Math.max(0, integerOr(raw?.char_start))
  return {
    word: stringOr(raw?.word),
    char_start: charStart,
    // Rust WordSpan uses an exclusive char_end.
    char_end: Math.max(charStart, integerOr(raw?.char_end, charStart)),
  }
}

function normalizeLine(raw, index, specLine, wire) {
  const fallback = specLine ?? {}
  const dy = numberOr(raw?.dy, 0)
  return {
    lineId: lineIdOf(raw, index),
    page: Math.max(1, integerOr(raw?.page, integerOr(fallback.page, 1))),
    prompt: stringOr(raw?.prompt, stringOr(fallback.prompt)),
    x0: numberOr(raw?.x0, numberOr(fallback.x0, 54)),
    x1: numberOr(raw?.x1, numberOr(fallback.x1, 558)),
    baseline: numberOr(raw?.baseline, numberOr(fallback.baseline, 0)),
    x_height: positiveOr(raw?.x_height, positiveOr(fallback.x_height, 17)),
    ascender: positiveOr(raw?.ascender, positiveOr(fallback.ascender, 25)),
    descender: positiveOr(raw?.descender, positiveOr(fallback.descender, 11)),
    dx: numberOr(raw?.dx, 0),
    // Rust wire dy is positive downward; editor dy is positive upward.
    dy: wire ? -dy : dy,
    strokes: (Array.isArray(raw?.strokes) ? raw.strokes : []).map(normalizeStroke),
    segments: canonicalizeSegments(raw?.segments),
    words: (Array.isArray(raw?.words) ? raw.words : []).map(normalizeWord),
    warnings: (Array.isArray(raw?.warnings) ? raw.warnings : []).map(String),
  }
}

export function normalizeExtraction(raw) {
  const source = parseJsonValue(raw, "extraction result") ?? {}
  const rawLines = Array.isArray(source.lines) ? source.lines : []
  const spec = specFromExtraction(source, rawLines)
  // Embedded specs are the editor/mock representation. A spec-less payload is
  // the authoritative Rust wire shape and needs positive-y/dy conversion.
  const wire = !source.spec
  return {
    version: integerOr(source.version, spec.version),
    template_id: stringOr(source.template_id ?? source.templateId, spec.id),
    page_width: numberOr(source.page_width, spec.page_width),
    page_height: numberOr(source.page_height, spec.page_height),
    warnings: (Array.isArray(source.warnings) ? source.warnings : []).map(String),
    spec,
    lines: rawLines.map((line, index) => {
      const id = lineIdOf(line, index)
      const specLine = spec.lines.find((candidate) => candidate.id === id) ?? spec.lines[index]
      return normalizeLine(line, index, specLine, wire)
    }),
  }
}

export function createAdjustedExtraction(extraction) {
  const normalized = normalizeExtraction(extraction)
  return {
    ...normalized,
    warnings: [...normalized.warnings],
    lines: normalized.lines.map((line) => ({
      ...line,
      dx: numberOr(line.dx, 0),
      dy: numberOr(line.dy, 0),
      strokes: line.strokes.map((stroke) => ({
        ...stroke,
        points: stroke.points.map((point) => [...point]),
        source_points: stroke.source_points.map((point) => [...point]),
      })),
      segments: line.segments.map((segment) => ({
        ...segment,
        extra_strokes: [...segment.extra_strokes],
        excluded: Boolean(segment.excluded),
      })),
      words: line.words.map((word) => ({ ...word })),
      warnings: [...line.warnings],
    })),
  }
}

export function boundariesOf(segments) {
  if (!segments.length) return []
  return [numberOr(segments[0].x0), ...segments.map((segment) => numberOr(segment.x1))]
}

export function segmentsShareBoundaries(segments) {
  for (let i = 1; i < segments.length; i++) {
    if (Math.abs(numberOr(segments[i].x0) - numberOr(segments[i - 1].x1)) > 1e-9) return false
  }
  return true
}

function clampBoundary(x, lower, upper) {
  if (lower > upper) return (lower + upper) / 2
  return Math.min(upper, Math.max(lower, x))
}

// Boundary 0 is the first segment's left edge, boundary segments.length is the
// final right edge, and every interior boundary is shared by two neighbors.
export function moveBoundary(segments, boundaryIndex, x, options = {}) {
  const source = canonicalizeSegments(segments)
  if (!source.length) return []
  const bounds = boundariesOf(source)
  const index = Math.max(0, Math.min(bounds.length - 1, integerOr(boundaryIndex)))
  const minWidth = Math.max(0.05, numberOr(options.minWidth, 0.5))
  const lower = index > 0 ? bounds[index - 1] + minWidth : -Infinity
  const upper = index < bounds.length - 1 ? bounds[index + 1] - minWidth : Infinity
  const nextX = clampBoundary(numberOr(x, bounds[index]), lower, upper)
  const next = source.map((segment) => ({ ...segment, extra_strokes: [...segment.extra_strokes] }))
  if (index === 0) {
    next[0].x0 = nextX
  } else if (index === bounds.length - 1) {
    next[next.length - 1].x1 = nextX
  } else {
    next[index - 1].x1 = nextX
    next[index].x0 = nextX
  }
  return next
}

export function toggleSegmentExcluded(line, segmentIndex) {
  const index = integerOr(segmentIndex)
  return {
    ...line,
    segments: line.segments.map((segment, i) => (
      i === index ? { ...segment, excluded: !segment.excluded } : segment
    )),
  }
}

export function nudgeLine(line, dx, dy) {
  return {
    ...line,
    dx: numberOr(line.dx) + numberOr(dx),
    dy: numberOr(line.dy) + numberOr(dy),
  }
}

export function setLineNudge(line, dx, dy) {
  return {
    ...line,
    dx: numberOr(dx),
    dy: numberOr(dy),
  }
}

export function specLineFor(spec, line) {
  return spec?.lines?.find((candidate) => candidate.id === line.lineId) ?? null
}

// Editor guide levels are positive upward from the baseline. The wire descender
// metric is a positive distance downward, hence the sign flip here only.
export function guideLevels(specLine) {
  if (!specLine) return { baseline: 0, xHeight: 17, ascender: 25, descender: -11 }
  return {
    baseline: 0,
    xHeight: positiveOr(specLine.x_height, 17),
    ascender: positiveOr(specLine.ascender, 25),
    descender: -positiveOr(specLine.descender, 11),
  }
}

// The coordinate frame intentionally ignores dx/dy. Those offsets are an ink
// correction rendered against fixed segmentation boundaries, not a move of the
// coordinate system itself.
export function lineExtent(line, specLine) {
  const guides = guideLevels(specLine)
  let minX = Infinity
  let maxX = -Infinity
  let minY = Math.min(0, guides.descender)
  let maxY = Math.max(guides.xHeight, guides.ascender, 1)
  const includeX = (x) => {
    minX = Math.min(minX, x)
    maxX = Math.max(maxX, x)
  }
  for (const segment of line.segments ?? []) {
    includeX(numberOr(segment.x0))
    includeX(numberOr(segment.x1))
  }
  for (const stroke of line.strokes ?? []) {
    for (const [x, y] of stroke.points ?? []) {
      includeX(x)
      minY = Math.min(minY, y)
      maxY = Math.max(maxY, y)
    }
  }
  if (!Number.isFinite(minX)) {
    minX = 0
    maxX = 100
  }
  return {
    minX: minX - 8,
    maxX: maxX + 8,
    minY: minY - 9,
    maxY: maxY + 8,
  }
}

export function makeLineTransform(line, specLine, zoom = 3, pad = 18) {
  const extent = lineExtent(line, specLine)
  const z = Math.max(0.5, numberOr(zoom, 3))
  const width = Math.max(1, (extent.maxX - extent.minX) * z + pad * 2)
  const height = Math.max(1, (extent.maxY - extent.minY) * z + pad * 2)
  const projectX = (x, nudged = false) => pad + (numberOr(x) + (nudged ? numberOr(line.dx) : 0) - extent.minX) * z
  const projectY = (y, nudged = false) => pad + (extent.maxY - (numberOr(y) + (nudged ? numberOr(line.dy) : 0))) * z
  const invertX = (x) => (numberOr(x) - pad) / z + extent.minX
  const invertY = (y) => extent.maxY - (numberOr(y) - pad) / z
  return { ...extent, zoom: z, pad, width, height, projectX, projectY, invertX, invertY }
}

export function round1(value) {
  return Math.round(numberOr(value) * 10) / 10
}

export function round3(value) {
  return Math.round(numberOr(value) * 1000) / 1000
}

// Serialize the editor model back to the exact Rust ExtractionResult/
// AdjustedExtraction wire shape. In particular: normalized stroke y and line dy
// flip back to positive-down, strokes carry both page and normalized arrays,
// and there is no embedded convenience `spec` object.
export function buildAdjustedExtraction(adjusted) {
  const normalized = normalizeExtraction(adjusted)
  return {
    version: normalized.version,
    template_id: normalized.template_id,
    page_width: round3(normalized.page_width),
    page_height: round3(normalized.page_height),
    warnings: [...normalized.warnings],
    lines: normalized.lines.map((line) => ({
      lineId: line.lineId,
      page: line.page,
      prompt: line.prompt,
      x0: round3(line.x0),
      x1: round3(line.x1),
      baseline: round3(line.baseline),
      x_height: round3(line.x_height),
      ascender: round3(line.ascender),
      descender: round3(line.descender),
      dx: round3(line.dx),
      dy: round3(-line.dy),
      strokes: line.strokes.map((stroke) => {
        const sourcePoints = Array.isArray(stroke.source_points) ? stroke.source_points : stroke.points
        const sourceWidth = positiveOr(stroke.source_width, stroke.width)
        return {
          points: sourcePoints.map((point) => [round3(point[0]), round3(point[1])]),
          normalized: stroke.points.map((point) => [round3(point[0]), round3(-point[1])]),
          width: round3(sourceWidth),
          normalized_width: round3(stroke.width),
        }
      }),
      warnings: [...line.warnings],
      segments: canonicalizeSegments(line.segments).map((segment) => ({
        ch: segment.ch,
        char_index: segment.char_index,
        x0: round3(segment.x0),
        x1: round3(segment.x1),
        extra_strokes: [...segment.extra_strokes],
        excluded: Boolean(segment.excluded),
      })),
      words: line.words.map((word) => ({
        word: word.word,
        char_start: word.char_start,
        char_end: word.char_end,
      })),
    })),
  }
}

function clamp01(value) {
  return Math.min(1, Math.max(0, numberOr(value)))
}

function rgbaFromHex(value) {
  const text = stringOr(value, "#20242c").trim()
  const match = text.match(/^#([0-9a-f]{3}|[0-9a-f]{6})$/i)
  if (!match) return [0.08, 0.09, 0.12, 1]
  let hex = match[1]
  if (hex.length === 3) hex = [...hex].map((ch) => ch + ch).join("")
  return [0, 2, 4].map((offset) => parseInt(hex.slice(offset, offset + 2), 16) / 255).concat(1)
}

function rgbaFromWire(value) {
  if (!Array.isArray(value) || value.length < 3) return null
  return [0, 1, 2, 3].map((index) => clamp01(value[index] ?? (index === 3 ? 1 : 0)))
}

// Convert the UI's camelCase preview controls into the snake_case SynthParams
// wire schema consumed by Rust. Unknown layout keys are passed through when
// they already use the wire names.
export function toSynthParams(value) {
  const source = parseJsonValue(value, "synthesis params") ?? {}
  const out = {}
  const fontSize = numberOr(source.font_size ?? source.fontSize, NaN)
  if (Number.isFinite(fontSize) && fontSize > 0) out.font_size = fontSize
  const widthScale = numberOr(source.width_scale ?? source.width, NaN)
  if (Number.isFinite(widthScale) && widthScale > 0) out.width_scale = widthScale
  const color = rgbaFromWire(source.ink_color) ?? (source.color ? rgbaFromHex(source.color) : null)
  if (color) out.ink_color = color
  const numericKeys = [
    ["line_spacing", "lineSpacing"],
    ["page_width", "pageWidth"],
    ["page_height", "pageHeight"],
    ["margin_x", "marginX"],
    ["margin_y", "marginY"],
    ["seed", "seed"],
    ["jitter", "jitter"],
  ]
  for (const [wireKey, uiKey] of numericKeys) {
    const n = numberOr(source[wireKey] ?? source[uiKey], NaN)
    if (Number.isFinite(n)) out[wireKey] = wireKey === "seed" ? Math.trunc(n) : n
  }
  return out
}
