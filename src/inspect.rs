use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Fast, bounded inspection of an image file for hidden metadata or peculiarities
/// (EXIF/XMP/IPTC, PNG tEXt/iTXt chunks, GIF comments, format mismatches, appended trailing data).
pub fn inspect_peculiarities(path: &Path) -> Vec<String> {
    let mut findings = Vec::new();
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(_) => return findings,
    };
    let file_len = match file.metadata() {
        Ok(m) => m.len(),
        Err(_) => return findings,
    };
    if file_len < 12 {
        return findings;
    }

    let mut head = [0u8; 32];
    if file.read_exact(&mut head).is_err() {
        return findings;
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();

    let actual_fmt = if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if head.starts_with(b"\xff\xd8\xff") {
        Some("jpg")
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some("gif")
    } else if &head[0..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    };

    if let Some(fmt) = actual_fmt {
        let ext_norm = if ext == "jpeg" { "jpg" } else { ext.as_str() };
        if !ext_norm.is_empty() && ext_norm != fmt {
            findings.push(format!(
                "⚠ Format mismatch: .{ext} is actually {}",
                fmt.to_ascii_uppercase()
            ));
        }
    }

    match actual_fmt {
        Some("png") => inspect_png(&mut file, file_len, &mut findings),
        Some("jpg") => inspect_jpeg(&mut file, file_len, &mut findings),
        Some("gif") => inspect_gif(&mut file, &mut findings),
        Some("webp") => inspect_webp(&mut file, file_len, &mut findings),
        _ => {}
    }

    findings
}

fn inspect_png(file: &mut File, file_len: u64, findings: &mut Vec<String>) {
    if file.seek(SeekFrom::Start(8)).is_err() {
        return;
    }
    let mut text_keys: Vec<String> = Vec::new();
    let mut has_exif = false;
    let mut iend_end: Option<u64> = None;

    for _ in 0..256 {
        let mut hdr = [0u8; 8];
        if file.read_exact(&mut hdr).is_err() {
            break;
        }
        let len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
        let ctype = &hdr[4..8];

        if ctype == b"tEXt" || ctype == b"iTXt" || ctype == b"zTXt" {
            let take = len.min(64) as usize;
            let mut buf = vec![0u8; take];
            if file.read_exact(&mut buf).is_ok() {
                let key_bytes = buf.split(|&b| b == 0).next().unwrap_or(&[]);
                let key = String::from_utf8_lossy(key_bytes).trim().to_string();
                if !key.is_empty() && !text_keys.contains(&key) && text_keys.len() < 5 {
                    text_keys.push(key);
                }
            }
            if file.seek(SeekFrom::Current((len as i64) - (take as i64) + 4)).is_err() {
                break;
            }
        } else if ctype == b"eXIf" {
            has_exif = true;
            if file.seek(SeekFrom::Current(len as i64 + 4)).is_err() {
                break;
            }
        } else if ctype == b"IEND" {
            if let Ok(pos) = file.stream_position() {
                iend_end = Some(pos + len + 4);
            }
            break;
        } else if file.seek(SeekFrom::Current(len as i64 + 4)).is_err() {
            break;
        }
    }

    if !text_keys.is_empty() {
        findings.push(format!("📝 PNG text: {}", text_keys.join(", ")));
    }
    if has_exif {
        findings.push("📷 PNG EXIF chunk".to_string());
    }
    if let Some(end) = iend_end {
        if file_len > end + 16 {
            let extra = file_len - end;
            let tag = classify_trailing(file, end);
            findings.push(format!("🔍 {tag} ({} after PNG IEND)", fmt_bytes(extra)));
        }
    }
}

