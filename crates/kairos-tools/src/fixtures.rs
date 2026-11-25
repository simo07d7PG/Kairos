//! Small documents built in code, for tests and for the evaluation fixtures
//! (`kairos eval`): a PDF, DOCX, XLSX, PPTX and HWPX file, text in CP949 and UTF-16, and a stand-in for
//! a binary `.hwp` file. They are minimal but real files: the reader opens them like any other.

use std::io::{Cursor, Write};

use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

/// Escapes text for an XML element.
fn xml(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn zip_of(files: &[(&str, String)]) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    // `mimetype` of a HWPX file is stored, not compressed; the rest does not care.
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for (name, content) in files {
        writer.start_file(*name, options).expect("start zip entry");
        writer.write_all(content.as_bytes()).expect("write zip entry");
    }
    writer.finish().expect("finish zip").into_inner()
}

/// Text in CP949 (the Korean Windows code page), without a byte order mark.
pub fn cp949(text: &str) -> Vec<u8> {
    let (bytes, _, _) = encoding_rs::EUC_KR.encode(text);
    bytes.into_owned()
}

/// Text in UTF-16, little endian, with a byte order mark.
pub fn utf16le(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xFE];
    bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
    bytes
}

/// What looks like a binary `.hwp` file to the reader: an OLE compound file header, then filler.
pub fn hwp_stub() -> Vec<u8> {
    let mut bytes = vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
    bytes.extend(std::iter::repeat_n(0u8, 1024));
    bytes
}

/// A DOCX file with one paragraph per entry.
pub fn docx(paragraphs: &[&str]) -> Vec<u8> {
    let body: String = paragraphs
        .iter()
        .map(|text| {
            format!("<w:p><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>", xml(text))
        })
        .collect();
    docx_body(&body)
}

/// A DOCX file whose `w:body` holds `body` as it is, well formed or not.
pub fn docx_body(body: &str) -> Vec<u8> {
    zip_of(&[
        (
            "[Content_Types].xml",
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/></Types>".to_owned(),
        ),
        (
            "_rels/.rels",
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/></Relationships>".to_owned(),
        ),
        (
            "word/document.xml",
            format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?><w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body>{body}</w:body></w:document>"),
        ),
    ])
}

/// One worksheet cell.
#[derive(Debug, Clone)]
pub enum Cell<'a> {
    Text(&'a str),
    Number(f64),
}

