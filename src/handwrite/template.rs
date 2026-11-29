use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::io::Read as _;
use ttf_parser::{Face, GlyphId, OutlineBuilder};

use crate::handwrite::text::compose_latin_nfc;

pub const TEMPLATE_VERSION: u32 = 2;
pub const TEMPLATE_ID: &str = "natural-capture-v2";
pub const INSTRUCTION: &str =
    "Copy each paragraph naturally below it, in your normal handwriting — don't try to be neat.";

/// Runtime font-input item for template generation: `(font_name, font_bytes)`.
/// Bytes may be either a plain TTF/OTF/OTC font or the same font gzip-compressed.
/// The language-to-font contract uses [`LATIN_FONT_NAME`] and [`HAN_FONT_NAME`].
pub type TemplateFont<'a> = (&'a str, &'a [u8]);

/// Required font name for Latin, Greek, and Cyrillic text.
pub const LATIN_FONT_NAME: &str = "noto-sans";
/// Required font name for simplified Chinese text.
pub const HAN_FONT_NAME: &str = "noto-sans-sc";

const MM_TO_PT: f32 = 72.0 / 25.4;
const DEFAULT_PAGES: usize = 4;
const MARGIN_X: f32 = 54.0;
const BLOCK_TOP: f32 = 52.0;
const PRINT_SIZE: f32 = 8.5;
const PRINT_LEADING: f32 = 11.0;
const CUSTOM_CHUNK_MAX_CHARS: usize = 320;
const CUSTOM_MAX_PAGES: usize = 8;

const SUPPORTED_LANGUAGES: &[&str] = &["en", "de", "fr", "es", "it", "pt", "ru", "el", "zh"];

#[derive(Debug, Clone, Copy)]
struct CorpusEntry {
    language: &'static str,
    text: &'static str,
}

