//! `read_file`: turns a document into what the model can use.
//!
//! Text files are decoded (UTF-8, UTF-16, CP949/EUC-KR). PDFs go to the model as native
//! `document` blocks where it takes them, in page ranges when they are long, and as extracted text
//! otherwise. DOCX, XLSX, PPTX and HWPX are extracted to text, images become image blocks, and
//! formats nobody here can read (binary `.hwp`, old Office files) are answered with a plain
//! "cannot read this format". Every cap says so when it cuts something off.

use std::{
    fs,
    io::{Cursor, Read},
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
};

use base64::Engine;
use calamine::{Data, Reader as _};
use quick_xml::{Reader as XmlReader, events::Event};
use serde_json::{Value, json};

pub const TOOL_NAME: &str = "read_file";

/// Characters of text returned by one call.
pub const MAX_TEXT_CHARS: usize = 60_000;
/// Pages of a PDF sent as one document block.
pub const MAX_NATIVE_PAGES: u32 = 100;
/// Bytes of a PDF sent as one document block. The whole request, which carries every earlier
/// document again, may not pass 32 MB.
pub const MAX_NATIVE_BYTES: usize = 10 * 1024 * 1024;
/// Largest image sent as an image block, and the largest side the API takes.
pub const MAX_IMAGE_BYTES: usize = 3_500_000;
pub const MAX_IMAGE_SIDE: u32 = 8000;
/// Largest file the reader opens at all.
const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;
/// Largest text file decoded; larger ones are cut by the shell instead.
const MAX_TEXT_BYTES: u64 = 32 * 1024 * 1024;
/// Largest XML part of an Office file unpacked (a guard against zip bombs).
const MAX_XML_BYTES: u64 = 64 * 1024 * 1024;
/// Rows of a sheet shown per call.
const MAX_SHEET_ROWS: usize = 2000;

/// The page range of a request: 1-based and inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pages {
    pub from: u32,
    pub to: u32,
}

impl Pages {
    /// Parses `"7"`, `"3-9"` or `"12-"` (to the end).
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let bad = || format!("`pages` must look like 7, 3-9 or 12-; got `{text}`");
        let number = |part: &str| part.trim().parse::<u32>().ok().filter(|n| *n >= 1);
        let range = match text.split_once('-') {
            None => number(text).map(|n| Self { from: n, to: n }),
            Some((from, "")) => number(from).map(|from| Self { from, to: u32::MAX }),
            Some((from, to)) => number(from).zip(number(to)).map(|(from, to)| Self { from, to }),
        };
        range.filter(|range| range.from <= range.to).ok_or_else(bad)
    }
}

/// What a call asks for besides the path.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// PDF pages or presentation slides.
    pub pages: Option<Pages>,
    /// The worksheet to show; every sheet when unset.
    pub sheet: Option<String>,
    /// Where in the extracted text to start, in characters, to continue a cut-off result.
    pub offset: usize,
    /// Send PDFs as document blocks. Off: the text is extracted instead.
    pub native_pdf: bool,
}

/// One piece of the result.
#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Text(String),
    Image { media_type: &'static str, data: Vec<u8> },
    Pdf { title: String, data: Vec<u8> },
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Output {
    pub parts: Vec<Part>,
}

impl Output {
    fn text(text: String) -> Self {
        Self { parts: vec![Part::Text(text)] }
    }

    /// All the text of the result, joined.
    pub fn text_of(&self) -> String {
        self.parts
            .iter()
            .filter_map(|part| match part {
                Part::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Bytes of PDF documents in the result.
    pub fn document_bytes(&self) -> usize {
        self.parts
            .iter()
            .map(|part| match part {
                Part::Pdf { data, .. } => data.len(),
                _ => 0,
            })
            .sum()
    }

    /// Whether the model gets something it has to look at (an image or a document).
    pub fn has_media(&self) -> bool {
        self.parts.iter().any(|part| !matches!(part, Part::Text(_)))
    }

    /// The `content` of a `tool_result`: a string for text, else content blocks.
    pub fn to_content(&self) -> Value {
        if !self.has_media() {
            return Value::String(self.text_of());
        }
        let engine = base64::engine::general_purpose::STANDARD;
        Value::Array(
            self.parts
                .iter()
                .map(|part| match part {
                    Part::Text(text) => json!({"type": "text", "text": text}),
                    Part::Image { media_type, data } => json!({
                        "type": "image",
                        "source": {"type": "base64", "media_type": media_type, "data": engine.encode(data)},
                    }),
                    Part::Pdf { title, data } => json!({
                        "type": "document",
                        "title": title,
                        "source": {"type": "base64", "media_type": "application/pdf", "data": engine.encode(data)},
                    }),
                })
                .collect(),
        )
    }
}

/// The tool definition sent to the model.
pub fn definition() -> Value {
    json!({
        "name": TOOL_NAME,
        "description": "Read a file the way the owner would see it, whatever its format: text and code (the \
            encoding is detected: UTF-8, UTF-16, Korean CP949), PDF (shown to you as the document itself, \
            pages and pictures included), Word (.docx), Excel (.xlsx, .xls), PowerPoint (.pptx), Hancom \
            (.hwpx) and images. Binary .hwp and old Word or PowerPoint files cannot be read; the result \
            says so, and you must tell the owner. Long files are cut off with a note that says how to \
            get the rest: `pages` for a PDF or a presentation, `sheet` for one worksheet, `offset` to \
            continue text. Use it instead of the shell for documents. It reads only and needs no approval.",
        "input_schema": {
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "The file, absolute or relative to the working directory."},
                "pages": {"type": "string", "description": "PDF pages or slides to show: `7`, `3-9` or `12-`. A PDF of more than 100 pages needs one."},
                "sheet": {"type": "string", "description": "Name of one worksheet of a spreadsheet; every sheet when left out."},
                "offset": {"type": "integer", "description": "Character to start at, to continue a result that was cut off."},
            },
            "required": ["path"],
        },
    })
}

/// A short human summary of a call, for the activity list.
pub fn summary(input: &Value) -> String {
    input.get("path").and_then(Value::as_str).unwrap_or("?").to_owned()
}

/// Reads the arguments of a tool call.
pub fn parse_input(input: &Value, native_pdf: bool) -> Result<(String, Options), String> {
    let path = input
        .get("path")
        .and_then(Value::as_str)
        .filter(|path| !path.trim().is_empty())
        .ok_or("missing string field `path`")?
        .to_owned();
    let pages = match input.get("pages") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if text.trim().is_empty() => None,
        Some(Value::String(text)) => Some(Pages::parse(text)?),
        Some(Value::Number(number)) => Some(Pages::parse(&number.to_string())?),
        Some(_) => return Err("`pages` must be a string like 3-9".to_owned()),
    };
    let sheet = input
        .get("sheet")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned);
    let offset = input.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
    Ok((path, Options { pages, sheet, offset, native_pdf }))
}

