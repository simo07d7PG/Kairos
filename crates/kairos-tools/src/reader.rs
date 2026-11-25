//! `read_file`: turns a document into what the model can use.
//!
//! Text files are decoded (UTF-8, UTF-16, CP949/EUC-KR). PDFs go to the model as native
//! `document` blocks where it takes them, in page ranges when they are long, and as extracted text
//! otherwise. DOCX, XLSX, PPTX and HWPX are extracted to text, images become image blocks, and
//! formats nobody here can read (binary `.hwp`, old Office files) are answered with a plain
//! "cannot read this format". Every cap says so when it cuts something off.

use std::{
    collections::BTreeMap,
    fs,
    io::{BufReader, Read},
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
/// Largest file the reader opens at all. Zipped formats are read from disk part by part, so
/// only they may come near it; other kinds have lower limits of their own below.
const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;
/// Largest PDF opened: it is parsed whole in memory.
const MAX_PDF_FILE_BYTES: u64 = 100 * 1024 * 1024;
/// Largest old binary Excel file opened: it is read whole.
const MAX_COMPOUND_BYTES: u64 = 100 * 1024 * 1024;
/// Largest text file decoded; larger ones are cut by the shell instead.
const MAX_TEXT_BYTES: u64 = 32 * 1024 * 1024;
/// Largest XML part of an Office file unpacked whole (a guard against zip bombs).
const MAX_XML_BYTES: u64 = 64 * 1024 * 1024;
/// XML unpacked from one file in all, across its parts.
const MAX_UNPACKED_BYTES: u64 = 256 * 1024 * 1024;
/// Rows with content of a sheet shown per call.
const MAX_SHEET_ROWS: usize = 2000;
/// Columns of a sheet shown, from its first used one.
const MAX_SHEET_COLUMNS: u32 = 256;
/// Cells an `.xls` or `.ods` workbook may span. Those formats are laid out whole, every sheet as
/// large as the area between its outermost cells, so a sheet with one cell at A1 and one far away
/// would otherwise take gigabytes.
const MAX_SHEET_CELLS: u64 = 1_000_000;
/// Bytes read to tell what a file is.
const HEAD_BYTES: u64 = 8192;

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
    Pdf { title: String, data: Vec<u8>, pages: u32 },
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

    /// Characters the images and documents of the result add to a request, base64-encoded.
    pub fn media_bytes(&self) -> usize {
        self.parts
            .iter()
            .map(|part| match part {
                Part::Pdf { data, .. } | Part::Image { data, .. } => base64_len(data.len()),
                Part::Text(_) => 0,
            })
            .sum()
    }

    /// Pages of the PDF documents in the result.
    pub fn document_pages(&self) -> u32 {
        self.parts
            .iter()
            .map(|part| match part {
                Part::Pdf { pages, .. } => *pages,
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
                    Part::Pdf { title, data, .. } => json!({
                        "type": "document",
                        "title": title,
                        "source": {"type": "base64", "media_type": "application/pdf", "data": engine.encode(data)},
                    }),
                })
                .collect(),
        )
    }
}

/// Length of `bytes` bytes once base64-encoded.
pub fn base64_len(bytes: usize) -> usize {
    bytes.div_ceil(3) * 4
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

/// The kinds of zipped document the reader tells apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Docx,
    Xlsx,
    Pptx,
    Hwpx,
    /// An Open Document spreadsheet.
    Ods,
    /// A zip of something else.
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
                // After the signature byte: 14 bits of width - 1, then 14 of height - 1.
                Some(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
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

/// Whether the bytes start like a PDF: `%PDF-` at the start, after an optional byte order mark
/// and white space.
pub fn is_pdf(head: &[u8]) -> bool {
    let head = head.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(head);
    let start = head.iter().position(|byte| !byte.is_ascii_whitespace()).unwrap_or(head.len());
    head[start..].starts_with(b"%PDF-")
}

/// Whether `%PDF-` is in the first kilobyte, where PDF readers still find it after junk; only
/// trusted for a file named `.pdf`.
fn has_pdf_marker(head: &[u8]) -> bool {
    head[..head.len().min(1024)].windows(5).any(|window| window == b"%PDF-")
}

fn extension(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

const MB: u64 = 1024 * 1024;
const COMPOUND_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

/// The first bytes of a file, which say what it is.
fn head_of(path: &Path) -> Result<Vec<u8>, String> {
    let file = fs::File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let mut head = Vec::new();
    file.take(HEAD_BYTES)
        .read_to_end(&mut head)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    Ok(head)
}

fn read_all(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))
}

fn open_file(path: &Path) -> Result<BufReader<fs::File>, String> {
    fs::File::open(path)
        .map(BufReader::new)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))
}

type Archive = zip::ZipArchive<BufReader<fs::File>>;

fn zip_has(archive: &Archive, name: &str) -> bool {
    archive.index_for_name(name).is_some()
}

/// What a zip file holds, by its parts; by the extension when the parts say nothing.
fn zip_kind(archive: &Archive, ext: &str) -> Kind {
    if zip_has(archive, "word/document.xml") {
        return Kind::Docx;
    }
    if zip_has(archive, "xl/workbook.xml") {
        return Kind::Xlsx;
    }
    if zip_has(archive, "ppt/presentation.xml") {
        return Kind::Pptx;
    }
    let hwpx = zip_has(archive, "Contents/content.hpf")
        || archive.file_names().any(|n| n.is_ok_and(|n| n.starts_with("Contents/section")));
    if hwpx {
        return Kind::Hwpx;
    }
    if zip_has(archive, "content.xml") && ext == "ods" {
        return Kind::Ods;
    }
    // A Word file with an unusual layout, or a zip of something else.
    match ext {
        "docx" => Kind::Docx,
        "xlsx" | "xlsm" => Kind::Xlsx,
        "pptx" => Kind::Pptx,
        "hwpx" => Kind::Hwpx,
        _ => Kind::Text,
    }
}

