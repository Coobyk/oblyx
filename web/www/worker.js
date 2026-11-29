// Web Worker: owns the oblyx WASM instance so the UI thread stays responsive.
// Plain classic worker — no imports, wasm fetched from the same directory.

let W; // WebAssembly.Instance.exports
let mem;

const dec = new TextDecoder();
const enc = new TextEncoder();

function outBytes() {
  // wasm pointers/lengths are i32 on the JS side: `>>> 0` reinterprets them
  // as u32 so buffers living above the 2 GiB mark don't turn negative.
  const p = W.oblyx_out_ptr() >>> 0;
  const n = W.oblyx_out_len() >>> 0;
  const bytes = new Uint8Array(mem.buffer, p, n).slice();
  W.oblyx_out_clear();
  return bytes;
}

function outText() {
  return dec.decode(outBytes());
}

function base64Bytes(base64) {
  const binary = atob(base64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
  return bytes;
}

function parseMaybeJson(text, label) {
  try {
    return JSON.parse(text || "{}");
  } catch (err) {
    throw new Error(`invalid ${label}: ${err && err.message ? err.message : String(err)}`);
  }
}

// Input-taking exports consume the buffer (no double free).
function withInput(bytes, fn) {
  const p = W.oblyx_alloc(bytes.length) >>> 0;
  new Uint8Array(mem.buffer, p, bytes.length).set(bytes);
  return fn(p, bytes.length);
}

function bytesView(bytes) {
  if (bytes instanceof ArrayBuffer) return new Uint8Array(bytes);
  if (ArrayBuffer.isView(bytes)) return new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  throw new Error("font bytes must be an ArrayBuffer or typed array");
}

// ABI frame for oblyx_hw_font_add: u16LE UTF-8 name length, name bytes, then
// the compressed font bytes exactly as fetched. Keeping this tiny and pure
// makes the integration byte layout directly testable outside a worker.
function frameFontInput(name, fontBytes) {
  const nameBytes = enc.encode(String(name ?? ""));
  if (!nameBytes.length) throw new Error("font name is empty");
  if (nameBytes.length > 0xffff) throw new Error("font name is too long");
  const bytes = bytesView(fontBytes);
  const frame = new Uint8Array(2 + nameBytes.length + bytes.length);
  new DataView(frame.buffer).setUint16(0, nameBytes.length, true);
  frame.set(nameBytes, 2);
  frame.set(bytes, 2 + nameBytes.length);
  return frame;
}

globalThis.oblyxFrameFontInput = frameFontInput;

const fontBytesCache = new Map();
const wasmFonts = new Set();

function normalizeFontAssets(raw) {
  const assets = [];
  for (const item of Array.isArray(raw) ? raw : []) {
    const asset = typeof item === "string" ? { name: item } : item;
    const name = String(asset?.name ?? "").trim();
    if (!name) continue;
    if (assets.some((candidate) => candidate.name === name)) continue;
    assets.push({
      name,
      url: String(asset?.url ?? `fonts/${name}.ttf.gz`),
    });
  }
  return assets;
}

function sameFontSet(assets) {
  if (assets.length !== wasmFonts.size) return false;
  return assets.every((asset) => wasmFonts.has(asset.name));
}

async function fetchFontBytes(asset) {
  if (fontBytesCache.has(asset.url)) return fontBytesCache.get(asset.url);
  const response = await fetch(asset.url);
  if (!response.ok) {
    throw new Error(`font ${asset.name} is missing at ${asset.url} (HTTP ${response.status}); font assets are not integrated yet`);
  }
  const bytes = await response.arrayBuffer();
  if (!bytes.byteLength) throw new Error(`font ${asset.name} at ${asset.url} is empty`);
  fontBytesCache.set(asset.url, bytes);
  return bytes;
}

function requireFontExports() {
  if (typeof W?.oblyx_hw_font_add !== "function" || typeof W?.oblyx_hw_fonts_clear !== "function") {
    throw new Error("this wasm build does not expose oblyx_hw_font_add/oblyx_hw_fonts_clear yet");
  }
}

async function ensureWasmFonts(rawAssets, rawLanguages = []) {
  const assets = normalizeFontAssets(rawAssets);
  const languages = [...new Set((Array.isArray(rawLanguages) ? rawLanguages : []).map(String))];
  const added = [];
  let cleared = false;
  if (!sameFontSet(assets)) {
    requireFontExports();
    W.oblyx_hw_fonts_clear();
    wasmFonts.clear();
    cleared = true;
    for (const asset of assets) {
      const bytes = await fetchFontBytes(asset);
      const frame = frameFontInput(asset.name, bytes);
      const rc = withInput(frame, (p, n) => W.oblyx_hw_font_add(p, n));
      if (rc !== 0) throw new Error(outText());
      wasmFonts.add(asset.name);
      added.push(asset.name);
    }
  }
  return {
    languages,
    fonts: assets.map((asset) => asset.name),
    added,
    cleared,
  };
}

function templateLanguages(optionsJson) {
  try {
    const options = JSON.parse(optionsJson || "{}");
    return Array.isArray(options.languages) ? options.languages.map(String) : [];
  } catch {
    return [];
  }
}

function runHwTemplate(msg) {
  // The wasm ABI has one output buffer. oblyx_hw_template therefore returns
  // {"spec": <object>, "pdf_base64": <bytes>}; decode the PDF here so the
  // UI receives the same binary buffer it would have had with a two-value ABI.
  const optionsJson = typeof msg.optionsJson === "string" ? msg.optionsJson : "";
  const rc = withInput(enc.encode(optionsJson), (p, n) => W.oblyx_hw_template(p, n));
  if (rc !== 0) throw new Error(outText());
  const envelope = JSON.parse(outText());
  const pdf = base64Bytes(envelope.pdf_base64 || "");
  const specJson = typeof envelope.spec === "string" ? envelope.spec : JSON.stringify(envelope.spec);
  postMessage({ type: "hw_template_ready", pdfBuffer: pdf.buffer, specJson }, [pdf.buffer]);
}

async function handleFontedMessage(msg) {
  if (msg.type === "hw_fonts_ensure") {
    if (!normalizeFontAssets(msg.fonts).length) {
      throw new Error("hw_fonts_ensure requires font asset metadata for the requested languages");
    }
    const result = await ensureWasmFonts(msg.fonts, msg.languages);
    postMessage({ type: "hw_fonts_ready", ...result });
    return;
  }
  const assets = normalizeFontAssets(msg.fonts);
  if (assets.length) {
    await ensureWasmFonts(assets, templateLanguages(msg.optionsJson));
  } else if (!wasmFonts.size) {
    throw new Error("hw_template requires a prior hw_fonts_ensure or font asset metadata");
  }
  runHwTemplate(msg);
}

async function init() {
  // Query string is the wasm hash. worker.js revalidates; the wasm file is
  // cached, so a new worker must not keep calling exports the cached module lacks.
  const resp = await fetch("oblyx_web.wasm?v=a97ecfc3bc55");
  if (!resp.ok) throw new Error(`wasm download failed: HTTP ${resp.status}`);
  const imports = {
    oblyx: {
      progress(phase, done, total) {
        postMessage({ type: "progress", phase, done, total });
      },
    },
  };
  // Compile while the bytes arrive when the server sends application/wasm.
  // Fall back to a buffered instantiate if the type is wrong or the
  // streaming path rejects (some local preview servers).
  const type = resp.headers.get("content-type") || "";
  let instance;
  if (WebAssembly.instantiateStreaming && /wasm/.test(type)) {
    ({ instance } = await WebAssembly.instantiateStreaming(resp, imports));
  } else {
    ({ instance } = await WebAssembly.instantiate(await resp.arrayBuffer(), imports));
  }
  W = instance.exports;
  mem = W.memory;
  postMessage({ type: "ready" });
}

function dispatchMessage(e) {
  const msg = e.data;
  if (msg.type === "hw_fonts_ensure" || msg.type === "hw_template") {
    handleFontedMessage(msg).catch((err) => {
      postMessage({ type: "error", message: err && err.message ? err.message : String(err) });
    });
    return;
  }
  try {
    switch (msg.type) {
      case "open": {
        const rc = withInput(new Uint8Array(msg.buffer), (p, n) => W.oblyx_open(p, n));
        if (rc !== 0) throw new Error(outText());
        const meta = JSON.parse(outText());
        postMessage({ type: "opened", pages: meta.pages, jobs: meta.jobs });
        break;
      }
      case "open_archive": {
        const rc = withInput(new Uint8Array(msg.buffer), (p, n) => W.oblyx_open_archive(p, n));
        if (rc !== 0) throw new Error(outText());
        const meta = JSON.parse(outText());
        postMessage({ type: "opened_archive", entries: meta.entries });
        break;
      }
      case "open_entry": {
        const rc = W.oblyx_open_entry(msg.index);
        if (rc !== 0) throw new Error(outText());
        const meta = JSON.parse(outText());
        postMessage({ type: "opened", pages: meta.pages, jobs: meta.jobs });
        break;
      }
      case "set_member": {
        const rc = withInput(enc.encode(msg.path), (p, n) => W.oblyx_set_member(p, n));
        if (rc !== 0) throw new Error(outText());
        postMessage({ type: "member_set" });
        break;
      }
      case "open_member": {
        const rc = withInput(new Uint8Array(msg.buffer), (p, n) => W.oblyx_open_member(p, n));
        if (rc !== 0) throw new Error(outText());
        const meta = JSON.parse(outText());
        postMessage({ type: "opened", pages: meta.pages, jobs: meta.jobs });
        break;
      }
      case "begin_archive": {
        const rc = W.oblyx_begin_archive();
        if (rc !== 0) throw new Error(outText());
        postMessage({ type: "begun" });
        break;
      }
      case "pack": {
        const rc = W.oblyx_pack_zip();
        if (rc !== 0) throw new Error(outText());
        const bytes = outBytes();
        postMessage({ type: "done", buffer: bytes.buffer }, [bytes.buffer]);
        break;
      }
      case "attachment": {
        const rc = withInput(enc.encode(msg.uuid), (p, n) => W.oblyx_attachment(p, n));
        if (rc !== 0) throw new Error(outText());
        const bytes = outBytes();
        postMessage({ type: "attachment", uuid: msg.uuid, buffer: bytes.buffer }, [bytes.buffer]);
        break;
      }
      case "raster": {
        const rc = withInput(new Uint8Array(msg.buffer), (p, n) =>
          W.oblyx_set_raster(msg.index, p, n),
        );
        if (rc !== 0) throw new Error(outText());
        postMessage({ type: "rastered" });
        break;
      }
      case "render_page": {
        const rc = W.oblyx_render_page(msg.index);
        if (rc !== 0) throw new Error(outText());
        const bytes = outBytes();
        postMessage({ type: "page_image", index: msg.index, buffer: bytes.buffer }, [bytes.buffer]);
        break;
      }
      case "hw_extract": {
        const specJson = typeof msg.specJson === "string" && msg.specJson.trim() ? msg.specJson : "null";
        const rc = withInput(enc.encode(specJson), (p, n) => W.oblyx_hw_extract(p, n));
        if (rc !== 0) throw new Error(outText());
        postMessage({ type: "hw_extracted", resultJson: outText() });
        break;
      }
      case "hw_segment": {
        const rc = withInput(enc.encode(msg.lineJson || ""), (p, n) => W.oblyx_hw_segment(p, n));
        if (rc !== 0) throw new Error(outText());
        postMessage({ type: "hw_segmented", lineJson: outText() });
        break;
      }
      case "hw_compile": {
        const rc = withInput(enc.encode(msg.adjustedJson || ""), (p, n) => W.oblyx_hw_compile(p, n));
        if (rc !== 0) throw new Error(outText());
        const bytes = outBytes();
        postMessage({ type: "hw_compiled", profileBuffer: bytes.buffer }, [bytes.buffer]);
        break;
      }
      case "hw_preview": {
        const params = typeof msg.paramsJson === "string"
          ? parseMaybeJson(msg.paramsJson, "preview params")
          : (msg.paramsJson ?? {});
        const request = enc.encode(JSON.stringify({ text: String(msg.text ?? ""), params }));
        const rc = withInput(request, (p, n) => W.oblyx_hw_preview(p, n));
        if (rc !== 0) throw new Error(outText());
        const preview = JSON.parse(outText());
        postMessage({ type: "hw_previewed", svg: preview.svg, missing: preview.missing || [] });
        break;
      }
      case "hw_export": {
        const params = typeof msg.paramsJson === "string"
          ? parseMaybeJson(msg.paramsJson, "export params")
          : (msg.paramsJson ?? {});
        const request = enc.encode(JSON.stringify({
          text: String(msg.text ?? ""),
          params,
          format: String(msg.format ?? "pdf"),
        }));
        const rc = withInput(request, (p, n) => W.oblyx_hw_export(p, n));
        if (rc !== 0) throw new Error(outText());
        const bytes = outBytes();
        postMessage({ type: "done", buffer: bytes.buffer }, [bytes.buffer]);
        break;
      }
      case "convert": {
        const rc = W.oblyx_convert(msg.fmt);
        if (rc !== 0) throw new Error(outText());
        const bytes = outBytes();
        postMessage({ type: "done", buffer: bytes.buffer }, [bytes.buffer]);
        break;
      }
      default:
        throw new Error(`unknown message ${msg.type}`);
    }
  } catch (err) {
    postMessage({ type: "error", message: err && err.message ? err.message : String(err) });
  }
}

if (typeof self !== "undefined" && typeof self.importScripts === "function") {
  self.onmessage = dispatchMessage;
  init().catch((err) => postMessage({ type: "error", message: err.message }));
}