/// An XLSX file with one sheet per entry: its name and its rows.
pub fn xlsx(sheets: &[(&str, Vec<Vec<Cell<'_>>>)]) -> Vec<u8> {
    let column = |index: usize| (b'A' + index as u8) as char;
    let sheets: Vec<(&str, String)> = sheets
        .iter()
        .map(|(name, rows)| {
            let rows: String = rows
                .iter()
                .enumerate()
                .map(|(r, cells)| {
                    let cells: String = cells
                        .iter()
                        .enumerate()
                        .map(|(c, cell)| {
                            let at = format!("{}{}", column(c), r + 1);
                            match cell {
                                Cell::Text(text) => format!(
                                    "<c r=\"{at}\" t=\"inlineStr\"><is><t>{}</t></is></c>",
                                    xml(text)
                                ),
                                Cell::Number(value) => format!("<c r=\"{at}\"><v>{value}</v></c>"),
                            }
                        })
                        .collect();
                    format!("<row r=\"{}\">{cells}</row>", r + 1)
                })
                .collect();
            (*name, rows)
        })
        .collect();
    xlsx_sheet_data(&sheets)
}

/// An XLSX file with one sheet per entry: its name and the inside of its `sheetData` element as
/// written, for sheets the cell list above cannot describe (formulas, far-apart cells).
pub fn xlsx_sheet_data(sheets: &[(&str, String)]) -> Vec<u8> {
    let mut files: Vec<(String, String)> = Vec::new();
    let mut overrides = String::new();
    let mut workbook_sheets = String::new();
    let mut relations = String::new();
    for (number, (name, rows)) in sheets.iter().enumerate() {
        let number = number + 1;
        files.push((
            format!("xl/worksheets/sheet{number}.xml"),
            format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?><worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData>{rows}</sheetData></worksheet>"),
        ));
        overrides.push_str(&format!("<Override PartName=\"/xl/worksheets/sheet{number}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>"));
        workbook_sheets.push_str(&format!(
            "<sheet name=\"{}\" sheetId=\"{number}\" r:id=\"rId{number}\"/>",
            xml(name)
        ));
        relations.push_str(&format!("<Relationship Id=\"rId{number}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{number}.xml\"/>"));
    }
    files.push((
        "[Content_Types].xml".to_owned(),
        format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>{overrides}</Types>"),
    ));
    files.push((
        "_rels/.rels".to_owned(),
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>".to_owned(),
    ));
    files.push((
        "xl/workbook.xml".to_owned(),
        format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?><workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><sheets>{workbook_sheets}</sheets></workbook>"),
    ));
    files.push((
        "xl/_rels/workbook.xml.rels".to_owned(),
        format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">{relations}</Relationships>"),
    ));
    let borrowed: Vec<(&str, String)> =
        files.iter().map(|(name, content)| (name.as_str(), content.clone())).collect();
    zip_of(&borrowed)
}

/// A PPTX file with one slide per entry, each a list of paragraphs.
pub fn pptx(slides: &[&[&str]]) -> Vec<u8> {
    let mut files: Vec<(String, String)> = vec![
        (
            "[Content_Types].xml".to_owned(),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/ppt/presentation.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml\"/></Types>".to_owned(),
        ),
        (
            "ppt/presentation.xml".to_owned(),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><p:presentation xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\"/>".to_owned(),
        ),
    ];
    for (number, paragraphs) in slides.iter().enumerate() {
        let text: String = paragraphs
            .iter()
            .map(|text| format!("<a:p><a:r><a:t>{}</a:t></a:r></a:p>", xml(text)))
            .collect();
        files.push((
            format!("ppt/slides/slide{}.xml", number + 1),
            format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?><p:sld xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\"><p:cSld><p:spTree><p:sp><p:txBody>{text}</p:txBody></p:sp></p:spTree></p:cSld></p:sld>"),
        ));
    }
    let borrowed: Vec<(&str, String)> =
        files.iter().map(|(name, content)| (name.as_str(), content.clone())).collect();
    zip_of(&borrowed)
}

/// A HWPX file (Hancom's zipped XML format) with one section per entry, each a list of paragraphs.
pub fn hwpx(sections: &[&[&str]]) -> Vec<u8> {
    let mut files: Vec<(String, String)> =
        vec![("mimetype".to_owned(), "application/hwp+zip".to_owned())];
    for (number, paragraphs) in sections.iter().enumerate() {
        let text: String = paragraphs
            .iter()
            .map(|text| format!("<hp:p><hp:run><hp:t>{}</hp:t></hp:run></hp:p>", xml(text)))
            .collect();
        files.push((
            format!("Contents/section{number}.xml"),
            format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?><hs:sec xmlns:hs=\"http://www.hancom.co.kr/hwpml/2011/section\" xmlns:hp=\"http://www.hancom.co.kr/hwpml/2011/paragraph\">{text}</hs:sec>"),
        ));
    }
    let borrowed: Vec<(&str, String)> =
        files.iter().map(|(name, content)| (name.as_str(), content.clone())).collect();
    zip_of(&borrowed)
}

/// How the text of a PDF is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfFont {
    /// Helvetica; ASCII text.
    Latin,
    /// Korean text in a font that is not embedded (the viewer substitutes one), addressed by
    /// Unicode through Adobe's Korea1 character collection.
    Korean,
}

