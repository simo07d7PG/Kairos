//! Reads a task's file for the preview panel.
//!
//! The content type is chosen here from the bytes, never from the file name,
//! and only from a short list. Anything that could run as a page (HTML, SVG,
//! scripts) is served as plain text, so nothing a task wrote can execute in
//! the app's origin. The client renders HTML itself in a sandboxed frame.

use std::{fs, io::Read, path::Path};

use crate::attachments::{self, Kind};

/// Largest file sent to the preview; bigger ones show their size only.
pub const MAX_PREVIEW_BYTES: u64 = 10 * 1024 * 1024;
const SNIFF_BYTES: usize = 8192;

pub const TEXT: &str = "text/plain; charset=utf-8";
pub const PDF: &str = "application/pdf";
pub const BINARY: &str = "application/octet-stream";

#[derive(Debug, PartialEq, Eq)]
pub enum Preview {
    File { content_type: &'static str, bytes: Vec<u8> },
    TooLarge { size: u64 },
}

/// The content type for a file's first bytes. `head` is at most [`SNIFF_BYTES`] long.
pub fn content_type(head: &[u8], whole_file_empty: bool) -> &'static str {
    if let Some(image) = attachments::image_type(head) {
        return image;
    }
    if head.starts_with(b"%PDF-") {
        return PDF;
    }
    if whole_file_empty || attachments::detect(head) == Kind::Text {
        return TEXT;
    }
    BINARY
}

pub fn read(path: &Path) -> std::io::Result<Preview> {
    let file = fs::File::open(path)?;
    let size = file.metadata()?.len();
    if size > MAX_PREVIEW_BYTES {
        return Ok(Preview::TooLarge { size });
    }
    let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
    // Reading through `take` keeps a file that grows meanwhile within the cap.
    file.take(MAX_PREVIEW_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PREVIEW_BYTES {
        return Ok(Preview::TooLarge { size: bytes.len() as u64 });
    }
    let content_type = content_type(&bytes[..bytes.len().min(SNIFF_BYTES)], bytes.is_empty());
    Ok(Preview::File { content_type, bytes })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_come_from_the_bytes() {
        assert_eq!(content_type(b"\x89PNG\r\n\x1a\n....", false), "image/png");
        assert_eq!(content_type(b"%PDF-1.7\n", false), PDF);
        assert_eq!(content_type(b"<html><script>alert(1)</script>", false), TEXT);
        assert_eq!(content_type(b"<svg xmlns='http://www.w3.org/2000/svg'/>", false), TEXT);
        assert_eq!(content_type("한글 text".as_bytes(), false), TEXT);
        assert_eq!(content_type(b"PK\x03\x04\0\0", false), BINARY);
        assert_eq!(content_type(b"", true), TEXT);
    }

    #[test]
    fn big_files_report_only_their_size() {
        let temp = tempfile::tempdir().expect("temp");
        let path = temp.path().join("big.txt");
        let file = fs::File::create(&path).expect("create");
        file.set_len(MAX_PREVIEW_BYTES + 1).expect("len");
        assert_eq!(read(&path).expect("read"), Preview::TooLarge { size: MAX_PREVIEW_BYTES + 1 });
        fs::write(&path, "small").expect("write");
        assert_eq!(
            read(&path).expect("read"),
            Preview::File { content_type: TEXT, bytes: b"small".to_vec() }
        );
    }
}