/// Reference prose corpus, grouped by language tag. Paragraphs are deliberately
/// ordinary rather than prompt-box writing: mixed sentence lengths, punctuation,
/// numbers and case where the script has case. Chinese text intentionally uses
/// common simplified characters covered by the offline subset font.
const CORPUS: &[CorpusEntry] = &[
    CorpusEntry {
        language: "en",
        text: "When the quick brown fox next door jumped over our lazy dog, everyone at the fence laughed and kept walking. It was Tuesday, June 12, and the morning already felt warm.",
    },
    CorpusEntry {
        language: "en",
        text: "Before the garage sale, I packed my box with five dozen liquor jugs, three cracked mugs, and a jar of buttons. Maya priced them at $2 each, then changed her mind.",
    },
    CorpusEntry {
        language: "en",
        text: "The museum opens at 10 a.m. on weekdays, but the quietest hour is just before lunch. We saw marble statues, brass keys, faded maps, and a tiny ivory whale.",
    },
    CorpusEntry {
        language: "en",
        text: "The recipe calls for 2 cups of flour, 1 teaspoon of salt, 3 eggs, and just enough milk to make the batter pour slowly. Grandmother never measured anything.",
    },
    CorpusEntry {
        language: "de",
        text: "Am Dienstagmorgen um 7:30 Uhr brachte Lena ihren Sohn zur Schule und fuhr dann mit dem Fahrrad zur Arbeit. Unterwegs kaufte sie zwei Brötchen, eine Flasche Wasser und drei Äpfel.",
    },
    CorpusEntry {
        language: "de",
        text: "Der kleine Garten hinter dem Haus verändert sich jede Woche. Im Frühling blühen zuerst die Krokusse, später die Tulpen, und im Sommer wachsen Tomaten neben den Kräutern.",
    },
    CorpusEntry {
        language: "de",
        text: "„Kannst du mir bitte den Schlüssel geben?“, fragte Jonas, während er die schwere Tasche auf den Tisch stellte. Seine Schwester lachte und zeigte auf den Haken neben der Tür.",
    },
    CorpusEntry {
        language: "de",
        text: "Für den Ausflug brauchen wir bequeme Schuhe, eine Karte, genug Wasser und vielleicht einen Regenschirm. Der Zug fährt um 9:15 Uhr, also sollten wir früh losgehen.",
    },
    CorpusEntry {
        language: "fr",
        text: "Le matin, Claire marche jusqu'à la boulangerie et achète deux croissants encore chauds. Elle paie 3,40 €, puis rejoint ses collègues près de la place du marché.",
    },
    CorpusEntry {
        language: "fr",
        text: "Pendant les vacances, nous aimons nous promener le long de la rivière. Les enfants comptent les canards, photographient les fleurs et cherchent des coquillages dans l'herbe.",
    },
    CorpusEntry {
        language: "fr",
        text: "« Tu as pensé à fermer la fenêtre ? » demande Marc en reposant son sac. Élodie vérifie la cuisine, éteint la lumière et répond que tout est prêt.",
    },
    CorpusEntry {
        language: "fr",
        text: "Pour la fête du quartier, il faut apporter des chaises, une nappe, du jus de fruits et assez de verres pour vingt personnes. La réunion commence à 18 h 30 précises.",
    },
    CorpusEntry {
        language: "es",
        text: "Cada mañana, Tomás desayuna pan con tomate y café mientras escucha las noticias. Sale de casa a las ocho menos cuarto y camina quince minutos hasta la estación.",
    },
    CorpusEntry {
        language: "es",
        text: "En el mercado compramos tres kilos de naranjas, una docena de huevos, arroz y unas flores amarillas. Todo costó 24 euros, un precio bastante razonable.",
    },
    CorpusEntry {
        language: "es",
        text: "¿Puedes ayudarme con esta caja? preguntó Marta señalando el pasillo. ¡Claro! respondió su hermano, aunque primero terminó de escribir el correo.",
    },
    CorpusEntry {
        language: "es",
        text: "El domingo por la tarde la familia se reunió en el patio. Los niños jugaron al escondite, los abuelos contaron historias, y todos compartieron una tarta de manzana.",
    },
    CorpusEntry {
        language: "it",
        text: "La mattina Giulia esce presto, compra un caffè al bar e arriva in ufficio prima delle otto. Il martedì porta sempre con sé un quaderno e due penne nere.",
    },
    CorpusEntry {
        language: "it",
        text: "Per cena prepariamo pasta con le verdure dell'orto, un po' di pane fresco e un'insalata semplice. Mio nonno aggiunge olio, sale e una foglia di basilico.",
    },
    CorpusEntry {
        language: "it",
        text: "«Hai visto il mio telefono?» chiede Andrea guardando sul tavolo. Sara ride, glielo restituisce e gli ricorda che la riunione comincia alle 14:30.",
    },
    CorpusEntry {
        language: "it",
        text: "D'estate ci piace passeggiare lungo il fiume quando l'aria diventa fresca. I bambini osservano le barche, contano i ponti e cercano more lungo il sentiero.",
    },
    CorpusEntry {
        language: "pt",
        text: "De manhã, Beatriz bebe café com pão e revisita as notas do dia. Às sete e meia apanha o autocarro, ouve música e chega ao escritório antes das oito.",
    },
    CorpusEntry {
        language: "pt",
        text: "No mercado comprámos dois quilos de maçãs, queijo, arroz, café e um ramo de flores. A conta ficou por 19 euros, e ainda sobraram moedas para a padaria.",
    },
    CorpusEntry {
        language: "pt",
        text: "«Não te esqueças do guarda-chuva», disse a avó quando o céu escureceu. Miguel sorriu, colocou-o na mochila e saiu a correr para a escola.",
    },
    CorpusEntry {
        language: "pt",
        text: "Ao fim da tarde gostamos de caminhar junto ao rio. As crianças observam os barcos, os cães brincam na relva e os amigos combinam o jantar de sábado.",
    },
    CorpusEntry {
        language: "ru",
        text: "Утром в семь часов я выхожу из дома и иду к остановке через парк. В это время на улице тихо, а над рекой часто поднимается лёгкий туман.",
    },
    CorpusEntry {
        language: "ru",
        text: "На рынке мы купили хлеб, два килограмма яблок, сыр, яйца и букет осенних цветов. Всё вместе стоило 840 рублей, а продавец добавил ещё одну грушу.",
    },
    CorpusEntry {
        language: "ru",
        text: "«Ты взял ключи?» — спросила Анна, закрывая дверь. Михаил проверил карманы, улыбнулся и ответил, что они лежат во внутреннем отделении сумки.",
    },
    CorpusEntry {
        language: "ru",
        text: "В субботу вся семья собралась на даче. Дети помогали дедушке поливать грядки, бабушка готовила суп, а после обеда все играли в карты и пили чай.",
    },
    CorpusEntry {
        language: "el",
        text: "Το πρωί πίνω καφέ στην κουζίνα και διαβάζω τις ειδήσεις στο κινητό. Στις οκτώ και τέταρτο φεύγω για τη δουλειά με το λεωφορείο.",
    },
    CorpusEntry {
        language: "el",
        text: "Η Μαρία αγόρασε ψωμί, δύο κιλά πορτοκάλια και λίγο τυρί από τη λαϊκή αγορά. Πλήρωσε 12 ευρώ και κράτησε την απόδειξη στο πορτοφόλι της.",
    },
    CorpusEntry {
        language: "el",
        text: "Το απόγευμα κάθομαι στο μπαλκόνι με ένα βιβλίο. Ο ήλιος χαμηλώνει πίσω από τα σπίτια και ο αέρας μυρίζει γιασεμί.",
    },
    CorpusEntry {
        language: "el",
        text: "Το Σάββατο θα πάμε στη θάλασσα με τους φίλους μας. Θα πάρουμε νερό, φρούτα, ψωμί και ένα τραπεζομάντηλο για πικνίκ.",
    },
    CorpusEntry {
        language: "zh",
        text: "今天早上七点半，我坐地铁去公司。车上的人很多，一位老人把座位让给抱着孩子的母亲，大家都觉得很温暖。",
    },
    CorpusEntry {
        language: "zh",
        text: "昨天放学后，我和同学去河边散步。我们买了两瓶水和三个面包，一共花了十八元，回家以前还看见了五只白色的小鸟。",
    },
    CorpusEntry {
        language: "zh",
        text: "妈妈在厨房里做晚饭，米饭的香味飘满了屋子。她说：“吃饭前要洗手。”爸爸笑着回答：“今天的青菜看起来真新鲜。”",
    },
    CorpusEntry {
        language: "zh",
        text: "周末我们全家去公园。弟弟带了笔记本，他想画下湖边的树和花。下午三点，天空忽然下起小雨，我们就在亭子里休息。",
    },
];

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum PaperStyle {
    #[default]
    Ruled,
    Grid,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum RulingSpacing {
    Narrow,
    #[default]
    College,
    Wide,
}

impl RulingSpacing {
    pub fn millimeters(self) -> f32 {
        match self {
            Self::Narrow => 6.0,
            Self::College => 7.0,
            Self::Wide => 8.5,
        }
    }

    pub fn points(self) -> f32 {
        self.millimeters() * MM_TO_PT
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TemplatePageSize {
    #[default]
    Letter,
    A4,
}

impl TemplatePageSize {
    pub fn dimensions(self) -> (f32, f32) {
        match self {
            Self::Letter => (612.0, 792.0),
            Self::A4 => (595.28, 841.89),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TemplateTextSource {
    #[default]
    Random,
    Custom,
}

/// v2 capture-template options JSON. Shape:
/// `{"paper":"ruled|grid","spacing":"narrow|college|wide","page_size":"letter|a4","pages":4,"seed":null,"text_source":"random|custom","custom_text":"","languages":["en"]}`.
/// Missing fields use defaults; camelCase aliases are accepted for `pageSize`,
/// `textSource` and `customText`. `seed` deterministically shuffles corpus
/// paragraph selection. With `text_source:"custom"`, non-empty `custom_text`
/// replaces corpus paragraphs and is chunked into per-page reference blocks.
/// `languages` selects corpus languages round-robin; when absent it defaults
/// to English. Region tags are normalized to their primary language subtag.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TemplateOptions {
    pub paper: PaperStyle,
    pub spacing: RulingSpacing,
    #[serde(alias = "pageSize")]
    pub page_size: TemplatePageSize,
    pub pages: usize,
    pub seed: Option<u64>,
    #[serde(alias = "textSource")]
    pub text_source: TemplateTextSource,
    #[serde(alias = "customText")]
    pub custom_text: String,
    pub languages: Vec<String>,
}

impl Default for TemplateOptions {
    fn default() -> Self {
        Self {
            paper: PaperStyle::Ruled,
            spacing: RulingSpacing::College,
            page_size: TemplatePageSize::Letter,
            pages: DEFAULT_PAGES,
            seed: None,
            text_source: TemplateTextSource::Random,
            custom_text: String::new(),
            languages: vec!["en".into()],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PaperSpec {
    pub style: PaperStyle,
    pub spacing_mm: f32,
    pub spacing_pt: f32,
    pub margin_x: f32,
    pub margin_top: f32,
    pub margin_bottom: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TemplatePageSpec {
    /// 1-based page number.
    pub page: u32,
    pub block_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TemplateBlock {
    pub id: String,
    /// 1-based page number. Every ink line detected on this page is initially
    /// assigned a proportional slice of this block's `text`.
    pub page: u32,
    /// Full reference paragraph (not pre-wrapped).
    pub text: String,
    /// Language tag of the reference paragraph. For custom text this is a
    /// best-effort script detection (Han → zh, Cyrillic → ru, Greek → el),
    /// falling back to the first selected language.
    #[serde(default = "default_block_language")]
    pub language: String,
    /// Index into the embedded corpus for random text, stable across template
    /// versions. For custom text this is the zero-based custom block ordinal.
    pub corpus_index: usize,
    /// Printed block bounds in page points, y downward.
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// Lines as actually wrapped in the printable PDF.
    #[serde(default)]
    pub printed_lines: Vec<String>,
}

fn default_block_language() -> String {
    "en".into()
}

/// v2 template spec. Unlike v1 it contains no per-writing-line boxes; the
/// geometry contract is only page size, ordinary paper ruling, and one
/// reference block per page. `warnings` records printable-text characters for
/// which no loaded font contains a glyph; those characters are omitted from
/// the PDF rather than replaced with `.notdef`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TemplateSpec {
    pub version: u32,
    pub id: String,
    pub page_width: f32,
    pub page_height: f32,
    pub options: TemplateOptions,
    pub paper: PaperSpec,
    pub pages: Vec<TemplatePageSpec>,
    pub blocks: Vec<TemplateBlock>,
    pub instruction: String,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Clone, Copy)]
struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        let state = seed ^ 0x9e37_79b9_7f4a_7c15;
        Self(if state == 0 {
            0x2545_f491_4f6c_dd1d
        } else {
            state
        })
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

fn normalize_language(language: &str) -> String {
    let lower = language.trim().to_ascii_lowercase().replace('_', "-");
    let primary = lower.split('-').next().unwrap_or_default();
    if SUPPORTED_LANGUAGES.contains(&primary) {
        primary.to_string()
    } else {
        lower
    }
}

fn normalized_supported_languages(options: &TemplateOptions) -> Result<Vec<String>> {
    let requested = if options.languages.is_empty() {
        vec!["en".to_string()]
    } else {
        options.languages.clone()
    };
    let mut languages: Vec<String> = Vec::new();
    for language in requested {
        let normalized = normalize_language(&language);
        if !normalized.is_empty() && !languages.contains(&normalized) {
            languages.push(normalized);
        }
    }
    if languages.is_empty() {
        languages.push("en".into());
    }
    let unsupported: Vec<&str> = languages
        .iter()
        .map(String::as_str)
        .filter(|language| !SUPPORTED_LANGUAGES.contains(language))
        .collect();
    if !unsupported.is_empty() {
        bail!(
            "unsupported template languages: {}; supported languages: {}",
            unsupported.join(", "),
            SUPPORTED_LANGUAGES.join(", ")
        );
    }
    Ok(languages)
}

fn corpus_selection(
    languages: &[String],
    pages: usize,
    seed: Option<u64>,
) -> Vec<(usize, &'static CorpusEntry)> {
    let mut grouped = Vec::with_capacity(languages.len());
    for (language_index, language) in languages.iter().enumerate() {
        let mut entries: Vec<(usize, &'static CorpusEntry)> = CORPUS
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.language == language)
            .collect();
        if let Some(seed) = seed {
            let mut rng = XorShift64::new(seed.wrapping_add(language_index as u64 + 1));
            for i in (1..entries.len()).rev() {
                let j = (rng.next() % (i as u64 + 1)) as usize;
                entries.swap(i, j);
            }
        }
        grouped.push(entries);
    }
    let count = pages.max(1);
    let mut selected = Vec::with_capacity(count);
    let mut cursors = vec![0usize; grouped.len()];
    while selected.len() < count {
        for language_index in 0..grouped.len() {
            let entries = &grouped[language_index];
            if entries.is_empty() || selected.len() >= count {
                continue;
            }
            let cursor = cursors[language_index];
            selected.push(entries[cursor % entries.len()]);
            cursors[language_index] += 1;
        }
    }
    selected
}

fn flush_custom_paragraph(paragraphs: &mut Vec<String>, current: &mut String) {
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        paragraphs.push(trimmed.to_string());
    }
    current.clear();
}

/// Blank lines are explicit page breaks. Single newlines are ordinary prose
/// whitespace, which keeps pasted text easy to edit in the small UI textarea.
fn custom_paragraphs(text: &str) -> Vec<String> {
    let mut paragraphs = Vec::new();
    let mut current = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            flush_custom_paragraph(&mut paragraphs, &mut current);
        } else {
            if !current.is_empty() {
                current.push(' ');
            }
            current.push_str(trimmed);
        }
    }
    flush_custom_paragraph(&mut paragraphs, &mut current);
    paragraphs
}

fn sentence_pieces(paragraph: &str) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut start = 0usize;
    let mut chars = paragraph.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if !matches!(ch, '.' | '!' | '?' | '。' | '！' | '？') {
            continue;
        }
        let end = idx + ch.len_utf8();
        if matches!(chars.peek(), Some((_, next)) if next.is_whitespace())
            || ch == '。'
            || ch == '！'
            || ch == '？'
        {
            let piece = paragraph[start..end].trim();
            if !piece.is_empty() {
                pieces.push(piece.to_string());
            }
            start = end;
        }
    }
    if start < paragraph.len() {
        let piece = paragraph[start..].trim();
        if !piece.is_empty() {
            pieces.push(piece.to_string());
        }
    }
    if pieces.is_empty() && !paragraph.trim().is_empty() {
        pieces.push(paragraph.trim().to_string());
    }
    pieces
}

fn push_chunk(chunks: &mut Vec<String>, current: &mut String) {
    if !current.is_empty() {
        chunks.push(std::mem::take(current));
    }
}

fn append_chunk_piece(chunks: &mut Vec<String>, current: &mut String, piece: &str) {
    let piece_len = piece.chars().count();
    let current_len = current.chars().count();
    if !current.is_empty() && current_len + piece_len + 1 > CUSTOM_CHUNK_MAX_CHARS {
        push_chunk(chunks, current);
    }
    if !current.is_empty() {
        current.push(' ');
    }
    current.push_str(piece);
}

fn word_chunks(text: &str) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        append_chunk_piece(&mut chunks, &mut current, word);
    }
    push_chunk(&mut chunks, &mut current);
    chunks
}

/// Split one pasted paragraph into page-sized reference blocks. Sentence
/// boundaries are preferred; very long sentences fall back to word wrapping.
fn chunk_custom_paragraph(paragraph: &str) -> Vec<String> {
    let normalized = paragraph.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.chars().count() <= CUSTOM_CHUNK_MAX_CHARS {
        return if normalized.is_empty() {
            Vec::new()
        } else {
            vec![normalized]
        };
    }

    let mut chunks = Vec::new();
    let mut current = String::new();
    for sentence in sentence_pieces(&normalized) {
        if sentence.chars().count() > CUSTOM_CHUNK_MAX_CHARS {
            push_chunk(&mut chunks, &mut current);
            chunks.extend(word_chunks(&sentence));
        } else {
            append_chunk_piece(&mut chunks, &mut current, &sentence);
        }
    }
    push_chunk(&mut chunks, &mut current);
    chunks
}

fn custom_text_blocks(options: &TemplateOptions) -> Vec<String> {
    if options.text_source != TemplateTextSource::Custom {
        return Vec::new();
    }
    let custom_text = compose_latin_nfc(&options.custom_text);
    custom_paragraphs(&custom_text)
        .iter()
        .flat_map(|paragraph| chunk_custom_paragraph(paragraph))
        .take(CUSTOM_MAX_PAGES)
        .collect()
}

struct FontData {
    name: String,
    data: Vec<u8>,
}

struct ParsedFont<'a> {
    name: &'a str,
    face: Face<'a>,
}

