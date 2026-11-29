export const LANGUAGE_CONFIG = Object.freeze([
  {
    code: "en",
    label: "English",
    fonts: Object.freeze(["noto-sans"]),
    available: true,
    mockParagraphs: Object.freeze([
      "On quiet mornings I write the quick brown fox story in a small notebook, letting every letter keep its ordinary shape. Pack my box with five dozen liquor jugs before we leave.",
      "Mara counts 0123456789 steps beside the river, then sketches bright vixens, lazy dogs, and a zigzag path through the grass. She never tries to make the page look perfect.",
      "Before breakfast we judge whether the parchment feels smooth enough for ink. A few odd marks, commas, questions, and apostrophes belong in ordinary notes too.",
      "The expedition journal mentions quartz, black sphinxes, velvet jackets, and six dozen careful measurements. Later, somebody adds a hurried exclamation in the margin!",
      "When the rain stops, Felix copies a practical recipe: whisk eggs, measure flour, add lemon zest, and share the warm cake with neighbors. Numbers and capitals appear naturally.",
    ]),
  },
  {
    code: "de",
    label: "Deutsch",
    fonts: Object.freeze(["noto-sans"]),
    available: true,
    mockParagraphs: Object.freeze([
      "Franz jagt im komplett verwahrlosten Taxi quer durch Bayern, während zwölf Boxkämpfer Eva beim Quiz über den großen Sylter Deich zwingen. Zärtliche Größe trifft auf nüchterne Übung.",
      "Vögel zwitschern übermüdet im Café, Fußgänger grüßen freundlich, und jemand notiert fünfzig ganz gewöhnliche Zahlen: 0123456789. Schnelle Feder, ruhige Hand, kein Perfektionszwang.",
    ]),
  },
  {
    code: "fr",
    label: "Français",
    fonts: Object.freeze(["noto-sans"]),
    available: true,
    mockParagraphs: Object.freeze([
      "Portez ce vieux whisky au juge blond qui fume sur son île intérieure, à côté de l'œuvre inachevée et des hôtes rêveurs. Les accents français apparaissent naturellement dans les phrases ordinaires.",
      "À la tombée du jour, Zoé écrit où le cœur balance: garçon, forêt, fenêtre, côte, Noël, maïs. Question rapide: combien de renards paresseux franchissent le quai numéro cinq?",
    ]),
  },
  {
    code: "es",
    label: "Español",
    fonts: Object.freeze(["noto-sans"]),
    available: true,
    mockParagraphs: Object.freeze([
      "El veloz murciélago hindú comía feliz cardillo y kiwi mientras la cigüeña tocaba el saxofón detrás del palenque de paja. ¿Quién escribió aquella señal? ¡Nadie lo recuerda!",
      "Un niño soñó con cañones, pingüinos y corazones valientes; contó 0123456789 pasos junto al río y guardó la última uva para mañana. La letra cotidiana no necesita adornos.",
    ]),
  },
  {
    code: "it",
    label: "Italiano",
    fonts: Object.freeze(["noto-sans"]),
    available: true,
    mockParagraphs: Object.freeze([
      "Quel vituperabile xenofobo zelante assaggia il whisky ed esclama: che rabbia! Le lettere scorrono naturalmente mentre la pioggia batte sulla finestra e il treno però arriva in ritardo.",
      "In quella piccola città lungo il mare, Giulia annota perché il pesce costa così tanto: trenta lire, un caffè, due panini e qualche pensiero velocissimo. Le virgole bastano.",
    ]),
  },
  {
    code: "pt",
    label: "Português",
    fonts: Object.freeze(["noto-sans"]),
    available: true,
    mockParagraphs: Object.freeze([
      "Luís argüia que Júlio, coração teimoso, não pôde almoçar porque o ônibus atravessou a avenida pingando chuva. Um pequeno cão vadio acompanhou o rebanho até ao cais.",
      "Amanhã João escreve pão, ação, limão, mãe, índice e açúcar numa página qualquer, depois conta 0123456789 passos. A mão fica solta e as palavras seguem comuns.",
    ]),
  },
  {
    code: "ru",
    label: "Русский",
    fonts: Object.freeze(["noto-sans"]),
    available: true,
    mockParagraphs: Object.freeze([
      "Съешь же ещё этих мягких французских булок, да выпей чаю, пока вечерний ветер тихо шумит за окном. В обычной записи появляются и буква ё, и неожиданный вопрос.",
      "Маша считает 0123456789 шагов вдоль реки, потом быстро пишет о лисах, ленивых собаках и узкой тропинке через траву. Не нужно выводить каждую букву слишком старательно.",
    ]),
  },
  {
    code: "zh",
    label: "中文（简体）",
    fonts: Object.freeze(["noto-sans-sc"]),
    available: true,
    mockParagraphs: Object.freeze([
      "清晨我在小笔记本里自然地写字，不去追求工整，只让每一笔保持平时的样子。狐狸、河流、数字和标点都可以随手出现。",
      "她沿着河边慢慢数着一二三四五六七八九，又在纸页角落画下弯曲的小路。写字的速度应该接近日常记录，而不是练习书法。",
    ]),
  },
  {
    code: "el",
    label: "Ελληνικά",
    fonts: Object.freeze(["noto-sans"]),
    available: true,
    mockParagraphs: Object.freeze([
      "Το πρωί γράφω φυσικά στο μικρό σημειωματάριο, χωρίς να προσπαθώ να κάνω κάθε γράμμα τέλειο. Η θάλασσα, ο ήλιος και τα ψώνια δίνουν απλές φράσεις.",
      "Η Μαρία μετράει τα βήματα δίπλα στο ποτάμι και σημειώνει αριθμούς, ερωτήσεις και μικρές ιστορίες. Η καθημερινή γραφή δεν χρειάζεται υπερβολική προσοχή.",
    ]),
  },
  {
    code: "ja",
    label: "日本語",
    fonts: Object.freeze(["noto-sans-jp"]),
    available: false,
    mockParagraphs: Object.freeze([
      "朝の静かな時間に、いつも通りの速さで文章を写します。難しい字も日常のメモも、自然な筆跡で十分です。",
    ]),
  },
])

