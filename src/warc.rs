use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;

use flate2::read::MultiGzDecoder;
use image::ImageReader;
use sha2::{Digest, Sha256};
use url::Url;
use zip::ZipArchive;

use crate::types::{Category, ExtractConfig, ExtractEvent, ExtractStats, ItemMark, LootItem};

const RISKY_EXTS: &[&str] = &[
    // executables / libraries
    ".exe", ".dll", ".sys", ".drv", ".ocx", ".scr", ".com", ".pif", ".cpl", ".msi", ".msp", ".mst",
    ".appx", ".msix", ".application", ".gadget", ".apk", ".msc",
    // scripts
    ".bat", ".cmd", ".ps1", ".psm1", ".vbs", ".vbe", ".js", ".jse", ".wsf", ".wsh", ".hta", ".sh",
    ".py", ".pyc", ".jar", ".reg", ".inf",
    // shortcuts / autorun
    ".lnk", ".url", ".scf", ".chm",
    // macro-capable Office
    ".docm", ".xlsm", ".pptm", ".dotm", ".xlam",
    // active web content
    ".html", ".htm", ".xhtml", ".svg", ".swf", ".css",
    // disk images
    ".iso", ".img", ".vhd",
];

const RISKY_MAGIC: &[(&[u8], &str)] = &[
    (b"MZ", "windows-executable"),
    (b"\x7fELF", "elf-executable"),
    (b"\xca\xfe\xba\xbe", "java-class-or-macho"),
    (b"\xcf\xfa\xed\xfe", "macho"),
    (b"\xce\xfa\xed\xfe", "macho"),
    (b"\xfe\xed\xfa\xce", "macho"),
    (b"\xfe\xed\xfa\xcf", "macho"),
    (b"#!", "script"),
    (b"MSCF", "cab"),
    (b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1", "ole2-office-macro-capable"),
    (b"FWS", "flash"),
    (b"CWS", "flash"),
    (b"ZWS", "flash"),
    (b"L\x00\x00\x00\x01\x14\x02\x00", "lnk"),
];

const MAGIC_EXT: &[(&[u8], &str)] = &[
    (b"\x89PNG\r\n\x1a\n", ".png"),
    (b"\xff\xd8\xff", ".jpg"),
    (b"GIF87a", ".gif"),
    (b"GIF89a", ".gif"),
    (b"%PDF-", ".pdf"),
    (b"PK\x03\x04", ".zip"),
    (b"Rar!\x1a\x07", ".rar"),
    (b"7z\xbc\xaf\x27\x1c", ".7z"),
    (b"\x1f\x8b", ".gz"),
    (b"ID3", ".mp3"),
    (b"OggS", ".ogg"),
    (b"fLaC", ".flac"),
    (b"\x1a\x45\xdf\xa3", ".mkv"),
];

const ZIP_FAMILY: &[&str] = &[
    ".zip", ".docx", ".xlsx", ".pptx", ".odt", ".ods", ".epub", ".cbz", ".apk", ".jar",
];

const WINDOWS_RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

pub fn category_for(ext: &str) -> Category {
    match ext {
        ".png" | ".jpg" | ".jpeg" | ".gif" | ".bmp" | ".webp" | ".tif" | ".tiff" | ".ico"
        | ".psd" | ".heic" => Category::Images,
        ".mp4" | ".mkv" | ".avi" | ".mov" | ".wmv" | ".flv" | ".webm" | ".mpg" | ".mpeg"
        | ".m4v" | ".3gp" => Category::Video,
        ".mp3" | ".ogg" | ".flac" | ".wav" | ".m4a" | ".aac" | ".wma" | ".mid" | ".midi" => {
            Category::Audio
        }
        ".pdf" | ".doc" | ".docx" | ".xls" | ".xlsx" | ".ppt" | ".pptx" | ".txt" | ".rtf"
        | ".odt" | ".ods" | ".csv" | ".epub" => Category::Documents,
        ".zip" | ".rar" | ".7z" | ".gz" | ".tar" | ".bz2" | ".xz" => Category::Archives,
        _ => Category::Other,
    }
}

fn sniff_ext(head: &[u8]) -> Option<&'static str> {
    for (sig, ext) in MAGIC_EXT {
        if head.starts_with(sig) {
            return Some(*ext);
        }
    }
    if head.len() >= 12 && &head[0..4] == b"RIFF" {
        match &head[8..12] {
            b"WEBP" => return Some(".webp"),
            b"WAVE" => return Some(".wav"),
            b"AVI " => return Some(".avi"),
            _ => {}
        }
    }
    if head.len() >= 12 && &head[4..8] == b"ftyp" {
        return Some(".mp4");
    }
    None
}