struct FontSet<'a> {
    fonts: Vec<ParsedFont<'a>>,
}

impl<'a> FontSet<'a> {
    fn index_named(&self, name: &str) -> Option<usize> {
        self.fonts.iter().position(|font| font.name == name)
    }

    fn preferred_index(&self, language: &str) -> Option<usize> {
        required_font_name(language).and_then(|name| self.index_named(name))
    }

    fn resolve_glyph(&self, ch: char, preferred: Option<usize>) -> Option<ResolvedGlyph> {
        let try_font = |index: usize| -> Option<ResolvedGlyph> {
            let font = &self.fonts[index];
            let id = font.face.glyph_index(ch)?;
            if id.0 == 0 {
                return None;
            }
            let advance = font
                .face
                .glyph_hor_advance(id)
                .or_else(|| font.face.glyph_hor_advance(GlyphId(0)))
                .unwrap_or(500);
            Some(ResolvedGlyph {
                font: index,
                id,
                advance,
                units_per_em: font.face.units_per_em(),
            })
        };
        if let Some(index) = preferred
            && let Some(glyph) = try_font(index)
        {
            return Some(glyph);
        }
        for index in 0..self.fonts.len() {
            if Some(index) == preferred {
                continue;
            }
            if let Some(glyph) = try_font(index) {
                return Some(glyph);
            }
        }
        None
    }
}

