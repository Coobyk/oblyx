import { createHwEngine } from "./hwengine.js"
import {
  boundariesOf,
  buildAdjustedExtraction,
  createAdjustedExtraction,
  guideLevels,
  makeLineTransform,
  moveBoundary,
  normalizeSpec,
  nudgeLine,
  round1,
  setLineNudge,
  specLineFor,
  toggleSegmentExcluded,
} from "./hwmodel.js"

const SVGNS = "http://www.w3.org/2000/svg"
const steps = ["template", "upload", "editor", "preview"]

function formatBytes(bytes) {
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`
}

function downloadBuffer(name, buffer, type = "application/octet-stream") {
  const blob = new Blob([buffer], { type })
  const url = URL.createObjectURL(blob)
  const link = document.createElement("a")
  link.href = url
  link.download = name
  link.click()
  setTimeout(() => URL.revokeObjectURL(url), 1000)
}

function svgElement(name, attributes = {}, parent = null) {
  const element = document.createElementNS(SVGNS, name)
  for (const [key, value] of Object.entries(attributes)) element.setAttribute(key, String(value))
  if (parent) parent.append(element)
  return element
}

function pathFromPoints(points, project) {
  return points.map((point, index) => {
    const [x, y] = project(point)
    return `${index === 0 ? "M" : "L"}${round1(x)} ${round1(y)}`
  }).join(" ")
}

export function initHandwriting() {
  const root = document.querySelector("#handwriting-view")
  if (!root) return

  const els = {
    engineLabel: root.querySelector("#hw-engine-label"),
    error: root.querySelector("#hw-error"),
    stepButtons: [...root.querySelectorAll(".hw-step")],
    panels: [...root.querySelectorAll("[data-panel]")],
    downloadTemplate: root.querySelector("#hw-download-template"),
    downloadSpec: root.querySelector("#hw-download-spec"),
    specFile: root.querySelector("#hw-spec-file"),
    templateStatus: root.querySelector("#hw-template-status"),
    toUpload: root.querySelector("#hw-to-upload"),
    notebookFile: root.querySelector("#hw-notebook-file"),
    notebookDropzone: root.querySelector("#hw-notebook-dropzone"),
    notebookRow: root.querySelector("#hw-notebook-row"),
    notebookName: root.querySelector("#hw-notebook-name"),
    notebookSize: root.querySelector("#hw-notebook-size"),
    clearNotebook: root.querySelector("#hw-clear-notebook"),
    extract: root.querySelector("#hw-extract"),
    sample: root.querySelector("#hw-sample"),
    uploadStatus: root.querySelector("#hw-upload-status"),
    progress: root.querySelector("#hw-progress"),
    lineList: root.querySelector("#hw-line-list"),
    editorPanel: root.querySelector("#hw-panel-editor"),
    zoomIn: root.querySelector("#hw-zoom-in"),
    zoomOut: root.querySelector("#hw-zoom-out"),
    zoomFit: root.querySelector("#hw-zoom-fit"),
    nudgeReset: root.querySelector("#hw-nudge-reset"),
    nudgeValue: root.querySelector("#hw-nudge-value"),
    approve: root.querySelector("#hw-approve"),
    linePrompt: root.querySelector("#hw-line-prompt"),
    lineWarning: root.querySelector("#hw-line-warning"),
    canvasWrap: root.querySelector("#hw-canvas-wrap"),
    canvas: root.querySelector("#hw-canvas"),
    previewText: root.querySelector("#hw-preview-text"),
    fontSize: root.querySelector("#hw-font-size"),
    inkColor: root.querySelector("#hw-ink-color"),
    inkWidth: root.querySelector("#hw-ink-width"),
    previewOutput: root.querySelector("#hw-preview-output"),
    missing: root.querySelector("#hw-missing"),
    downloadProfile: root.querySelector("#hw-download-profile"),
    exportTest: root.querySelector("#hw-export-test"),
    previewStatus: root.querySelector("#hw-preview-status"),
  }

  const state = {
    engine: createHwEngine(),
    spec: null,
    pdfBuffer: null,
    customSpec: false,
    notebookFile: null,
    extraction: null,
    adjusted: null,
    approvals: new Map(),
    currentLineIndex: 0,
    zoom: 3,
    step: "template",
    busy: false,
    drag: null,
    profileBuffer: null,
    profileDirty: true,
    revision: 0,
    compilePromise: null,
    previewTimer: 0,
    previewRequest: 0,
  }

  function showError(message = "") {
    els.error.textContent = message
    els.error.hidden = !message
  }

  function errorText(error) {
    return error instanceof Error ? error.message : String(error)
  }

  function currentLine() {
    return state.adjusted?.lines[state.currentLineIndex] ?? null
  }

  function replaceCurrentLine(line) {
    if (!state.adjusted) return
    state.adjusted.lines[state.currentLineIndex] = line
  }

  function approved(line) {
    return Boolean(line && state.approvals.get(line.lineId))
  }

  function approvedCount() {
    if (!state.adjusted) return 0
    return state.adjusted.lines.filter((line) => approved(line)).length
  }

  function markDirty() {
    const line = currentLine()
    if (line) state.approvals.set(line.lineId, false)
    state.profileDirty = true
    state.revision++
  }

  function canAccess(step) {
    if (step === "template") return true
    if (step === "upload") return Boolean(state.spec)
    return Boolean(state.adjusted)
  }

  function updateStepButtons() {
    for (const button of els.stepButtons) {
      const step = button.dataset.step
      button.disabled = !canAccess(step)
      button.classList.toggle("is-active", step === state.step)
    }
  }

  function updateTemplateStatus(note = "") {
    if (note) {
      els.templateStatus.textContent = note
    } else if (state.spec) {
      const kind = state.customSpec ? "Custom spec" : "Template"
      els.templateStatus.textContent = `${kind} ready · ${state.spec.lines.length} lines · ${state.spec.page_width}×${state.spec.page_height} pt`
    } else {
      els.templateStatus.textContent = "Loading template…"
    }
    els.toUpload.disabled = !state.spec
    els.downloadSpec.disabled = !state.spec
    updateStepButtons()
  }

  function resetExtraction() {
    state.extraction = null
    state.adjusted = null
    state.approvals.clear()
    state.currentLineIndex = 0
    state.profileBuffer = null
    state.profileDirty = true
    state.revision++
    state.compilePromise = null
    updateStepButtons()
  }

  function setStep(step) {
    if (!steps.includes(step) || !canAccess(step)) return
    state.step = step
    showError()
    for (const panel of els.panels) panel.hidden = panel.dataset.panel !== step
    updateStepButtons()
    if (step === "editor") renderEditor()
    if (step === "preview") schedulePreview(0)
  }

  async function loadTemplate() {
    try {
      const template = await state.engine.getTemplate()
      state.pdfBuffer = template.pdfBuffer
      if (!state.customSpec) state.spec = template.spec
      updateTemplateStatus()
    } catch (error) {
      updateTemplateStatus(state.engine.kind === "wasm"
        ? "The wasm template endpoint is not available yet. Upload a spec JSON to continue."
        : "Could not create the mock template.")
      if (state.engine.kind === "mock") showError(errorText(error))
    }
  }

  async function ensureTemplate() {
    if (!state.spec) await loadTemplate()
    if (!state.spec) throw new Error("No template spec is loaded.")
  }

  function resetNotebook() {
    state.notebookFile = null
    els.notebookFile.value = ""
    els.notebookRow.hidden = true
    els.notebookDropzone.hidden = false
    els.uploadStatus.textContent = ""
  }

  function selectNotebook(file) {
    if (!file) return
    if (!/\.(goodnotes|ntb)$/i.test(file.name)) {
      showError("Choose a .goodnotes or .ntb notebook for handwriting extraction.")
      return
    }
    showError()
    state.notebookFile = file
    els.notebookName.textContent = file.name
    els.notebookSize.textContent = `${formatBytes(file.size)} · filled template notebook`
    els.notebookDropzone.hidden = true
    els.notebookRow.hidden = false
    els.uploadStatus.textContent = "Ready to extract."
  }

  async function extractInk(useSample) {
    if (state.busy) return
    showError()
    if (!state.spec) {
      showError("Load the template spec before extracting ink.")
      return
    }
    if (useSample && !state.engine.supportsSample) {
      showError("Sample ink is only available with the mock engine.")
      return
    }
    if (!useSample && !state.notebookFile) {
      showError("Choose the filled notebook first, or use sample ink in mock mode.")
      return
    }
    state.busy = true
    els.extract.disabled = true
    els.sample.disabled = true
    els.uploadStatus.textContent = useSample ? "Creating sample extraction…" : "Extracting ink from notebook…"
    try {
      const extraction = await state.engine.extract(useSample ? null : state.notebookFile, state.spec)
      state.extraction = extraction
      state.adjusted = createAdjustedExtraction(extraction)
      state.approvals.clear()
      for (const line of state.adjusted.lines) state.approvals.set(line.lineId, false)
      state.currentLineIndex = 0
      state.profileBuffer = null
      state.profileDirty = true
      state.revision++
      els.uploadStatus.textContent = `Extracted ${state.adjusted.lines.length} lines.`
      setStep("editor")
    } catch (error) {
      els.uploadStatus.textContent = ""
      showError(errorText(error))
    } finally {
      state.busy = false
      els.extract.disabled = false
      els.sample.disabled = !state.engine.supportsSample
    }
  }

  function renderProgress() {
    if (!state.adjusted) {
      els.progress.textContent = "0/0 approved"
      els.approve.disabled = true
      return
    }
    const done = approvedCount()
    const total = state.adjusted.lines.length
    els.progress.textContent = done === total ? `${done}/${total} approved · complete` : `${done}/${total} approved`
    const line = currentLine()
    els.approve.disabled = !line || approved(line)
    els.approve.textContent = line && approved(line) ? "Approved" : "Approve line"
  }

  function renderLineList() {
    els.lineList.replaceChildren()
    if (!state.adjusted) return
    state.adjusted.lines.forEach((line, index) => {
      const specLine = specLineFor(state.adjusted.spec, line)
      const item = document.createElement("button")
      item.type = "button"
      item.className = "hw-line-item"
      item.dataset.index = String(index)
      item.setAttribute("role", "option")
      item.setAttribute("aria-selected", String(index === state.currentLineIndex))
      item.classList.toggle("is-active", index === state.currentLineIndex)
      item.classList.toggle("is-approved", approved(line))

      const status = document.createElement("span")
      status.className = "hw-line-status"
      status.textContent = approved(line) ? "✓" : "•"
      const text = document.createElement("span")
      text.className = "hw-line-copy"
      const title = document.createElement("span")
      title.className = "hw-line-title"
      title.textContent = `Line ${index + 1}`
      const prompt = document.createElement("span")
      prompt.className = "hw-line-snippet"
      prompt.textContent = specLine?.prompt ?? line.lineId
      text.append(title, prompt)
      item.append(status, text)
      els.lineList.append(item)
    })
    renderProgress()
  }

  function updateNudgeLabel() {
    const line = currentLine()
    els.nudgeValue.textContent = line ? `dx ${round1(line.dx)} · dy ${round1(line.dy)}` : "dx 0 · dy 0"
  }

  function addGuides(svg, transform, specLine) {
    const guides = guideLevels(specLine)
    const entries = [
      [guides.ascender, "#d7dce4", 1, "5 5"],
      [guides.xHeight, "#b9c2cf", 1, "4 4"],
      [0, "#798391", 1.4, ""],
      [guides.descender, "#d7dce4", 1, "5 5"],
    ]
    for (const [level, color, width, dash] of entries) {
      const y = transform.projectY(level)
      const line = svgElement("line", {
        x1: transform.pad,
        x2: transform.width - transform.pad,
        y1: y,
        y2: y,
        stroke: color,
        "stroke-width": width,
        class: "hw-guide",
      }, svg)
      if (dash) line.setAttribute("stroke-dasharray", dash)
    }
  }

  function addWordBackgrounds(svg, line, transform) {
    line.words.forEach((word, index) => {
      const first = line.segments[word.char_start]
      const last = line.segments[word.char_end - 1]
      if (!first || !last || index % 2) return
      const x0 = transform.projectX(first.x0)
      const x1 = transform.projectX(last.x1)
      svgElement("rect", {
        x: x0,
        y: transform.pad * 0.55,
        width: Math.max(1, x1 - x0),
        height: transform.height - transform.pad * 1.1,
        fill: "#eef3f6",
        opacity: 0.62,
        rx: 5,
      }, svg)
    })
  }

  function addInk(svg, line, transform) {
    for (const stroke of line.strokes) {
      if (!stroke.points.length) continue
      svgElement("path", {
        d: pathFromPoints(stroke.points, ([x, y]) => [transform.projectX(x, true), transform.projectY(y, true)]),
        fill: "none",
        stroke: "#171a20",
        "stroke-width": Math.max(0.8, stroke.width * transform.zoom * 0.78),
        "stroke-linecap": "round",
        "stroke-linejoin": "round",
        class: "hw-ink",
      }, svg)
    }
  }

  function addHatchDefs(svg) {
    const defs = svgElement("defs", {}, svg)
    const pattern = svgElement("pattern", {
      id: "hw-hatch",
      width: 8,
      height: 8,
      patternUnits: "userSpaceOnUse",
      patternTransform: "rotate(45)",
    }, defs)
    svgElement("rect", { width: 8, height: 8, fill: "#f3d9d9", opacity: 0.56 }, pattern)
    svgElement("line", { x1: 0, y1: 0, x2: 0, y2: 8, stroke: "#a85454", "stroke-width": 2 }, pattern)
  }

  function renderCanvas() {
    const line = currentLine()
    els.canvas.replaceChildren()
    if (!line || !state.adjusted) return
    const specLine = specLineFor(state.adjusted.spec, line)
    const transform = state.drag?.transform ?? makeLineTransform(line, specLine, state.zoom, 20)
    els.canvas.setAttribute("width", String(Math.ceil(transform.width)))
    els.canvas.setAttribute("height", String(Math.ceil(transform.height)))
    els.canvas.setAttribute("viewBox", `0 0 ${Math.ceil(transform.width)} ${Math.ceil(transform.height)}`)
    els.canvas.style.width = `${Math.ceil(transform.width)}px`
    els.canvas.style.height = `${Math.ceil(transform.height)}px`

    els.linePrompt.textContent = specLine?.prompt ?? line.lineId
    const warning = line.warnings.join(" ")
    els.lineWarning.textContent = warning
    els.lineWarning.hidden = !warning

    addHatchDefs(els.canvas)
    svgElement("rect", { width: transform.width, height: transform.height, fill: "#fffdf8", rx: 8 }, els.canvas)
    addWordBackgrounds(els.canvas, line, transform)
    addGuides(els.canvas, transform, specLine)
    addInk(els.canvas, line, transform)

    for (const [index, segment] of line.segments.entries()) {
      if (!segment.excluded) continue
      const x0 = transform.projectX(segment.x0)
      const x1 = transform.projectX(segment.x1)
      svgElement("rect", {
        x: x0,
        y: transform.pad * 0.55,
        width: Math.max(2, x1 - x0),
        height: transform.height - transform.pad * 1.1,
        fill: "url(#hw-hatch)",
        opacity: 0.86,
        "pointer-events": "none",
      }, els.canvas)
    }

    for (const [index, segment] of line.segments.entries()) {
      const x0 = transform.projectX(segment.x0)
      const x1 = transform.projectX(segment.x1)
      const center = (x0 + x1) / 2
      const label = svgElement("text", {
        x: center,
        y: transform.height - 8,
        "text-anchor": "middle",
        class: `hw-letter${segment.excluded ? " is-excluded" : ""}`,
      }, els.canvas)
      label.textContent = segment.ch === " " ? "␣" : segment.ch
      svgElement("rect", {
        x: x0,
        y: 0,
        width: Math.max(2, x1 - x0),
        height: transform.height,
        fill: "#000000",
        opacity: 0.001,
        "data-segment-index": index,
        class: "hw-segment-hit",
      }, els.canvas)
    }

    const bounds = boundariesOf(line.segments)
    for (const [index, x] of bounds.entries()) {
      const sx = transform.projectX(x)
      const endpoint = index === 0 || index === bounds.length - 1
      svgElement("line", {
        x1: sx,
        x2: sx,
        y1: 6,
        y2: transform.height - 20,
        class: `hw-boundary${endpoint ? " is-endpoint" : ""}`,
        "pointer-events": "none",
      }, els.canvas)
      svgElement("line", {
        x1: sx,
        x2: sx,
        y1: 0,
        y2: transform.height,
        stroke: "#000000",
        "stroke-width": 18,
        opacity: 0.001,
        "data-boundary-index": index,
        class: "hw-boundary-hit",
      }, els.canvas)
    }

    updateNudgeLabel()
    renderProgress()
  }

  function renderEditor() {
    renderLineList()
    renderCanvas()
  }

  function selectLine(index, focus = false) {
    if (!state.adjusted) return
    const next = Math.max(0, Math.min(state.adjusted.lines.length - 1, index))
    if (next === state.currentLineIndex && !focus) return
    state.currentLineIndex = next
    renderEditor()
    if (focus) els.lineList.querySelector(`[data-index="${next}"]`)?.focus()
  }

  function approveCurrent() {
    const line = currentLine()
    if (!line || !state.adjusted) return
    state.approvals.set(line.lineId, true)
    const next = state.adjusted.lines.findIndex((candidate) => !approved(candidate))
    if (next >= 0) state.currentLineIndex = next
    renderEditor()
  }

  function canvasPoint(event) {
    const rect = els.canvas.getBoundingClientRect()
    if (!rect.width || !rect.height) return null
    const width = Number(els.canvas.getAttribute("width")) || rect.width
    const height = Number(els.canvas.getAttribute("height")) || rect.height
    return {
      x: (event.clientX - rect.left) * (width / rect.width),
      y: (event.clientY - rect.top) * (height / rect.height),
    }
  }

  function moveDraggedBoundary(event) {
    if (!state.drag) return
    if (event.pointerId !== state.drag.pointerId) return
    const line = currentLine()
    const point = canvasPoint(event)
    if (!line || !point || !state.adjusted) return
    const specLine = specLineFor(state.adjusted.spec, line)
    const transform = state.drag.transform ?? makeLineTransform(line, specLine, state.zoom, 20)
    const x = transform.invertX(point.x)
    const moved = moveBoundary(line.segments, state.drag.boundaryIndex, x)
    replaceCurrentLine({ ...line, segments: moved })
    markDirty()
    renderCanvas()
  }

  function zoomBy(multiplier) {
    state.zoom = Math.max(1, Math.min(7, state.zoom * multiplier))
    renderCanvas()
  }

  function fitZoom() {
    const line = currentLine()
    if (!line || !state.adjusted) return
    const specLine = specLineFor(state.adjusted.spec, line)
    const unitTransform = makeLineTransform(line, specLine, 1, 20)
    const units = Math.max(1, unitTransform.width - 40)
    const available = Math.max(240, els.canvasWrap.clientWidth - 28)
    state.zoom = Math.max(1, Math.min(7, available / units))
    renderCanvas()
  }

  function previewParams() {
    return {
      fontSize: Number(els.fontSize.value) || 30,
      color: els.inkColor.value || "#20242c",
      width: Number(els.inkWidth.value) || 1,
    }
  }

  async function ensureProfile() {
    if (!state.adjusted) throw new Error("Extract and adjust ink before compiling.")
    while (state.profileDirty || !state.profileBuffer) {
      if (!state.compilePromise) {
        state.compilePromise = (async () => {
          els.previewStatus.textContent = "Compiling handwriting profile…"
          const revision = state.revision
          const adjustedJson = buildAdjustedExtraction(state.adjusted)
          const buffer = await state.engine.compile(adjustedJson)
          return { buffer, revision }
        })().finally(() => {
          state.compilePromise = null
        })
      }
      const { buffer, revision } = await state.compilePromise
      state.profileBuffer = buffer
      state.profileDirty = revision !== state.revision
      if (!state.profileDirty) {
        els.downloadProfile.disabled = false
        els.previewStatus.textContent = `Profile compiled · ${formatBytes(buffer.byteLength)}`
        return buffer
      }
      els.previewStatus.textContent = "Profile changed while compiling; recompiling…"
    }
    return state.profileBuffer
  }

  async function runPreview() {
    if (state.step !== "preview" || !state.adjusted) return
    const request = ++state.previewRequest
    try {
      await ensureProfile()
      const result = await state.engine.preview(els.previewText.value, previewParams())
      if (request !== state.previewRequest) return
      els.previewOutput.innerHTML = result.svg || ""
      const missing = result.missing ?? []
      els.missing.hidden = missing.length === 0
      els.missing.textContent = missing.length ? `Missing characters: ${missing.join("  ")}` : ""
      if (!result.svg) els.previewStatus.textContent = "The engine returned an empty preview."
    } catch (error) {
      if (request !== state.previewRequest) return
      els.previewOutput.replaceChildren()
      els.previewStatus.textContent = ""
      showError(errorText(error))
    }
  }

  function schedulePreview(delay = 180) {
    window.clearTimeout(state.previewTimer)
    state.previewTimer = window.setTimeout(() => {
      void runPreview()
    }, delay)
  }

  async function downloadProfile() {
    try {
      const buffer = await ensureProfile()
      downloadBuffer("handwriting.oblyxfont", buffer, "application/octet-stream")
    } catch (error) {
      showError(errorText(error))
    }
  }

  async function exportTestPdf() {
    if (!state.engine.supportsExport) return
    els.exportTest.disabled = true
    try {
      await ensureProfile()
      const buffer = await state.engine.export(els.previewText.value, previewParams(), "pdf")
      downloadBuffer("handwriting-test.pdf", buffer, "application/pdf")
    } catch (error) {
      showError(errorText(error))
    } finally {
      els.exportTest.disabled = !state.engine.supportsExport
    }
  }

  els.engineLabel.textContent = state.engine.kind === "wasm" ? "wasm engine" : "mock engine"
  els.engineLabel.title = state.engine.kind === "wasm" ? "Using /worker.js handwriting endpoints" : "Using local sample data; add ?engine=wasm for integration"
  els.sample.hidden = !state.engine.supportsSample
  els.exportTest.disabled = !state.engine.supportsExport
  els.exportTest.title = state.engine.supportsExport ? "Render a test PDF with the compiled profile" : "Test PDF export is wasm-only"

  els.stepButtons.forEach((button) => {
    button.addEventListener("click", () => setStep(button.dataset.step))
  })
  root.querySelectorAll("[data-goto]").forEach((button) => {
    button.addEventListener("click", () => setStep(button.dataset.goto))
  })

  els.downloadTemplate.addEventListener("click", async () => {
    showError()
    try {
      await ensureTemplate()
      if (!state.pdfBuffer) throw new Error("The template PDF is not available yet.")
      downloadBuffer("oblyx-handwriting-template.pdf", state.pdfBuffer, "application/pdf")
    } catch (error) {
      showError(errorText(error))
    }
  })

  els.downloadSpec.addEventListener("click", async () => {
    showError()
    try {
      await ensureTemplate()
      downloadBuffer("oblyx-handwriting-template-spec.json", new TextEncoder().encode(JSON.stringify(state.spec, null, 2)), "application/json")
    } catch (error) {
      showError(errorText(error))
    }
  })

  els.specFile.addEventListener("change", async () => {
    const file = els.specFile.files?.[0]
    els.specFile.value = ""
    if (!file) return
    showError()
    try {
      state.spec = normalizeSpec(await file.text())
      state.customSpec = true
      resetExtraction()
      updateTemplateStatus()
    } catch (error) {
      showError(errorText(error))
    }
  })

  els.toUpload.addEventListener("click", () => setStep("upload"))
  els.notebookFile.addEventListener("change", () => selectNotebook(els.notebookFile.files?.[0]))
  els.clearNotebook.addEventListener("click", resetNotebook)
  els.extract.addEventListener("click", () => void extractInk(false))
  els.sample.addEventListener("click", () => void extractInk(true))

  els.notebookDropzone.addEventListener("dragenter", (event) => {
    event.preventDefault()
    els.notebookDropzone.classList.add("is-over")
  })
  els.notebookDropzone.addEventListener("dragover", (event) => event.preventDefault())
  els.notebookDropzone.addEventListener("dragleave", () => els.notebookDropzone.classList.remove("is-over"))
  els.notebookDropzone.addEventListener("drop", (event) => {
    event.preventDefault()
    els.notebookDropzone.classList.remove("is-over")
    selectNotebook(event.dataTransfer?.files[0])
  })
  els.notebookDropzone.addEventListener("keydown", (event) => {
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault()
      els.notebookFile.click()
    }
  })

  els.lineList.addEventListener("click", (event) => {
    const item = event.target.closest("[data-index]")
    if (item) selectLine(Number(item.dataset.index))
  })

  els.editorPanel.addEventListener("keydown", (event) => {
    if (event.target.closest("textarea, input")) return
    if (event.key === "ArrowDown" || event.key === "ArrowRight") {
      event.preventDefault()
      selectLine(state.currentLineIndex + 1, true)
    } else if (event.key === "ArrowUp" || event.key === "ArrowLeft") {
      event.preventDefault()
      selectLine(state.currentLineIndex - 1, true)
    } else if (event.key === "Enter" && (!event.target.closest("button") || event.target.closest(".hw-line-item"))) {
      event.preventDefault()
      approveCurrent()
    }
  })

  els.canvas.addEventListener("pointerdown", (event) => {
    const boundary = event.target.closest("[data-boundary-index]")
    if (!boundary) return
    event.preventDefault()
    const line = currentLine()
    const specLine = line && state.adjusted ? specLineFor(state.adjusted.spec, line) : null
    state.drag = {
      pointerId: event.pointerId,
      boundaryIndex: Number(boundary.dataset.boundaryIndex),
      transform: line ? makeLineTransform(line, specLine, state.zoom, 20) : null,
    }
    els.canvas.classList.add("is-dragging")
  })

  document.addEventListener("pointermove", (event) => {
    if (!state.drag) return
    event.preventDefault()
    moveDraggedBoundary(event)
  }, { passive: false })

  document.addEventListener("pointerup", (event) => {
    if (!state.drag || event.pointerId !== state.drag.pointerId) return
    state.drag = null
    els.canvas.classList.remove("is-dragging")
    renderLineList()
  })

  document.addEventListener("pointercancel", (event) => {
    if (!state.drag || event.pointerId !== state.drag.pointerId) return
    state.drag = null
    els.canvas.classList.remove("is-dragging")
  })

  els.canvas.addEventListener("click", (event) => {
    const hit = event.target.closest("[data-segment-index]")
    if (!hit || state.drag) return
    const line = currentLine()
    if (!line) return
    replaceCurrentLine(toggleSegmentExcluded(line, Number(hit.dataset.segmentIndex)))
    markDirty()
    renderCanvas()
  })

  els.zoomIn.addEventListener("click", () => zoomBy(1.25))
  els.zoomOut.addEventListener("click", () => zoomBy(0.8))
  els.zoomFit.addEventListener("click", fitZoom)

  root.querySelectorAll("[data-nudge-x], [data-nudge-y]").forEach((button) => {
    button.addEventListener("click", () => {
      const line = currentLine()
      if (!line) return
      replaceCurrentLine(nudgeLine(line, Number(button.dataset.nudgeX ?? 0), Number(button.dataset.nudgeY ?? 0)))
      markDirty()
      renderCanvas()
    })
  })

  els.nudgeReset.addEventListener("click", () => {
    const line = currentLine()
    if (!line) return
    replaceCurrentLine(setLineNudge(line, 0, 0))
    markDirty()
    renderCanvas()
  })

  els.approve.addEventListener("click", approveCurrent)

  for (const input of [els.previewText, els.fontSize, els.inkColor, els.inkWidth]) {
    input.addEventListener("input", () => schedulePreview())
  }
  els.downloadProfile.addEventListener("click", () => void downloadProfile())
  els.exportTest.addEventListener("click", () => void exportTestPdf())

  updateTemplateStatus()
  updateStepButtons()
  void loadTemplate()
}
