use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use egui::{ColorImage, Context, TextureHandle, TextureOptions};
use image::codecs::gif::GifDecoder;
use image::imageops::FilterType;
use image::{AnimationDecoder, ImageReader, Limits};
use rand::Rng;
use rodio::{Decoder, OutputStream, OutputStreamHandle, Sink};

use crate::config::{SfxEvent, SoundBanks};
use crate::inspect::inspect_peculiarities;

const AUDIO_EXTS: &[&str] = &["wav", "ogg", "mp3", "flac"];

pub struct DecodedFrames {
    pub path: PathBuf,
    pub is_full: bool,
    pub frames: Vec<(ColorImage, Duration)>,
    pub orig_dims: Option<(u32, u32)>,
    pub peculiarities: Vec<String>,
}

pub enum CachedTex {
    Loading,
    Failed,
    Ready {
        textures: Vec<(TextureHandle, Duration)>,
        orig_dims: Option<(u32, u32)>,
    },
}

pub struct ImageCache {
    thumbs: HashMap<PathBuf, CachedTex>,
    full: HashMap<PathBuf, CachedTex>,
    in_flight: HashSet<(PathBuf, bool)>,
    tx: Sender<DecodedFrames>,
    rx: Receiver<DecodedFrames>,
}

impl ImageCache {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            thumbs: HashMap::new(),
            full: HashMap::new(),
            in_flight: HashSet::new(),
            tx,
            rx,
        }
    }

    pub fn clear(&mut self) {
        self.thumbs.clear();
        self.full.clear();
        self.in_flight.clear();
    }

    pub fn invalidate(&mut self, path: &Path) {
        self.thumbs.remove(path);
        self.full.remove(path);
    }

    pub fn poll(&mut self, ctx: &Context) -> Vec<(PathBuf, Vec<String>)> {
        let mut discovered_meta = Vec::new();
        while let Ok(res) = self.rx.try_recv() {
            self.in_flight.remove(&(res.path.clone(), res.is_full));
            let map = if res.is_full {
                &mut self.full
            } else {
                &mut self.thumbs
            };
            if res.frames.is_empty() {
                map.insert(res.path, CachedTex::Failed);
            } else {
                let mut textures = Vec::with_capacity(res.frames.len());
                for (idx, (img, delay)) in res.frames.into_iter().enumerate() {
                    let name = format!("img_{}_{}_{}", res.path.display(), res.is_full, idx);
                    let handle = ctx.load_texture(name, img, TextureOptions::LINEAR);
                    textures.push((handle, delay));
                }
                if !res.peculiarities.is_empty() {
                    discovered_meta.push((res.path.clone(), res.peculiarities.clone()));
                }
                map.insert(
                    res.path,
                    CachedTex::Ready {
                        textures,
                        orig_dims: res.orig_dims,
                    },
                );
            }
            if self.thumbs.len() > 220 {
                let drop_keys: Vec<PathBuf> = self.thumbs.keys().take(60).cloned().collect();
                for k in drop_keys {
                    self.thumbs.remove(&k);
                }
            }
            if self.full.len() > 16 {
                let drop_keys: Vec<PathBuf> = self.full.keys().take(8).cloned().collect();
                for k in drop_keys {
                    self.full.remove(&k);
                }
            }
        }
        discovered_meta
    }

    pub fn get_or_load(&mut self, path: &Path, full: bool) -> Option<&CachedTex> {
        let map = if full { &mut self.full } else { &mut self.thumbs };
        if !map.contains_key(path) {
            let key = (path.to_path_buf(), full);
            if !self.in_flight.contains(&key) {
                self.in_flight.insert(key);
                map.insert(path.to_path_buf(), CachedTex::Loading);
                let tx = self.tx.clone();
                let p = path.to_path_buf();
                rayon::spawn(move || {
                    let max_dim = if full { 2400 } else { 720 };
                    let decoded = decode_image_safe(&p, max_dim, full);
                    let peculiarities = inspect_peculiarities(&p);
                    let _ = tx.send(DecodedFrames {
                        path: p,
                        is_full: full,
                        frames: decoded.0,
                        orig_dims: decoded.1,
                        peculiarities,
                    });
                });
            }
        }
        map.get(path)
    }

    pub fn prefetch(&mut self, paths: &[PathBuf]) {
        for p in paths {
            let _ = self.get_or_load(p, false);
        }
    }
}

