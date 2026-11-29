import { normalizeLanguageList } from "./hwlanguages.js"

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

function clamp(value, lower, upper) {
  return Math.min(upper, Math.max(lower, value))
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

const spacingMillimeters = {
  narrow: 6,
  college: 7,
  wide: 8.5,
}

const mmToPt = 72 / 25.4

function choiceOr(value, choices, fallback) {
  return choices.includes(value) ? value : fallback
}

// Template options cross directly into the Rust worker API. Unknown JSON
// fields are kept out of the wire object.
export function normalizeTemplateOptions(raw = {}) {
  const source = parseJsonValue(raw, "template options") ?? {}
  const spacing = choiceOr(stringOr(source.spacing, "college"), Object.keys(spacingMillimeters), "college")
  const textSource = choiceOr(stringOr(source.text_source ?? source.textSource, "random"), ["random", "custom"], "random")
  const seed = source.seed == null ? null : Math.max(0, integerOr(source.seed, 0))
  return {
    paper: choiceOr(stringOr(source.paper ?? source.paper_style ?? source.paperStyle, "ruled"), ["ruled", "grid"], "ruled"),
    spacing,
    page_size: choiceOr(stringOr(source.page_size ?? source.pageSize, "letter"), ["letter", "a4"], "letter"),
    pages: clamp(integerOr(source.pages, 4), 1, 8),
    seed,
    text_source: textSource,
    custom_text: stringOr(source.custom_text ?? source.customText),
    languages: normalizeLanguageList(source.languages),
  }
}

function rawBlocksFromSpec(source) {
  if (Array.isArray(source.blocks)) return source.blocks
  if (Array.isArray(source.paragraphs)) {
    return source.paragraphs.map((paragraph, index) => ({
      id: paragraph?.id,
      page: paragraph?.page,
      text: paragraph?.text ?? paragraph?.prompt,
      corpus_index: index,
      x: paragraph?.x0 ?? paragraph?.x,
      y: paragraph?.print_y ?? paragraph?.y,
      width: numberOr(paragraph?.x1, 558) - numberOr(paragraph?.x0, 54),
      height: paragraph?.height,
      printed_lines: paragraph?.printed_lines,
    }))
  }
  if (Array.isArray(source.pages) && source.pages.some((page) => page?.paragraph || page?.text)) {
    return source.pages.map((page, index) => ({
      id: page?.paragraph?.id ?? page?.paragraph_id ?? `p${integerOr(page?.page, index + 1)}-block`,
      page: page?.page,
      text: page?.paragraph?.text ?? page?.text,
      corpus_index: index,
      x: page?.x,
      y: page?.print_y,
      width: page?.width,
      height: page?.height,
      printed_lines: page?.printed_lines,
    }))
  }
  // v1 specs carried one rigid prompt box per line. Treating those prompts as
  // reference blocks keeps old hand-written fixture files readable without
  // preserving the rigid-box geometry in the v2 editor.
  if (Array.isArray(source.lines)) {
    return source.lines.map((line, index) => ({
      id: line?.id,
      page: line?.page,
      text: line?.prompt ?? line?.text,
      corpus_index: index,
      x: line?.x0,
      y: 52,
      width: numberOr(line?.x1, 558) - numberOr(line?.x0, 54),
      height: 44,
    }))
  }
  return []
}

// The v2 template spec describes natural-copy paper, not target boxes. Each
// page has one printed reference block at the top and ordinary writing paper
// underneath it. Extraction uses blocks only for positional transcript prefill.
export function normalizeSpec(raw) {
  const source = parseJsonValue(raw, "template spec") ?? {}
  const rawBlocks = rawBlocksFromSpec(source)
  if (!rawBlocks.length) throw new Error("Template spec has no reference blocks.")
  const options = normalizeTemplateOptions({
    ...(source.options ?? {}),
    paper: source.paper?.style ?? source.options?.paper,
    spacing: source.options?.spacing ?? source.spacing,
  })
  const pageWidth = positiveOr(source.page_width, 612)
  const pageHeight = positiveOr(source.page_height, 792)
  const spacingMm = positiveOr(source.paper?.spacing_mm, spacingMillimeters[options.spacing])
  const marginX = positiveOr(source.paper?.margin_x, 54)
  const blocks = rawBlocks.map((block, index) => {
    const page = Math.max(1, integerOr(block?.page, index + 1))
    const text = stringOr(block?.text ?? block?.prompt)
    return {
      ...block,
      id: stringOr(block?.id, `p${page}-block`),
      page,
      text,
      corpus_index: integerOr(block?.corpus_index, index),
      x: numberOr(block?.x, marginX),
      y: numberOr(block?.y, 52),
      width: positiveOr(block?.width, pageWidth - marginX * 2),
      height: positiveOr(block?.height, 44),
      printed_lines: Array.isArray(block?.printed_lines) ? block.printed_lines.map(String) : [text],
    }
  })
  return {
    version: integerOr(source.version, 2),
    id: stringOr(source.id, "natural-capture-v2"),
    page_width: pageWidth,
    page_height: pageHeight,
    options,
    paper: {
      style: options.paper,
      spacing_mm: spacingMm,
      spacing_pt: positiveOr(source.paper?.spacing_pt, spacingMm * mmToPt),
      margin_x: marginX,
      margin_top: positiveOr(source.paper?.margin_top, 42),
      margin_bottom: positiveOr(source.paper?.margin_bottom, 42),
    },
    pages: blocks.map((block) => ({ page: block.page, block_id: block.id })),
    blocks,
    instruction: stringOr(source.instruction, "Copy each paragraph naturally below it, in your normal handwriting — don't try to be neat."),
  }
}

function normalizeOptionalSpec(raw) {
  if (!raw) return null
  try {
    return normalizeSpec(raw)
  } catch {
    return null
  }
}

function lineIdOf(raw, index) {
  return stringOr(raw?.lineId ?? raw?.line_id, `p1-l${String(index + 1).padStart(2, "0")}`)
}

function normalizeBBox(raw, baseline, xHeight) {
  const box = raw?.bbox ?? {}
  const fallbackX0 = numberOr(raw?.x0, 40)
  const fallbackX1 = numberOr(raw?.x1, fallbackX0 + 420)
  const x0 = numberOr(box.x0, fallbackX0)
  const x1 = numberOr(box.x1, Math.max(fallbackX1, x0 + 1))
  const y0 = numberOr(box.y0, baseline - xHeight * 2.2)
  const y1 = numberOr(box.y1, Math.max(baseline + xHeight, y0 + xHeight))
  return { x0, y0, x1, y1 }
}

function lineHasWireStrokes(raw, version) {
  const strokes = Array.isArray(raw?.strokes) ? raw.strokes : []
  if (strokes.some((stroke) => Array.isArray(stroke?.normalized))) return true
  // Canonical editor strokes always carry source_points. A v2 payload without
  // that editor-only field is treated as wire data even when its normalized
  // array was omitted by a hand-written fixture.
  return version >= 2 && strokes.length > 0 && !strokes.some((stroke) => Array.isArray(stroke?.source_points))
}

// Rust InkStroke has page-space `points` plus line-local `normalized` points.
// The editor uses the normalized points, flipped to positive-y-up. The original
// page-space values are retained only so buildAdjustedExtraction can emit the
// authoritative wire shape without loss.
function normalizeStroke(raw, wire) {
  const hasWireNormalized = Array.isArray(raw?.normalized)
  const width = hasWireNormalized
    ? positiveOr(raw?.normalized_width, positiveOr(raw?.width, 1.2))
    : positiveOr(raw?.width, 1.2)
  const normalized = copyPoints(hasWireNormalized ? raw.normalized : raw?.points)
  const sourcePoints = copyPoints(Array.isArray(raw?.points) && raw.points.length ? raw.points : normalized)
  const flip = wire || hasWireNormalized
  return {
    points: normalized.map(([x, y]) => [x, flip ? -y : y]),
    width: Math.max(0.1, width),
    source_points: sourcePoints,
    source_width: positiveOr(raw?.width, width),
  }
}

export function canonicalizeSegments(rawSegments) {
  if (rawSegments == null) return null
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

export function wordSpansFor(transcript) {
  const chars = [...stringOr(transcript)]
  const words = []
  let start = -1
  let word = ""
  for (let i = 0; i <= chars.length; i++) {
    const end = i === chars.length || /\s/u.test(chars[i])
    if (!end && start < 0) {
      start = i
      word = ""
    }
    if (!end) word += chars[i]
    if (end && start >= 0) {
      words.push({ word, char_start: start, char_end: i })
      start = -1
      word = ""
    }
  }
  return words
}

function specBlockFor(spec, line, index) {
  if (!spec) return null
  return spec.blocks?.find((block) => block.id === lineIdOf(line, index))
    ?? spec.blocks?.find((block) => block.page === integerOr(line?.page, 1))
    ?? spec.blocks?.[index]
    ?? null
}

function normalizeLine(raw, index, spec, version) {
  const paragraph = specBlockFor(spec, raw, index)
  const baseline = numberOr(raw?.baseline, numberOr(raw?.bbox?.y1, 0))
  const xHeight = positiveOr(raw?.x_height, 9.5)
  const wire = lineHasWireStrokes(raw, version)
  const dy = numberOr(raw?.dy, 0)
  const transcript = stringOr(raw?.transcript, stringOr(raw?.prompt, stringOr(paragraph?.text)))
  return {
    lineId: lineIdOf(raw, index),
    page: Math.max(1, integerOr(raw?.page, integerOr(paragraph?.page, 1))),
    bbox: normalizeBBox(raw, baseline, xHeight),
    baseline,
    baseline_adjust: numberOr(raw?.baseline_adjust, 0),
    x_height: xHeight,
    slope: numberOr(raw?.slope, 0),
    ascender: positiveOr(raw?.ascender, xHeight * 1.8),
    descender: positiveOr(raw?.descender, xHeight * 0.75),
    dx: numberOr(raw?.dx, 0),
    // Rust wire dy is positive downward; editor dy is positive upward.
    dy: wire ? -dy : dy,
    transcript,
    strokes: (Array.isArray(raw?.strokes) ? raw.strokes : []).map((stroke) => normalizeStroke(stroke, wire)),
    segments: canonicalizeSegments(raw?.segments),
    words: (Array.isArray(raw?.words) ? raw.words.map(normalizeWord) : wordSpansFor(transcript)),
    warnings: (Array.isArray(raw?.warnings) ? raw.warnings : []).map(String),
    skipped: Boolean(raw?.skipped),
  }
}

export function normalizeExtraction(raw, options = {}) {
  const source = parseJsonValue(raw, "extraction result") ?? {}
  const rawLines = Array.isArray(source.lines) ? source.lines : []
  const version = integerOr(source.version, 2)
  const spec = normalizeOptionalSpec(source.spec ?? options.spec)
  return {
    version,
    template_id: stringOr(source.template_id ?? source.templateId, spec?.id ?? ""),
    page_width: numberOr(source.page_width, spec?.page_width ?? 0),
    page_height: numberOr(source.page_height, spec?.page_height ?? 0),
    warnings: (Array.isArray(source.warnings) ? source.warnings : []).map(String),
    spec,
    lines: rawLines.map((line, index) => normalizeLine(line, index, spec, version)),
  }
}

export function createAdjustedExtraction(extraction, options = {}) {
  const normalized = normalizeExtraction(extraction, options)
  return {
    ...normalized,
    warnings: [...normalized.warnings],
    lines: normalized.lines.map((line) => ({
      ...line,
      bbox: { ...line.bbox },
      dx: numberOr(line.dx, 0),
      dy: numberOr(line.dy, 0),
      transcript: stringOr(line.transcript),
      strokes: line.strokes.map((stroke) => ({
        ...stroke,
        points: stroke.points.map((point) => [...point]),
        source_points: stroke.source_points.map((point) => [...point]),
      })),
      segments: line.segments?.map((segment) => ({
        ...segment,
        extra_strokes: [...segment.extra_strokes],
        excluded: Boolean(segment.excluded),
      })) ?? null,
      words: line.words.map((word) => ({ ...word })),
      warnings: [...line.warnings],
      skipped: Boolean(line.skipped),
    })),
  }
}

export function setLineTranscript(line, transcript) {
  const text = stringOr(transcript).trim()
  return {
    ...line,
    transcript: text,
    segments: null,
    words: wordSpansFor(text),
  }
}

export function setLineSkipped(line, skipped = true) {
  return { ...line, skipped: Boolean(skipped) }
}

// Correcting the baseline estimate re-normalizes the ink: in the wire frame
// y_down = page_y - baseline, so moving the page baseline downward increases
// the editor's positive-up normalized y values by the same amount. x-height
// is a scale estimate and therefore changes no point coordinates itself.
export function adjustLineMetrics(line, adjustments = {}) {
  const baselineDelta = numberOr(adjustments.baselineDelta, 0)
  const xHeightDelta = numberOr(adjustments.xHeightDelta, 0)
  return {
    ...line,
    baseline: numberOr(line.baseline) + baselineDelta,
    baseline_adjust: numberOr(line.baseline_adjust, 0) + baselineDelta,
    x_height: clamp(numberOr(line.x_height, 9.5) + xHeightDelta, 2, 32),
    strokes: baselineDelta === 0 ? line.strokes : line.strokes.map((stroke) => ({
      ...stroke,
      points: stroke.points.map(([x, y]) => [x, y + baselineDelta]),
    })),
  }
}

function charWeight(ch) {
  if (/\s/u.test(ch)) return 0.62
  if (/[iltfj.,;:'!|]/u.test(ch)) return 0.58
  if (/[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}\uFF00-\uFFEF]/u.test(ch)) return 1.55
  if (/[mwMW]/u.test(ch)) return 1.32
  if (/[A-Z0-9]/u.test(ch)) return 1.08
  return 1
}

// Crude proportional segmentation used by the mock engine and as a graceful
// fallback when an old wasm worker lacks hw_segment. Ink extents determine the
// outer edges; character classes only change relative widths.
export function proposeSegmentsForTranscript(line, transcript = line?.transcript) {
  const chars = [...stringOr(transcript)]
  if (!chars.length) return []
  let minX = Infinity
  let maxX = -Infinity
  for (const stroke of line?.strokes ?? []) {
    for (const [x] of stroke.points ?? []) {
      minX = Math.min(minX, x)
      maxX = Math.max(maxX, x)
    }
  }
  if (!Number.isFinite(minX) || !Number.isFinite(maxX) || maxX <= minX) {
    minX = 0
    maxX = chars.reduce((total, ch) => total + charWeight(ch) * 12, 0)
  } else {
    minX -= 1.5
    maxX += 1.5
  }
  const weights = chars.map(charWeight)
  const totalWeight = weights.reduce((total, weight) => total + weight, 0)
  const width = Math.max(chars.length * 2, maxX - minX)
  const segments = []
  let edge = minX
  for (let i = 0; i < chars.length; i++) {
    const nextEdge = i === chars.length - 1 ? maxX : edge + width * (weights[i] / totalWeight)
    segments.push({
      ch: chars[i],
      char_index: i,
      x0: edge,
      x1: Math.max(edge + 0.5, nextEdge),
      extra_strokes: [],
      excluded: false,
    })
    edge = segments[segments.length - 1].x1
  }
  segments[segments.length - 1].x1 = maxX
  return canonicalizeSegments(segments)
}

export function mergeSegmentedLine(current, segmented) {
  const transcript = stringOr(current?.transcript, stringOr(segmented?.transcript))
  return {
    ...segmented,
    ...current,
    transcript,
    segments: segmented?.segments ?? current?.segments ?? null,
    words: wordSpansFor(transcript),
    warnings: [...new Set([...(current?.warnings ?? []), ...(segmented?.warnings ?? [])])],
    dx: numberOr(current?.dx, numberOr(segmented?.dx, 0)),
    dy: numberOr(current?.dy, numberOr(segmented?.dy, 0)),
    skipped: Boolean(current?.skipped),
  }
}

export function boundariesOf(segments) {
  if (!Array.isArray(segments) || !segments.length) return []
  return [numberOr(segments[0].x0), ...segments.map((segment) => numberOr(segment.x1))]
}

export function segmentsShareBoundaries(segments) {
  if (!Array.isArray(segments)) return true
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
  if (!Array.isArray(source) || !source.length) return source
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
  if (!Array.isArray(line.segments)) return line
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
  return spec?.blocks?.find((candidate) => candidate.id === line.lineId)
    ?? spec?.blocks?.find((candidate) => candidate.page === line.page)
    ?? null
}

// Editor guide levels are positive upward from the corrected baseline. The
// ascender/descender defaults are proportional because v2 extraction estimates
// only x-height.
export function guideLevels(line) {
  const xHeight = positiveOr(line?.x_height, 9.5)
  return {
    baseline: 0,
    xHeight,
    ascender: positiveOr(line?.ascender, xHeight * 1.8),
    descender: -positiveOr(line?.descender, xHeight * 0.75),
  }
}

// The coordinate frame intentionally ignores dx/dy. Those offsets are an ink
// correction rendered against fixed segmentation boundaries, not a move of the
// coordinate system itself.
export function lineExtent(line) {
  const guides = guideLevels(line)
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

export function makeLineTransform(line, _specLine = null, zoom = 3, pad = 18) {
  const extent = lineExtent(line)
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

function roundPoint(point) {
  return [round3(point[0]), round3(point[1])]
}

// Serialize one canonical editor line to the v2 wire shape. dx/dy are kept as
// optional adjustment fields because the v1 compiler already understood them;
// they are zero in extractor output.
export function buildWireLine(line) {
  const normalized = normalizeExtraction({ version: 2, lines: [line] }).lines[0]
  return {
    lineId: normalized.lineId,
    page: normalized.page,
    bbox: {
      x0: round3(normalized.bbox.x0),
      y0: round3(normalized.bbox.y0),
      x1: round3(normalized.bbox.x1),
      y1: round3(normalized.bbox.y1),
    },
    baseline: round3(normalized.baseline),
    x_height: round3(normalized.x_height),
    ascender: round3(normalized.ascender),
    descender: round3(normalized.descender),
    slope: round3(normalized.slope),
    dx: round3(normalized.dx),
    dy: round3(-normalized.dy),
    transcript: normalized.transcript,
    strokes: normalized.strokes.map((stroke) => {
      const sourcePoints = Array.isArray(stroke.source_points) ? stroke.source_points : stroke.points
      const sourceWidth = positiveOr(stroke.source_width, stroke.width)
      return {
        points: sourcePoints.map(roundPoint),
        normalized: stroke.points.map((point) => [round3(point[0]), round3(-point[1])]),
        width: round3(sourceWidth),
        normalized_width: round3(stroke.width),
      }
    }),
    warnings: [...normalized.warnings],
    words: normalized.words.map((word) => ({
      word: word.word,
      char_start: word.char_start,
      char_end: word.char_end,
    })),
    segments: Array.isArray(normalized.segments)
      ? canonicalizeSegments(normalized.segments).map((segment) => ({
        ch: segment.ch,
        char_index: segment.char_index,
        x0: round3(segment.x0),
        x1: round3(segment.x1),
        extra_strokes: [...segment.extra_strokes],
        excluded: Boolean(segment.excluded),
      }))
      : null,
  }
}

// Serialize the editor model back to the v2 ExtractionResult/AdjustedExtraction
// wire shape. Skipped lines are training junk and are omitted entirely. There
// is no embedded convenience `spec` object.
export function buildAdjustedExtraction(adjusted) {
  const normalized = normalizeExtraction(adjusted)
  return {
    version: 2,
    template_id: normalized.template_id,
    page_width: round3(normalized.page_width),
    page_height: round3(normalized.page_height),
    warnings: [...normalized.warnings],
    lines: normalized.lines.filter((line) => !line.skipped).map(buildWireLine),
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