#[derive(Clone, Copy)]
struct ResolvedGlyph {
    font: usize,
    id: GlyphId,
    advance: u16,
    units_per_em: u16,
}

fn glyph_width(glyph: ResolvedGlyph, size: f32) -> f32 {
    f32::from(glyph.advance) * size / f32::from(glyph.units_per_em)
}

fn required_font_name(language: &str) -> Option<&'static str> {
    match language {
        "en" | "de" | "fr" | "es" | "it" | "pt" | "ru" | "el" => Some(LATIN_FONT_NAME),
        "zh" => Some(HAN_FONT_NAME),
        _ => None,
    }
}

fn decode_font_bytes(name: &str, bytes: &[u8]) -> Result<Vec<u8>> {
    if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut decoded = Vec::new();
        flate2::read::GzDecoder::new(bytes)
            .read_to_end(&mut decoded)
            .with_context(|| format!("decompress gzip font '{name}'"))?;
        return Ok(decoded);
    }
    Ok(bytes.to_vec())
}

fn load_font_data(fonts: &[TemplateFont<'_>]) -> Result<Vec<FontData>> {
    let mut loaded = Vec::with_capacity(fonts.len());
    for &(name, bytes) in fonts {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            bail!("font names must not be empty");
        }
        if loaded.iter().any(|font: &FontData| font.name == trimmed) {
            bail!("duplicate font '{trimmed}'");
        }
        loaded.push(FontData {
            name: trimmed.to_string(),
            data: decode_font_bytes(trimmed, bytes)?,
        });
    }
    Ok(loaded)
}

fn parse_font_data(loaded: &[FontData]) -> Result<Vec<ParsedFont<'_>>> {
    loaded
        .iter()
        .map(|font| {
            Face::parse(&font.data, 0)
                .map(|face| ParsedFont {
                    name: font.name.as_str(),
                    face,
                })
                .map_err(|err| anyhow!("parse font '{}': {err:?}", font.name))
        })
        .collect()
}