fn hwp_refusal(name: &str) -> String {
    format!(
        "Cannot read this format: {name} is a binary .hwp file (Hancom Word), which this \
         computer has no way to open. Tell the owner you could not read it, and ask them to \
         save it as .hwpx or PDF from Hancom Office."
    )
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
    let size = metadata.len();
    if size > MAX_FILE_BYTES {
        return Err(format!(
            "{} is {} MB, larger than the reader opens ({} MB); use the shell to look at part of it.",
            path.display(),
            size / MB,
            MAX_FILE_BYTES / MB
        ));
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = extension(path);
    // The kind comes from the first bytes, so each kind can have its own size limit before
    // anything large is read into memory.
    let head = head_of(path)?;
    let too_large = |limit: u64, what: &str| {
        if size > limit {
            Err(format!(
                "{name} is {} MB, larger than the reader opens for {what} ({} MB). Tell the owner, \
                 or use the shell to look at part of it.",
                size / MB,
                limit / MB
            ))
        } else {
            Ok(())
        }
    };
    if is_pdf(&head) || (ext == "pdf" && has_pdf_marker(&head)) {
        too_large(MAX_PDF_FILE_BYTES, "a PDF")?;
        return match read_pdf(&name, read_all(path)?, options) {
            Ok(output) => Ok(output),
            // Text that happens to begin like a PDF, in a file not named as one.
            Err(PdfError::Unreadable(error)) if ext != "pdf" => {
                read_text_file(path, &name, size, options).map_err(|_| error)
            }
            Err(PdfError::Unreadable(error) | PdfError::Refused(error)) => Err(error),
        };
    }
    if let Some(media_type) = image_type(&head) {
        if size > MAX_IMAGE_BYTES as u64 {
            return Err(format!(
                "{name} is an image of {} MB, larger than the {} MB shown directly. Scale it down \
                 with the shell first, or tell the owner you could not look at it.",
                size / MB,
                MAX_IMAGE_BYTES as u64 / MB
            ));
        }
        return read_image(&name, read_all(path)?, media_type);
    }
    if head.starts_with(b"PK\x03\x04") {
        let archive = match zip::ZipArchive::new(open_file(path)?) {
            Ok(archive) => archive,
            Err(error) if matches!(ext.as_str(), "docx" | "xlsx" | "xlsm" | "pptx" | "hwpx") => {
                return Err(format!("{name} could not be opened (it is damaged): {error}"));
            }
            Err(_) => return read_text_file(path, &name, size, options),
        };
        return match zip_kind(&archive, &ext) {
            Kind::Docx => office(&name, "Word document", archive, options, docx_text),
            Kind::Hwpx => office(&name, "Hancom HWPX document", archive, options, hwpx_text),
            Kind::Pptx => read_pptx(&name, archive, options),
            Kind::Xlsx => read_xlsx(&name, path, archive, options),
            Kind::Ods => read_ods(&name, path, archive, options),
            _ => read_text_file(path, &name, size, options),
        };
    }
    if head.starts_with(&COMPOUND_MAGIC) {
        return match ext.as_str() {
            "hwp" => Err(hwp_refusal(&name)),
            "xls" => {
                too_large(MAX_COMPOUND_BYTES, "an old Excel file")?;
                read_xls(&name, path, options)
            }
            _ => Err(format!(
                "Cannot read this format: {name} is an old binary Office file (.doc, .ppt or \
                 similar). Tell the owner you could not read it; saved as .docx, .pptx or PDF it \
                 can be read."
            )),
        };
    }
    // A `.hwp` file that is not a compound file is still not text.
    if ext == "hwp" {
        return Err(hwp_refusal(&name));
    }
    read_text_file(path, &name, size, options)
}

fn read_text_file(path: &Path, name: &str, size: u64, options: &Options) -> Result<Output, String> {
    if size > MAX_TEXT_BYTES {
        return Err(format!(
            "{name} is {} MB of text, larger than the reader decodes in one go; use the shell to \
             look at part of it.",
            size / MB
        ));
    }
    read_text(name, &read_all(path)?, options)
}

/// Why extracted text stops before the end of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// It already holds everything this call can show; the rest is read by a call with `offset`.
    Enough,
    /// The file unpacks to more XML than the reader takes.
    TooMuchXml,
}

/// Text extracted for one call, and whether it is the whole of the file.
struct Sink {
    text: String,
    /// Bytes of text past which this call needs no more. A character takes at most four bytes,
    /// so this many bytes always hold the window the call shows.
    enough_at: usize,
    /// XML unpacked so far, across the parts of the file.
    unpacked: u64,
    stopped: Option<Stop>,
    /// Parts that broke off before their end.
    damaged: usize,
}

impl Sink {
    fn new(options: &Options) -> Self {
        Self {
            text: String::new(),
            enough_at: options.offset.saturating_add(MAX_TEXT_CHARS).saturating_mul(4),
            unpacked: 0,
            stopped: None,
            damaged: 0,
        }
    }

    /// Text that is complete as it is.
    fn whole(text: String) -> Self {
        Self { text, enough_at: usize::MAX, unpacked: 0, stopped: None, damaged: 0 }
    }

    /// Whether nothing more should be read.
    fn full(&mut self) -> bool {
        if self.stopped.is_none() && self.text.len() > self.enough_at {
            self.stopped = Some(Stop::Enough);
        }
        self.stopped.is_some()
    }

    fn end_line(&mut self) {
        end_line(&mut self.text);
    }

    /// Notes that a part broke off, where it did.
    fn damaged_here(&mut self, part: &str) {
        self.damaged += 1;
        self.end_line();
        self.text.push_str(&format!(
            "[The file is damaged here: the rest of {part} could not be read.]\n"
        ));
    }
}

fn end_line(text: &mut String) {
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
}

