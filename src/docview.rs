use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use flate2::read::ZlibDecoder;
use zip::ZipArchive;

const MAX_READ_BYTES: usize = 8 * 1024 * 1024;
const MAX_TEXT_CHARS: usize = 120_000;

pub struct DocPreview {
    pub kind: String,
    pub warnings: Vec<String>,
    pub text: String,
}

/// Pure-Rust, zero-execution document previewer.
/// Never executes JS/macros, never launches external viewers, and caps allocations.
pub fn preview_document(path: &Path) -> DocPreview {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();

    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) => {
            return DocPreview {
                kind: "Error".to_string(),
                warnings: vec![format!("Could not open file: {e}")],
                text: String::new(),
            }
        }
    };

    let mut raw = Vec::new();
    let _ = (&mut file).take(MAX_READ_BYTES as u64).read_to_end(&mut raw);

    if raw.starts_with(b"%PDF-") || ext == "pdf" {
        return preview_pdf(&raw);
    }

    if raw.starts_with(b"{\\rtf") || ext == "rtf" {
        return DocPreview {
            kind: "RTF Document".to_string(),
            warnings: Vec::new(),
            text: strip_rtf(&String::from_utf8_lossy(&raw)),
        };
    }

    if raw.starts_with(b"PK\x03\x04") || matches!(ext.as_str(), "docx" | "odt" | "epub") {
        return preview_zip_doc(path, &ext);
    }

    if matches!(
        ext.as_str(),
        "txt" | "csv" | "log" | "md" | "json" | "xml" | "ini" | "cfg"
    ) {
        let mut s = String::from_utf8_lossy(&raw).into_owned();
        if s.len() > MAX_TEXT_CHARS {
            s.truncate(MAX_TEXT_CHARS);
            s.push_str("\n\n... [truncated for preview]");
        }
        return DocPreview {
            kind: format!("Plain Text (.{ext})"),
            warnings: Vec::new(),
            text: s,
        };
    }

    // Fallback: extract printable ASCII/UTF-8 strings for unknown/legacy binary docs (.doc, .xls, etc.)
    let strings = extract_printable_strings(&raw, 6);
    DocPreview {
        kind: format!("Binary / Legacy Document (.{ext})"),
        warnings: vec![
            "Legacy binary format — showing extracted readable strings only (safe mode)."
                .to_string(),
        ],
        text: if strings.is_empty() {
            "[No readable text strings found in first 8 MB]".to_string()
        } else {
            strings
        },
    }
}

fn preview_zip_doc(path: &Path, ext: &str) -> DocPreview {
    let f = match File::open(path) {
        Ok(f) => f,
        Err(e) => {
            return DocPreview {
                kind: "Archive Document".to_string(),
                warnings: vec![format!("Open failed: {e}")],
                text: String::new(),
            }
        }
    };
    let mut zip = match ZipArchive::new(BufReader::new(f)) {
        Ok(z) => z,
        Err(e) => {
            return DocPreview {
                kind: "Archive Document".to_string(),
                warnings: vec![format!("Not a valid ZIP container: {e}")],
                text: String::new(),
            }
        }
    };

    let mut warnings = Vec::new();
    let mut target_names: Vec<String> = Vec::new();
    for i in 0..zip.len() {
        if let Ok(entry) = zip.by_index(i) {
            let name = entry.name().to_string();
            let lower = name.to_ascii_lowercase();
            if lower.ends_with(".bin") && lower.contains("vbaproject") {
                warnings.push("⚠ Contains VBA macro binary (vbaProject.bin)".to_string());
            }
            if lower == "word/document.xml"
                || lower == "content.xml"
                || (ext == "epub"
                    && (lower.ends_with(".xhtml")
                        || lower.ends_with(".html")
                        || lower.ends_with(".htm")))
            {
                target_names.push(name);
            }
        }
    }
    target_names.sort();

    let mut combined = String::new();
    for name in target_names.into_iter().take(24) {
        if let Ok(entry) = zip.by_name(&name) {
            let mut xml = String::new();
            let _ = entry.take(1024 * 1024).read_to_string(&mut xml);
            let plain = strip_xml_tags(&xml);
            if !plain.trim().is_empty() {
                if !combined.is_empty() {
                    combined.push_str("\n\n---\n\n");
                }
                combined.push_str(&plain);
            }
            if combined.len() >= MAX_TEXT_CHARS {
                combined.truncate(MAX_TEXT_CHARS);
                combined.push_str("\n\n... [truncated]");
                break;
            }
        }
    }

    DocPreview {
        kind: format!("{} Document", ext.to_ascii_uppercase()),
        warnings,
        text: if combined.trim().is_empty() {
            "[No readable text content found inside document]".to_string()
        } else {
            combined
        },
    }
}