export const DEFAULT_LANGUAGES = Object.freeze(["en"])
export const LANGUAGE_STORAGE_KEY = "oblyx.hw.languages"

// Font asset filenames are integration surface: the wasm receives `name`, while
// the worker fetches the exact compressed static file named here.
export const FONT_FILE_NAMES = Object.freeze({
  "noto-sans": "noto-sans.ttf.gz",
  "noto-sans-sc": "noto-sans-sc.otf.gz",
  "noto-sans-jp": "noto-sans-jp.ttf.gz",
  "noto-sans-kr": "noto-sans-kr.ttf.gz",
})

export function availableLanguageEntries(config = LANGUAGE_CONFIG) {
  return config.filter((entry) => entry.available !== false)
}

export function languageEntry(code, config = LANGUAGE_CONFIG) {
  return config.find((entry) => entry.code === code) ?? null
}

export function normalizeLanguageList(value, config = LANGUAGE_CONFIG, fallback = DEFAULT_LANGUAGES) {
  const requested = Array.isArray(value) ? value.map(String) : []
  const available = new Set(availableLanguageEntries(config).map((entry) => entry.code))
  const selected = []
  for (const code of requested) {
    if (available.has(code) && !selected.includes(code)) selected.push(code)
  }
  if (selected.length) return selected
  const fallbackSelected = fallback.filter((code) => available.has(code))
  return fallbackSelected.length ? fallbackSelected : [availableLanguageEntries(config)[0]?.code ?? "en"]
}

export function fontNamesForLanguages(languages, config = LANGUAGE_CONFIG) {
  const names = []
  for (const code of normalizeLanguageList(languages, config)) {
    const entry = languageEntry(code, config)
    for (const name of entry?.fonts ?? []) {
      if (!names.includes(name)) names.push(name)
    }
  }
  return names
}

export function fontAssetsForLanguages(languages, config = LANGUAGE_CONFIG) {
  return fontNamesForLanguages(languages, config).map((name) => ({
    name,
    url: `fonts/${FONT_FILE_NAMES[name] ?? `${name}.ttf.gz`}`,
  }))
}

export function readStoredLanguages(storage, key = LANGUAGE_STORAGE_KEY, config = LANGUAGE_CONFIG) {
  try {
    const raw = storage?.getItem?.(key)
    if (!raw) return null
    const parsed = JSON.parse(raw)
    if (!Array.isArray(parsed)) return null
    const normalized = normalizeLanguageList(parsed, config, [])
    return normalized.length ? normalized : null
  } catch {
    return null
  }
}

export function writeStoredLanguages(storage, languages, key = LANGUAGE_STORAGE_KEY, config = LANGUAGE_CONFIG) {
  const normalized = normalizeLanguageList(languages, config)
  try {
    storage?.setItem?.(key, JSON.stringify(normalized))
  } catch {}
  return normalized
}

export function validateLanguageConfig(config = LANGUAGE_CONFIG) {
  const errors = []
  const codes = new Set()
  for (const entry of config) {
    if (!entry || typeof entry !== "object") {
      errors.push("language entry must be an object")
      continue
    }
    if (!/^[a-z]{2,3}(-[a-z0-9]+)?$/i.test(String(entry.code ?? ""))) errors.push(`invalid language code ${entry.code}`)
    if (codes.has(entry.code)) errors.push(`duplicate language code ${entry.code}`)
    codes.add(entry.code)
    if (!entry.label) errors.push(`${entry.code} is missing a readable label`)
    if (!Array.isArray(entry.fonts) || !entry.fonts.length) {
      errors.push(`${entry.code} has no fonts`)
    } else {
      for (const font of entry.fonts) {
        if (!FONT_FILE_NAMES[font]) errors.push(`${entry.code} font ${font} has no asset filename`)
      }
    }
    if (entry.available !== false && !Array.isArray(entry.mockParagraphs)) errors.push(`${entry.code} has no mock paragraphs`)
  }
  if (!availableLanguageEntries(config).length) errors.push("at least one language must be available")
  return errors
}