/// Cuts the text to the window the options ask for and says what was left out.
fn window(header: &str, sink: Sink, options: &Options) -> Output {
    let text = sink.text;
    let total = text.chars().count();
    let start = options.offset.min(total);
    let shown: String = text.chars().skip(start).take(MAX_TEXT_CHARS).collect();
    let end = start + shown.chars().count();
    let mut out = format!("{header}\n\n{shown}");
    if end < total || (sink.stopped == Some(Stop::Enough) && end > start) {
        let of = if sink.stopped == Some(Stop::Enough) {
            "of more".to_owned()
        } else {
            format!("of {total}")
        };
        out.push_str(&format!(
            "\n\n[Truncated: showing characters {start}-{end} {of}. Call read_file again with \
             offset={end} to continue.]"
        ));
    } else if start > 0 {
        out.push_str(&format!("\n\n[End of file: characters {start}-{total} of {total}.]"));
    }
    if sink.stopped == Some(Stop::TooMuchXml) {
        out.push_str(&format!(
            "\n\n[Reading stopped: the file unpacks to more than {} MB, more than the reader \
             takes, so the parts after this point were not read. Tell the owner if they matter.]",
            MAX_UNPACKED_BYTES / MB
        ));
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
    Ok(window(&header, Sink::whole(text), options))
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

/// What lopdf could tell about a PDF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PdfInfo {
    pub pages: u32,
    /// It needs a password to open.
    pub locked: bool,
    /// It was encrypted with an empty user password (an owner password only): it opens, but the
    /// file itself is still encrypted, which the API does not read.
    pub encrypted: bool,
}

fn load_pdf(bytes: &[u8]) -> Option<lopdf::Document> {
    catch_unwind(AssertUnwindSafe(|| lopdf::Document::load_mem(bytes))).ok()?.ok()
}

/// Pages and protection of a PDF, or `None` when it cannot be parsed.
pub fn inspect_pdf(bytes: &[u8]) -> Option<PdfInfo> {
    let doc = load_pdf(bytes)?;
    Some(PdfInfo {
        pages: u32::try_from(doc.get_pages().len()).unwrap_or(u32::MAX),
        locked: doc.is_encrypted(),
        encrypted: doc.was_encrypted(),
    })
}

/// Number of pages of a PDF, or `None` when it cannot be parsed.
pub fn pdf_page_count(bytes: &[u8]) -> Option<u32> {
    inspect_pdf(bytes).map(|info| info.pages)
}

enum PdfError {
    /// lopdf could not parse it.
    Unreadable(String),
    /// It is a PDF, and this request cannot be served.
    Refused(String),
}

fn read_pdf(name: &str, bytes: Vec<u8>, options: &Options) -> Result<Output, PdfError> {
    let refused = |text: String| PdfError::Refused(text);
    let loaded =
        catch_unwind(AssertUnwindSafe(|| lopdf::Document::load_mem(&bytes))).map_err(|_| {
            PdfError::Unreadable(format!(
                "{name} is a PDF that could not be opened (it is damaged)."
            ))
        })?;
    let mut doc = loaded.map_err(|e| {
        PdfError::Unreadable(format!("{name} is a PDF that could not be opened: {e}"))
    })?;
    if doc.is_encrypted() {
        return Err(refused(format!(
            "Cannot read this format: {name} is a password-protected PDF. Ask the owner for an \
             unprotected copy, or tell them you could not read it."
        )));
    }
    // Opened with the empty user password: the bytes on disk are still encrypted.
    let decrypted = doc.was_encrypted();
    let pages = u32::try_from(doc.get_pages().len()).unwrap_or(u32::MAX);
    if pages == 0 {
        return Err(refused(format!("{name} is a PDF without pages.")));
    }
    let (from, to, asked) = match options.pages {
        Some(range) => {
            if range.from > pages {
                return Err(refused(format!(
                    "{name} has {pages} pages; page {} does not exist.",
                    range.from
                )));
            }
            (range.from, range.to.min(pages), true)
        }
        None => (1, pages.min(MAX_NATIVE_PAGES), false),
    };
    if asked && to - from + 1 > MAX_NATIVE_PAGES && options.native_pdf {
        return Err(refused(format!(
            "{name} has {pages} pages; at most {MAX_NATIVE_PAGES} can be shown at once. Ask for \
             a range such as pages=\"{from}-{}\".",
            from + MAX_NATIVE_PAGES - 1
        )));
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
        let data = if whole && !decrypted && bytes.len() <= MAX_NATIVE_BYTES {
            bytes
        } else {
            // Cut to the pages asked for; a decrypted document is written out without its
            // encryption either way.
            let keep: Vec<u32> = (from..=to).collect();
            let drop: Vec<u32> = (1..=pages).filter(|page| !keep.contains(page)).collect();
            if !drop.is_empty() {
                doc.delete_pages(&drop);
                doc.prune_objects();
            }
            let mut out = Vec::new();
            catch_unwind(AssertUnwindSafe(|| doc.save_to(&mut out)))
                .map_err(|_| refused(format!("cannot write the pages of {name} (it is damaged).")))?
                .map_err(|e| refused(format!("cannot cut pages out of {name}: {e}")))?;
            out
        };
        if data.len() > MAX_NATIVE_BYTES {
            return Err(refused(format!(
                "{name} (pages {from}-{to}) is {} MB, more than the {} MB that can be shown at \
                 once. Ask for fewer pages, e.g. pages=\"{from}-{}\".",
                data.len() / (1024 * 1024),
                MAX_NATIVE_BYTES / (1024 * 1024),
                from + (to - from) / 2
            )));
        }
        return Ok(Output {
            parts: vec![
                Part::Text(note),
                Part::Pdf { title: name.to_owned(), data, pages: to - from + 1 },
            ],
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
        if text.len() > options.offset.saturating_add(MAX_TEXT_CHARS).saturating_mul(4) && page < to
        {
            note.push_str(&format!(
                "\n[Text extraction stopped after page {page}: that is more than one call shows.]"
            ));
            break;
        }
    }
    note.push_str("\n[The text of the pages, extracted from the file; layout and pictures are lost and the extraction can be incomplete.]");
    if empty == to - from + 1 {
        note.push_str("\n[No text could be extracted: the PDF may be a scan. Tell the owner the content could not be read.]");
    }
    Ok(window(&note, Sink::whole(text), options))
}

// --- Office ----------------------------------------------------------------------------------

/// Unpacks one XML part, or `None` when the file already unpacked as much as the reader takes.
fn read_entry(
    archive: &mut Archive,
    name: &str,
    sink: &mut Sink,
) -> Result<Option<Vec<u8>>, String> {
    let entry =
        archive.by_name(name).map_err(|e| format!("cannot read {name} in the file: {e}"))?;
    // The size the archive declares; reading more than it is an error in the zip reader.
    let declared = entry.size();
    if declared > MAX_XML_BYTES {
        return Err(format!(
            "{name} inside the file is larger than {} MB unpacked.",
            MAX_XML_BYTES / MB
        ));
    }
    if sink.unpacked + declared > MAX_UNPACKED_BYTES {
        sink.stopped = Some(Stop::TooMuchXml);
        return Ok(None);
    }
    let mut data = Vec::new();
    entry
        .take(MAX_XML_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|e| format!("cannot unpack {name}: {e}"))?;
    if data.len() as u64 > MAX_XML_BYTES {
        return Err(format!(
            "{name} inside the file is larger than {} MB unpacked.",
            MAX_XML_BYTES / MB
        ));
    }
    sink.unpacked += data.len() as u64;
    Ok(Some(data))
}

/// Checks, before a library unpacks them whole, that the XML parts of a file stay within the
/// reader's limits. Parts that `streamed` says are read piece by piece are left out.
fn check_parts(
    archive: &mut Archive,
    name: &str,
    streamed: impl Fn(&str) -> bool,
) -> Result<(), String> {
    let mut total = 0u64;
    for index in 0..archive.len() {
        let Ok(entry) = archive.by_index_raw(index) else { continue };
        let Ok(part) = entry.name().map(|n| n.into_owned()) else { continue };
        if streamed(&part) || !(part.ends_with(".xml") || part.ends_with(".rels")) {
            continue;
        }
        let size = entry.size();
        if size > MAX_XML_BYTES {
            return Err(format!(
                "{name} cannot be read: its part {part} unpacks to more than {} MB.",
                MAX_XML_BYTES / MB
            ));
        }
        total += size;
    }
    if total > MAX_UNPACKED_BYTES {
        return Err(format!(
            "{name} cannot be read: it unpacks to more than {} MB.",
            MAX_UNPACKED_BYTES / MB
        ));
    }
    Ok(())
}

fn office(
    name: &str,
    what: &str,
    mut archive: Archive,
    options: &Options,
    extract: fn(&mut Archive, &mut Sink) -> Result<(), String>,
) -> Result<Output, String> {
    let mut sink = Sink::new(options);
    extract(&mut archive, &mut sink)?;
    if sink.text.trim().is_empty() {
        return Ok(Output::text(format!(
            "File: {name} ({what}) has no text in it. Pictures and text boxes inside it are not read."
        )));
    }
    let count = sink.text.chars().count();
    let amount = if sink.stopped == Some(Stop::Enough) {
        format!("more than {count} characters of text")
    } else {
        format!("{count} characters of text")
    };
    let damage = if sink.damaged > 0 { "; damaged in places, see the notes" } else { "" };
    let header = format!("File: {name} ({what}, {amount}; pictures are not shown{damage})");
    Ok(window(&header, sink, options))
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

/// Adds the text of an XML part to the sink: one line per paragraph, one line per table row with
/// the cells separated by tabs. Returns `false` when the XML broke off before its end.
fn xml_text(data: &[u8], rules: XmlRules, sink: &mut Sink) -> bool {
    let mut reader = XmlReader::from_reader(data);
    let mut in_text = false;
    let mut in_cell = 0usize;
    let mut cell_started = false;
    loop {
        if sink.full() {
            return true;
        }
        let out = &mut sink.text;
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
                        end_line(out);
                    }
                } else if name == rules.cell {
                    in_cell = in_cell.saturating_sub(1);
                    while out.ends_with(' ') {
                        out.pop();
                    }
                } else if name == rules.row {
                    end_line(out);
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
            Ok(Event::Eof) => return true,
            Err(_) => return false,
            Ok(_) => {}
        }
    }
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

/// Adds one part's text; notes where it broke off.
fn part_text(
    archive: &mut Archive,
    part: &str,
    rules: XmlRules,
    sink: &mut Sink,
) -> Result<(), String> {
    if let Some(data) = read_entry(archive, part, sink)?
        && !xml_text(&data, rules, sink)
    {
        sink.damaged_here(part);
    }
    Ok(())
}

fn docx_text(archive: &mut Archive, sink: &mut Sink) -> Result<(), String> {
    part_text(archive, "word/document.xml", DOCX_RULES, sink)?;
    for (part, title) in [("word/footnotes.xml", "Footnotes"), ("word/endnotes.xml", "Endnotes")] {
        if sink.full() || !zip_has(archive, part) {
            continue;
        }
        let mark = sink.text.len();
        sink.text.push_str(&format!("\n{title}:\n"));
        let heading_end = sink.text.len();
        part_text(archive, part, DOCX_RULES, sink)?;
        if sink.text[heading_end..].trim().is_empty() {
            sink.text.truncate(mark);
        }
    }
    Ok(())
}

/// Numbers in part names such as `section12.xml`, for ordering.
fn numbered(archive: &Archive, dir: &str, stem: &str) -> Vec<(u32, String)> {
    let mut found: Vec<(u32, String)> = archive
        .file_names()
        .filter_map(|name| name.ok().map(|n| n.into_owned()))
        .filter_map(|name| {
            let rest = name.strip_prefix(dir)?.strip_prefix(stem)?.strip_suffix(".xml")?;
            Some((rest.parse::<u32>().ok()?, name))
        })
        .collect();
    found.sort();
    found
}

fn hwpx_text(archive: &mut Archive, sink: &mut Sink) -> Result<(), String> {
    let sections = numbered(archive, "Contents/", "section");
    if sections.is_empty() {
        return Err("the HWPX file has no Contents/section*.xml parts.".to_owned());
    }
    for (_, part) in sections {
        if sink.full() {
            break;
        }
        part_text(archive, &part, HWPX_RULES, sink)?;
    }
    Ok(())
}

fn read_pptx(name: &str, mut archive: Archive, options: &Options) -> Result<Output, String> {
    let slides = numbered(&archive, "ppt/slides/", "slide");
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
    let notes = numbered(&archive, "ppt/notesSlides/", "notesSlide");
    let mut sink = Sink::new(options);
    for (number, part) in &slides {
        if *number < from || *number > to {
            continue;
        }
        if sink.full() {
            break;
        }
        sink.text.push_str(&format!("--- slide {number} ---\n"));
        part_text(&mut archive, part, PPTX_RULES, &mut sink)?;
        sink.end_line();
        if let Some((_, note)) = notes.iter().find(|(n, _)| n == number)
            && !sink.full()
        {
            let mark = sink.text.len();
            sink.text.push_str("Speaker notes: ");
            let heading_end = sink.text.len();
            part_text(&mut archive, note, PPTX_RULES, &mut sink)?;
            if sink.text[heading_end..].trim().is_empty() {
                sink.text.truncate(mark);
            } else {
                let spoken = sink.text.split_off(heading_end);
                sink.text.push_str(spoken.trim());
                sink.text.push('\n');
            }
        }
    }
    let mut header = if from == 1 && to == total {
        format!("File: {name} (presentation, {total} slides; pictures are not shown)")
    } else {
        format!("File: {name} (presentation, {total} slides; showing slides {from}-{to})")
    };
    if sink.damaged > 0 {
        header.push_str(" [damaged in places, see the notes]");
    }
    Ok(window(&header, sink, options))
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

/// The used cells of one sheet that one call shows, kept sparse: a sheet with one stray cell far
/// from the rest costs nothing.
#[derive(Default)]
struct Table {
    rows: BTreeMap<u32, Vec<(u32, String)>>,
    /// The first row with content that is not shown, when rows were left out.
    next_row: Option<u32>,
    /// Text bytes held, against the sink's budget.
    bytes: usize,
    /// The text budget ran out before the sheet did.
    enough: bool,
    cut_columns: bool,
    formulas: usize,
    /// Where the sheet broke off, when it did.
    damaged: Option<String>,
}

impl Table {
    /// Adds a cell. Returns `false` once the table holds everything one call shows.
    fn push(&mut self, (row, column): (u32, u32), text: String, budget: usize) -> bool {
        if text.is_empty() {
            return true;
        }
        if !self.rows.contains_key(&row) && self.rows.len() >= MAX_SHEET_ROWS {
            self.next_row = Some(row);
            return false;
        }
        let cells = self.rows.entry(row).or_default();
        if cells.len() >= MAX_SHEET_COLUMNS as usize {
            self.cut_columns = true;
            return true;
        }
        self.bytes += text.len() + 1;
        cells.push((column, text));
        if self.bytes > budget {
            self.enough = true;
            return false;
        }
        true
    }

    fn complete(&self) -> bool {
        self.next_row.is_none() && !self.enough && self.damaged.is_none()
    }

    /// Writes the sheet: a heading with its size, then one line per row with content, the row
    /// number first as the owner sees it in Excel.
    fn write(mut self, sink: &mut Sink, sheet: &str) {
        let first_column = self.rows.values().flatten().map(|(column, _)| *column).min();
        let last_column = self.rows.values().flatten().map(|(column, _)| *column).max();
        let first_row = self.rows.keys().next().copied();
        let last_row = self.rows.keys().next_back().copied();
        let size = match (first_row, last_row, first_column, last_column) {
            (Some(first_row), Some(last_row), Some(first), Some(last)) => {
                let (rows, columns) = (last_row - first_row + 1, last - first + 1);
                if self.complete() {
                    format!("{rows} rows, {columns} columns")
                } else {
                    format!("at least {rows} rows, {columns} columns")
                }
            }
            _ => "empty".to_owned(),
        };
        sink.text.push_str(&format!("## Sheet `{sheet}` ({size})\n"));
        let first_column = first_column.unwrap_or(0);
        for (row, mut cells) in std::mem::take(&mut self.rows) {
            cells.sort_by_key(|(column, _)| *column);
            let mut line: Vec<String> = Vec::new();
            for (column, text) in cells {
                let at = (column - first_column) as usize;
                if at >= MAX_SHEET_COLUMNS as usize {
                    self.cut_columns = true;
                    continue;
                }
                if line.len() <= at {
                    line.resize(at + 1, String::new());
                }
                line[at] = text;
            }
            sink.text.push_str(&format!("{}\t{}\n", row as u64 + 1, line.join("\t")));
        }
        if let Some(next) = self.next_row {
            sink.text.push_str(&format!(
                "[Only the first {MAX_SHEET_ROWS} rows with content are shown; spreadsheet row {} is the next. Use the shell for the rest.]\n",
                next as u64 + 1
            ));
        }
        if self.cut_columns {
            sink.text.push_str(&format!(
                "[Columns beyond the first {MAX_SHEET_COLUMNS} from the first used one are not shown.]\n"
            ));
        }
        if self.formulas > 0 {
            sink.text.push_str(&format!(
                "[{} of the cells read hold formulas; the values shown are the ones stored in the file.]\n",
                self.formulas
            ));
        }
        if let Some(error) = &self.damaged {
            sink.text.push_str(&format!(
                "[The sheet is damaged here ({error}); the rest of it could not be read.]\n"
            ));
            sink.damaged += 1;
        }
        if self.enough {
            sink.stopped = Some(Stop::Enough);
        }
        sink.text.push('\n');
    }
}

/// The sheets a call asks for: one by name, or all of them.
fn wanted_sheets(name: &str, names: &[String], options: &Options) -> Result<Vec<String>, String> {
    match &options.sheet {
        Some(sheet) => match names.iter().find(|candidate| candidate.eq_ignore_ascii_case(sheet)) {
            Some(found) => Ok(vec![found.clone()]),
            None => Err(format!(
                "{name} has no sheet named `{sheet}`. Its sheets are: {}.",
                names.join(", ")
            )),
        },
        None => Ok(names.to_vec()),
    }
}

fn sheets_output(name: &str, names: &[String], sink: Sink, options: &Options) -> Output {
    let header = format!(
        "File: {name} (spreadsheet, {} sheet{}: {}). The first column is the row number in the sheet.",
        names.len(),
        if names.len() == 1 { "" } else { "s" },
        names.join(", ")
    );
    window(&header, sink, options)
}

/// An XLSX workbook, read cell by cell from the XML stream: nothing the size of the used area is
/// ever built, so a stray cell at XFD1048576 costs no memory, and reading stops once a call has
/// what it can show.
fn read_xlsx(
    name: &str,
    path: &Path,
    mut archive: Archive,
    options: &Options,
) -> Result<Output, String> {
    // Worksheets are streamed; the shared strings, styles and the workbook are unpacked whole.
    check_parts(&mut archive, name, |part| part.starts_with("xl/worksheets/"))?;
    drop(archive);
    let opened = catch_unwind(AssertUnwindSafe(|| -> Result<_, String> {
        calamine::Xlsx::new(open_file(path)?).map_err(|e| e.to_string())
    }));
    let mut workbook = match opened {
        Ok(Ok(workbook)) => workbook,
        Ok(Err(error)) => {
            return Err(format!("{name} could not be opened as a spreadsheet: {error}"));
        }
        Err(_) => {
            return Err(format!("{name} could not be opened as a spreadsheet (it is damaged)."));
        }
    };
    let names = workbook.sheet_names();
    let wanted = wanted_sheets(name, &names, options)?;
    let mut sink = Sink::new(options);
    for sheet in &wanted {
        if sink.full() {
            break;
        }
        let budget = sink.enough_at.saturating_sub(sink.text.len());
        let table = catch_unwind(AssertUnwindSafe(|| -> Result<Table, String> {
            let mut cells = workbook
                .worksheet_cells_reader(sheet)
                .map_err(|e| format!("cannot read sheet `{sheet}` of {name}: {e}"))?;
            let mut table = Table::default();
            loop {
                match cells.next_cell_with_formula_metadata() {
                    Ok(Some(record)) => {
                        table.formulas += usize::from(record.formula.is_some());
                        let text = cell_text(&Data::from(record.value));
                        if !table.push(record.pos, text, budget) {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(error) => {
                        table.damaged = Some(error.to_string());
                        break;
                    }
                }
            }
            Ok(table)
        }));
        match table {
            Ok(Ok(table)) => table.write(&mut sink, sheet),
            Ok(Err(error)) => return Err(error),
            Err(_) => {
                return Err(format!("cannot read sheet `{sheet}` of {name} (it is damaged)."));
            }
        }
    }
    Ok(sheets_output(name, &names, sink, options))
}

/// Writes sheets that a library has already read whole (`.xls`, `.ods`).
fn read_whole_sheets<RS, W>(
    name: &str,
    mut workbook: W,
    options: &Options,
) -> Result<Output, String>
where
    RS: Read + std::io::Seek,
    W: calamine::Reader<RS>,
    W::Error: std::fmt::Display,
{
    let names = workbook.sheet_names();
    let wanted = wanted_sheets(name, &names, options)?;
    let mut sink = Sink::new(options);
    for sheet in &wanted {
        if sink.full() {
            break;
        }
        let range = workbook
            .worksheet_range(sheet)
            .map_err(|e| format!("cannot read sheet `{sheet}` of {name}: {e}"))?;
        let budget = sink.enough_at.saturating_sub(sink.text.len());
        let formulas = workbook
            .worksheet_formula(sheet)
            .map(|formulas| formulas.rows().flatten().filter(|f| !f.is_empty()).count())
            .unwrap_or(0);
        let mut table = Table { formulas, ..Table::default() };
        let (first_row, first_column) = range.start().unwrap_or((0, 0));
        'rows: for (index, row) in range.rows().enumerate() {
            for (offset, cell) in row.iter().enumerate() {
                let at = (first_row + index as u32, first_column + offset as u32);
                if !table.push(at, cell_text(cell), budget) {
                    break 'rows;
                }
            }
        }
        table.write(&mut sink, sheet);
    }
    Ok(sheets_output(name, &names, sink, options))
}

/// Refuses a workbook whose sheets span more cells than the reader lets a library lay out.
fn check_cells(name: &str, cells: u64) -> Result<(), String> {
    if cells > MAX_SHEET_CELLS {
        return Err(format!(
            "{name} cannot be read here: its sheets span about {cells} cells, more than the \
             {MAX_SHEET_CELLS} the reader lays out for this format. Ask the owner to save it as \
             .xlsx or .csv, or tell them you could not read it."
        ));
    }
    Ok(())
}

/// An Open Document spreadsheet. The library lays every sheet out whole, as large as its used
/// area with repeated rows and columns expanded, so that area is measured first.
fn read_ods(
    name: &str,
    path: &Path,
    mut archive: Archive,
    options: &Options,
) -> Result<Output, String> {
    check_parts(&mut archive, name, |_| false)?;
    check_cells(name, ods_cells(&mut archive)?)?;
    drop(archive);
    let opened = catch_unwind(AssertUnwindSafe(|| -> Result<_, String> {
        let workbook: calamine::Ods<_> = calamine::Reader::new(open_file(path)?)
            .map_err(|e: calamine::OdsError| e.to_string())?;
        Ok(workbook)
    }));
    match opened {
        Ok(Ok(workbook)) => read_whole_sheets(name, workbook, options),
        Ok(Err(error)) => Err(format!("{name} could not be opened as a spreadsheet: {error}")),
        Err(_) => Err(format!("{name} could not be opened as a spreadsheet (it is damaged).")),
    }
}

/// The used area of the tables of `content.xml`, in cells, counted as the library will lay them
/// out: repeated rows and columns count as many times as they repeat, up to the last cell that
/// holds something.
fn ods_cells(archive: &mut Archive) -> Result<u64, String> {
    let entry =
        archive.by_name("content.xml").map_err(|e| format!("cannot read content.xml: {e}"))?;
    let mut reader = XmlReader::from_reader(BufReader::new(entry));
    let repeats = |e: &quick_xml::events::BytesStart<'_>, key: &str| -> u64 {
        e.try_get_attribute(key)
            .ok()
            .flatten()
            .and_then(|a| a.value.parse::<u64>().ok())
            .unwrap_or(1)
            .max(1)
    };
    #[derive(Default)]
    struct Extent {
        rows: Option<(u64, u64)>,
        columns: Option<(u64, u64)>,
    }
    let widen = |range: &mut Option<(u64, u64)>, from: u64, to: u64| {
        *range = Some(match *range {
            Some((low, high)) => (low.min(from), high.max(to)),
            None => (from, to),
        });
    };
    let mut total = 0u64;
    let mut table = Extent::default();
    let (mut row_at, mut row_repeats, mut column_at) = (0u64, 1u64, 0u64);
    let mut row_columns: Option<(u64, u64)> = None;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let (start, empty) = match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => (e.into_owned(), false),
            Ok(Event::Empty(e)) => (e.into_owned(), true),
            Ok(Event::End(e)) => {
                match e.name().0 {
                    "table:table-row" => {
                        if let Some((low, high)) = row_columns.take() {
                            widen(&mut table.rows, row_at, row_at + row_repeats - 1);
                            widen(&mut table.columns, low, high);
                        }
                        row_at += row_repeats;
                    }
                    "table:table" => {
                        if let (Some((r0, r1)), Some((c0, c1))) = (table.rows, table.columns) {
                            total = total.saturating_add((r1 - r0 + 1).saturating_mul(c1 - c0 + 1));
                        }
                        table = Extent::default();
                        row_at = 0;
                    }
                    _ => {}
                }
                continue;
            }
            Ok(Event::Eof) => break,
            Err(error) => return Err(format!("content.xml is damaged: {error}")),
            Ok(_) => continue,
        };
        match start.name().0 {
            "table:table-row" => {
                row_repeats = repeats(&start, "table:number-rows-repeated");
                column_at = 0;
                row_columns = None;
                if empty {
                    row_at += row_repeats;
                }
            }
            "table:table-cell" | "table:covered-table-cell" => {
                let count = repeats(&start, "table:number-columns-repeated");
                let holds = !empty
                    || start.try_get_attribute("office:value-type").ok().flatten().is_some()
                    || start.try_get_attribute("table:formula").ok().flatten().is_some();
                if holds {
                    widen(&mut row_columns, column_at, column_at + count - 1);
                }
                column_at = column_at.saturating_add(count);
            }
            _ => {}
        }
    }
    Ok(total)
}

/// An old binary Excel file. The library lays every sheet out whole at open, as large as the
/// area between its outermost cells (and reserves what each sheet's DIMENSIONS record claims),
/// so both are measured first.
fn read_xls(name: &str, path: &Path, options: &Options) -> Result<Output, String> {
    let measured = catch_unwind(AssertUnwindSafe(|| -> Result<u64, String> {
        let mut file = cfb::CompoundFile::open(open_file(path)?)
            .map_err(|e| format!("{name} could not be opened as an Excel file: {e}"))?;
        let stream = ["/Workbook", "/Book"]
            .iter()
            .find_map(|stream| file.open_stream(stream).ok())
            .ok_or_else(|| format!("{name} has no workbook in it."))?;
        let mut data = Vec::new();
        stream
            .take(MAX_COMPOUND_BYTES)
            .read_to_end(&mut data)
            .map_err(|e| format!("cannot read {name}: {e}"))?;
        Ok(xls_cells(&data))
    }));
    let cells = match measured {
        Ok(result) => result?,
        Err(_) => return Err(format!("{name} could not be opened (it is damaged).")),
    };
    check_cells(name, cells)?;
    let opened = catch_unwind(AssertUnwindSafe(|| -> Result<_, String> {
        let workbook: calamine::Xls<_> = calamine::Reader::new(open_file(path)?)
            .map_err(|e: calamine::XlsError| e.to_string())?;
        Ok(workbook)
    }));
    match opened {
        Ok(Ok(workbook)) => read_whole_sheets(name, workbook, options),
        Ok(Err(error)) => Err(format!("{name} could not be opened as a spreadsheet: {error}")),
        Err(_) => Err(format!("{name} could not be opened as a spreadsheet (it is damaged).")),
    }
}

fn u16_at(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?)))
}