fn sniff_risk(head: &[u8]) -> Vec<String> {
    let mut reasons = Vec::new();
    for (sig, label) in RISKY_MAGIC {
        if head.starts_with(sig) {
            reasons.push(format!("magic:{label}"));
            break;
        }
    }
    let slice = &head[..head.len().min(2048)];
    let lower: Vec<u8> = slice.iter().map(|b| b.to_ascii_lowercase()).collect();
    if contains_subslice(&lower, b"<html")
        || contains_subslice(&lower, b"<!doctype html")
        || contains_subslice(&lower, b"<script")
        || contains_subslice(&lower, b"<svg")
    {
        reasons.push("magic:html-svg-or-script".to_string());
    }
    reasons
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn plausible_ext(ext: &str) -> bool {
    ext.starts_with('.')
        && ext.len() <= 6
        && ext.len() >= 2
        && ext[1..].chars().all(|c| c.is_ascii_alphanumeric())
}

pub fn sanitize_component(raw: &str, maxlen: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(maxlen));
    for c in raw.chars() {
        if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (c as u32) < 32 {
            out.push('_');
        } else {
            out.push(c);
        }
    }
    let trimmed = out.trim_matches(|c| c == ' ' || c == '.');
    let mut s = if trimmed.is_empty() {
        "file".to_string()
    } else {
        trimmed.to_string()
    };
    let stem_upper = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    if WINDOWS_RESERVED.contains(&stem_upper.as_str()) {
        s.insert(0, '_');
    }
    s.chars().take(maxlen).collect()
}

fn ext_from_content_type(ct: &str) -> &'static str {
    let mime = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    match mime.as_str() {
        "image/jpeg" | "image/jpg" => ".jpg",
        "image/png" => ".png",
        "image/gif" => ".gif",
        "image/webp" => ".webp",
        "image/bmp" => ".bmp",
        "image/tiff" => ".tif",
        "image/x-icon" | "image/vnd.microsoft.icon" => ".ico",
        "image/svg+xml" => ".svg",
        "video/mp4" => ".mp4",
        "video/webm" => ".webm",
        "video/x-msvideo" => ".avi",
        "video/quicktime" => ".mov",
        "video/x-matroska" => ".mkv",
        "audio/mpeg" => ".mp3",
        "audio/ogg" => ".ogg",
        "audio/flac" => ".flac",
        "audio/wav" | "audio/x-wav" => ".wav",
        "application/pdf" => ".pdf",
        "application/zip" => ".zip",
        "application/x-rar-compressed" | "application/vnd.rar" => ".rar",
        "application/x-7z-compressed" => ".7z",
        "text/html" => ".html",
        "application/javascript" | "text/javascript" => ".js",
        "text/css" => ".css",
        "text/plain" => ".txt",
        _ => "",
    }
}

struct Classified {
    stem: String,
    ext: String,
    category: Category,
    flags: Vec<String>,
}

fn classify(head: &[u8], uri: &str, content_type: Option<&str>) -> Classified {
    let url_path = Url::parse(uri)
        .map(|u| u.path().to_string())
        .unwrap_or_else(|_| uri.to_string());
    let base = url_path.rsplit('/').next().unwrap_or("file");
    let url_ext = match base.rfind('.') {
        Some(idx) if idx > 0 => {
            let e = base[idx..].to_ascii_lowercase();
            if plausible_ext(&e) {
                e
            } else {
                String::new()
            }
        }
        _ => String::new(),
    };

    let ct_ext = content_type.map(ext_from_content_type).unwrap_or("");
    let sniffed = sniff_ext(head);
    let mut flags = sniff_risk(head);

    let ext = if sniffed == Some(".zip") && ZIP_FAMILY.contains(&url_ext.as_str()) {
        url_ext.clone()
    } else if let Some(s) = sniffed {
        s.to_string()
    } else if !url_ext.is_empty() {
        url_ext.clone()
    } else if !ct_ext.is_empty() {
        ct_ext.to_string()
    } else {
        ".bin".to_string()
    };

    for (label, e) in [
        ("final", ext.as_str()),
        ("url", url_ext.as_str()),
        ("content-type", ct_ext),
    ] {
        if !e.is_empty() && RISKY_EXTS.contains(&e) {
            flags.push(format!("ext:{label}:{e}"));
        }
    }

    let raw_stem = if !url_ext.is_empty() && base.to_ascii_lowercase().ends_with(&url_ext) {
        &base[..base.len() - url_ext.len()]
    } else {
        base
    };
    let stem = sanitize_component(if raw_stem.is_empty() { "file" } else { raw_stem }, 100);
    let category = category_for(&ext);

    Classified {
        stem,
        ext,
        category,
        flags,
    }
}