/// The kinds of file the reader tells apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Pdf,
    Image(&'static str),
    Docx,
    Xlsx,
    Pptx,
    Hwpx,
    /// An old binary Excel file, which the spreadsheet reader takes.
    Xls,
    /// An Open Document spreadsheet.
    Ods,
    /// Binary `.hwp`.
    Hwp,
    /// Old Word, PowerPoint or other compound files.
    LegacyOffice,
    Text,
}

/// The type of an image from its first bytes.
pub fn image_type(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

fn be16(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?)))
}

fn le16(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?)))
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn le24(bytes: &[u8], at: usize) -> Option<u32> {
    let part = bytes.get(at..at + 3)?;
    Some(u32::from(part[0]) | u32::from(part[1]) << 8 | u32::from(part[2]) << 16)
}

/// Width and height read from the file header, when the format is known.
pub fn image_size(bytes: &[u8]) -> Option<(u32, u32)> {
    match image_type(bytes)? {
        "image/png" => Some((be32(bytes, 16)?, be32(bytes, 20)?)),
        "image/gif" => Some((le16(bytes, 6)?, le16(bytes, 8)?)),
        "image/webp" => match bytes.get(12..16)? {
            b"VP8X" => Some((le24(bytes, 24)? + 1, le24(bytes, 27)? + 1)),
            b"VP8 " => Some((le16(bytes, 26)? & 0x3fff, le16(bytes, 28)? & 0x3fff)),
            b"VP8L" => {
                let bits = u32::from_le_bytes(bytes.get(21..25)?.try_into().ok()?);
                Some(((bits >> 8 & 0x3fff) + 1, (bits >> 22 & 0x3fff) + 1))
            }
            _ => None,
        },
        _ => jpeg_size(bytes),
    }
}

fn jpeg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut at = 2;
    while at + 4 <= bytes.len() {
        if bytes[at] != 0xFF {
            at += 1;
            continue;
        }
        let marker = bytes[at + 1];
        match marker {
            0xFF => at += 1,
            0xD8 | 0x01 | 0xD0..=0xD7 => at += 2,
            // Frame headers; 0xC4, 0xC8 and 0xCC are not frames.
            0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                return Some((be16(bytes, at + 7)?, be16(bytes, at + 5)?));
            }
            _ => at += 2 + be16(bytes, at + 2)? as usize,
        }
    }
    None
}

/// Whether the bytes start like a PDF.
pub fn is_pdf(head: &[u8]) -> bool {
    head.iter()
        .take(1024)
        .collect::<Vec<_>>()
        .windows(5)
        .any(|w| w == [&b'%', &b'P', &b'D', &b'F', &b'-'])
}

fn extension(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

fn zip_has(archive: &mut zip::ZipArchive<Cursor<&[u8]>>, name: &str) -> bool {
    archive.by_name(name).is_ok()
}

fn sniff(bytes: &[u8], ext: &str) -> Kind {
    if is_pdf(bytes) {
        return Kind::Pdf;
    }
    if let Some(media_type) = image_type(bytes) {
        return Kind::Image(media_type);
    }
    if bytes.starts_with(b"PK\x03\x04") {
        if let Ok(mut archive) = zip::ZipArchive::new(Cursor::new(bytes)) {
            if zip_has(&mut archive, "word/document.xml") {
                return Kind::Docx;
            }
            if zip_has(&mut archive, "xl/workbook.xml") {
                return Kind::Xlsx;
            }
            if zip_has(&mut archive, "ppt/presentation.xml") {
                return Kind::Pptx;
            }
            let hwpx = zip_has(&mut archive, "Contents/content.hpf")
                || (0..archive.len()).any(|i| {
                    archive
                        .by_index(i)
                        .is_ok_and(|f| f.name().is_ok_and(|n| n.starts_with("Contents/section")))
                });
            if hwpx {
                return Kind::Hwpx;
            }
            if zip_has(&mut archive, "content.xml") && ext == "ods" {
                return Kind::Ods;
            }
        }
        // A zip of something else, or a Word file with an unusual layout: let the extension say.
        return match ext {
            "docx" => Kind::Docx,
            "xlsx" | "xlsm" => Kind::Xlsx,
            "pptx" => Kind::Pptx,
            "hwpx" => Kind::Hwpx,
            _ => Kind::Text,
        };
    }
    if bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) {
        return match ext {
            "hwp" => Kind::Hwp,
            "xls" => Kind::Xls,
            _ => Kind::LegacyOffice,
        };
    }
    // A `.hwp` file that is not a compound file is still not text.
    if ext == "hwp" {
        return Kind::Hwp;
    }
    Kind::Text
}