fn preview_pdf(raw: &[u8]) -> DocPreview {
    let mut warnings = Vec::new();

    // Check PDF version header
    let ver = raw
        .get(..16)
        .map(|s| String::from_utf8_lossy(s))
        .unwrap_or_default();
    let version = ver
        .lines()
        .next()
        .unwrap_or("%PDF-?")
        .trim()
        .to_string();

    // Scan for risky PDF active elements (never executed)
    let risky_markers: &[(&[u8], &str)] = &[
        (b"/JavaScript", "⚠ Contains /JavaScript"),
        (b"/JS", "⚠ Contains /JS action"),
        (b"/OpenAction", "⚠ Contains /OpenAction (auto-run trigger)"),
        (b"/Launch", "⚠ Contains /Launch (external command trigger)"),
        (b"/EmbeddedFile", "⚠ Contains /EmbeddedFile attachment"),
        (b"/RichMedia", "⚠ Contains /RichMedia (Flash/media)"),
        (b"/XFA", "⚠ Contains /XFA dynamic form"),
    ];
    for (needle, msg) in risky_markers {
        if find_bytes(raw, needle).is_some() {
            warnings.push((*msg).to_string());
        }
    }

    let page_count = count_occurrences(raw, b"/Type /Page")
        .saturating_sub(count_occurrences(raw, b"/Type /Pages"));

    // Extract text from uncompressed or /FlateDecode streams
    let mut extracted = String::new();
    let mut pos = 0usize;
    let mut streams_checked = 0usize;

    while let Some(rel_start) = find_bytes(&raw[pos..], b"stream") {
        let s_kw = pos + rel_start;
        let dict_window_start = s_kw.saturating_sub(300);
        let dict_slice = &raw[dict_window_start..s_kw];
        let is_flate = find_bytes(dict_slice, b"/FlateDecode").is_some();

        let mut data_start = s_kw + 6;
        if raw.get(data_start) == Some(&b'\r') {
            data_start += 1;
        }
        if raw.get(data_start) == Some(&b'\n') {
            data_start += 1;
        } else {
            pos = data_start;
            continue;
        }

        let Some(rel_end) = find_bytes(&raw[data_start..], b"endstream") else {
            break;
        };
        let data_end = data_start + rel_end;
        let stream_bytes = &raw[data_start..data_end];
        pos = data_end + 9;
        streams_checked += 1;
        if streams_checked > 400 || extracted.len() >= MAX_TEXT_CHARS {
            break;
        }

        if is_flate {
            let mut dec = ZlibDecoder::new(stream_bytes);
            let mut out = Vec::new();
            if (&mut dec).take(1024 * 1024).read_to_end(&mut out).is_ok() && !out.is_empty() {
                extract_pdf_text_ops(&out, &mut extracted);
            }
        } else if stream_bytes.len() < 512 * 1024 {
            extract_pdf_text_ops(stream_bytes, &mut extracted);
        }
    }

    if extracted.trim().is_empty() {
        // Fallback: printable strings from raw PDF
        extracted = extract_printable_strings(raw, 8);
    }
    if extracted.len() > MAX_TEXT_CHARS {
        extracted.truncate(MAX_TEXT_CHARS);
        extracted.push_str("\n\n... [truncated]");
    }

    let pages_info = if page_count > 0 {
        format!(" (~{page_count} pages)")
    } else {
        String::new()
    };

    DocPreview {
        kind: format!("PDF Document [{version}]{pages_info} — Safe Text-Only View"),
        warnings,
        text: if extracted.trim().is_empty() {
            "[No extractable text found — PDF may be scanned images or encrypted]".to_string()
        } else {
            extracted
        },
    }
}