/// A PDF with one page per entry, each a list of text lines.
pub fn pdf(pages: &[Vec<String>], font: PdfFont) -> Vec<u8> {
    pdf_padded(pages, font, 0)
}

/// Like [`pdf`], with an unused stream of `padding` bytes in the file, to make a large one.
pub fn pdf_padded(pages: &[Vec<String>], font: PdfFont, padding: usize) -> Vec<u8> {
    // Object numbers: 1 catalog, 2 page tree, 3 font (and 4 its descendant for Korean), then a
    // page and its content stream for every page.
    let font_objects = if font == PdfFont::Korean { 2 } else { 1 };
    let first_page = 3 + font_objects;
    let mut objects: Vec<String> = Vec::new();
    objects.push("<< /Type /Catalog /Pages 2 0 R >>".to_owned());
    let kids: String = (0..pages.len()).map(|n| format!("{} 0 R ", first_page + 2 * n)).collect();
    objects.push(format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", pages.len()));
    match font {
        PdfFont::Latin => objects.push(
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                .to_owned(),
        ),
        PdfFont::Korean => {
            objects.push("<< /Type /Font /Subtype /Type0 /BaseFont /HYSMyeongJo-Medium /Encoding /UniKS-UCS2-H /DescendantFonts [4 0 R] >>".to_owned());
            objects.push("<< /Type /Font /Subtype /CIDFontType0 /BaseFont /HYSMyeongJo-Medium /CIDSystemInfo << /Registry (Adobe) /Ordering (Korea1) /Supplement 1 >> /DW 1000 >>".to_owned());
        }
    }
    for (number, lines) in pages.iter().enumerate() {
        let content_object = first_page + 2 * number + 1;
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_object} 0 R >>"
        ));
        let mut stream = String::from("BT /F1 12 Tf 16 TL 56 780 Td\n");
        for line in lines {
            match font {
                PdfFont::Latin => {
                    let escaped =
                        line.replace('\\', "\\\\").replace('(', "\\(").replace(')', "\\)");
                    stream.push_str(&format!("({escaped}) Tj T*\n"));
                }
                PdfFont::Korean => {
                    let hex: String =
                        line.encode_utf16().map(|unit| format!("{unit:04X}")).collect();
                    stream.push_str(&format!("<{hex}> Tj T*\n"));
                }
            }
        }
        stream.push_str("ET");
        objects.push(format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()));
    }
    if padding > 0 {
        objects
            .push(format!("<< /Length {padding} >>\nstream\n{}\nendstream", " ".repeat(padding)));
    }
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for offset in offsets {
        out.extend(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

/// An Open Document spreadsheet with one table whose rows are given as `table:table-row`
/// elements, written as they are.
pub fn ods(rows: &str) -> Vec<u8> {
    zip_of(&[
        ("mimetype", "application/vnd.oasis.opendocument.spreadsheet".to_owned()),
        (
            "META-INF/manifest.xml",
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><manifest:manifest xmlns:manifest=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0\" manifest:version=\"1.2\"><manifest:file-entry manifest:full-path=\"/\" manifest:media-type=\"application/vnd.oasis.opendocument.spreadsheet\"/><manifest:file-entry manifest:full-path=\"content.xml\" manifest:media-type=\"text/xml\"/></manifest:manifest>".to_owned(),
        ),
        (
            "content.xml",
            format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?><office:document-content xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\" xmlns:table=\"urn:oasis:names:tc:opendocument:xmlns:table:1.0\" xmlns:text=\"urn:oasis:names:tc:opendocument:xmlns:text:1.0\" office:version=\"1.2\"><office:body><office:spreadsheet><table:table table:name=\"Sheet1\">{rows}</table:table></office:spreadsheet></office:body></office:document-content>"),
        ),
    ])
}

/// An ODS cell holding a number.
pub fn ods_number(value: f64) -> String {
    format!(
        "<table:table-cell office:value-type=\"float\" office:value=\"{value}\"><text:p>{value}</text:p></table:table-cell>"
    )
}

fn biff(kind: u16, data: &[u8]) -> Vec<u8> {
    let mut record = kind.to_le_bytes().to_vec();
    record.extend((data.len() as u16).to_le_bytes());
    record.extend(data);
    record
}

/// A BIFF8 NUMBER record: a number at a row and column.
pub fn xls_number(row: u16, column: u16, value: f64) -> Vec<u8> {
    let mut data = row.to_le_bytes().to_vec();
    data.extend(column.to_le_bytes());
    data.extend(0u16.to_le_bytes());
    data.extend(value.to_le_bytes());
    biff(0x0203, &data)
}

/// A BIFF8 DIMENSIONS record, as a file declares its used area.
pub fn xls_dimensions(
    first_row: u32,
    last_row: u32,
    first_column: u16,
    last_column: u16,
) -> Vec<u8> {
    let mut data = first_row.to_le_bytes().to_vec();
    data.extend(last_row.to_le_bytes());
    data.extend(first_column.to_le_bytes());
    data.extend(last_column.to_le_bytes());
    data.extend(0u16.to_le_bytes());
    biff(0x0200, &data)
}

/// An old binary Excel file (BIFF8 in a compound file) with one sheet named `Sheet1` whose
/// records are `sheet`, as written.
pub fn xls(sheet: &[Vec<u8>]) -> Vec<u8> {
    let bof = |kind: u16| {
        let mut data = 0x0600u16.to_le_bytes().to_vec();
        data.extend(kind.to_le_bytes());
        data.extend([0u8; 12]);
        biff(0x0809, &data)
    };
    let name = b"Sheet1";
    let boundsheet = |position: u32| {
        let mut data = position.to_le_bytes().to_vec();
        data.extend([0u8, 0u8, name.len() as u8, 0u8]);
        data.extend(name);
        biff(0x0085, &data)
    };
    let globals_len = bof(0x0005).len() + boundsheet(0).len() + biff(0x000A, &[]).len();
    let mut stream = bof(0x0005);
    stream.extend(boundsheet(globals_len as u32));
    stream.extend(biff(0x000A, &[]));
    stream.extend(bof(0x0010));
    for record in sheet {
        stream.extend(record);
    }
    stream.extend(biff(0x000A, &[]));
    let mut file = cfb::CompoundFile::create(Cursor::new(Vec::new())).expect("compound file");
    {
        let mut workbook = file.create_stream("/Workbook").expect("workbook stream");
        workbook.write_all(&stream).expect("write workbook");
    }
    file.flush().expect("flush");
    file.into_inner().into_inner()
}

/// The PDF made by [`pdf`], encrypted. With an empty `user_password` it opens without one (only
/// the owner password restricts it), as many bank and government PDFs do.
pub fn encrypted_pdf(pages: &[Vec<String>], user_password: &str) -> Vec<u8> {
    let mut doc = lopdf::Document::load_mem(&pdf(pages, PdfFont::Latin)).expect("fixture pdf");
    doc.trailer.set(
        "ID",
        lopdf::Object::Array(vec![
            lopdf::Object::string_literal(b"0123456789abcdef".to_vec()),
            lopdf::Object::string_literal(b"fedcba9876543210".to_vec()),
        ]),
    );
    let state = lopdf::EncryptionState::try_from(lopdf::EncryptionVersion::V2 {
        document: &doc,
        owner_password: "owner",
        user_password,
        key_length: 128,
        permissions: lopdf::Permissions::all(),
    })
    .expect("encryption");
    doc.encrypt(&state).expect("encrypt");
    let mut out = Vec::new();
    doc.save_to(&mut out).expect("save");
    out
}

/// A 1x1 PNG, for tests that only need a valid image.
pub const PNG_1X1: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0, 0,
    1, 0, 0, 0, 1, 8, 6, 0, 0, 0,
];