/// Reads `path`. The error is a sentence for the model.
pub fn read(path: &Path, options: &Options) -> Result<Output, String> {
    let metadata =
        fs::metadata(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    if metadata.is_dir() {
        return Err(format!(
            "{} is a folder; list it with the file editor's `view` command.",
            path.display()
        ));
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err(format!(
            "{} is {} MB, larger than the reader opens ({} MB); use the shell to look at part of it.",
            path.display(),
            metadata.len() / (1024 * 1024),
            MAX_FILE_BYTES / (1024 * 1024)
        ));
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = extension(path);
    // Text files are the only ones that can be large and still be read whole, so they are cut by
    // size first.
    let bytes = fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let kind = sniff(&bytes, &ext);
    match kind {
        Kind::Pdf => read_pdf(&name, bytes, options),
        Kind::Image(media_type) => read_image(&name, bytes, media_type),
        Kind::Docx => office(&name, "Word document", bytes, options, docx_text),
        Kind::Pptx => read_pptx(&name, &bytes, options),
        Kind::Hwpx => office(&name, "Hancom HWPX document", bytes, options, hwpx_text),
        Kind::Xlsx | Kind::Xls | Kind::Ods => read_sheets(&name, bytes, options),
        Kind::Hwp => Err(format!(
            "Cannot read this format: {name} is a binary .hwp file (Hancom Word), which this \
             computer has no way to open. Tell the owner you could not read it, and ask them to \
             save it as .hwpx or PDF from Hancom Office."
        )),
        Kind::LegacyOffice => Err(format!(
            "Cannot read this format: {name} is an old binary Office file (.doc, .ppt or similar). \
             Tell the owner you could not read it; saved as .docx, .pptx or PDF it can be read."
        )),
        Kind::Text => {
            if metadata.len() > MAX_TEXT_BYTES {
                return Err(format!(
                    "{name} is {} MB of text, larger than the reader decodes in one go; use the \
                     shell to look at part of it.",
                    metadata.len() / (1024 * 1024)
                ));
            }
            read_text(&name, &bytes, options)
        }
    }
}

/// Cuts `text` to the window the options ask for and says what was left out.
fn window(header: &str, text: &str, options: &Options) -> Output {
    let total = text.chars().count();
    let start = options.offset.min(total);
    let shown: String = text.chars().skip(start).take(MAX_TEXT_CHARS).collect();
    let end = start + shown.chars().count();
    let mut out = format!("{header}\n\n{shown}");
    if end < total {
        out.push_str(&format!(
            "\n\n[Truncated: showing characters {start}-{end} of {total}. Call read_file again with \
             offset={end} to continue.]"
        ));
    } else if start > 0 {
        out.push_str(&format!("\n\n[End of file: characters {start}-{total} of {total}.]"));
    }
    Output::text(out)
}

/// Decodes text and names the encoding it used.
pub fn decode_text(bytes: &[u8]) -> (String, &'static str) {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return (String::from_utf8_lossy(rest).into_owned(), "UTF-8 (with BOM)");
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (text, _) = encoding_rs::UTF_16LE.decode_without_bom_handling(rest);
        return (text.into_owned(), "UTF-16 (little endian)");
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (text, _) = encoding_rs::UTF_16BE.decode_without_bom_handling(rest);
        return (text.into_owned(), "UTF-16 (big endian)");
    }
    if let Some(little) = utf16_without_bom(bytes) {
        let encoding = if little { encoding_rs::UTF_16LE } else { encoding_rs::UTF_16BE };
        let (text, _) = encoding.decode_without_bom_handling(bytes);
        let label =
            if little { "UTF-16 (little endian, no BOM)" } else { "UTF-16 (big endian, no BOM)" };
        return (text.into_owned(), label);
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return (text.to_owned(), "UTF-8");
    }
    if let Some(text) =
        encoding_rs::EUC_KR.decode_without_bom_handling_and_without_replacement(bytes)
    {
        return (text.into_owned(), "CP949 (EUC-KR)");
    }
    let (text, _) = encoding_rs::WINDOWS_1252.decode_without_bom_handling(bytes);
    (text.into_owned(), "windows-1252 (a guess: the bytes are neither UTF-8 nor Korean text)")
}

/// Whether the bytes look like UTF-16 without a byte order mark; `Some(true)` for little endian.
fn utf16_without_bom(bytes: &[u8]) -> Option<bool> {
    let sample = &bytes[..bytes.len().min(4096) & !1];
    if sample.len() < 4 {
        return None;
    }
    let pairs = sample.len() / 2;
    let even_zero = sample.chunks(2).filter(|pair| pair[0] == 0).count();
    let odd_zero = sample.chunks(2).filter(|pair| pair[1] == 0).count();
    // Latin text has a zero in one half of every pair; Korean text has few zeros at all, so a
    // file of it is left to the other tests.
    if odd_zero * 10 >= pairs * 3 && even_zero * 20 < pairs {
        Some(true)
    } else if even_zero * 10 >= pairs * 3 && odd_zero * 20 < pairs {
        Some(false)
    } else {
        None
    }
}

fn read_text(name: &str, bytes: &[u8], options: &Options) -> Result<Output, String> {
    let is_utf16 = bytes.starts_with(&[0xFF, 0xFE])
        || bytes.starts_with(&[0xFE, 0xFF])
        || utf16_without_bom(bytes).is_some();
    if !is_utf16 && bytes.iter().take(8192).any(|&byte| byte == 0) {
        return Err(format!(
            "Cannot read this format: {name} is a binary file, not text or a document the reader \
             knows. Tell the owner you could not read it."
        ));
    }
    let (text, encoding) = decode_text(bytes);
    let lines = text.lines().count();
    let header = format!(
        "File: {name} (text, {encoding}, {lines} lines, {} characters)",
        text.chars().count()
    );
    Ok(window(&header, &text, options))
}

fn read_image(name: &str, bytes: Vec<u8>, media_type: &'static str) -> Result<Output, String> {
    let (width, height) = image_size(&bytes).unwrap_or((0, 0));
    if width == 0 || height == 0 || width > MAX_IMAGE_SIDE || height > MAX_IMAGE_SIDE {
        return Err(format!(
            "{name} is an image the model cannot take directly (size {width}x{height}, at most \
             {MAX_IMAGE_SIDE} pixels a side). Tell the owner, or scale it down with the shell."
        ));
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(format!(
            "{name} is an image of {} MB, larger than the {} MB shown directly. Scale it down with \
             the shell first, or tell the owner you could not look at it.",
            bytes.len() / (1024 * 1024),
            MAX_IMAGE_BYTES / (1024 * 1024)
        ));
    }
    Ok(Output {
        parts: vec![
            Part::Text(format!("File: {name} (image, {width}x{height}, {media_type})")),
            Part::Image { media_type, data: bytes },
        ],
    })
}

// --- PDF -------------------------------------------------------------------------------------

/// Number of pages of a PDF, or `None` when it cannot be parsed.
pub fn pdf_page_count(bytes: &[u8]) -> Option<u32> {
    let doc = catch_unwind(AssertUnwindSafe(|| lopdf::Document::load_mem(bytes))).ok()?.ok()?;
    u32::try_from(doc.get_pages().len()).ok()
}

fn read_pdf(name: &str, bytes: Vec<u8>, options: &Options) -> Result<Output, String> {
    let loaded = catch_unwind(AssertUnwindSafe(|| lopdf::Document::load_mem(&bytes)))
        .map_err(|_| format!("{name} is a PDF that could not be opened (it is damaged)."))?;
    let mut doc = loaded.map_err(|e| format!("{name} is a PDF that could not be opened: {e}"))?;
    if doc.is_encrypted() {
        return Err(format!(
            "Cannot read this format: {name} is a password-protected PDF. Ask the owner for an \
             unprotected copy, or tell them you could not read it."
        ));
    }
    let pages = u32::try_from(doc.get_pages().len()).unwrap_or(u32::MAX);
    if pages == 0 {
        return Err(format!("{name} is a PDF without pages."));
    }
    let (from, to, asked) = match options.pages {
        Some(range) => {
            if range.from > pages {
                return Err(format!(
                    "{name} has {pages} pages; page {} does not exist.",
                    range.from
                ));
            }
            (range.from, range.to.min(pages), true)
        }
        None => (1, pages.min(MAX_NATIVE_PAGES), false),
    };
    if asked && to - from + 1 > MAX_NATIVE_PAGES && options.native_pdf {
        return Err(format!(
            "{name} has {pages} pages; at most {MAX_NATIVE_PAGES} can be shown at once. Ask for \
             a range such as pages=\"{from}-{}\".",
            from + MAX_NATIVE_PAGES - 1
        ));
    }
    let (from, to) =
        if options.native_pdf { (from, to.min(from + MAX_NATIVE_PAGES - 1)) } else { (from, to) };
    let whole = from == 1 && to == pages;
    let mut note = if whole {
        format!("File: {name} (PDF, {pages} pages)")
    } else {
        format!("File: {name} (PDF, {pages} pages; showing pages {from}-{to})")
    };
    if !whole && to < pages {
        note.push_str(&format!(
            "\n[Pages {}-{pages} are not shown. Call read_file again with pages=\"{}-\" for the rest.]",
            to + 1,
            to + 1
        ));
    }
    if options.native_pdf {
        let data = if whole && bytes.len() <= MAX_NATIVE_BYTES {
            bytes
        } else {
            let keep: Vec<u32> = (from..=to).collect();
            let drop: Vec<u32> = (1..=pages).filter(|page| !keep.contains(page)).collect();
            doc.delete_pages(&drop);
            doc.prune_objects();
            let mut out = Vec::new();
            doc.save_to(&mut out).map_err(|e| format!("cannot cut pages out of {name}: {e}"))?;
            out
        };
        if data.len() > MAX_NATIVE_BYTES {
            return Err(format!(
                "{name} (pages {from}-{to}) is {} MB, more than the {} MB that can be shown at \
                 once. Ask for fewer pages, e.g. pages=\"{from}-{}\".",
                data.len() / (1024 * 1024),
                MAX_NATIVE_BYTES / (1024 * 1024),
                from + (to - from) / 2
            ));
        }
        return Ok(Output {
            parts: vec![Part::Text(note), Part::Pdf { title: name.to_owned(), data }],
        });
    }
    // The text of each page, when the model cannot be given the document itself.
    let mut text = String::new();
    let mut empty = 0;
    for page in from..=to {
        let extracted =
            catch_unwind(AssertUnwindSafe(|| doc.extract_text(&[page]))).ok().and_then(Result::ok);
        let extracted = extracted.unwrap_or_default();
        if extracted.trim().is_empty() {
            empty += 1;
        }
        text.push_str(&format!("--- page {page} ---\n{}\n", extracted.trim()));
    }
    note.push_str("\n[The text of the pages, extracted from the file; layout and pictures are lost and the extraction can be incomplete.]");
    if empty == to - from + 1 {
        note.push_str("\n[No text could be extracted: the PDF may be a scan. Tell the owner the content could not be read.]");
    }
    Ok(window(&note, &text, options))
}

// --- Office ----------------------------------------------------------------------------------

fn read_entry(archive: &mut zip::ZipArchive<Cursor<&[u8]>>, name: &str) -> Result<Vec<u8>, String> {
    let entry =
        archive.by_name(name).map_err(|e| format!("cannot read {name} in the file: {e}"))?;
    let mut data = Vec::new();
    entry
        .take(MAX_XML_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|e| format!("cannot unpack {name}: {e}"))?;
    if data.len() as u64 > MAX_XML_BYTES {
        return Err(format!(
            "{name} inside the file is larger than {} MB unpacked.",
            MAX_XML_BYTES / (1024 * 1024)
        ));
    }
    Ok(data)
}

type Archive<'a> = zip::ZipArchive<Cursor<&'a [u8]>>;

fn office(
    name: &str,
    what: &str,
    bytes: Vec<u8>,
    options: &Options,
    extract: fn(&mut Archive<'_>) -> Result<String, String>,
) -> Result<Output, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes.as_slice()))
        .map_err(|e| format!("{name} could not be opened as a {what}: {e}"))?;
    let text = extract(&mut archive)?;
    if text.trim().is_empty() {
        return Ok(Output::text(format!(
            "File: {name} ({what}) has no text in it. Pictures and text boxes inside it are not read."
        )));
    }
    let header = format!(
        "File: {name} ({what}, {} characters of text; pictures are not shown)",
        text.chars().count()
    );
    Ok(window(&header, &text, options))
}