fn decode_image_safe(
    path: &Path,
    max_dim: u32,
    animate_gif: bool,
) -> (Vec<(ColorImage, Duration)>, Option<(u32, u32)>) {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "gif" && animate_gif {
        if let Ok(file) = File::open(path) {
            if let Ok(dec) = GifDecoder::new(BufReader::new(file)) {
                let mut out = Vec::new();
                let mut orig_dims = None;
                for frame_res in dec.into_frames().take(48) {
                    if let Ok(frame) = frame_res {
                        let (num, den) = frame.delay().numer_denom_ms();
                        let ms = if den == 0 { 100 } else { (num / den).max(20) };
                        let buf = frame.into_buffer();
                        if orig_dims.is_none() {
                            orig_dims = Some((buf.width(), buf.height()));
                        }
                        let dyn_img = image::DynamicImage::ImageRgba8(buf);
                        let resized = if dyn_img.width() > max_dim || dyn_img.height() > max_dim {
                            dyn_img.resize(max_dim, max_dim, FilterType::Triangle)
                        } else {
                            dyn_img
                        };
                        let rgba = resized.to_rgba8();
                        let size = [rgba.width() as usize, rgba.height() as usize];
                        out.push((
                            ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()),
                            Duration::from_millis(ms as u64),
                        ));
                    }
                }
                if !out.is_empty() {
                    return (out, orig_dims);
                }
            }
        }
    }

    let file = match File::open(path) {
        Ok(f) => f,
        Err(_) => return (Vec::new(), None),
    };
    let mut reader = match ImageReader::new(BufReader::new(file)).with_guessed_format() {
        Ok(r) => r,
        Err(_) => return (Vec::new(), None),
    };
    let mut limits = Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);

    let img = match reader.decode() {
        Ok(i) => i,
        Err(_) => return (Vec::new(), None),
    };
    let orig_dims = Some((img.width(), img.height()));
    let resized = if img.width() > max_dim || img.height() > max_dim {
        img.resize(max_dim, max_dim, FilterType::Triangle)
    } else {
        img
    };
    let rgba = resized.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    (
        vec![(
            ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()),
            Duration::from_millis(100),
        )],
        orig_dims,
    )
}

#[derive(Clone)]
pub struct SfxClip {
    pub name: String,
    pub path: PathBuf,
    bytes: Arc<Vec<u8>>,
}

pub struct AudioPlayer {
    _stream: Option<OutputStream>,
    handle: Option<OutputStreamHandle>,
    music_sink: Option<Sink>,
    pub current_path: Option<PathBuf>,
    sfx_sinks: Vec<Sink>,
    pub banks: HashMap<SfxEvent, Vec<SfxClip>>,
    last_idx: HashMap<SfxEvent, usize>,
}

impl AudioPlayer {
    pub fn new() -> Self {
        match OutputStream::try_default() {
            Ok((stream, handle)) => Self {
                _stream: Some(stream),
                handle: Some(handle),
                music_sink: None,
                current_path: None,
                sfx_sinks: Vec::new(),
                banks: HashMap::new(),
                last_idx: HashMap::new(),
            },
            Err(_) => Self {
                _stream: None,
                handle: None,
                music_sink: None,
                current_path: None,
                sfx_sinks: Vec::new(),
                banks: HashMap::new(),
                last_idx: HashMap::new(),
            },
        }
    }

    pub fn play(&mut self, path: &Path) -> Result<(), String> {
        self.stop();
        let handle = self
            .handle
            .as_ref()
            .ok_or_else(|| "No audio output device".to_string())?;
        let sink = Sink::try_new(handle).map_err(|e| e.to_string())?;
        let file = File::open(path).map_err(|e| e.to_string())?;
        let source = Decoder::new(BufReader::new(file)).map_err(|e| e.to_string())?;
        sink.append(source);
        self.music_sink = Some(sink);
        self.current_path = Some(path.to_path_buf());
        Ok(())
    }

    pub fn stop(&mut self) {
        if let Some(s) = self.music_sink.take() {
            s.stop();
        }
        self.current_path = None;
    }

    pub fn is_playing(&self, path: &Path) -> bool {
        if let (Some(cur), Some(s)) = (&self.current_path, &self.music_sink) {
            cur == path && !s.empty()
        } else {
            false
        }
    }

    pub fn total_sfx_count(&self) -> usize {
        self.banks.values().map(|v| v.len()).sum()
    }

    pub fn load_all_sfx(&mut self, sound_banks: &SoundBanks) -> Vec<String> {
        self.banks.clear();
        self.last_idx.clear();
        let mut errors = Vec::new();
        for &ev in SfxEvent::ALL {
            let paths = sound_banks.get(ev);
            let auto_conveyor = ev == SfxEvent::ConveyorStep && paths.is_empty();
            let clips = load_clips_from_paths(paths, auto_conveyor, &mut errors);
            if !clips.is_empty() {
                self.banks.insert(ev, clips);
            }
        }
        errors
    }

    pub fn play_event(&mut self, ev: SfxEvent, volume: f32) {
        let Some(clips) = self.banks.get(&ev) else {
            return;
        };
        if clips.is_empty() {
            return;
        }
        let len = clips.len();
        let idx = if len == 1 {
            0
        } else {
            let mut rng = rand::thread_rng();
            let mut pick = rng.gen_range(0..len);
            if self.last_idx.get(&ev).copied() == Some(pick) {
                pick = (pick + 1 + rng.gen_range(0..(len - 1))) % len;
            }
            pick
        };
        self.last_idx.insert(ev, idx);
        self.play_event_index(ev, idx, volume);
    }