fn peek_zip(path: &Path) -> Option<String> {
    let f = File::open(path).ok()?;
    let archive = ZipArchive::new(f).ok()?;
    let count = archive.len();
    let mut exts: HashMap<String, usize> = HashMap::new();
    let mut risky_inside = Vec::new();
    for name in archive.file_names() {
        if name.ends_with('/') {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        if let Some(dot) = lower.rfind('.') {
            let ext = &lower[dot..];
            if ext.len() <= 6 {
                *exts.entry(ext.to_string()).or_insert(0) += 1;
                if RISKY_EXTS.contains(&ext) && risky_inside.len() < 3 {
                    risky_inside.push(ext.to_string());
                }
            }
        }
    }
    let mut top: Vec<(String, usize)> = exts.into_iter().collect();
    top.sort_by(|a, b| b.1.cmp(&a.1));
    let summary: Vec<String> = top.into_iter().take(4).map(|(e, n)| format!("{n}×{e}")).collect();
    let mut s = format!("{count} entries ({})", summary.join(", "));
    if !risky_inside.is_empty() {
        s.push_str(&format!("  [⚠ contains {}]", risky_inside.join(", ")));
    }
    Some(s)
}

pub fn thumb_key_for_item(item: &LootItem) -> String {
    if item.sha256.len() >= 12 {
        item.sha256[..12].to_string()
    } else {
        let mut h = Sha256::new();
        h.update(item.original_path.to_string_lossy().as_bytes());
        let d = hex::encode(h.finalize());
        d[..12].to_string()
    }
}

pub fn generate_ffmpeg_thumb(
    video_path: &Path,
    thumb_dir: &Path,
    digest_prefix: &str,
) -> Option<PathBuf> {
    fs::create_dir_all(thumb_dir).ok()?;
    let out = thumb_dir.join(format!("{digest_prefix}.jpg"));
    if out.exists() && out.metadata().map(|m| m.len() > 0).unwrap_or(false) {
        return Some(out);
    }

    for seek in ["00:00:01", "00:00:00"] {
        let _ = fs::remove_file(&out);
        let status = Command::new("ffmpeg")
            .args(["-y", "-loglevel", "error", "-ss", seek, "-i"])
            .arg(video_path)
            .args(["-frames:v", "1", "-vf", "scale=320:-1"])
            .arg(&out)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .ok();
        if matches!(status, Some(s) if s.success())
            && out.exists()
            && out.metadata().map(|m| m.len() > 0).unwrap_or(false)
        {
            return Some(out);
        }
    }
    let _ = fs::remove_file(&out);
    None
}

struct CountingReader<R> {
    inner: R,
    count: Arc<AtomicU64>,
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.count.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

fn read_line_crlf<R: BufRead>(reader: &mut R, buf: &mut Vec<u8>) -> io::Result<usize> {
    buf.clear();
    reader.read_until(b'\n', buf)
}

fn parse_http_headers(raw: &[u8]) -> Option<(usize, String, Option<String>, bool)> {
    // Locate header end (\r\n\r\n or \n\n)
    let (hdr_end, sep_len) = if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
        (pos, 4)
    } else if let Some(pos) = raw.windows(2).position(|w| w == b"\n\n") {
        (pos, 2)
    } else {
        return None;
    };

    let hdr_str = String::from_utf8_lossy(&raw[..hdr_end]);
    let mut lines = hdr_str.lines();
    let status_line = lines.next()?.trim();
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("")
        .to_string();

    let mut content_type = None;
    let mut chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let vl = v.trim();
            if kl == "content-type" {
                content_type = Some(vl.to_string());
            } else if kl == "transfer-encoding" && vl.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
        }
    }

    Some((hdr_end + sep_len, status_code, content_type, chunked))
}