#[derive(Clone, Copy)]
struct XmlRules {
    paragraph: &'static str,
    text: &'static str,
    row: &'static str,
    cell: &'static str,
    tab: &'static str,
    line_break: &'static str,
}

/// The text of an XML part: one line per paragraph, one line per table row with the cells
/// separated by tabs.
fn xml_text(data: &[u8], rules: XmlRules) -> String {
    let mut reader = XmlReader::from_reader(data);
    let mut out = String::new();
    let mut in_text = false;
    let mut in_cell = 0usize;
    let mut cell_started = false;
    let end_line = |out: &mut String| {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
    };
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = e.local_name().into_inner();
                if name == rules.text {
                    in_text = true;
                } else if name == rules.cell {
                    if in_cell == 0 && cell_started {
                        out.push('\t');
                    }
                    in_cell += 1;
                    cell_started = true;
                } else if name == rules.row {
                    cell_started = false;
                }
            }
            Ok(Event::Empty(e)) => {
                let name = e.local_name().into_inner();
                if name == rules.tab {
                    out.push('\t');
                } else if name == rules.line_break {
                    out.push(if in_cell > 0 { ' ' } else { '\n' });
                }
            }
            Ok(Event::End(e)) => {
                let name = e.local_name().into_inner();
                if name == rules.text {
                    in_text = false;
                } else if name == rules.paragraph {
                    if in_cell > 0 {
                        if !out.ends_with(['\t', ' ']) && !out.ends_with('\n') {
                            out.push(' ');
                        }
                    } else {
                        end_line(&mut out);
                    }
                } else if name == rules.cell {
                    in_cell = in_cell.saturating_sub(1);
                    while out.ends_with(' ') {
                        out.pop();
                    }
                } else if name == rules.row {
                    end_line(&mut out);
                    cell_started = false;
                }
            }
            Ok(Event::Text(text)) if in_text => out.push_str(&text.xml10_content()),
            Ok(Event::GeneralRef(reference)) if in_text => {
                if let Ok(Some(ch)) = reference.resolve_char_ref() {
                    out.push(ch);
                } else {
                    match &*reference {
                        "amp" => out.push('&'),
                        "lt" => out.push('<'),
                        "gt" => out.push('>'),
                        "apos" => out.push('\''),
                        "quot" => out.push('"'),
                        _ => {}
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }
    out
}

const DOCX_RULES: XmlRules =
    XmlRules { paragraph: "p", text: "t", row: "tr", cell: "tc", tab: "tab", line_break: "br" };
const PPTX_RULES: XmlRules =
    XmlRules { paragraph: "p", text: "t", row: "tr", cell: "tc", tab: "tab", line_break: "br" };
const HWPX_RULES: XmlRules = XmlRules {
    paragraph: "p",
    text: "t",
    row: "tr",
    cell: "tc",
    tab: "tab",
    line_break: "lineBreak",
};

fn docx_text(archive: &mut zip::ZipArchive<Cursor<&[u8]>>) -> Result<String, String> {
    let mut text = xml_text(&read_entry(archive, "word/document.xml")?, DOCX_RULES);
    for (part, title) in [("word/footnotes.xml", "Footnotes"), ("word/endnotes.xml", "Endnotes")] {
        if let Ok(data) = read_entry(archive, part) {
            let notes = xml_text(&data, DOCX_RULES);
            if !notes.trim().is_empty() {
                text.push_str(&format!("\n{title}:\n{notes}"));
            }
        }
    }
    Ok(text)
}

/// Numbers in file names such as `section12.xml`, for ordering.
fn numbered(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    dir: &str,
    stem: &str,
) -> Vec<(u32, String)> {
    let mut found: Vec<(u32, String)> = (0..archive.len())
        .filter_map(|i| {
            archive.by_index(i).ok().and_then(|f| f.name().ok().map(|n| n.into_owned()))
        })
        .filter_map(|name| {
            let rest = name.strip_prefix(dir)?.strip_prefix(stem)?.strip_suffix(".xml")?;
            Some((rest.parse::<u32>().ok()?, name))
        })
        .collect();
    found.sort();
    found
}

fn hwpx_text(archive: &mut zip::ZipArchive<Cursor<&[u8]>>) -> Result<String, String> {
    let sections = numbered(archive, "Contents/", "section");
    if sections.is_empty() {
        return Err("the HWPX file has no Contents/section*.xml parts.".to_owned());
    }
    let mut text = String::new();
    for (_, name) in sections {
        text.push_str(&xml_text(&read_entry(archive, &name)?, HWPX_RULES));
    }
    Ok(text)
}

fn read_pptx(name: &str, bytes: &[u8], options: &Options) -> Result<Output, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| format!("{name} could not be opened as a presentation: {e}"))?;
    let slides = numbered(&mut archive, "ppt/slides/", "slide");
    if slides.is_empty() {
        return Ok(Output::text(format!("File: {name} (presentation) has no slides.")));
    }
    let total = slides.len() as u32;
    let (from, to) = match options.pages {
        Some(range) if range.from > total => {
            return Err(format!("{name} has {total} slides; slide {} does not exist.", range.from));
        }
        Some(range) => (range.from, range.to.min(total)),
        None => (1, total),
    };
    let notes = numbered(&mut archive, "ppt/notesSlides/", "notesSlide");
    let mut text = String::new();
    for (number, part) in &slides {
        if *number < from || *number > to {
            continue;
        }
        text.push_str(&format!(
            "--- slide {number} ---\n{}\n",
            xml_text(&read_entry(&mut archive, part)?, PPTX_RULES).trim()
        ));
        if let Some((_, note)) = notes.iter().find(|(n, _)| n == number) {
            let spoken = xml_text(&read_entry(&mut archive, note)?, PPTX_RULES);
            if !spoken.trim().is_empty() {
                text.push_str(&format!("Speaker notes: {}\n", spoken.trim()));
            }
        }
    }
    let header = if from == 1 && to == total {
        format!("File: {name} (presentation, {total} slides; pictures are not shown)")
    } else {
        format!("File: {name} (presentation, {total} slides; showing slides {from}-{to})")
    };
    Ok(window(&header, &text, options))
}