fn inspect_jpeg(file: &mut File, file_len: u64, findings: &mut Vec<String>) {
    if file.seek(SeekFrom::Start(2)).is_err() {
        return;
    }
    let mut has_exif = false;
    let mut has_gps = false;
    let mut has_xmp = false;
    let mut has_iptc = false;
    let mut comment: Option<String> = None;

    for _ in 0..128 {
        let mut marker = [0u8; 2];
        if file.read_exact(&mut marker).is_err() {
            break;
        }
        if marker[0] != 0xFF {
            break;
        }
        // Skip padding 0xFF bytes
        let mut m = marker[1];
        while m == 0xFF {
            let mut b = [0u8; 1];
            if file.read_exact(&mut b).is_err() {
                break;
            }
            m = b[0];
        }
        // SOS (Start of Scan) or EOI: stop walking header markers
        if m == 0xDA || m == 0xD9 || m == 0x00 {
            break;
        }
        // Standalone markers without length
        if matches!(m, 0xD0..=0xD8 | 0x01) {
            continue;
        }

        let mut len_buf = [0u8; 2];
        if file.read_exact(&mut len_buf).is_err() {
            break;
        }
        let seg_len = u16::from_be_bytes(len_buf) as usize;
        if seg_len < 2 {
            break;
        }
        let payload_len = seg_len - 2;

        if matches!(m, 0xE1 | 0xED | 0xFE) {
            let read_len = payload_len.min(8192);
            let mut buf = vec![0u8; read_len];
            if file.read_exact(&mut buf).is_err() {
                break;
            }
            if m == 0xE1 {
                if buf.starts_with(b"Exif\0\0") {
                    has_exif = true;
                    // Look for GPS IFD tag (0x8825) inside the EXIF header
                    if buf.windows(2).any(|w| w == [0x88, 0x25] || w == [0x25, 0x88])
                        && (buf.windows(3).any(|w| w == b"GPS")
                            || buf.windows(2).any(|w| w == b"N\0" || w == b"S\0" || w == b"E\0" || w == b"W\0"))
                    {
                        has_gps = true;
                    }
                } else if buf.starts_with(b"http://ns.adobe.com/xap/") {
                    has_xmp = true;
                }
            } else if m == 0xED && buf.starts_with(b"Photoshop 3.0") {
                has_iptc = true;
            } else if m == 0xFE && comment.is_none() {
                let s: String = buf
                    .iter()
                    .take(48)
                    .filter(|&&b| b >= 0x20 && b < 0x7F)
                    .map(|&b| b as char)
                    .collect();
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    comment = Some(trimmed.to_string());
                }
            }
            if payload_len > read_len
                && file
                    .seek(SeekFrom::Current((payload_len - read_len) as i64))
                    .is_err()
            {
                break;
            }
        } else if file.seek(SeekFrom::Current(payload_len as i64)).is_err() {
            break;
        }
    }

    if has_gps {
        findings.push("📍 EXIF + GPS metadata".to_string());
    } else if has_exif {
        findings.push("📷 EXIF metadata".to_string());
    }
    if has_xmp {
        findings.push("🏷 Adobe XMP metadata".to_string());
    }
    if has_iptc {
        findings.push("🎨 Photoshop IPTC".to_string());
    }
    if let Some(c) = comment {
        findings.push(format!("💬 Comment: \"{c}\""));
    }

    // Check for trailing data after the last FF D9 in the tail of the file
    let tail_scan = file_len.min(65_536);
    if file.seek(SeekFrom::Start(file_len - tail_scan)).is_ok() {
        let mut tail = vec![0u8; tail_scan as usize];
        if file.read_exact(&mut tail).is_ok() {
            if let Some(rel_eoi) = tail.windows(2).rposition(|w| w == [0xFF, 0xD9]) {
                let eoi_end = (file_len - tail_scan) + rel_eoi as u64 + 2;
                if file_len > eoi_end + 64 {
                    let extra = file_len - eoi_end;
                    let tag = classify_trailing(file, eoi_end);
                    findings.push(format!("🔍 {tag} ({} after JPEG EOI)", fmt_bytes(extra)));
                }
            }
        }
    }
}

fn inspect_gif(file: &mut File, findings: &mut Vec<String>) {
    if file.seek(SeekFrom::Start(6)).is_err() {
        return;
    }
    let mut buf = vec![0u8; 65_536];
    let n = match file.read(&mut buf) {
        Ok(n) => n,
        Err(_) => return,
    };
    let slice = &buf[..n];
    if slice.windows(2).any(|w| w == [0x21, 0xFE]) {
        findings.push("💬 GIF Comment extension".to_string());
    }
    let frame_markers = slice.iter().filter(|&&b| b == 0x2C).count();
    if frame_markers > 1 {
        findings.push("🎞 Animated GIF".to_string());
    }
}

fn inspect_webp(file: &mut File, file_len: u64, findings: &mut Vec<String>) {
    if file.seek(SeekFrom::Start(12)).is_err() {
        return;
    }
    let mut has_exif = false;
    let mut has_xmp = false;
    let mut has_anim = false;

    for _ in 0..64 {
        let mut hdr = [0u8; 8];
        if file.read_exact(&mut hdr).is_err() {
            break;
        }
        let fourcc = &hdr[0..4];
        let size = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as u64;
        if fourcc == b"EXIF" {
            has_exif = true;
        } else if fourcc == b"XMP " {
            has_xmp = true;
        } else if fourcc == b"ANIM" {
            has_anim = true;
        }
        let padded = size + (size & 1);
        let pos = file.stream_position().unwrap_or(file_len);
        if pos + padded > file_len {
            break;
        }
        if file.seek(SeekFrom::Current(padded as i64)).is_err() {
            break;
        }
    }

    if has_exif {
        findings.push("📷 WebP EXIF".to_string());
    }
    if has_xmp {
        findings.push("🏷 WebP XMP".to_string());
    }
    if has_anim {
        findings.push("🎞 Animated WebP".to_string());
    }
}

fn classify_trailing(file: &mut File, offset: u64) -> &'static str {
    let mut head = [0u8; 16];
    if file.seek(SeekFrom::Start(offset)).is_ok() && file.read(&mut head).unwrap_or(0) >= 4 {
        if head.starts_with(b"PK\x03\x04") {
            return "⚠ Appended ZIP archive";
        }
        if head.starts_with(b"Rar!") {
            return "⚠ Appended RAR archive";
        }
        if head.starts_with(b"7z\xbc\xaf") {
            return "⚠ Appended 7z archive";
        }
        let lower: Vec<u8> = head.iter().map(|b| b.to_ascii_lowercase()).collect();
        if lower.windows(5).any(|w| w == b"<html") || lower.windows(7).any(|w| w == b"<script") {
            return "⚠ Appended HTML/script";
        }
    }
    "Trailing data"
}

fn fmt_bytes(b: u64) -> String {
    if b >= 1024 * 1024 {
        format!("{:.1} MB", b as f64 / (1024.0 * 1024.0))
    } else if b >= 1024 {
        format!("{:.1} KB", b as f64 / 1024.0)
    } else {
        format!("{b} B")
    }
}