fn decode_chunked_into<R: Read, W: Write>(mut reader: R, mut out: W) -> io::Result<u64> {
    let mut total = 0u64;
    let mut br = BufReader::new(&mut reader);
    let mut line = String::new();
    loop {
        line.clear();
        if br.read_line(&mut line)? == 0 {
            break;
        }
        let hex_part = line.split(';').next().unwrap_or("").trim();
        if hex_part.is_empty() {
            continue;
        }
        let size = match usize::from_str_radix(hex_part, 16) {
            Ok(s) => s,
            Err(_) => break,
        };
        if size == 0 {
            break;
        }
        let mut limited = (&mut br).take(size as u64);
        let copied = io::copy(&mut limited, &mut out)?;
        total += copied;
        if copied < size as u64 {
            break;
        }
        // consume trailing CRLF
        let mut crlf = [0u8; 2];
        let _ = br.read_exact(&mut crlf);
    }
    Ok(total)
}

pub fn extract_warc(
    warc_path: &Path,
    out_dir: &Path,
    config: &ExtractConfig,
    cancel: Arc<AtomicBool>,
    tx: Sender<ExtractEvent>,
) {
    if let Err(e) = fs::create_dir_all(out_dir) {
        let _ = tx.send(ExtractEvent::Error(format!("Cannot create output dir: {e}")));
        return;
    }

    let manifest_path = out_dir.join("manifest.csv");
    let mut seen: HashSet<String> = HashSet::new();

    // Load existing manifest hashes for cross-WARC dedupe & resume
    let manifest_exists = manifest_path.exists();
    if manifest_exists {
        if let Ok(mut rdr) = csv::Reader::from_path(&manifest_path) {
            for rec in rdr.records().flatten() {
                if let Some(hash) = rec.get(4) {
                    if !hash.is_empty() {
                        seen.insert(hash.to_string());
                    }
                }
            }
        }
    }

    let mf = match OpenOptions::new()
        .create(true)
        .append(true)
        .open(&manifest_path)
    {
        Ok(f) => f,
        Err(e) => {
            let _ = tx.send(ExtractEvent::Error(format!("Cannot open manifest.csv: {e}")));
            return;
        }
    };
    let mut csv_writer = csv::Writer::from_writer(BufWriter::new(mf));
    if !manifest_exists {
        let _ = csv_writer.write_record([
            "record",
            "url",
            "content_type",
            "size",
            "sha256",
            "saved_as",
            "flags",
        ]);
    }

    let fh = match File::open(warc_path) {
        Ok(f) => f,
        Err(e) => {
            let _ = tx.send(ExtractEvent::Error(format!("Cannot open WARC: {e}")));
            return;
        }
    };

    let total_bytes = fh.metadata().map(|m| m.len()).unwrap_or(0);
    let bytes_counter = Arc::new(AtomicU64::new(0));
    let counting_fh = CountingReader {
        inner: fh,
        count: bytes_counter.clone(),
    };

    let is_gz = warc_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("gz"))
        .unwrap_or(false);

    let reader: Box<dyn Read> = if is_gz {
        Box::new(MultiGzDecoder::new(BufReader::with_capacity(
            256 * 1024,
            counting_fh,
        )))
    } else {
        Box::new(BufReader::with_capacity(256 * 1024, counting_fh))
    };

    let mut br = BufReader::with_capacity(256 * 1024, reader);
    let mut stats = ExtractStats {
        total_bytes,
        ..Default::default()
    };
    println!(
        "[WARC] Opening {} ({:.2} MB) -> {}",
        warc_path.display(),
        total_bytes as f64 / (1024.0 * 1024.0),
        out_dir.display()
    );
    let mut line_buf = Vec::with_capacity(1024);
    let tmp_path = out_dir.join(".partial");
    let thumb_dir = out_dir.join("_thumbs");
    let max_bytes = config.max_bytes_mb * 1024 * 1024;
    let mut rec_idx: u64 = 0;
    let mut cat_counts: HashMap<Category, u64> = HashMap::new();
    let mut host_counts: HashMap<String, u64> = HashMap::new();

    loop {
        if cancel.load(Ordering::Relaxed) {
            break;
        }

        // Seek next WARC/1.x header
        let mut found_warc = false;
        loop {
            match read_line_crlf(&mut br, &mut line_buf) {
                Ok(0) => break,
                Ok(_) => {
                    if line_buf.starts_with(b"WARC/") {
                        found_warc = true;
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        if !found_warc {
            break;
        }

        let mut rec_type = String::new();
        let mut target_uri = String::new();
        let mut content_length: u64 = 0;

        loop {
            match read_line_crlf(&mut br, &mut line_buf) {
                Ok(0) => break,
                Ok(_) => {
                    let s = String::from_utf8_lossy(&line_buf);
                    let trimmed = s.trim();
                    if trimmed.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = trimmed.split_once(':') {
                        let kl = k.trim().to_ascii_lowercase();
                        let vl = v.trim();
                        match kl.as_str() {
                            "warc-type" => rec_type = vl.to_ascii_lowercase(),
                            "warc-target-uri" => target_uri = vl.to_string(),
                            "content-length" => {
                                content_length = vl.parse::<u64>().unwrap_or(0);
                            }
                            _ => {}
                        }
                    }
                }
                Err(_) => break,
            }
        }

        rec_idx += 1;
        if rec_type != "response" && rec_type != "resource" {
            let mut sink = io::sink();
            let _ = io::copy(&mut (&mut br).take(content_length), &mut sink);
            continue;
        }

        stats.records += 1;
        stats.bytes_read = bytes_counter.load(Ordering::Relaxed);
        if stats.records % 250 == 0 {
            let _ = tx.send(ExtractEvent::Progress(stats.clone()));
        }
        if stats.records % 500 == 0 {
            println!(
                "[WARC] {:.1}% | {} records | {} saved | {} dupes | {} skipped ({})",
                stats.progress_frac() * 100.0,
                stats.records,
                stats.saved,
                stats.dupes,
                stats.skipped,
                stats.breakdown()
            );
        }

        if target_uri.is_empty() || content_length == 0 {
            let mut sink = io::sink();
            let _ = io::copy(&mut (&mut br).take(content_length), &mut sink);
            continue;
        }

        let mut rec_stream = (&mut br).take(content_length);

        let mut content_type: Option<String> = None;
        let mut is_chunked = false;
        let mut body_prefix: Vec<u8> = Vec::new();

        if rec_type == "response" {
            // Read up to 16 KB to parse HTTP headers
            let mut hdr_buf = Vec::with_capacity(4096);
            let mut tmp = [0u8; 4096];
            let mut parsed = None;
            while hdr_buf.len() < 16384 {
                let n = match rec_stream.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(_) => break,
                };
                hdr_buf.extend_from_slice(&tmp[..n]);
                if let Some(p) = parse_http_headers(&hdr_buf) {
                    parsed = Some(p);
                    break;
                }
            }

            if let Some((body_start, status, ct, chunked)) = parsed {
                if status != "200" {
                    stats.skipped += 1;
                    stats.skipped_status += 1;
                    let _ = io::copy(&mut rec_stream, &mut io::sink());
                    continue;
                }
                content_type = ct;
                is_chunked = chunked;
                body_prefix.extend_from_slice(&hdr_buf[body_start..]);
            } else {
                stats.skipped += 1;
                stats.skipped_status += 1;
                let _ = io::copy(&mut rec_stream, &mut io::sink());
                continue;
            }
        }

        // Buffer up to 8 KB in RAM first and classify BEFORE creating .partial on disk!
        // This prevents Windows Defender from ever seeing risky HTML/JS/EXE payloads.
        let mut combined_reader = io::Cursor::new(body_prefix).chain(&mut rec_stream);
        let mut sha = Sha256::new();
        let mut head = Vec::with_capacity(8192);
        let mut size: u64 = 0;

        let mut early_skip_junk = false;
        let mut early_skip_size = false;
        let mut write_ok = true;

        if is_chunked {
            // Decode chunked into a small RAM buffer first if <= 16 MB, or stream to .partial after head
            // For chunked HTTP payloads, decode into RAM up to 8 KB first to pre-classify.
            let mut decoded_ram = Vec::new();
            let mut dec_ok = decode_chunked_into(&mut combined_reader, &mut decoded_ram).is_ok();
            if max_bytes > 0 && (decoded_ram.len() as u64) > max_bytes {
                dec_ok = false;
                early_skip_size = true;
            }
            if !dec_ok || decoded_ram.is_empty() || (decoded_ram.len() as u64) < config.min_bytes {
                early_skip_size = true;
                write_ok = false;
            } else {
                let take = decoded_ram.len().min(8192);
                head.extend_from_slice(&decoded_ram[..take]);
                let pre_meta = classify(&head, &target_uri, content_type.as_deref());
                let pre_risky = !pre_meta.flags.is_empty();
                if pre_risky && config.skip_web_junk && !config.quarantine_risky {
                    early_skip_junk = true;
                    write_ok = false;
                } else {
                    size = decoded_ram.len() as u64;
                    sha.update(&decoded_ram);
                    if let Ok(f) = File::create(&tmp_path) {
                        let mut bw = BufWriter::new(f);
                        if bw.write_all(&decoded_ram).is_err() || bw.flush().is_err() {
                            write_ok = false;
                        }
                    } else {
                        write_ok = false;
                    }
                }
            }
        } else {
            // Read first 8 KB in RAM
            let mut buf = vec![0u8; 64 * 1024];
            let mut eof_early = false;
            while head.len() < 8192 {
                let want = (8192 - head.len()).min(buf.len());
                match combined_reader.read(&mut buf[..want]) {
                    Ok(0) => {
                        eof_early = true;
                        break;
                    }
                    Ok(n) => {
                        head.extend_from_slice(&buf[..n]);
                        size += n as u64;
                    }
                    Err(_) => {
                        write_ok = false;
                        break;
                    }
                }
            }

            if !write_ok || head.is_empty() || (eof_early && size < config.min_bytes) {
                early_skip_size = true;
                write_ok = false;
            } else {
                let pre_meta = classify(&head, &target_uri, content_type.as_deref());
                let pre_risky = !pre_meta.flags.is_empty();
                if pre_risky && config.skip_web_junk && !config.quarantine_risky {
                    early_skip_junk = true;
                    write_ok = false;
                } else {
                    sha.update(&head);
                    if let Ok(f) = File::create(&tmp_path) {
                        let mut bw = BufWriter::new(f);
                        if bw.write_all(&head).is_err() {
                            write_ok = false;
                        }
                        if write_ok && !eof_early {
                            loop {
                                match combined_reader.read(&mut buf) {
                                    Ok(0) => break,
                                    Ok(n) => {
                                        size += n as u64;
                                        if max_bytes > 0 && size > max_bytes {
                                            early_skip_size = true;
                                            write_ok = false;
                                            break;
                                        }
                                        sha.update(&buf[..n]);
                                        if bw.write_all(&buf[..n]).is_err() {
                                            write_ok = false;
                                            break;
                                        }
                                    }
                                    Err(_) => {
                                        write_ok = false;
                                        break;
                                    }
                                }
                            }
                        }
                        if bw.flush().is_err() {
                            write_ok = false;
                        }
                    } else {
                        write_ok = false;
                    }
                }
            }
        }

        // Drain any remaining bytes of the WARC record
        let _ = io::copy(&mut rec_stream, &mut io::sink());

        if early_skip_junk {
            stats.skipped += 1;
            stats.skipped_junk += 1;
            continue;
        }
        if early_skip_size || !write_ok || size == 0 || size < config.min_bytes {
            stats.skipped += 1;
            stats.skipped_size += 1;
            continue;
        }

        let meta = classify(&head, &target_uri, content_type.as_deref());
        let risky = !meta.flags.is_empty();

        if risky && config.skip_web_junk && !config.quarantine_risky {
            stats.skipped += 1;
            stats.skipped_junk += 1;
            continue;
        }

        // Fast header-only dimension check for images to filter out tracking pixels / UI spacers
        let mut img_dims: Option<(u32, u32)> = None;
        if !risky && meta.category == Category::Images {
            if let Ok(f) = File::open(&tmp_path) {
                if let Ok(reader) = ImageReader::new(BufReader::new(f)).with_guessed_format() {
                    if let Ok((w, h)) = reader.into_dimensions() {
                        img_dims = Some((w, h));
                        if w < config.min_image_dim || h < config.min_image_dim {
                            stats.skipped += 1;
                            stats.skipped_dim += 1;
                            continue;
                        }
                        let ratio = (w as f32 / h.max(1) as f32).max(h as f32 / w.max(1) as f32);
                        if ratio > config.max_aspect_ratio {
                            stats.skipped += 1;
                            stats.skipped_dim += 1;
                            continue;
                        }
                    }
                }
            }
        }

        let digest = hex::encode(sha.finalize());
        if seen.contains(&digest) {
            stats.dupes += 1;
            continue;
        }

        let host = Url::parse(&target_uri)
            .ok()
            .and_then(|u| u.host_str().map(|s| s.to_string()))
            .map(|h| sanitize_component(&h, 60))
            .unwrap_or_else(|| "unknown".to_string());

        let (dest_dir, filename) = if risky {
            (
                out_dir.join("_quarantine").join(&host),
                format!("{}{}.risky", meta.stem, meta.ext),
            )
        } else {
            (
                out_dir.join(meta.category.as_str()).join(&host),
                format!("{}{}", meta.stem, meta.ext),
            )
        };

        if fs::create_dir_all(&dest_dir).is_err() {
            stats.errors += 1;
            continue;
        }

        let mut dest = dest_dir.join(&filename);
        if dest.exists() {
            let suffix = if risky { ".risky" } else { "" };
            dest = dest_dir.join(format!("{}_{}{}{}", meta.stem, &digest[..8], meta.ext, suffix));
        }

        if fs::rename(&tmp_path, &dest).is_err() {
            // Fallback copy+remove across volumes
            if fs::copy(&tmp_path, &dest).is_err() {
                stats.errors += 1;
                continue;
            }
            let _ = fs::remove_file(&tmp_path);
        }

        seen.insert(digest.clone());
        if risky {
            stats.quarantined += 1;
        } else {
            stats.saved += 1;
        }

        let rel = dest
            .strip_prefix(out_dir)
            .unwrap_or(&dest)
            .to_string_lossy()
            .to_string();
        let _ = csv_writer.write_record([
            &rec_idx.to_string(),
            &target_uri,
            content_type.as_deref().unwrap_or(""),
            &size.to_string(),
            &digest,
            &rel,
            &meta.flags.join(";"),
        ]);

        if !risky {
            *cat_counts.entry(meta.category).or_insert(0) += 1;
            *host_counts.entry(host.clone()).or_insert(0) += 1;
            let archive_peek = if meta.ext == ".zip" {
                peek_zip(&dest)
            } else {
                None
            };
            let thumb_path = if meta.category == Category::Video && config.ffmpeg_thumbs {
                generate_ffmpeg_thumb(&dest, &thumb_dir, &digest[..12])
            } else {
                None
            };

            let item = LootItem {
                name: dest
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| filename.clone()),
                path: dest.clone(),
                original_path: dest,
                kept_path: None,
                mark: ItemMark::None,
                url: target_uri,
                host,
                category: meta.category,
                size,
                width: img_dims.map(|d| d.0),
                height: img_dims.map(|d| d.1),
                sha256: digest,
                archive_peek,
                thumb_path,
                risky_flags: meta.flags,
                peculiarities: Vec::new(),
            };
            let _ = tx.send(ExtractEvent::Item(item));
        }
    }

    stats.bytes_read = bytes_counter.load(Ordering::Relaxed);
    let _ = csv_writer.flush();
    if tmp_path.exists() {
        let _ = fs::remove_file(&tmp_path);
    }
    println!(
        "[WARC] Finished ({:.1}% read): {} records | {} saved | {} quarantined | {} dupes | {} skipped ({}) | {} errors",
        stats.progress_frac() * 100.0,
        stats.records,
        stats.saved,
        stats.quarantined,
        stats.dupes,
        stats.skipped,
        stats.breakdown(),
        stats.errors
    );

    if config.trash_warc_with_receipt && !cancel.load(Ordering::Relaxed) {
        if let Some(msg) = write_receipt_and_trash_warc(
            warc_path,
            out_dir,
            &stats,
            &cat_counts,
            &host_counts,
        ) {
            println!("[WARC] {msg}");
            let _ = tx.send(ExtractEvent::Receipt(msg));
        }
    }

    let _ = tx.send(ExtractEvent::Finished(stats));
}

fn write_receipt_and_trash_warc(
    warc_path: &Path,
    out_dir: &Path,
    stats: &ExtractStats,
    cat_counts: &HashMap<Category, u64>,
    host_counts: &HashMap<String, u64>,
) -> Option<String> {
    let fname = warc_path.file_name()?.to_string_lossy().to_string();
    let stem = fname
        .strip_suffix(".warc.gz")
        .or_else(|| fname.strip_suffix(".warc"))
        .or_else(|| warc_path.file_stem().and_then(|s| s.to_str()))
        .unwrap_or("warc_receipt");
    let receipt_path = warc_path.parent()?.join(format!("{stem}.txt"));

    let mut top_hosts: Vec<(&String, &u64)> = host_counts.iter().collect();
    top_hosts.sort_by(|a, b| b.1.cmp(a.1));

    let mut body = String::new();
    body.push_str(&format!("WARC File: {fname}\n"));
    body.push_str(&format!(
        "Archive Size: {:.2} MB\n",
        stats.total_bytes as f64 / (1024.0 * 1024.0)
    ));
    body.push_str(&format!("Extracted To: {}\n", out_dir.display()));
    body.push_str(&format!(
        "Read: {:.1}% | Records: {} | Saved: {} | Dupes: {} | Skipped: {} ({}) | Errors: {}\n\n",
        stats.progress_frac() * 100.0,
        stats.records,
        stats.saved,
        stats.dupes,
        stats.skipped,
        stats.breakdown(),
        stats.errors
    ));
    body.push_str("Categories:\n");
    for cat in [
        Category::Images,
        Category::Video,
        Category::Audio,
        Category::Documents,
        Category::Archives,
        Category::Other,
    ] {
        let n = cat_counts.get(&cat).copied().unwrap_or(0);
        if n > 0 {
            body.push_str(&format!("  {}: {n}\n", cat.label()));
        }
    }
    if !top_hosts.is_empty() {
        body.push_str("\nTop Hosts:\n");
        for (h, n) in top_hosts.into_iter().take(12) {
            body.push_str(&format!("  {h}: {n}\n"));
        }
    }
    body.push_str("\nNotes:\n- \n");

    match fs::write(&receipt_path, body) {
        Ok(_) => match trash::delete(warc_path) {
            Ok(_) => Some(format!(
                "Trashed {fname} & saved receipt {}",
                receipt_path.file_name().unwrap_or_default().to_string_lossy()
            )),
            Err(e) => Some(format!(
                "Saved receipt {}, but failed to trash WARC: {e}",
                receipt_path.display()
            )),
        },
        Err(e) => Some(format!("Failed to write receipt {}: {e}", receipt_path.display())),
    }
}

pub fn scan_existing_folder(folder: &Path) -> Vec<LootItem> {
    let mut url_by_rel: HashMap<String, (String, String)> = HashMap::new();
    let manifest_path = folder.join("manifest.csv");
    if manifest_path.exists() {
        if let Ok(mut rdr) = csv::Reader::from_path(&manifest_path) {
            for rec in rdr.records().flatten() {
                let url = rec.get(1).unwrap_or("").to_string();
                let sha = rec.get(4).unwrap_or("").to_string();
                let saved_as = rec.get(5).unwrap_or("").replace('\\', "/");
                if !saved_as.is_empty() {
                    url_by_rel.insert(saved_as, (url, sha));
                }
            }
        }
    }

    let mut out = Vec::new();
    let mut stack = vec![folder.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if matches!(name, "_keepers" | "_quarantine" | "_thumbs") {
                    continue;
                }
                stack.push(p);
                continue;
            }
            let ext = p
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| format!(".{}", e.to_ascii_lowercase()))
                .unwrap_or_default();
            if ext.is_empty() || ext == ".csv" || ext == ".risky" || ext == ".partial" {
                continue;
            }
            let cat = category_for(&ext);
            if cat == Category::Other {
                continue;
            }
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            let rel = p
                .strip_prefix(folder)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            let (url, sha) = url_by_rel.remove(&rel).unwrap_or_default();
            let host = if !url.is_empty() {
                Url::parse(&url)
                    .ok()
                    .and_then(|u| u.host_str().map(|s| s.to_string()))
                    .unwrap_or_else(|| "local".to_string())
            } else {
                p.parent()
                    .and_then(|par| par.file_name())
                    .and_then(|n| n.to_str())
                    .unwrap_or("local")
                    .to_string()
            };
            let archive_peek = if ext == ".zip" { peek_zip(&p) } else { None };
            let mut item = LootItem {
                name: p
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default(),
                path: p.clone(),
                original_path: p,
                kept_path: None,
                mark: ItemMark::None,
                url,
                host,
                category: cat,
                size,
                width: None,
                height: None,
                sha256: sha,
                archive_peek,
                thumb_path: None,
                risky_flags: Vec::new(),
                peculiarities: Vec::new(),
            };
            if cat == Category::Video {
                let key = thumb_key_for_item(&item);
                let candidate = folder.join("_thumbs").join(format!("{key}.jpg"));
                if candidate.exists()
                    && candidate.metadata().map(|m| m.len() > 0).unwrap_or(false)
                {
                    item.thumb_path = Some(candidate);
                }
            }
            out.push(item);
        }
    }
    out
}