    pub fn play_event_index(&mut self, ev: SfxEvent, idx: usize, volume: f32) {
        let Some(handle) = &self.handle else {
            return;
        };
        let Some(clip) = self.banks.get(&ev).and_then(|v| v.get(idx)) else {
            return;
        };
        self.sfx_sinks.retain(|s| !s.empty());
        if self.sfx_sinks.len() >= 16 {
            let oldest = self.sfx_sinks.remove(0);
            oldest.stop();
        }
        if let Ok(sink) = Sink::try_new(handle) {
            sink.set_volume(volume.clamp(0.0, 1.5));
            let bytes = clip.bytes.clone();
            if let Ok(source) = Decoder::new(Cursor::new(bytes.as_ref().clone())) {
                sink.append(source);
                self.sfx_sinks.push(sink);
            }
        }
    }
}

fn load_clips_from_paths(
    configured_paths: &[PathBuf],
    auto_conveyor: bool,
    errors: &mut Vec<String>,
) -> Vec<SfxClip> {
    let mut files: Vec<PathBuf> = Vec::new();
    if auto_conveyor {
        let mut search_dirs = Vec::new();
        if let Ok(cwd) = std::env::current_dir() {
            search_dirs.push(cwd);
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(parent) = exe.parent() {
                search_dirs.push(parent.to_path_buf());
            }
        }
        for dir in search_dirs {
            let mut found = Vec::new();
            if let Ok(entries) = fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_file() && is_audio_file(&p) {
                        let name_lower = p
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("")
                            .to_ascii_lowercase();
                        if name_lower.starts_with("conveyor") {
                            found.push(p);
                        }
                    }
                }
            }
            if !found.is_empty() {
                found.sort();
                files.extend(found);
                break;
            }
        }
    } else {
        for p in configured_paths {
            if p.is_dir() {
                if let Ok(entries) = fs::read_dir(p) {
                    let mut dir_files: Vec<PathBuf> = entries
                        .flatten()
                        .map(|e| e.path())
                        .filter(|f| f.is_file() && is_audio_file(f))
                        .collect();
                    dir_files.sort();
                    files.extend(dir_files);
                }
            } else if p.is_file() && is_audio_file(p) {
                files.push(p.clone());
            }
        }
    }

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for path in files {
        if !seen.insert(path.clone()) {
            continue;
        }
        match fs::read(&path) {
            Ok(raw) => {
                let bytes = Arc::new(raw);
                if let Err(e) = Decoder::new(Cursor::new(bytes.as_ref().clone())) {
                    errors.push(format!("{}: {e}", path.display()));
                    continue;
                }
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.display().to_string());
                out.push(SfxClip { name, path, bytes });
            }
            Err(e) => errors.push(format!("{}: {e}", path.display())),
        }
    }
    out
}

fn is_audio_file(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .map(|e| AUDIO_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

pub struct TrashWorker {
    tx: Sender<PathBuf>,
}

impl TrashWorker {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<PathBuf>();
        thread::spawn(move || {
            while let Ok(path) = rx.recv() {
                if path.exists() {
                    let _ = trash::delete(&path);
                }
            }
        });
        Self { tx }
    }

    pub fn enqueue(&self, path: PathBuf) {
        let _ = self.tx.send(path);
    }

    pub fn enqueue_batch(&self, paths: Vec<PathBuf>) {
        for p in paths {
            let _ = self.tx.send(p);
        }
    }
}

pub fn move_to_keepers(src: &Path, keep_dir: &Path) -> Result<PathBuf, String> {
    fs::create_dir_all(keep_dir).map_err(|e| e.to_string())?;
    let file_name = src
        .file_name()
        .ok_or_else(|| "Invalid filename".to_string())?;
    let mut dst = keep_dir.join(file_name);
    let stem = src
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let ext = src
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{e}"))
        .unwrap_or_default();
    let mut n = 1usize;
    while dst.exists() {
        dst = keep_dir.join(format!("{stem}_{n}{ext}"));
        n += 1;
    }
    if fs::rename(src, &dst).is_err() {
        fs::copy(src, &dst).map_err(|e| e.to_string())?;
        fs::remove_file(src).map_err(|e| e.to_string())?;
    }
    Ok(dst)
}

pub fn restore_from_keepers(kept_path: &Path, orig_path: &Path) -> Result<(), String> {
    if let Some(parent) = orig_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if fs::rename(kept_path, orig_path).is_err() {
        fs::copy(kept_path, orig_path).map_err(|e| e.to_string())?;
        fs::remove_file(kept_path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn send_to_trash(path: &Path) -> Result<(), String> {
    trash::delete(path).map_err(|e| e.to_string())
}