fn extract_pdf_text_ops(stream: &[u8], out: &mut String) {
    // Only scan streams that look like PDF content streams (contain BT/ET or Tj/TJ)
    if find_bytes(stream, b"Tj").is_none() && find_bytes(stream, b"TJ").is_none() {
        return;
    }
    let mut i = 0usize;
    let n = stream.len();
    let mut line_len = 0usize;
    while i < n {
        if stream[i] == b'(' {
            i += 1;
            let mut depth = 1i32;
            let mut chunk = String::new();
            while i < n && depth > 0 {
                let b = stream[i];
                if b == b'\\' && i + 1 < n {
                    let next = stream[i + 1];
                    match next {
                        b'n' => chunk.push('\n'),
                        b'r' => {}
                        b't' => chunk.push('\t'),
                        b'(' | b')' | b'\\' => chunk.push(next as char),
                        _ => {}
                    }
                    i += 2;
                    continue;
                }
                if b == b'(' {
                    depth += 1;
                    chunk.push('(');
                } else if b == b')' {
                    depth -= 1;
                    if depth > 0 {
                        chunk.push(')');
                    }
                } else if (0x20..0x7F).contains(&b) {
                    chunk.push(b as char);
                }
                i += 1;
            }
            if !chunk.is_empty() {
                out.push_str(&chunk);
                line_len += chunk.len();
            }
        } else {
            if (stream[i] == b'\n' || stream[i] == b'\r') && line_len > 0 {
                if !out.ends_with('\n') {
                    out.push('\n');
                }
                line_len = 0;
            } else if stream[i] == b'T'
                && i + 1 < n
                && matches!(stream[i + 1], b'd' | b'D' | b'*')
                && line_len > 0
            {
                if !out.ends_with('\n') {
                    out.push('\n');
                }
                line_len = 0;
            }
            i += 1;
        }
        if out.len() >= MAX_TEXT_CHARS {
            break;
        }
    }
    if !out.ends_with('\n') && !out.is_empty() {
        out.push('\n');
    }
}

fn strip_xml_tags(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len() / 3);
    let mut in_tag = false;
    let mut last_was_nl = true;
    for ch in xml.chars() {
        if ch == '<' {
            in_tag = true;
            if !last_was_nl {
                out.push(' ');
            }
        } else if ch == '>' {
            in_tag = false;
        } else if !in_tag {
            if ch == '\n' || ch == '\r' {
                if !last_was_nl {
                    out.push('\n');
                    last_was_nl = true;
                }
            } else {
                out.push(ch);
                last_was_nl = false;
            }
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn strip_rtf(rtf: &str) -> String {
    let mut out = String::new();
    let bytes = rtf.as_bytes();
    let mut i = 0;
    let mut skip_group = 0i32;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'{' => {
                if skip_group > 0 {
                    skip_group += 1;
                }
                i += 1;
            }
            b'}' => {
                if skip_group > 0 {
                    skip_group -= 1;
                }
                i += 1;
            }
            b'\\' => {
                i += 1;
                if i >= bytes.len() {
                    break;
                }
                let next = bytes[i];
                if matches!(next, b'\\' | b'{' | b'}') {
                    if skip_group == 0 {
                        out.push(next as char);
                    }
                    i += 1;
                } else if next == b'*' {
                    skip_group = 1;
                    i += 1;
                } else {
                    let start = i;
                    while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    let word = &bytes[start..i];
                    if (word == b"par" || word == b"line") && skip_group == 0 {
                        out.push('\n');
                    } else if matches!(word, b"fonttbl" | b"colortbl" | b"stylesheet" | b"info") {
                        skip_group = 1;
                    }
                    if i < bytes.len() && (bytes[i] == b'-' || bytes[i].is_ascii_digit()) {
                        i += 1;
                        while i < bytes.len() && bytes[i].is_ascii_digit() {
                            i += 1;
                        }
                    }
                    if i < bytes.len() && bytes[i] == b' ' {
                        i += 1;
                    }
                }
            }
            b'\r' | b'\n' => i += 1,
            _ => {
                if skip_group == 0 && (0x20..0x7F).contains(&b) {
                    out.push(b as char);
                }
                i += 1;
            }
        }
        if out.len() >= MAX_TEXT_CHARS {
            out.push_str("\n\n... [truncated]");
            break;
        }
    }
    out
}

fn extract_printable_strings(raw: &[u8], min_len: usize) -> String {
    let mut out = String::new();
    let mut cur = String::new();
    for &b in raw {
        if (0x20..0x7F).contains(&b) || b == b'\t' {
            cur.push(b as char);
        } else {
            if cur.len() >= min_len {
                out.push_str(&cur);
                out.push('\n');
                if out.len() >= MAX_TEXT_CHARS {
                    out.push_str("... [truncated]");
                    break;
                }
            }
            cur.clear();
        }
    }
    if cur.len() >= min_len && out.len() < MAX_TEXT_CHARS {
        out.push_str(&cur);
    }
    out
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn count_occurrences(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() || haystack.len() < needle.len() {
        return 0;
    }
    haystack.windows(needle.len()).filter(|w| *w == needle).count()
}
