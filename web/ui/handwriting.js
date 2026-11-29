import { createHwEngine } from "./hwengine.js"
import {
  availableLanguageEntries,
  fontNamesForLanguages,
  normalizeLanguageList,
  readStoredLanguages,
  writeStoredLanguages,
} from "./hwlanguages.js"
import {
  adjustLineMetrics,
  boundariesOf,
  buildAdjustedExtraction,
  createAdjustedExtraction,
  guideLevels,
  makeLineTransform,
  mergeSegmentedLine,
  moveBoundary,
  normalizeSpec,
  normalizeTemplateOptions,
  nudgeLine,
  proposeSegmentsForTranscript,
  round1,
  setLineNudge,
  setLineSkipped,
  setLineTranscript,
  toggleSegmentExcluded,
  wordSpansFor,
} from "./hwmodel.js"

const SVGNS = "http://www.w3.org/2000/svg"
const steps = ["template", "upload", "editor", "preview"]

function formatBytes(bytes) {
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`
}

function unicodeEscape(ch) {
  const code = ch?.codePointAt?.(0) ?? 0
  return `U+${code.toString(16).toUpperCase().padStart(code > 0xffff ? 6 : 4, "0")}`
}

function missingCharacterLabel(ch) {
  const code = ch?.codePointAt?.(0) ?? 0
  if (!ch || code < 32 || (code >= 0x7f && code < 0xa0)) return unicodeEscape(ch)
  return code > 126 ? `${ch} ${unicodeEscape(ch)}` : ch
}

function segmentCharacterLabel(ch) {
  const code = ch?.codePointAt?.(0) ?? 0
  if (ch === " ") return "␣"
  if (!ch || code < 32 || (code >= 0x7f && code < 0xa0)) return unicodeEscape(ch)
  return ch
}

function wideGlyph(ch) {
  return /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}\uFF00-\uFFEF]/u.test(ch ?? "")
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

function browserStorage() {
  try {
    return globalThis.localStorage
  } catch {
    return null
  }
}

export function initHandwriting() {
  const root = document.querySelector("#handwriting-view")
  if (!root) return

  const els = {
    engineLabel: root.querySelector("#hw-engine-label"),
    error: root.querySelector("#hw-error"),
    stepButtons: [...root.querySelectorAll(".hw-step")],
    panels: [...root.querySelectorAll("[data-panel]")],
    useTemplate: root.querySelector("#hw-use-template"),
    useFreeform: root.querySelector("#hw-use-freeform"),
    templateSettings: root.querySelector("#hw-template-settings"),
    paperStyle: root.querySelector("#hw-paper-style"),
    paperSpacing: root.querySelector("#hw-paper-spacing"),
    textSource: root.querySelector("#hw-text-source"),
    languageGrid: root.querySelector("#hw-language-grid"),
    languageStatus: root.querySelector("#hw-language-status"),
    customTextWrap: root.querySelector("#hw-custom-text-wrap"),
    customText: root.querySelector("#hw-custom-text"),
    regenerateTemplate: root.querySelector("#hw-regenerate-template"),
    downloadTemplate: root.querySelector("#hw-download-template"),
    downloadSpec: root.querySelector("#hw-download-spec"),
    specFile: root.querySelector("#hw-spec-file"),
    templateStatus: root.querySelector("#hw-template-status"),
    toUpload: root.querySelector("#hw-to-upload"),
    modeTemplate: root.querySelector("#hw-mode-template"),
    modeFreeform: root.querySelector("#hw-mode-freeform"),
    uploadCopy: root.querySelector("#hw-upload-copy"),
    dropTitle: root.querySelector("#hw-drop-title"),
    dropHint: root.querySelector("#hw-drop-hint"),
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
    compileStatus: root.querySelector("#hw-compile-status"),
    approveAll: root.querySelector("#hw-approve-all"),
    lineList: root.querySelector("#hw-line-list"),
    editorPanel: root.querySelector("#hw-panel-editor"),
    zoomIn: root.querySelector("#hw-zoom-in"),
    zoomOut: root.querySelector("#hw-zoom-out"),
    zoomFit: root.querySelector("#hw-zoom-fit"),
    metricValue: root.querySelector("#hw-metric-value"),
    nudgeReset: root.querySelector("#hw-nudge-reset"),
    nudgeValue: root.querySelector("#hw-nudge-value"),
    skip: root.querySelector("#hw-skip"),
    approve: root.querySelector("#hw-approve"),
    transcript: root.querySelector("#hw-transcript"),
    segment: root.querySelector("#hw-segment"),
    transcriptStatus: root.querySelector("#hw-transcript-status"),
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
    captureMode: "template",
    templateOptions: normalizeTemplateOptions({
      languages: readStoredLanguages(browserStorage()) ?? undefined,
    }),
    templateToken: 0,
    spec: null,
    pdfBuffer: null,
    customSpec: false,
    notebookFile: null,
    extraction: null,
    adjusted: null,
    approvals: new Map(),
    segmentTokens: new Map(),
    segmenting: new Set(),
    segmentNotes: new Map(),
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

  function replaceLineById(lineId, nextLine) {
    if (!state.adjusted) return
    const index = state.adjusted.lines.findIndex((line) => line.lineId === lineId)
    if (index >= 0) state.adjusted.lines[index] = nextLine
  }

  function approved(line) {
    return Boolean(line && state.approvals.get(line.lineId))
  }

  function transcriptLength(line) {
    return [...(line?.transcript ?? "")].length
  }

  function lineReady(line) {
    return Boolean(
      line
      && !line.skipped
      && line.transcript.trim()
      && Array.isArray(line.segments)
      && line.segments.length > 0
      && line.segments.length === transcriptLength(line),
    )
  }

  function activeLines() {
    return state.adjusted?.lines.filter((line) => !line.skipped) ?? []
  }

  function lineAttentionLabel(line, index) {
    return `line ${index + 1} (${line.lineId}, page ${line.page})`
  }

  function compileReadiness() {
    const blockers = []
    const empty = []
    const active = activeLines()
    let usable = 0
    state.adjusted?.lines.forEach((line, index) => {
      if (line.skipped) return
      const label = lineAttentionLabel(line, index)
      const transcript = line.transcript.trim()
      if (!transcript) {
        empty.push(label)
        return
      }
      if (!Array.isArray(line.segments) || line.segments.length === 0) {
        blockers.push(`${label}: needs character splits`)
        return
      }
      const chars = transcriptLength(line)
      if (line.segments.length !== chars) {
        blockers.push(`${label}: transcript has ${chars} characters but ${line.segments.length} splits`)
        return
      }
      usable++
    })
    if (state.adjusted && active.length === 0) {
      blockers.push("all detected lines are skipped")
    } else if (state.adjusted && usable === 0 && blockers.length === 0) {
      blockers.push("no usable segmented transcript lines")
    }
    return { blockers, empty, usable }
  }

  function summarizeAttention(items) {
    const shown = items.slice(0, 4).join("; ")
    const remaining = items.length - 4
    return remaining > 0 ? `${shown}; and ${remaining} more` : shown
  }

  function compileBlockerMessage(blockers) {
    return `Compile disabled: ${summarizeAttention(blockers)}. Correct the transcript, choose Propose splits, or skip the line.`
  }

  function emptyTranscriptMessage(empty) {
    const noun = empty.length === 1 ? "line" : "lines"
    return `${empty.length} unskipped ${noun} with empty transcripts will not train the profile: ${summarizeAttention(empty)}. Transcribe or skip them so their ink is not wasted.`
  }

  function renderCompileStatus() {
    if (!state.adjusted) {
      els.compileStatus.hidden = true
      els.compileStatus.textContent = ""
      updateStepButtons()
      return
    }
    const readiness = compileReadiness()
    const blocked = readiness.blockers.length > 0
    if (blocked) {
      const emptyNote = readiness.empty.length ? ` ${emptyTranscriptMessage(readiness.empty)}` : ""
      els.compileStatus.textContent = `${compileBlockerMessage(readiness.blockers)}${emptyNote}`
      els.compileStatus.hidden = false
    } else if (readiness.empty.length) {
      els.compileStatus.textContent = emptyTranscriptMessage(readiness.empty)
      els.compileStatus.hidden = false
    } else {
      els.compileStatus.textContent = ""
      els.compileStatus.hidden = true
    }
    for (const button of root.querySelectorAll("[data-goto='preview']")) button.disabled = blocked
    els.downloadProfile.disabled = blocked
    els.exportTest.disabled = !state.engine.supportsExport || blocked
    updateStepButtons()
  }

  function approvedCount() {
    return activeLines().filter((line) => approved(line)).length
  }

  function markDirty(line = currentLine()) {
    if (line) state.approvals.set(line.lineId, false)
    state.profileDirty = true
    state.revision++
  }

  function canAccess(step) {
    if (step === "template" || step === "upload") return true
    if (!state.adjusted) return false
    if (step === "preview") return compileReadiness().blockers.length === 0
    return true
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
      const pages = new Set(state.spec.blocks.map((block) => block.page)).size
      els.templateStatus.textContent = `${kind} ready · ${state.spec.blocks.length} paragraph${state.spec.blocks.length === 1 ? "" : "s"} on ${pages} page${pages === 1 ? "" : "s"} · ${state.spec.paper.style}/${state.spec.options.spacing}`
    } else {
      els.templateStatus.textContent = "Loading template…"
    }
    els.toUpload.disabled = state.captureMode === "template" && !state.spec
    els.downloadSpec.disabled = !state.spec
    updateStepButtons()
  }

  function resetExtraction() {
    state.extraction = null
    state.adjusted = null
    state.approvals.clear()
    state.segmentTokens.clear()
    state.segmenting.clear()
    state.segmentNotes.clear()
    state.currentLineIndex = 0
    state.profileBuffer = null
    state.profileDirty = true
    state.revision++
    state.compilePromise = null
    els.compileStatus.hidden = true
    els.compileStatus.textContent = ""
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

  function selectedSegment(container) {
    return container.querySelector(".segment.is-active")?.dataset.value ?? ""
  }

  function selectSegment(container, value) {
    for (const button of container.querySelectorAll(".segment")) {
      const selected = button.dataset.value === value
      button.classList.toggle("is-active", selected)
      button.setAttribute("aria-pressed", String(selected))
    }
  }

  function languageInputs() {
    return [...els.languageGrid.querySelectorAll("input[data-language]")]
  }

  function syncLanguageOptions() {
    const inputs = languageInputs()
    for (const input of inputs) input.checked = state.templateOptions.languages.includes(input.dataset.language)
    const checked = inputs.filter((input) => input.checked)
    for (const input of inputs) input.disabled = checked.length <= 1 && input.checked
  }

  function renderLanguageOptions() {
    els.languageGrid.replaceChildren()
    for (const entry of availableLanguageEntries()) {
      const label = document.createElement("label")
      label.className = "hw-language-toggle"
      label.title = `${entry.label} requires ${entry.fonts.join(", ")}`
      const input = document.createElement("input")
      input.type = "checkbox"
      input.dataset.language = entry.code
      input.checked = state.templateOptions.languages.includes(entry.code)
      const copy = document.createElement("span")
      copy.className = "hw-language-copy"
      const name = document.createElement("span")
      name.className = "hw-language-name"
      name.textContent = entry.label
      const fonts = document.createElement("span")
      fonts.className = "hw-language-font"
      fonts.textContent = entry.fonts.join(" · ")
      copy.append(name, fonts)
      label.append(input, copy)
      els.languageGrid.append(label)
    }
    syncLanguageOptions()
  }

  function selectedTemplateLanguages() {
    const checked = languageInputs().filter((input) => input.checked).map((input) => input.dataset.language)
    return normalizeLanguageList(checked.length ? checked : state.templateOptions.languages)
  }

  function persistLanguages(languages) {
    state.templateOptions = {
      ...state.templateOptions,
      languages: writeStoredLanguages(browserStorage(), languages),
    }
    syncLanguageOptions()
  }

  function templateOptionsFromUi() {
    return normalizeTemplateOptions({
      paper: selectedSegment(els.paperStyle),
      spacing: selectedSegment(els.paperSpacing),
      text_source: selectedSegment(els.textSource),
      custom_text: els.customText.value,
      languages: selectedTemplateLanguages(),
    })
  }

  function syncTemplateOptionVisibility() {
    els.customTextWrap.hidden = selectedSegment(els.textSource) !== "custom"
  }

  async function loadTemplate() {
    const token = ++state.templateToken
    updateTemplateStatus("Creating copy paper…")
    try {
      const template = await state.engine.getTemplate(state.templateOptions)
      if (token !== state.templateToken) return
      state.pdfBuffer = template.pdfBuffer
      if (!state.customSpec) state.spec = template.spec
      updateTemplateStatus()
    } catch (error) {
      if (token !== state.templateToken) return
      updateTemplateStatus(state.engine.kind === "wasm"
        ? "The wasm template endpoint is not available yet. Upload a v2 spec JSON or use mock mode."
        : "Could not create the mock template.")
      if (state.engine.kind === "mock") showError(errorText(error))
    }
  }

  async function regenerateTemplate() {
    state.templateOptions = templateOptionsFromUi()
    syncTemplateOptionVisibility()
    if (state.templateOptions.text_source === "custom" && !state.templateOptions.custom_text.trim()) {
      state.customSpec = false
      state.spec = null
      state.pdfBuffer = null
      resetExtraction()
      updateTemplateStatus("Paste at least one paragraph, then choose Update template.")
      return
    }
    state.customSpec = false
    resetExtraction()
    await loadTemplate()
  }

  async function ensureTemplate() {
    if (!state.spec) await loadTemplate()
    if (!state.spec) throw new Error("No template spec is loaded.")
  }

  function setChoice(button, active) {
    button.classList.toggle("is-active", active)
    button.setAttribute("aria-pressed", String(active))
  }

  function syncCaptureModeUi() {
    const templateMode = state.captureMode === "template"
    for (const button of [els.useTemplate, els.modeTemplate]) setChoice(button, templateMode)
    for (const button of [els.useFreeform, els.modeFreeform]) setChoice(button, !templateMode)
    els.templateSettings.hidden = !templateMode
    els.uploadCopy.innerHTML = templateMode
      ? "Export the written copy paper as a <code>.ntb</code> or <code>.goodnotes</code> file and choose it here. The notebook never leaves your device."
      : "Choose any existing <code>.ntb</code> or <code>.goodnotes</code> notebook — real notes are fine. Ink lines are detected without a template, and transcripts start empty."
    els.dropTitle.textContent = templateMode ? "Choose the filled copy-paper notebook" : "Choose any existing notebook"
    els.dropHint.textContent = templateMode ? ".goodnotes or .ntb exported after copying" : ".goodnotes or .ntb · no template needed"
    els.extract.textContent = templateMode ? "Extract copy-paper ink" : "Detect ink lines"
    els.sample.textContent = templateMode ? "Use sample copy ink" : "Use sample notebook"
    if (state.notebookFile) {
      els.notebookSize.textContent = `${formatBytes(state.notebookFile.size)} · ${templateMode ? "filled copy paper" : "existing notebook"}`
    }
    updateTemplateStatus()
  }

  function setCaptureMode(mode, navigate = false) {
    if (!["template", "freeform"].includes(mode)) return
    if (state.captureMode !== mode) {
      state.captureMode = mode
      resetNotebook()
      resetExtraction()
    }
    syncCaptureModeUi()
    if (navigate) setStep("upload")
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
    els.notebookSize.textContent = `${formatBytes(file.size)} · ${state.captureMode === "template" ? "filled copy paper" : "existing notebook"}`
    els.notebookDropzone.hidden = true
    els.notebookRow.hidden = false
    els.uploadStatus.textContent = state.captureMode === "template" ? "Ready to extract." : "Ready to detect ink lines."
  }

  async function extractInk(useSample) {
    if (state.busy) return
    showError()
    const templateMode = state.captureMode === "template"
    if (templateMode && !state.spec) {
      showError("Create or upload the copy-paper spec before extracting ink.")
      return
    }
    if (useSample && !state.engine.supportsSample) {
      showError("Sample ink is only available with the mock engine.")
      return
    }
    if (!useSample && !state.notebookFile) {
      showError("Choose a notebook first, or use sample ink in mock mode.")
      return
    }
    state.busy = true
    els.extract.disabled = true
    els.sample.disabled = true
    els.uploadStatus.textContent = useSample
      ? (templateMode ? "Creating sample copy-paper extraction…" : "Creating sample notebook extraction…")
      : (templateMode ? "Extracting ink from copy paper…" : "Detecting ink lines in notebook…")
    try {
      const extraction = await state.engine.extract(
        useSample ? null : state.notebookFile,
        templateMode ? state.spec : null,
      )
      state.extraction = extraction
      state.adjusted = createAdjustedExtraction(extraction)
      if (!state.adjusted.lines.length) throw new Error("The extraction did not detect any ink lines.")
      state.approvals.clear()
      state.segmentTokens.clear()
      state.segmenting.clear()
      state.segmentNotes.clear()
      for (const line of state.adjusted.lines) state.approvals.set(line.lineId, false)
      state.currentLineIndex = 0
      state.profileBuffer = null
      state.profileDirty = true
      state.revision++
      const empty = state.adjusted.lines.filter((line) => !line.transcript).length
      els.uploadStatus.textContent = templateMode
        ? `Detected ${state.adjusted.lines.length} ink lines with positional transcripts.`
        : `Detected ${state.adjusted.lines.length} ink lines · ${empty} need transcripts.`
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
      els.approveAll.disabled = true
      return
    }
    const active = activeLines()
    const done = approvedCount()
    const skipped = state.adjusted.lines.length - active.length
    const empty = compileReadiness().empty.length
    els.progress.textContent = `${done}/${active.length} approved${skipped ? ` · ${skipped} skipped` : ""}${empty ? ` · ${empty} empty` : ""}`
    const line = currentLine()
    els.approve.disabled = !line || line.skipped || !lineReady(line) || approved(line)
    els.approve.textContent = line && approved(line) ? "Approved" : "Approve line"
    els.approveAll.disabled = !active.some((candidate) => lineReady(candidate) && !approved(candidate))
    renderCompileStatus()
  }

  function lineStatusText(line) {
    if (line.skipped) return "–"
    if (approved(line)) return "✓"
    if (Array.isArray(line.segments)) return "◦"
    if (line.transcript) return "…"
    return "!"
  }

  function renderLineList() {
    els.lineList.replaceChildren()
    if (!state.adjusted) return
    state.adjusted.lines.forEach((line, index) => {
      const item = document.createElement("button")
      item.type = "button"
      item.className = "hw-line-item"
      item.dataset.index = String(index)
      item.setAttribute("role", "option")
      item.setAttribute("aria-selected", String(index === state.currentLineIndex))
      item.classList.toggle("is-active", index === state.currentLineIndex)
      item.classList.toggle("is-approved", approved(line))
      item.classList.toggle("is-skipped", line.skipped)
      item.classList.toggle("is-empty", !line.transcript && !line.skipped)

      const status = document.createElement("span")
      status.className = "hw-line-status"
      status.textContent = lineStatusText(line)
      const text = document.createElement("span")
      text.className = "hw-line-copy"
      const title = document.createElement("span")
      title.className = "hw-line-title"
      title.textContent = `Line ${index + 1} · p${line.page}`
      const snippet = document.createElement("span")
      snippet.className = "hw-line-snippet"
      snippet.textContent = line.skipped
        ? "Skipped — excluded from profile"
        : line.transcript || "No transcript yet"
      text.append(title, snippet)
      item.append(status, text)
      els.lineList.append(item)
    })
    renderProgress()
  }

  function signed1(value) {
    const rounded = round1(value)
    return `${rounded >= 0 ? "+" : ""}${rounded}`
  }

  function updateNudgeLabel() {
    const line = currentLine()
    els.nudgeValue.textContent = line ? `dx ${round1(line.dx)} · dy ${round1(line.dy)}` : "dx 0 · dy 0"
    els.metricValue.textContent = line ? `base ${signed1(line.baseline_adjust)} · xh ${round1(line.x_height)}` : "base +0 · xh 0"
  }

  function transcriptStatusText(line) {
    if (!line) return ""
    if (line.skipped) return "Skipped lines are excluded from the compiled profile."
    if (state.segmenting.has(line.lineId)) return "Proposing character splits…"
    const note = state.segmentNotes.get(line.lineId)
    if (!line.transcript) return state.captureMode === "freeform"
      ? "Type exactly what this ink line says, then press Enter."
      : "The positional prefill is empty for this line. Type the transcript, then press Enter."
    if (!Array.isArray(line.segments)) return state.captureMode === "template"
      ? "Check the positional transcript, correct it if needed, then press Enter or Propose splits."
      : "Transcript saved. Press Enter or Propose splits to segment it."
    if (note) return `${note} Adjust the approximate boundaries before approving.`
    return `${line.segments.length} character splits proposed. Adjust boundaries or approve the line.`
  }

  function syncTranscriptControls(force = false) {
    const line = currentLine()
    const disabled = !line || line.skipped
    els.transcript.disabled = disabled
    els.segment.disabled = disabled || state.segmenting.has(line?.lineId)
    els.skip.textContent = line?.skipped ? "Include line" : "Skip line"
    els.skip.setAttribute("aria-pressed", String(Boolean(line?.skipped)))
    if (!line) {
      els.transcript.value = ""
      els.transcript.dataset.lineId = ""
      els.transcriptStatus.textContent = ""
      return
    }
    const editing = document.activeElement === els.transcript && els.transcript.dataset.lineId === line.lineId
    if (force || !editing) {
      els.transcript.value = line.transcript
      els.transcript.dataset.lineId = line.lineId
    }
    els.transcriptStatus.textContent = transcriptStatusText(line)
  }

  function addGuides(svg, transform, line) {
    const guides = guideLevels(line)
    const entries = [
      [guides.ascender, "#d7dce4", 1, "5 5"],
      [guides.xHeight, "#b9c2cf", 1, "4 4"],
      [0, "#798391", 1.4, ""],
      [guides.descender, "#d7dce4", 1, "5 5"],
    ]
    for (const [level, color, width, dash] of entries) {
      const y = transform.projectY(level)
      const guide = svgElement("line", {
        x1: transform.pad,
        x2: transform.width - transform.pad,
        y1: y,
        y2: y,
        stroke: color,
        "stroke-width": width,
        class: "hw-guide",
      }, svg)
      if (dash) guide.setAttribute("stroke-dasharray", dash)
    }
  }

  function addWordBackgrounds(svg, line, transform) {
    if (!Array.isArray(line.segments)) return
    const words = line.words.length ? line.words : wordSpansFor(line.transcript)
    words.forEach((word, index) => {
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
    if (!line || !state.adjusted) {
      syncTranscriptControls()
      return
    }
    const transform = state.drag?.transform ?? makeLineTransform(line, null, state.zoom, 20)
    els.canvas.setAttribute("width", String(Math.ceil(transform.width)))
    els.canvas.setAttribute("height", String(Math.ceil(transform.height)))
    els.canvas.setAttribute("viewBox", `0 0 ${Math.ceil(transform.width)} ${Math.ceil(transform.height)}`)
    els.canvas.style.width = `${Math.ceil(transform.width)}px`
    els.canvas.style.height = `${Math.ceil(transform.height)}px`
    els.canvas.classList.toggle("is-skipped", line.skipped)

    els.linePrompt.textContent = `Page ${line.page} · ${line.lineId}`
    const warning = line.warnings.join(" ")
    els.lineWarning.textContent = warning
    els.lineWarning.hidden = !warning

    addHatchDefs(els.canvas)
    svgElement("rect", { width: transform.width, height: transform.height, fill: "#fffdf8", rx: 8 }, els.canvas)
    addWordBackgrounds(els.canvas, line, transform)
    addGuides(els.canvas, transform, line)
    addInk(els.canvas, line, transform)

    if (!Array.isArray(line.segments)) {
      const message = svgElement("text", {
        x: transform.width / 2,
        y: 22,
        "text-anchor": "middle",
        class: "hw-canvas-note",
      }, els.canvas)
      message.textContent = line.skipped ? "line skipped" : "commit a transcript to propose character splits"
    }

    for (const [index, segment] of (line.segments ?? []).entries()) {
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

    for (const [index, segment] of (line.segments ?? []).entries()) {
      const x0 = transform.projectX(segment.x0)
      const x1 = transform.projectX(segment.x1)
      const center = (x0 + x1) / 2
      const label = svgElement("text", {
        x: center,
        y: transform.height - 8,
        "text-anchor": "middle",
        class: `hw-letter${segment.excluded ? " is-excluded" : ""}`,
      }, els.canvas)
      label.textContent = segmentCharacterLabel(segment.ch)
      const labelWidth = x1 - x0
      if (wideGlyph(segment.ch) && labelWidth < 17) {
        label.setAttribute("font-size", String(Math.max(6.5, Math.min(10, labelWidth * 0.68))))
        label.setAttribute("textLength", String(Math.max(5, labelWidth - 2)))
        label.setAttribute("lengthAdjust", "spacingAndGlyphs")
      }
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
    syncTranscriptControls()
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
    els.transcript.dataset.lineId = ""
    renderEditor()
    syncTranscriptControls(true)
    if (focus) els.lineList.querySelector(`[data-index="${next}"]`)?.focus()
  }

  function approveCurrent() {
    const line = currentLine()
    if (!line || !state.adjusted || !lineReady(line)) return
    state.approvals.set(line.lineId, true)
    const next = state.adjusted.lines.findIndex((candidate) => !candidate.skipped && !approved(candidate))
    if (next >= 0) {
      state.currentLineIndex = next
      els.transcript.dataset.lineId = ""
    }
    renderEditor()
    syncTranscriptControls(true)
  }

  function approveAllSegmented() {
    if (!state.adjusted) return
    for (const line of state.adjusted.lines) {
      if (lineReady(line)) state.approvals.set(line.lineId, true)
    }
    renderEditor()
  }

  function nextSegmentToken(lineId) {
    const token = (state.segmentTokens.get(lineId) ?? 0) + 1
    state.segmentTokens.set(lineId, token)
    return token
  }

  async function commitTranscript(force = false) {
    const line = currentLine()
    if (!line || line.skipped || !state.adjusted) return
    const transcript = els.transcript.value.trim()
    if (!transcript) {
      if (line.transcript || Array.isArray(line.segments)) {
        const cleared = setLineTranscript(line, "")
        replaceCurrentLine(cleared)
        state.segmentNotes.delete(line.lineId)
        markDirty(cleared)
        renderEditor()
      }
      return
    }
    if (!force && transcript === line.transcript && Array.isArray(line.segments)) return
    if (!force && transcript === line.transcript && state.segmenting.has(line.lineId)) return

    const updated = setLineTranscript(line, transcript)
    replaceCurrentLine(updated)
    state.segmentNotes.delete(line.lineId)
    markDirty(updated)
    const token = nextSegmentToken(line.lineId)
    state.segmenting.add(line.lineId)
    renderEditor()

    try {
      const segmented = await state.engine.segmentLine(updated)
      if (state.segmentTokens.get(line.lineId) !== token || !state.adjusted) return
      const latest = state.adjusted.lines.find((candidate) => candidate.lineId === line.lineId) ?? updated
      const merged = mergeSegmentedLine(latest, segmented)
      replaceLineById(line.lineId, merged)
      state.segmentNotes.delete(line.lineId)
      markDirty(merged)
    } catch {
      if (state.segmentTokens.get(line.lineId) !== token || !state.adjusted) return
      const latest = state.adjusted.lines.find((candidate) => candidate.lineId === line.lineId) ?? updated
      const fallback = {
        ...latest,
        transcript,
        segments: proposeSegmentsForTranscript(latest, transcript),
        words: wordSpansFor(transcript),
      }
      replaceLineById(line.lineId, fallback)
      state.segmentNotes.set(line.lineId, "Segmentation endpoint unavailable; using approximate proportional splits.")
      markDirty(fallback)
    } finally {
      if (state.segmentTokens.get(line.lineId) === token) state.segmenting.delete(line.lineId)
      renderEditor()
    }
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
    if (!line || !point || !state.adjusted || !Array.isArray(line.segments)) return
    const transform = state.drag.transform ?? makeLineTransform(line, null, state.zoom, 20)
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
    const unitTransform = makeLineTransform(line, null, 1, 20)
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
    const readiness = compileReadiness()
    if (readiness.blockers.length) throw new Error(compileBlockerMessage(readiness.blockers))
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
      els.missing.textContent = missing.length ? `Missing characters: ${missing.map(missingCharacterLabel).join("  ")}` : ""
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
    button.addEventListener("click", () => {
      if (button.dataset.goto === "preview") {
        const readiness = compileReadiness()
        if (readiness.blockers.length) {
          showError(compileBlockerMessage(readiness.blockers))
          return
        }
      }
      setStep(button.dataset.goto)
    })
  })

  els.useTemplate.addEventListener("click", () => setCaptureMode("template"))
  els.useFreeform.addEventListener("click", () => setCaptureMode("freeform", true))
  els.modeTemplate.addEventListener("click", () => setCaptureMode("template"))
  els.modeFreeform.addEventListener("click", () => setCaptureMode("freeform"))

  for (const container of [els.paperStyle, els.paperSpacing]) {
    container.addEventListener("click", (event) => {
      const button = event.target.closest(".segment")
      if (!button) return
      selectSegment(container, button.dataset.value)
      void regenerateTemplate()
    })
  }
  els.textSource.addEventListener("click", (event) => {
    const button = event.target.closest(".segment")
    if (!button) return
    selectSegment(els.textSource, button.dataset.value)
    syncTemplateOptionVisibility()
    void regenerateTemplate()
  })
  els.languageGrid.addEventListener("change", (event) => {
    const input = event.target.closest("input[data-language]")
    if (!input) return
    const checked = languageInputs().filter((candidate) => candidate.checked)
    if (!checked.length) {
      input.checked = true
      els.languageStatus.textContent = "Keep at least one language selected."
      syncLanguageOptions()
      return
    }
    const languages = checked.map((candidate) => candidate.dataset.language)
    persistLanguages(languages)
    const fonts = fontNamesForLanguages(languages)
    els.languageStatus.textContent = fonts.length > 1 ? `Fonts: ${fonts.join(" + ")}` : ""
    void regenerateTemplate()
  })
  els.customText.addEventListener("change", () => void regenerateTemplate())
  els.regenerateTemplate.addEventListener("click", () => void regenerateTemplate())

  els.downloadTemplate.addEventListener("click", async () => {
    showError()
    try {
      await ensureTemplate()
      if (!state.pdfBuffer) throw new Error("The template PDF is not available yet.")
      downloadBuffer("oblyx-natural-copy-template.pdf", state.pdfBuffer, "application/pdf")
    } catch (error) {
      showError(errorText(error))
    }
  })

  els.downloadSpec.addEventListener("click", async () => {
    showError()
    try {
      await ensureTemplate()
      downloadBuffer("oblyx-natural-copy-spec.json", new TextEncoder().encode(JSON.stringify(state.spec, null, 2)), "application/json")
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
      setCaptureMode("template")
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

  els.transcript.addEventListener("keydown", (event) => {
    if (event.key !== "Enter") return
    event.preventDefault()
    void commitTranscript()
  })
  els.transcript.addEventListener("blur", () => void commitTranscript())
  els.segment.addEventListener("click", () => void commitTranscript(true))

  els.canvas.addEventListener("pointerdown", (event) => {
    const boundary = event.target.closest("[data-boundary-index]")
    if (!boundary) return
    event.preventDefault()
    const line = currentLine()
    state.drag = {
      pointerId: event.pointerId,
      boundaryIndex: Number(boundary.dataset.boundaryIndex),
      transform: line ? makeLineTransform(line, null, state.zoom, 20) : null,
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
    if (!line || line.skipped) return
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
      if (!line || line.skipped) return
      replaceCurrentLine(nudgeLine(line, Number(button.dataset.nudgeX ?? 0), Number(button.dataset.nudgeY ?? 0)))
      markDirty()
      renderCanvas()
    })
  })

  els.nudgeReset.addEventListener("click", () => {
    const line = currentLine()
    if (!line || line.skipped) return
    replaceCurrentLine(setLineNudge(line, 0, 0))
    markDirty()
    renderCanvas()
  })

  root.querySelectorAll("[data-baseline-delta], [data-xheight-delta]").forEach((button) => {
    button.addEventListener("click", () => {
      const line = currentLine()
      if (!line || line.skipped) return
      replaceCurrentLine(adjustLineMetrics(line, {
        baselineDelta: Number(button.dataset.baselineDelta ?? 0),
        xHeightDelta: Number(button.dataset.xheightDelta ?? 0),
      }))
      markDirty()
      renderCanvas()
    })
  })

  els.skip.addEventListener("click", () => {
    const line = currentLine()
    if (!line) return
    const next = setLineSkipped(line, !line.skipped)
    replaceCurrentLine(next)
    if (next.skipped) state.segmentNotes.delete(next.lineId)
    markDirty(next)
    renderEditor()
  })

  els.approve.addEventListener("click", approveCurrent)
  els.approveAll.addEventListener("click", approveAllSegmented)

  for (const input of [els.previewText, els.fontSize, els.inkColor, els.inkWidth]) {
    input.addEventListener("input", () => schedulePreview())
  }
  els.downloadProfile.addEventListener("click", () => void downloadProfile())
  els.exportTest.addEventListener("click", () => void exportTestPdf())

  renderLanguageOptions()
  selectSegment(els.paperStyle, state.templateOptions.paper)
  selectSegment(els.paperSpacing, state.templateOptions.spacing)
  selectSegment(els.textSource, state.templateOptions.text_source)
  syncTemplateOptionVisibility()
  syncCaptureModeUi()
  updateTemplateStatus()
  updateStepButtons()
  void loadTemplate()
}