fn u32_at(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?)))
}

/// The lowest and highest row (or column) seen, when any.
type Span = Option<(u64, u64)>;

/// The cells the library would lay out for a BIFF workbook stream: for each sheet the box
/// between its outermost cells, and the cells its DIMENSIONS record claims. A record the library
/// would read as a box of negative size counts as too large.
fn xls_cells(stream: &[u8]) -> u64 {
    // Sheets start where the BOUNDSHEET records of the workbook globals say.
    let mut starts = Vec::new();
    let mut at = 0usize;
    while let (Some(kind), Some(len)) = (u16_at(stream, at), u16_at(stream, at + 2)) {
        let data = stream.get(at + 4..(at + 4 + len as usize).min(stream.len())).unwrap_or(&[]);
        match kind {
            0x0085 => starts.extend(u32_at(data, 0)),
            0x000A => break,
            _ => {}
        }
        at += 4 + len as usize;
    }
    let mut total = 0u64;
    for start in starts {
        let mut rows: Span = None;
        let mut columns: Span = None;
        let mut declared = 0u64;
        let mut depth = 0usize;
        let mut seen_bof = false;
        let mut at = start as usize;
        let widen = |range: &mut Span, from: u64, to: u64| {
            *range = Some(match *range {
                Some((low, high)) => (low.min(from), high.max(to)),
                None => (from.min(to), from.max(to)),
            });
        };
        while let (Some(kind), Some(len)) = (u16_at(stream, at), u16_at(stream, at + 2)) {
            let data = stream.get(at + 4..(at + 4 + len as usize).min(stream.len())).unwrap_or(&[]);
            at += 4 + len as usize;
            if depth > 0 {
                match kind {
                    0x0809 => depth += 1,
                    0x000A => depth -= 1,
                    _ => {}
                }
                continue;
            }
            match kind {
                0x0809 if seen_bof => depth += 1,
                0x0809 => seen_bof = true,
                0x000A => break,
                // DIMENSIONS: BIFF8 rows are 32-bit, older ones 16-bit.
                0x0200 => {
                    let (first_row, last_row, first_col, last_col) = if data.len() >= 14 {
                        (u32_at(data, 0), u32_at(data, 4), u16_at(data, 8), u16_at(data, 10))
                    } else {
                        (u16_at(data, 0), u16_at(data, 2), u16_at(data, 4), u16_at(data, 6))
                    };
                    if let (Some(fr), Some(lr), Some(fc), Some(lc)) =
                        (first_row, last_row, first_col, last_col)
                    {
                        let fc = if fc > 0xFF || lc < fc { 0 } else { fc };
                        declared = if lr >= 1 && lc >= 1 {
                            if lr - 1 < fr || lc - 1 < fc {
                                u64::MAX
                            } else {
                                (lr - fr).saturating_mul(lc - fc)
                            }
                        } else {
                            1
                        };
                    }
                }
                // Cells with a row and a column at the start.
                0x0203 | 0x0204 | 0x00D6 | 0x0205 | 0x027E | 0x00FD | 0x0006 => {
                    if let (Some(row), Some(col)) = (u16_at(data, 0), u16_at(data, 2)) {
                        widen(&mut rows, row, row);
                        widen(&mut columns, col, col);
                    }
                }
                // MULRK: a row, the first column, and the last column at the end.
                0x00BD if data.len() >= 6 => {
                    if let (Some(row), Some(first), Some(last)) =
                        (u16_at(data, 0), u16_at(data, 2), u16_at(data, data.len() - 2))
                    {
                        widen(&mut rows, row, row);
                        widen(&mut columns, first, last);
                    }
                }
                _ => {}
            }
        }
        let spanned = match (rows, columns) {
            (Some((r0, r1)), Some((c0, c1))) => (r1 - r0 + 1).saturating_mul(c1 - c0 + 1),
            _ => 0,
        };
        total = total.saturating_add(spanned.max(declared));
    }
    total
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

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
    fn a_sheet_with_one_cell_far_away_is_read_without_laying_it_out() {
        // A1 and XFD1048576: a dense table of this sheet would be about 1.7e10 cells.
        let rows = "<row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>첫 칸</t></is></c></row>\
                    <row r=\"1048576\"><c r=\"XFD1048576\"><v>7</v></c></row>"
            .to_owned();
        let xlsx = fixtures::xlsx_sheet_data(&[("시트", rows)]);
        let out = text(read_bytes("먼칸.xlsx", &xlsx, &options()));
        assert!(out.contains("1\t첫 칸"), "{out}");
        assert!(out.contains("Columns beyond the first 256"), "{out}");
        assert!(!out.contains("1048576\t7"), "the far column is cut: {out}");
        // A far row in the first column is shown with its own row number.
        let rows = "<row r=\"1\"><c r=\"A1\"><v>1</v></c></row>\
                    <row r=\"1048576\"><c r=\"A1048576\"><v>2</v></c></row>"
            .to_owned();
        let out =
            text(read_bytes("먼줄.xlsx", &fixtures::xlsx_sheet_data(&[("s", rows)]), &options()));
        assert!(out.contains("(1048576 rows, 1 columns)") && out.contains("1048576\t2"), "{out}");
    }

    #[test]
    fn formulas_are_counted_in_the_same_pass_and_rows_are_capped() {
        let mut rows = String::from(
            "<row r=\"1\"><c r=\"A1\"><v>1</v></c><c r=\"B1\"><f>A1*2</f><v>2</v></c></row>",
        );
        for row in 2..=MAX_SHEET_ROWS + 5 {
            rows.push_str(&format!("<row r=\"{row}\"><c r=\"A{row}\"><v>{row}</v></c></row>"));
        }
        let xlsx = fixtures::xlsx_sheet_data(&[("계산", rows)]);
        let out = text(read_bytes("계산.xlsx", &xlsx, &options()));
        assert!(
            out.contains("1\t1\t2") && out.contains("1 of the cells read hold formulas"),
            "{out}"
        );
        assert!(
            out.contains("Only the first 2000 rows") && out.contains("row 2001 is the next"),
            "{out}"
        );
        assert!(out.contains(&format!("at least {MAX_SHEET_ROWS} rows")), "{out}");
    }

    #[test]
    fn an_ods_sheet_is_read_and_a_huge_one_is_refused_before_it_is_laid_out() {
        let row = |cells: &str| format!("<table:table-row>{cells}</table:table-row>");
        let small = fixtures::ods(
            &[
                row(&fixtures::ods_number(12.0)),
                row(&format!("{}{}", fixtures::ods_number(3.0), fixtures::ods_number(4.5))),
            ]
            .concat(),
        );
        let out = text(read_bytes("작은.ods", &small, &options()));
        assert!(out.contains("1\t12") && out.contains("2\t3\t4.5"), "{out}");
        // A row repeated a million times with values in the first column and in column 16002:
        // laid out, about 1.6e10 cells.
        let huge = fixtures::ods(&format!(
            "<table:table-row table:number-rows-repeated=\"1000000\">{}<table:table-cell table:number-columns-repeated=\"16000\"/>{}</table:table-row>",
            fixtures::ods_number(1.0),
            fixtures::ods_number(2.0)
        ));
        let error = read_bytes("큰.ods", &huge, &options()).expect_err("refused");
        assert!(error.contains("cannot be read here") && error.contains(".xlsx"), "{error}");
        // Trailing empty rows, as LibreOffice writes them, do not count.
        let tail = fixtures::ods(&format!(
            "{}<table:table-row table:number-rows-repeated=\"1048000\"><table:table-cell table:number-columns-repeated=\"1024\"/></table:table-row>",
            row(&fixtures::ods_number(5.0))
        ));
        assert!(text(read_bytes("꼬리.ods", &tail, &options())).contains("1\t5"));
    }

    #[test]
    fn an_xls_spanning_too_many_cells_is_refused_before_it_is_laid_out() {
        // Two numbers at opposite corners of the sheet.
        let far = fixtures::xls(&[
            fixtures::xls_number(0, 0, 1.0),
            fixtures::xls_number(65535, 255, 2.0),
        ]);
        let error = read_bytes("구석.xls", &far, &options()).expect_err("refused");
        assert!(error.contains("cannot be read here"), "{error}");
        // A DIMENSIONS record whose box has a negative size would be laid out as a huge one.
        let lying = fixtures::xls(&[fixtures::xls_dimensions(10, 2, 0, 3)]);
        assert!(
            read_bytes("거짓.xls", &lying, &options())
                .expect_err("refused")
                .contains("cannot be read here")
        );
        // As does one that claims the whole sheet.
        let claims = fixtures::xls(&[fixtures::xls_dimensions(0, 65536, 0, 256)]);
        assert!(read_bytes("전부.xls", &claims, &options()).is_err());
        assert!(xls_cells(&[]) == 0);
    }

    #[test]
    fn a_small_xls_passes_the_measure() {
        let small = fixtures::xls(&[
            fixtures::xls_dimensions(0, 2, 0, 2),
            fixtures::xls_number(0, 0, 10.0),
            fixtures::xls_number(1, 1, 20.0),
        ]);
        // The measure reads the workbook stream as the library will.
        let mut file = cfb::CompoundFile::open(Cursor::new(small.clone())).expect("cfb");
        let mut stream = Vec::new();
        file.open_stream("/Workbook").expect("stream").read_to_end(&mut stream).expect("read");
        assert_eq!(xls_cells(&stream), 4);
        let out = text(read_bytes("작은.xls", &small, &options()));
        assert!(out.contains("(2 rows, 2 columns)") && out.contains("1\t10\n2\t\t20"), "{out}");
    }

    #[test]
    fn long_documents_stop_unpacking_once_a_call_has_what_it_shows() {
        let slide = "가".repeat(5000);
        let slides: Vec<[&str; 1]> = (0..60).map(|_| [slide.as_str()]).collect();
        let slides: Vec<&[&str]> = slides.iter().map(|s| s.as_slice()).collect();
        let pptx = fixtures::pptx(&slides);
        let first = text(read_bytes("긴발표.pptx", &pptx, &options()));
        assert!(first.contains("slide 1 ---") && !first.contains("slide 60 ---"), "stopped early");
        assert!(
            first.contains("of more") && first.contains("offset=60000"),
            "{}",
            &first[first.len() - 300..]
        );
        // The next call reads further.
        let next = text(read_bytes("긴발표.pptx", &pptx, &Options { offset: 60_000, ..options() }));
        assert!(next.contains("slide 13 ---"), "{}", &next[..300]);
    }

    #[test]
    fn the_total_unpacked_from_one_file_is_capped() {
        let docx = fixtures::docx(&["본문"]);
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("a.docx");
        fs::write(&path, &docx).expect("write");
        let mut archive = zip::ZipArchive::new(open_file(&path).expect("open")).expect("zip");
        let mut sink = Sink::new(&options());
        sink.unpacked = MAX_UNPACKED_BYTES - 10;
        assert!(read_entry(&mut archive, "word/document.xml", &mut sink).expect("read").is_none());
        assert_eq!(sink.stopped, Some(Stop::TooMuchXml));
        let out = window("File", sink, &options()).text_of();
        assert!(out.contains("Reading stopped"), "{out}");
    }

    #[test]
    fn a_damaged_part_says_where_it_broke_off() {
        let docx = fixtures::docx_body(
            "<w:p><w:r><w:t>제1조 계약 기간</w:t></w:r></w:p><w:p><w:r><w:t>제2조</w:t></w:q>",
        );
        let out = text(read_bytes("깨진.docx", &docx, &options()));
        assert!(out.contains("제1조 계약 기간"), "{out}");
        assert!(out.contains("damaged here") && out.contains("damaged in places"), "{out}");
    }

    #[test]
    fn lossless_webp_sizes_come_from_the_right_bits() {
        // The smallest valid lossless WebP: one pixel.
        let one: &[u8] = b"RIFF\x1a\x00\x00\x00WEBPVP8L\x0d\x00\x00\x00\x2f\x00\x00\x00\x10\x07\x10\x11\x11\x88\x88\xfe\x07\x00";
        assert_eq!(image_size(one), Some((1, 1)));
        let header = |width: u32, height: u32| {
            let mut bytes = b"RIFF\0\0\0\0WEBPVP8L\0\0\0\0\x2f".to_vec();
            bytes.extend(((width - 1) | (height - 1) << 14).to_le_bytes());
            bytes
        };
        assert_eq!(image_size(&header(4000, 3000)), Some((4000, 3000)));
        assert_eq!(image_size(&header(16384, 2)), Some((16384, 2)));
    }

    #[test]
    fn only_a_pdf_marker_at_the_start_makes_a_pdf_unless_the_name_says_so() {
        let note = "Notes on %PDF-1.7 files and how to fix them.\n둘째 줄";
        let out = text(read_bytes("메모.txt", note.as_bytes(), &options()));
        assert!(out.contains("둘째 줄") && out.contains("UTF-8"), "{out}");
        assert!(is_pdf(b"%PDF-1.4") && is_pdf(b"\xEF\xBB\xBF  %PDF-1.4") && !is_pdf(b"x %PDF-1.4"));
        // A text file that starts like a PDF but is not one, under another name, is still text.
        let fake = text(read_bytes("x.md", b"%PDF-1.4 is the version we use", &options()));
        assert!(fake.contains("version we use"), "{fake}");
        // A real PDF with junk before the marker is still a PDF when named as one.
        let mut junk = b"junk\n".to_vec();
        junk.extend(fixtures::pdf(&pages(1), PdfFont::Latin));
        assert!(read_bytes("j.pdf", &junk, &options()).is_ok_and(|out| out.has_media()));
    }

    #[test]
    fn encrypted_pdfs_are_refused_or_sent_decrypted() {
        let locked = fixtures::encrypted_pdf(&pages(2), "secret");
        let error = read_bytes("잠김.pdf", &locked, &options()).expect_err("locked");
        assert!(error.contains("password-protected"), "{error}");
        let info = inspect_pdf(&locked).expect("parses");
        assert!(info.locked);

        // An owner password only: it opens, and what is sent is no longer encrypted.
        let owner_only = fixtures::encrypted_pdf(&pages(2), "");
        let info = inspect_pdf(&owner_only).expect("parses");
        assert!(!info.locked && info.encrypted && info.pages == 2, "{info:?}");
        let out = read_bytes("은행.pdf", &owner_only, &options()).expect("opens");
        let Part::Pdf { data, pages: sent, .. } = &out.parts[1] else {
            panic!("document expected")
        };
        assert_ne!(data, &owner_only, "the encrypted bytes are not sent");
        let resent = inspect_pdf(data).expect("the sent copy parses");
        assert!(
            !resent.locked && !resent.encrypted && resent.pages == 2 && *sent == 2,
            "{resent:?}"
        );
        // Without document blocks its text is extracted from the decrypted document.
        let text_only = read_bytes("은행.pdf", &owner_only, &Options::default()).expect("text");
        assert!(text_only.text_of().contains("Clause number 2"), "{}", text_only.text_of());
    }

    #[test]
    fn an_image_too_large_to_show_is_refused_before_it_is_read() {
        let mut big = fixtures::PNG_1X1.to_vec();
        big.resize(MAX_IMAGE_BYTES + 10, 0);
        let error = read_bytes("큰사진.png", &big, &options()).expect_err("too large");
        assert!(error.contains("larger than") && error.contains("Scale it down"), "{error}");
    }

    #[test]
    fn a_folder_is_not_read() {
        let dir = tempfile::tempdir().expect("temp dir");
        let error = read(dir.path(), &options()).expect_err("folder");
        assert!(error.contains("is a folder"), "{error}");
    }
}