fn with_parsed_fonts<T>(
    fonts: &[TemplateFont<'_>],
    f: impl FnOnce(&FontSet<'_>) -> Result<T>,
) -> Result<T> {
    let loaded = load_font_data(fonts)?;
    let parsed = parse_font_data(&loaded)?;
    let set = FontSet { fonts: parsed };
    f(&set)
}

fn validate_required_fonts(languages: &[String], fonts: &FontSet<'_>) -> Result<()> {
    let mut missing: Vec<(&'static str, Vec<&str>)> = Vec::new();
    for language in languages {
        let Some(font_name) = required_font_name(language) else {
            continue;
        };
        if fonts.index_named(font_name).is_some() {
            continue;
        }
        if let Some((_, languages_for_font)) =
            missing.iter_mut().find(|(name, _)| *name == font_name)
        {
            if !languages_for_font.contains(&language.as_str()) {
                languages_for_font.push(language.as_str());
            }
        } else {
            missing.push((font_name, vec![language.as_str()]));
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    let details = missing
        .iter()
        .map(|(font, languages)| format!("font '{font}' for language(s): {}", languages.join(", ")))
        .collect::<Vec<_>>()
        .join("; ");
    bail!("missing required font data: {details}")
}

fn add_missing(missing: &mut Vec<char>, ch: char) {
    if !missing.contains(&ch) {
        missing.push(ch);
    }
}

fn measure_text(
    fonts: &FontSet<'_>,
    text: &str,
    language: &str,
    size: f32,
    missing: &mut Vec<char>,
) -> f32 {
    let preferred = fonts.preferred_index(language);
    let mut width = 0.0;
    for ch in text.chars() {
        if let Some(glyph) = fonts.resolve_glyph(ch, preferred) {
            width += glyph_width(glyph, size);
        } else {
            width += size * 0.5;
            add_missing(missing, ch);
        }
    }
    width
}

fn is_cjk_break_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x2e80..=0x9fff | 0xf900..=0xfaff | 0xff00..=0xffef
    )
}

#[derive(Debug)]
struct TextToken {
    text: String,
    whitespace: bool,
}

fn tokenize_for_wrap(text: &str) -> Vec<TextToken> {
    let mut tokens = Vec::new();
    let mut word = String::new();
    let flush_word = |tokens: &mut Vec<TextToken>, word: &mut String| {
        if !word.is_empty() {
            tokens.push(TextToken {
                text: std::mem::take(word),
                whitespace: false,
            });
        }
    };
    for ch in text.chars() {
        if ch.is_whitespace() {
            flush_word(&mut tokens, &mut word);
            tokens.push(TextToken {
                text: ch.to_string(),
                whitespace: true,
            });
        } else if is_cjk_break_char(ch) {
            flush_word(&mut tokens, &mut word);
            tokens.push(TextToken {
                text: ch.to_string(),
                whitespace: false,
            });
        } else {
            word.push(ch);
        }
    }
    flush_word(&mut tokens, &mut word);
    tokens
}

fn push_wrapped_line(lines: &mut Vec<String>, current: &mut String, width: &mut f32) {
    let line = current.trim_end().to_string();
    if !line.is_empty() {
        lines.push(line);
    }
    current.clear();
    *width = 0.0;
}

fn wrap_block(
    fonts: &FontSet<'_>,
    text: &str,
    language: &str,
    width: f32,
    size: f32,
) -> (Vec<String>, Vec<char>) {
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_width = 0.0;
    let mut missing = Vec::new();
    for token in tokenize_for_wrap(text) {
        let token_width = measure_text(fonts, &token.text, language, size, &mut missing);
        if token.whitespace {
            if !current.is_empty() && !current.ends_with(char::is_whitespace) {
                current.push_str(&token.text);
                current_width += token_width;
            }
            continue;
        }

        if token_width > width && token.text.chars().count() > 1 {
            for ch in token.text.chars() {
                let mut char_text = [0u8; 4];
                let ch_text = ch.encode_utf8(&mut char_text);
                let ch_width = measure_text(fonts, ch_text, language, size, &mut missing);
                if !current.is_empty() && current_width + ch_width > width {
                    push_wrapped_line(&mut lines, &mut current, &mut current_width);
                }
                current.push(ch);
                current_width += ch_width;
            }
            continue;
        }

        if !current.is_empty() && current_width + token_width > width {
            push_wrapped_line(&mut lines, &mut current, &mut current_width);
        }
        current.push_str(&token.text);
        current_width += token_width;
    }
    push_wrapped_line(&mut lines, &mut current, &mut current_width);
    (lines, missing)
}

fn is_han(ch: char) -> bool {
    matches!(ch as u32, 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff)
}

fn detect_custom_language(text: &str, languages: &[String]) -> String {
    if text.chars().any(is_han) {
        return "zh".into();
    }
    if text.chars().any(|ch| matches!(ch as u32, 0x0400..=0x04ff)) {
        return "ru".into();
    }
    if text.chars().any(|ch| matches!(ch as u32, 0x0370..=0x03ff)) {
        return "el".into();
    }
    languages.first().cloned().unwrap_or_else(|| "en".into())
}

fn append_missing_warnings(warnings: &mut Vec<String>, missing: &[char], context: &str) {
    for &ch in missing {
        let warning = format!(
            "missing glyph '{ch}' (U+{:04X}) in {context}; character omitted from the PDF",
            ch as u32
        );
        if !warnings.contains(&warning) {
            warnings.push(warning);
        }
    }
}

fn build_spec(
    options: &TemplateOptions,
    languages: &[String],
    fonts: &FontSet<'_>,
) -> TemplateSpec {
    let (page_width, page_height) = options.page_size.dimensions();
    let custom = custom_text_blocks(options);
    let block_texts: Vec<(usize, String, String)> = if custom.is_empty() {
        corpus_selection(languages, options.pages, options.seed)
            .into_iter()
            .map(|(corpus_index, entry)| {
                (
                    corpus_index,
                    entry.text.to_string(),
                    entry.language.to_string(),
                )
            })
            .collect()
    } else {
        custom
            .into_iter()
            .enumerate()
            .map(|(index, text)| {
                let language = detect_custom_language(&text, languages);
                (index, text, language)
            })
            .collect()
    };
    let printable_width = page_width - MARGIN_X * 2.0;
    let mut pages = Vec::new();
    let mut blocks = Vec::new();
    let mut warnings = Vec::new();
    for (idx, (corpus_index, text, language)) in block_texts.into_iter().enumerate() {
        let page = idx as u32 + 1;
        let id = format!("p{page}-block");
        let (printed_lines, missing) =
            wrap_block(fonts, &text, &language, printable_width, PRINT_SIZE);
        append_missing_warnings(&mut warnings, &missing, &format!("{id} ({language})"));
        let height = printed_lines.len() as f32 * PRINT_LEADING + 5.0;
        pages.push(TemplatePageSpec {
            page,
            block_id: id.clone(),
        });
        blocks.push(TemplateBlock {
            id,
            page,
            text,
            language,
            corpus_index,
            x: MARGIN_X,
            y: BLOCK_TOP,
            width: printable_width,
            height,
            printed_lines,
        });
    }

    let mut instruction_missing = Vec::new();
    measure_text(fonts, INSTRUCTION, "en", 8.0, &mut instruction_missing);
    append_missing_warnings(&mut warnings, &instruction_missing, "the instruction line");
    let footer_sample = format!(
        "oblyx-template:v{}:{}:page 1",
        TEMPLATE_VERSION, TEMPLATE_ID
    );
    let mut footer_missing = Vec::new();
    measure_text(fonts, &footer_sample, "en", 6.5, &mut footer_missing);
    append_missing_warnings(&mut warnings, &footer_missing, "the page footer");

    let mut normalized_options = options.clone();
    normalized_options.languages = languages.to_vec();
    TemplateSpec {
        version: TEMPLATE_VERSION,
        id: TEMPLATE_ID.into(),
        page_width,
        page_height,
        options: normalized_options,
        paper: PaperSpec {
            style: options.paper,
            spacing_mm: options.spacing.millimeters(),
            spacing_pt: options.spacing.points(),
            margin_x: MARGIN_X,
            margin_top: 42.0,
            margin_bottom: 42.0,
        },
        pages,
        blocks,
        instruction: INSTRUCTION.into(),
        warnings,
    }
}

/// Build the v2 spec for already-normalized options. `fonts` is a list of
/// `(font_name, font_bytes)` pairs; bytes may be gzip-compressed. This function
/// uses the actual font advances for wrapping, so the returned `printed_lines`
/// match the PDF generated with the same fonts.
pub fn template_spec_v2(
    options: &TemplateOptions,
    fonts: &[TemplateFont<'_>],
) -> Result<TemplateSpec> {
    let languages = normalized_supported_languages(options)?;
    with_parsed_fonts(fonts, |font_set| {
        validate_required_fonts(&languages, font_set)?;
        Ok(build_spec(options, &languages, font_set))
    })
}

pub fn parse_template_options(options_json: &str) -> Result<TemplateOptions> {
    if options_json.trim().is_empty() || options_json.trim() == "null" {
        return Ok(TemplateOptions::default());
    }
    serde_json::from_str(options_json).context("parse template options JSON")
}

fn num(v: f32) -> String {
    if !v.is_finite() {
        return "0".into();
    }
    let mut s = format!("{v:.2}");
    while s.contains('.') && s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    if s == "-0" { "0".into() } else { s }
}

#[derive(Default)]
struct PdfOutlineBuilder {
    path: String,
    x: f32,
    y: f32,
}

impl OutlineBuilder for PdfOutlineBuilder {
    fn move_to(&mut self, x: f32, y: f32) {
        self.x = x;
        self.y = y;
        let _ = writeln!(self.path, "{} {} m", num(x), num(y));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.x = x;
        self.y = y;
        let _ = writeln!(self.path, "{} {} l", num(x), num(y));
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        // PDF has cubic Béziers only. Elevate the quadratic segment using the
        // standard control-point conversion before writing a `c` operator.
        let c1x = self.x + (2.0 / 3.0) * (x1 - self.x);
        let c1y = self.y + (2.0 / 3.0) * (y1 - self.y);
        let c2x = x + (2.0 / 3.0) * (x1 - x);
        let c2y = y + (2.0 / 3.0) * (y1 - y);
        let _ = writeln!(
            self.path,
            "{} {} {} {} {} {} c",
            num(c1x),
            num(c1y),
            num(c2x),
            num(c2y),
            num(x),
            num(y)
        );
        self.x = x;
        self.y = y;
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let _ = writeln!(
            self.path,
            "{} {} {} {} {} {} c",
            num(x1),
            num(y1),
            num(x2),
            num(y2),
            num(x),
            num(y)
        );
        self.x = x;
        self.y = y;
    }

    fn close(&mut self) {
        self.path.push_str("h\n");
    }
}

struct OutlineText<'a> {
    x: f32,
    y_topdown: f32,
    size: f32,
    gray: f32,
    text: &'a str,
    language: &'a str,
}

fn outline_text_op(text: OutlineText<'_>, page_h: f32, fonts: &FontSet<'_>) -> String {
    // PDF user space is y-up, as are font outline coordinates. The baseline is
    // therefore the inverse of our top-down layout coordinate, with no y-flip.
    let baseline = page_h - text.y_topdown;
    let preferred = fonts.preferred_index(text.language);
    let mut out = String::new();
    let mut pen_x = text.x;
    for ch in text.text.chars() {
        let Some(glyph) = fonts.resolve_glyph(ch, preferred) else {
            pen_x += text.size * 0.5;
            continue;
        };
        let font = &fonts.fonts[glyph.font];
        let scale = text.size / f32::from(glyph.units_per_em);
        let mut builder = PdfOutlineBuilder::default();
        if font.face.outline_glyph(glyph.id, &mut builder).is_some() && !builder.path.is_empty() {
            let _ = write!(
                out,
                "q\n{} g\n{} 0 0 {} {} {} cm\n{}f\nQ\n",
                num(text.gray),
                num(scale),
                num(scale),
                num(pen_x),
                num(baseline),
                builder.path
            );
        }
        pen_x += glyph_width(glyph, text.size);
    }
    out
}

fn line_op(x0: f32, y0: f32, x1: f32, y1: f32, page_h: f32) -> String {
    format!(
        "{} {} m {} {} l S\n",
        num(x0),
        num(page_h - y0),
        num(x1),
        num(page_h - y1)
    )
}

fn page_content(spec: &TemplateSpec, page_no: u32, fonts: &FontSet<'_>) -> String {
    let w = spec.page_width;
    let h = spec.page_height;
    let mut s = String::with_capacity(64 * 1024);
    s.push_str("q\n1 1 1 rg\n0 0 ");
    s.push_str(&num(w));
    s.push(' ');
    s.push_str(&num(h));
    s.push_str(" re f\nQ\n");

    // Ordinary notebook paper across the whole page. The printed block sits on
    // top of this normal ruling; there are no capture boxes.
    s.push_str("0.78 0.85 0.9 RG\n0.45 w\n");
    let left = spec.paper.margin_x;
    let right = w - spec.paper.margin_x;
    let mut y = spec.paper.margin_top;
    while y <= h - spec.paper.margin_bottom {
        s.push_str(&line_op(left, y, right, y, h));
        y += spec.paper.spacing_pt;
    }
    if spec.paper.style == PaperStyle::Grid {
        let mut x = left;
        while x <= right + 0.1 {
            s.push_str(&line_op(
                x,
                spec.paper.margin_top,
                x,
                h - spec.paper.margin_bottom,
                h,
            ));
            x += spec.paper.spacing_pt;
        }
    }

    if page_no == 1 {
        s.push_str(&outline_text_op(
            OutlineText {
                x: left,
                y_topdown: 32.0,
                size: 8.0,
                gray: 0.36,
                text: &spec.instruction,
                language: "en",
            },
            h,
            fonts,
        ));
    }
    if let Some(block) = spec.blocks.iter().find(|b| b.page == page_no) {
        let mut ty = block.y + PRINT_SIZE;
        for line in &block.printed_lines {
            s.push_str(&outline_text_op(
                OutlineText {
                    x: block.x,
                    y_topdown: ty,
                    size: PRINT_SIZE,
                    gray: 0.48,
                    text: line,
                    language: &block.language,
                },
                h,
                fonts,
            ));
            ty += PRINT_LEADING;
        }
    }
    let footer = format!(
        "oblyx-template:v{}:{}:page {}",
        spec.version, spec.id, page_no
    );
    s.push_str(&outline_text_op(
        OutlineText {
            x: left,
            y_topdown: h - 20.0,
            size: 6.5,
            gray: 0.62,
            text: &footer,
            language: "en",
        },
        h,
        fonts,
    ));
    s
}

fn build_pdf(page_width: f32, page_height: f32, contents: &[String]) -> Vec<u8> {
    let page_count = contents.len();
    let object_count = 2 + page_count * 2;
    let mut objects: Vec<Vec<u8>> = vec![Vec::new(); object_count + 1];
    objects[1] = b"<< /Type /Catalog /Pages 2 0 R >>".to_vec();
    let mut kids = String::new();
    for i in 0..page_count {
        let _ = write!(kids, "{} 0 R ", 3 + i * 2);
    }
    objects[2] = format!("<< /Type /Pages /Kids [{kids}] /Count {page_count} >>").into_bytes();
    for (i, content) in contents.iter().enumerate() {
        let page_obj = 3 + i * 2;
        let content_obj = page_obj + 1;
        objects[page_obj] = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Contents {} 0 R >>",
            num(page_width),
            num(page_height),
            content_obj
        )
        .into_bytes();
        let mut stream = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
        stream.extend_from_slice(content.as_bytes());
        stream.extend_from_slice(b"\nendstream");
        objects[content_obj] = stream;
    }

    let mut out = Vec::with_capacity(64 * 1024);
    out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets = vec![0usize; object_count + 1];
    for i in 1..=object_count {
        offsets[i] = out.len();
        out.extend_from_slice(format!("{i} 0 obj\n").as_bytes());
        out.extend_from_slice(&objects[i]);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", object_count + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets.iter().skip(1) {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            object_count + 1
        )
        .as_bytes(),
    );
    out
}

/// Render a v2 natural-capture template PDF. The PDF is written directly here
/// rather than through `render::pdf` because that renderer intentionally has a
/// fixed A4 MediaBox; template printing needs exact letter/A4 geometry. All
/// text is emitted as filled glyph outlines, so the PDF contains no font
/// objects or encoding dependencies.
fn render_template_pdf(spec: &TemplateSpec, fonts: &FontSet<'_>) -> Vec<u8> {
    let contents: Vec<String> = spec
        .pages
        .iter()
        .map(|p| page_content(spec, p.page, fonts))
        .collect();
    build_pdf(spec.page_width, spec.page_height, &contents)
}

pub fn template_pdf_and_spec(
    options_json: &str,
    fonts: &[TemplateFont<'_>],
) -> Result<(Vec<u8>, String)> {
    let options = parse_template_options(options_json)?;
    let languages = normalized_supported_languages(&options)?;
    with_parsed_fonts(fonts, |font_set| {
        validate_required_fonts(&languages, font_set)?;
        let spec = build_spec(&options, &languages, font_set);
        let pdf = render_template_pdf(&spec, font_set);
        Ok((pdf, serde_json::to_string(&spec)?))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LATIN_FONT: &[u8] = include_bytes!("../../web/www/fonts/noto-sans.ttf.gz");
    const HAN_FONT: &[u8] = include_bytes!("../../web/www/fonts/noto-sans-sc.otf.gz");

    fn test_fonts() -> [TemplateFont<'static>; 2] {
        [(LATIN_FONT_NAME, LATIN_FONT), (HAN_FONT_NAME, HAN_FONT)]
    }

    #[test]
    fn corpus_has_four_paragraphs_for_each_supported_language() {
        for language in SUPPORTED_LANGUAGES {
            let count = CORPUS
                .iter()
                .filter(|entry| entry.language == *language)
                .count();
            assert_eq!(count, 4, "language {language}");
        }
    }

    #[test]
    fn embedded_corpus_is_covered_by_prepared_fonts() {
        let fonts = test_fonts();
        let loaded = load_font_data(&fonts).unwrap();
        let parsed = parse_font_data(&loaded).unwrap();
        let set = FontSet { fonts: parsed };
        for entry in CORPUS {
            let preferred = set.preferred_index(entry.language);
            let missing: Vec<char> = entry
                .text
                .chars()
                .filter(|&ch| set.resolve_glyph(ch, preferred).is_none())
                .collect();
            assert!(
                missing.is_empty(),
                "{} corpus has missing glyphs: {:?}",
                entry.language,
                missing
            );
        }
    }

    #[test]
    fn gzip_and_raw_font_bytes_produce_identical_template_pdf() {
        let gz = decode_font_bytes(LATIN_FONT_NAME, LATIN_FONT).unwrap();
        assert!(gz.len() > LATIN_FONT.len());
        assert!(gz.starts_with(&[0, 1, 0, 0]) || gz.starts_with(b"OTTO"));
        let compressed = [(LATIN_FONT_NAME, LATIN_FONT)];
        let raw = [(LATIN_FONT_NAME, gz.as_slice())];
        let options = serde_json::json!({"pages": 1}).to_string();
        let (compressed_pdf, _) = template_pdf_and_spec(&options, &compressed).unwrap();
        let (raw_pdf, _) = template_pdf_and_spec(&options, &raw).unwrap();
        assert_eq!(compressed_pdf, raw_pdf);
    }

    #[test]
    fn default_spec_has_blocks_not_line_boxes() {
        let spec = template_spec_v2(&TemplateOptions::default(), &test_fonts()).unwrap();
        assert_eq!(spec.version, 2);
        assert_eq!(spec.pages.len(), DEFAULT_PAGES);
        assert_eq!(spec.blocks.len(), DEFAULT_PAGES);
        assert!(spec.blocks.iter().all(|b| b.language == "en"));
        assert!(
            spec.blocks
                .iter()
                .all(|b| !b.text.is_empty() && !b.printed_lines.is_empty())
        );
        assert_eq!(spec.instruction, INSTRUCTION);
        assert!(spec.warnings.is_empty(), "{:?}", spec.warnings);
    }

    #[test]
    fn language_selection_is_round_robin_and_seeded() {
        let options = TemplateOptions {
            pages: 4,
            languages: vec!["en".into(), "ru".into(), "zh".into()],
            seed: Some(42),
            ..TemplateOptions::default()
        };
        let a = template_spec_v2(&options, &test_fonts()).unwrap();
        let b = template_spec_v2(&options, &test_fonts()).unwrap();
        assert_eq!(a.blocks, b.blocks);
        assert_eq!(
            a.blocks
                .iter()
                .map(|b| b.language.as_str())
                .collect::<Vec<_>>(),
            vec!["en", "ru", "zh", "en"]
        );
        let mut different_seed = options.clone();
        different_seed.seed = Some(43);
        let c = template_spec_v2(&different_seed, &test_fonts()).unwrap();
        assert_ne!(a.blocks, c.blocks);
    }

    #[test]
    fn page_count_is_honored_by_cycling_language_corpus() {
        let spec = template_spec_v2(
            &TemplateOptions {
                pages: 6,
                ..TemplateOptions::default()
            },
            &test_fonts(),
        )
        .unwrap();
        assert_eq!(spec.pages.len(), 6);
        assert_eq!(spec.blocks.len(), 6);
        assert!(spec.blocks.iter().all(|block| block.language == "en"));
        assert!(spec.blocks[4].corpus_index == spec.blocks[0].corpus_index);
    }

    #[test]
    fn custom_text_replaces_corpus_and_splits_pages() {
        let first = "My own capture paragraph stays exactly here.";
        let second = (0..14)
            .map(|i| format!("Sentence {i} gives the copier another natural line."))
            .collect::<Vec<_>>()
            .join(" ");
        let spec = template_spec_v2(
            &TemplateOptions {
                pages: 4,
                text_source: TemplateTextSource::Custom,
                custom_text: format!("{first}\n\n{second}"),
                ..TemplateOptions::default()
            },
            &test_fonts(),
        )
        .unwrap();

        assert!(spec.blocks.len() >= 3);
        assert_eq!(spec.pages.len(), spec.blocks.len());
        assert_eq!(spec.blocks[0].text, first);
        assert_eq!(spec.blocks[0].corpus_index, 0);
        assert_eq!(spec.blocks[1].corpus_index, 1);
        assert!(
            spec.blocks
                .iter()
                .all(|block| block.text.chars().count() <= CUSTOM_CHUNK_MAX_CHARS)
        );
        assert!(
            spec.blocks
                .iter()
                .all(|block| !block.printed_lines.is_empty())
        );
    }

    #[test]
    fn custom_latin_nfd_text_is_composed_before_layout() {
        let spec = template_spec_v2(
            &TemplateOptions {
                text_source: TemplateTextSource::Custom,
                custom_text: "u\u{308}ber e\u{301}lèves".into(),
                ..TemplateOptions::default()
            },
            &test_fonts(),
        )
        .unwrap();
        assert_eq!(spec.blocks[0].text, "über élèves");
    }

    #[test]
    fn missing_glyphs_are_warnings_not_substitutes() {
        let spec = template_spec_v2(
            &TemplateOptions {
                text_source: TemplateTextSource::Custom,
                custom_text: "plain text ♞ more".into(),
                ..TemplateOptions::default()
            },
            &test_fonts(),
        )
        .unwrap();
        assert!(
            spec.warnings
                .iter()
                .any(|warning| warning.contains("♞") && warning.contains("U+265E")),
            "{:?}",
            spec.warnings
        );
    }

    #[test]
    fn missing_required_font_lists_language() {
        let err = template_spec_v2(
            &TemplateOptions {
                languages: vec!["zh".into()],
                ..TemplateOptions::default()
            },
            &[(LATIN_FONT_NAME, LATIN_FONT)],
        )
        .unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains("noto-sans-sc"), "{message}");
        assert!(message.contains("zh"), "{message}");
    }

    #[test]
    fn outline_extraction_and_pdf_use_paths_without_font_objects() {
        let gz = decode_font_bytes(LATIN_FONT_NAME, LATIN_FONT).unwrap();
        let face = Face::parse(&gz, 0).unwrap();
        let glyph = face.glyph_index('A').unwrap();
        let mut builder = PdfOutlineBuilder::default();
        let bbox = face.outline_glyph(glyph, &mut builder).unwrap();
        assert!(bbox.x_min >= 0 && bbox.y_min >= 0);
        assert!(bbox.x_max > bbox.x_min + 300, "{bbox:?}");
        assert!(bbox.y_max > bbox.y_min + 500, "{bbox:?}");
        assert!(builder.path.contains(" m\n"));
        assert!(builder.path.contains(" c\n") || builder.path.contains(" l\n"));
        assert!(builder.path.contains("h\n"));

        let han_raw = decode_font_bytes(HAN_FONT_NAME, HAN_FONT).unwrap();
        assert!(
            han_raw.starts_with(b"OTTO"),
            "Noto Sans SC subset should stay CFF-flavored"
        );
        let han_face = Face::parse(&han_raw, 0).unwrap();
        let han_glyph = han_face.glyph_index('中').unwrap();
        let mut han_builder = PdfOutlineBuilder::default();
        let han_bbox = han_face.outline_glyph(han_glyph, &mut han_builder).unwrap();
        assert!(han_bbox.x_max > han_bbox.x_min + 500, "{han_bbox:?}");
        assert!(han_bbox.y_max > han_bbox.y_min + 500, "{han_bbox:?}");
        assert!(
            han_builder.path.contains(" m\n")
                && (han_builder.path.contains(" c\n") || han_builder.path.contains(" l\n")),
            "CFF outline should contain path segments"
        );

        let spec = template_spec_v2(&TemplateOptions::default(), &test_fonts()).unwrap();
        let loaded = load_font_data(&test_fonts()).unwrap();
        let parsed = parse_font_data(&loaded).unwrap();
        let set = FontSet { fonts: parsed };
        let pdf = render_template_pdf(&spec, &set);
        assert!(pdf.starts_with(b"%PDF-"));
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("/MediaBox [0 0 612 792]"));
        assert!(
            !text.contains("/Font"),
            "PDF must not reference font objects"
        );
        assert!(text.contains(" cm\n"), "missing glyph transform");
        assert!(text.contains(" m\n"), "missing path move operator");
        assert!(text.contains(" c\n"), "missing cubic path operator");
        assert!(text.contains("f\nQ"), "missing filled outline");
    }

    #[test]
    fn chinese_wraps_at_character_boundaries_inside_width() {
        let fonts = test_fonts();
        let loaded = load_font_data(&fonts).unwrap();
        let parsed = parse_font_data(&loaded).unwrap();
        let set = FontSet { fonts: parsed };
        let zh = CORPUS.iter().find(|entry| entry.language == "zh").unwrap();
        let printable_width = 612.0 - MARGIN_X * 2.0;
        let repeated = zh.text.repeat(3);
        let (lines, missing) = wrap_block(&set, &repeated, "zh", printable_width, PRINT_SIZE);
        assert!(missing.is_empty());
        assert!(lines.len() > 1, "{lines:?}");
        for line in &lines {
            let mut line_missing = Vec::new();
            let width = measure_text(&set, line, "zh", PRINT_SIZE, &mut line_missing);
            assert!(
                width <= printable_width + 0.1,
                "{width} > {printable_width}: {line}"
            );
        }
    }

    #[test]
    fn pdf_media_box_matches_requested_page_size() {
        let spec = template_spec_v2(
            &TemplateOptions {
                page_size: TemplatePageSize::A4,
                ..TemplateOptions::default()
            },
            &test_fonts(),
        )
        .unwrap();
        let loaded = load_font_data(&test_fonts()).unwrap();
        let parsed = parse_font_data(&loaded).unwrap();
        let set = FontSet { fonts: parsed };
        let pdf = render_template_pdf(&spec, &set);
        assert!(pdf.starts_with(b"%PDF-"));
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("/MediaBox [0 0 595.28 841.89]"));
        assert!(!text.contains("/MediaBox [0 0 612 792]"));
    }
}