// --- Spreadsheets ----------------------------------------------------------------------------

fn cell_text(cell: &Data) -> String {
    match cell {
        Data::Empty => String::new(),
        Data::String(text) => text.replace(['\t', '\n', '\r'], " "),
        Data::Float(value) if value.fract() == 0.0 && value.abs() < 1e15 => {
            format!("{}", *value as i64)
        }
        Data::Float(value) => format!("{value}"),
        Data::Int(value) => value.to_string(),
        Data::Bool(value) => value.to_string(),
        Data::DateTime(value) => value
            .as_datetime()
            .map(|time| {
                if time.time() == chrono::NaiveTime::MIN {
                    time.format("%Y-%m-%d").to_string()
                } else {
                    time.format("%Y-%m-%d %H:%M").to_string()
                }
            })
            .unwrap_or_else(|| value.as_f64().to_string()),
        Data::DateTimeIso(text) | Data::DurationIso(text) => text.clone(),
        Data::Error(error) => format!("#{error:?}"),
    }
}

fn read_sheets(name: &str, bytes: Vec<u8>, options: &Options) -> Result<Output, String> {
    let mut workbook = calamine::open_workbook_auto_from_rs(Cursor::new(bytes))
        .map_err(|e| format!("{name} could not be opened as a spreadsheet: {e}"))?;
    let names = workbook.sheet_names();
    let wanted: Vec<String> = match &options.sheet {
        Some(sheet) => {
            let found = names.iter().find(|candidate| candidate.eq_ignore_ascii_case(sheet));
            match found {
                Some(found) => vec![found.clone()],
                None => {
                    return Err(format!(
                        "{name} has no sheet named `{sheet}`. Its sheets are: {}.",
                        names.join(", ")
                    ));
                }
            }
        }
        None => names.clone(),
    };
    let mut text = String::new();
    for sheet in &wanted {
        let range = workbook
            .worksheet_range(sheet)
            .map_err(|e| format!("cannot read sheet `{sheet}` of {name}: {e}"))?;
        let (rows, columns) = range.get_size();
        text.push_str(&format!("## Sheet `{sheet}` ({rows} rows, {columns} columns)\n"));
        let (first_row, first_column) = range.start().unwrap_or((0, 0));
        for (index, row) in range.rows().enumerate() {
            if index >= MAX_SHEET_ROWS {
                text.push_str(&format!(
                    "[Rows after {MAX_SHEET_ROWS} are not shown; the sheet has {rows}. Spreadsheet row {} is the next.]\n",
                    first_row as usize + index + 1
                ));
                break;
            }
            let mut cells: Vec<String> = row.iter().map(cell_text).collect();
            while cells.last().is_some_and(String::is_empty) {
                cells.pop();
            }
            // The row number is the one the owner sees in Excel.
            text.push_str(&format!("{}\t{}\n", first_row as usize + index + 1, cells.join("\t")));
        }
        let _ = first_column;
        let formulas = workbook
            .worksheet_formula(sheet)
            .map(|range| range.rows().flatten().filter(|f| !f.is_empty()).count())
            .unwrap_or(0);
        if formulas > 0 {
            text.push_str(&format!(
                "[{formulas} cells hold formulas; the values shown are the ones stored in the file.]\n"
            ));
        }
        text.push('\n');
    }
    let header = format!(
        "File: {name} (spreadsheet, {} sheet{}: {}). The first column is the row number in the sheet.",
        names.len(),
        if names.len() == 1 { "" } else { "s" },
        names.join(", ")
    );
    Ok(window(&header, &text, options))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::{self, Cell, PdfFont};

    fn options() -> Options {
        Options { native_pdf: true, ..Options::default() }
    }

    fn read_bytes(name: &str, bytes: &[u8], options: &Options) -> Result<Output, String> {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(name);
        fs::write(&path, bytes).expect("write");
        read(&path, options)
    }

    fn text(result: Result<Output, String>) -> String {
        result.expect("readable").text_of()
    }

    #[test]
    fn utf8_text_is_read_with_its_korean_name() {
        let out = text(read_bytes("회의록.txt", "안녕하세요\n두 번째 줄".as_bytes(), &options()));
        assert!(out.contains("회의록.txt") && out.contains("UTF-8"), "{out}");
        assert!(out.contains("안녕하세요") && out.contains("두 번째 줄"));
    }

    #[test]
    fn cp949_csv_is_decoded() {
        let csv = fixtures::cp949("거래처,금액\n(주)한빛,120000\n한빛상사,30000\n");
        assert!(std::str::from_utf8(&csv).is_err(), "the fixture is not UTF-8");
        let out = text(read_bytes("거래처_매출.csv", &csv, &options()));
        assert!(out.contains("CP949"), "{out}");
        assert!(out.contains("(주)한빛,120000") && out.contains("한빛상사,30000"), "{out}");
    }

    #[test]
    fn utf16_text_is_decoded_with_and_without_a_bom() {
        let with_bom = fixtures::utf16le("가나다\r\n라마바");
        let out = text(read_bytes("a.txt", &with_bom, &options()));
        assert!(
            out.contains("UTF-16") && out.contains("가나다") && out.contains("라마바"),
            "{out}"
        );
        // Latin text without a BOM, the way many exports write it.
        let plain: Vec<u8> =
            "name,total\nabc,10\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let out = text(read_bytes("b.csv", &plain, &options()));
        assert!(out.contains("UTF-16") && out.contains("abc,10"), "{out}");
    }

    #[test]
    fn long_text_is_cut_with_a_note_and_continues_at_the_offset() {
        let body = "가".repeat(MAX_TEXT_CHARS + 500);
        let first = text(read_bytes("긴글.txt", body.as_bytes(), &options()));
        assert!(
            first.contains("Truncated") && first.contains(&format!("offset={MAX_TEXT_CHARS}")),
            "{first}"
        );
        let rest = text(read_bytes(
            "긴글.txt",
            body.as_bytes(),
            &Options { offset: MAX_TEXT_CHARS, ..options() },
        ));
        assert!(!rest.contains("Truncated") && rest.contains("End of file"), "{rest}");
        assert_eq!(rest.matches('가').count(), 500);
    }

    #[test]
    fn binary_files_and_hwp_are_refused_plainly() {
        let hwp =
            read_bytes("사업계획서.hwp", &fixtures::hwp_stub(), &options()).expect_err("no hwp");
        assert!(hwp.contains("Cannot read this format") && hwp.contains(".hwp"), "{hwp}");
        assert!(hwp.contains("사업계획서.hwp"));
        let legacy = read_bytes("옛날.doc", &fixtures::hwp_stub(), &options()).expect_err("no doc");
        assert!(legacy.contains("Cannot read this format"), "{legacy}");
        let binary =
            read_bytes("data.bin", &[1, 2, 0, 3, 0, 0, 9, 8], &options()).expect_err("binary");
        assert!(binary.contains("Cannot read this format"), "{binary}");
    }

    #[test]
    fn docx_text_comes_out_paragraph_by_paragraph() {
        let docx = fixtures::docx(&["제1조 (목적)", "이 계약은 <갑>과 <을> & 관련자의 합의다."]);
        let out = text(read_bytes("계약서.docx", &docx, &options()));
        assert!(out.contains("Word document"), "{out}");
        assert!(out.contains("제1조 (목적)\n이 계약은 <갑>과 <을> & 관련자의 합의다."), "{out}");
    }

    #[test]
    fn xlsx_rows_and_numbers_come_out_as_a_table() {
        let xlsx = fixtures::xlsx(&[
            (
                "11월",
                vec![
                    vec![Cell::Text("거래처"), Cell::Text("금액")],
                    vec![Cell::Text("(주)한빛"), Cell::Number(1200000.0)],
                    vec![Cell::Text("한빛상사"), Cell::Number(350000.5)],
                ],
            ),
            ("메모", vec![vec![Cell::Text("끝")]]),
        ]);
        let out = text(read_bytes("정산.xlsx", &xlsx, &options()));
        assert!(out.contains("## Sheet `11월` (3 rows, 2 columns)"), "{out}");
        assert!(
            out.contains("2\t(주)한빛\t1200000") && out.contains("3\t한빛상사\t350000.5"),
            "{out}"
        );
        assert!(out.contains("## Sheet `메모`"), "{out}");
        let only = text(read_bytes(
            "정산.xlsx",
            &xlsx,
            &Options { sheet: Some("메모".into()), ..options() },
        ));
        assert!(only.contains("메모") && !only.contains("(주)한빛"), "{only}");
        let missing =
            read_bytes("정산.xlsx", &xlsx, &Options { sheet: Some("없음".into()), ..options() })
                .expect_err("no such sheet");
        assert!(missing.contains("11월, 메모"), "{missing}");
    }

    #[test]
    fn pptx_slides_can_be_picked() {
        let pptx = fixtures::pptx(&[&["표지", "2026 사업계획"], &["매출 전망"], &["마무리"]]);
        let all = text(read_bytes("발표.pptx", &pptx, &options()));
        assert!(
            all.contains("--- slide 1 ---\n표지\n2026 사업계획") && all.contains("slide 3"),
            "{all}"
        );
        let two = text(read_bytes(
            "발표.pptx",
            &pptx,
            &Options { pages: Some(Pages { from: 2, to: 2 }), ..options() },
        ));
        assert!(
            two.contains("매출 전망")
                && !two.contains("표지")
                && two.contains("showing slides 2-2"),
            "{two}"
        );
    }

    #[test]
    fn hwpx_sections_are_read_in_order() {
        let hwpx = fixtures::hwpx(&[&["첫 문단", "둘째 문단"], &["다음 구역"]]);
        let out = text(read_bytes("공문.hwpx", &hwpx, &options()));
        assert!(out.contains("Hancom HWPX"), "{out}");
        assert!(out.contains("첫 문단\n둘째 문단\n다음 구역"), "{out}");
    }

    #[test]
    fn images_become_image_blocks_and_oversized_ones_are_refused() {
        let out = read_bytes("사진.png", fixtures::PNG_1X1, &options()).expect("image");
        assert!(out.has_media());
        let content = out.to_content();
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content[1]["source"]["media_type"], "image/png");
        // A header that claims a huge picture.
        let mut huge = fixtures::PNG_1X1.to_vec();
        huge[16..20].copy_from_slice(&20_000u32.to_be_bytes());
        let error = read_bytes("큰.png", &huge, &options()).expect_err("too big");
        assert!(error.contains("cannot take directly"), "{error}");
    }

    fn pages(count: usize) -> Vec<Vec<String>> {
        (1..=count)
            .map(|n| vec![format!("Clause number {n}"), "Payment is due in 30 days.".into()])
            .collect()
    }

    #[test]
    fn a_short_pdf_goes_out_unchanged_as_a_document_block() {
        let pdf = fixtures::pdf(&pages(3), PdfFont::Latin);
        let out = read_bytes("contract.pdf", &pdf, &options()).expect("pdf");
        assert!(out.text_of().contains("PDF, 3 pages"), "{}", out.text_of());
        let content = out.to_content();
        assert_eq!(content[1]["type"], "document");
        assert_eq!(content[1]["title"], "contract.pdf");
        let data = content[1]["source"]["data"].as_str().expect("data");
        let sent = base64::engine::general_purpose::STANDARD.decode(data).expect("base64");
        assert_eq!(sent, pdf, "a PDF that fits is not rewritten");
    }

    #[test]
    fn a_long_pdf_is_cut_into_page_ranges() {
        let pdf = fixtures::pdf(&pages(130), PdfFont::Latin);
        // The first call shows the first 100 pages and says how to get the rest.
        let first = read_bytes("long.pdf", &pdf, &options()).expect("pdf");
        let note = first.text_of();
        assert!(note.contains("showing pages 1-100") && note.contains("pages=\"101-\""), "{note}");
        let Part::Pdf { data, .. } = &first.parts[1] else { panic!("document expected") };
        assert_eq!(pdf_page_count(data), Some(100));
        // A range returns exactly those pages.
        let range = read_bytes(
            "long.pdf",
            &pdf,
            &Options { pages: Some(Pages::parse("101-130").expect("range")), ..options() },
        )
        .expect("pdf range");
        let Part::Pdf { data, .. } = &range.parts[1] else { panic!("document expected") };
        assert_eq!(pdf_page_count(data), Some(30));
        let extracted = read_bytes(
            "long.pdf",
            &pdf,
            &Options {
                pages: Some(Pages::parse("7").expect("range")),
                native_pdf: false,
                ..Options::default()
            },
        )
        .expect("text");
        assert!(
            extracted.text_of().contains("Clause number 7")
                && !extracted.text_of().contains("Clause number 8")
        );
        let beyond = read_bytes(
            "long.pdf",
            &pdf,
            &Options { pages: Some(Pages { from: 500, to: 500 }), ..options() },
        )
        .expect_err("beyond the end");
        assert!(beyond.contains("130 pages"), "{beyond}");
        let too_many = read_bytes(
            "long.pdf",
            &pdf,
            &Options { pages: Some(Pages { from: 1, to: 130 }), ..options() },
        )
        .expect_err("a range over the cap is refused with advice");
        assert!(too_many.contains("at most 100") && too_many.contains("1-100"), "{too_many}");
    }

    #[test]
    fn a_pdf_without_native_support_falls_back_to_extracted_text() {
        let pdf = fixtures::pdf(&pages(2), PdfFont::Latin);
        let out = read_bytes("contract.pdf", &pdf, &Options::default()).expect("pdf");
        assert!(!out.has_media());
        let text = out.text_of();
        assert!(text.contains("--- page 2 ---") && text.contains("Clause number 2"), "{text}");
        assert!(text.contains("extracted from the file"), "{text}");
    }

    #[test]
    fn a_damaged_pdf_says_so() {
        let error = read_bytes("broken.pdf", b"%PDF-1.4\nthis is not a pdf", &options())
            .expect_err("damaged");
        assert!(error.contains("broken.pdf") && error.contains("could not be opened"), "{error}");
    }

    #[test]
    fn page_ranges_parse() {
        assert_eq!(Pages::parse("7"), Ok(Pages { from: 7, to: 7 }));
        assert_eq!(Pages::parse("3-9"), Ok(Pages { from: 3, to: 9 }));
        assert_eq!(Pages::parse("12-"), Ok(Pages { from: 12, to: u32::MAX }));
        for bad in ["", "0", "9-3", "a-b", "-3", "1-2-3"] {
            assert!(Pages::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn input_parsing_accepts_numbers_and_rejects_nonsense() {
        let (path, options) =
            parse_input(&json!({"path": "a.pdf", "pages": 5, "offset": 10}), true).expect("input");
        assert_eq!(
            (path.as_str(), options.pages, options.offset),
            ("a.pdf", Some(Pages { from: 5, to: 5 }), 10)
        );
        assert!(parse_input(&json!({}), true).is_err());
        assert!(parse_input(&json!({"path": "a", "pages": "x"}), true).is_err());
    }

    #[test]
    fn a_folder_is_not_read() {
        let dir = tempfile::tempdir().expect("temp dir");
        let error = read(dir.path(), &options()).expect_err("folder");
        assert!(error.contains("is a folder"), "{error}");
    }
}
