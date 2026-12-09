use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::Instant;

use eframe::egui::{self, Color32, CornerRadius, Key, Pos2, Rect, Sense, Stroke, Vec2};

use crate::media::{
    move_to_keepers, restore_from_keepers, send_to_trash, AudioPlayer, CachedTex, ImageCache,
};
use crate::types::{Category, ExtractConfig, ExtractEvent, ExtractStats, LootItem};
use crate::warc::{extract_warc, scan_existing_folder};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LayoutMode {
    Belt,
    Grid3,
    Grid5,
}

impl LayoutMode {
    fn label(self) -> &'static str {
        match self {
            LayoutMode::Belt => "Belt (5)",
            LayoutMode::Grid3 => "Grid 3x3",
            LayoutMode::Grid5 => "Grid 5x5",
        }
    }

    fn slot_count(self) -> usize {
        match self {
            LayoutMode::Belt => 5,
            LayoutMode::Grid3 => 9,
            LayoutMode::Grid5 => 25,
        }
    }

    fn cols(self) -> Option<usize> {
        match self {
            LayoutMode::Belt => None,
            LayoutMode::Grid3 => Some(3),
            LayoutMode::Grid5 => Some(5),
        }
    }

    fn next(self) -> Self {
        match self {
            LayoutMode::Belt => LayoutMode::Grid3,
            LayoutMode::Grid3 => LayoutMode::Grid5,
            LayoutMode::Grid5 => LayoutMode::Belt,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortMode {
    Size,
    Name,
    Host,
}

impl SortMode {
    fn label(self) -> &'static str {
        match self {
            SortMode::Size => "size",
            SortMode::Name => "name",
            SortMode::Host => "host",
        }
    }

    fn next(self) -> Self {
        match self {
            SortMode::Size => SortMode::Name,
            SortMode::Name => SortMode::Host,
            SortMode::Host => SortMode::Size,
        }
    }
}

pub struct StorageWarsApp {
    work_dir: Option<PathBuf>,
    config: ExtractConfig,
    show_settings: bool,
    safe_mode: bool,

    // Extraction state
    extracting: bool,
    extract_rx: Option<Receiver<ExtractEvent>>,
    extract_cancel: Option<Arc<AtomicBool>>,
    extract_stats: ExtractStats,
    status_msg: String,

    // Active tab
    active_tab: Category,

    // Image triage state
    belt: VecDeque<LootItem>,
    remaining: VecDeque<LootItem>,
    undo_stack: VecDeque<Vec<LootItem>>,
    trashed_count: usize,
    kept_count: usize,
    layout: LayoutMode,
    sort_mode: SortMode,
    sort_desc: bool,
    paused: bool,
    interval_secs: f32,
    elapsed_secs: f32,
    last_tick: Instant,
    hovered_item: Option<LootItem>,
    lightbox: Option<LootItem>,

    // Other category items
    videos: Vec<LootItem>,
    audios: Vec<LootItem>,
    docs: Vec<LootItem>,
    archives: Vec<LootItem>,

    // Media helpers
    images: ImageCache,
    audio_player: AudioPlayer,
}

impl StorageWarsApp {
    pub fn new(initial_path: Option<PathBuf>) -> Self {
        let mut app = Self {
            work_dir: None,
            config: ExtractConfig::default(),
            show_settings: false,
            safe_mode: false,
            extracting: false,
            extract_rx: None,
            extract_cancel: None,
            extract_stats: ExtractStats::default(),
            status_msg: "Drop a .warc / .warc.gz or folder here to start Storage Wars!".to_string(),
            active_tab: Category::Images,
            belt: VecDeque::new(),
            remaining: VecDeque::new(),
            undo_stack: VecDeque::new(),
            trashed_count: 0,
            kept_count: 0,
            layout: LayoutMode::Belt,
            sort_mode: SortMode::Size,
            sort_desc: true,
            paused: true,
            interval_secs: 2.0,
            elapsed_secs: 0.0,
            last_tick: Instant::now(),
            hovered_item: None,
            lightbox: None,
            videos: Vec::new(),
            audios: Vec::new(),
            docs: Vec::new(),
            archives: Vec::new(),
            images: ImageCache::new(),
            audio_player: AudioPlayer::new(),
        };

        if let Some(p) = initial_path {
            app.open_path(p);
        }
        app
    }

    fn flush_undo_buffer(&mut self) {
        while let Some(batch) = self.undo_stack.pop_front() {
            if !self.safe_mode {
                for item in batch {
                    if !item.is_kept() {
                        let _ = send_to_trash(item.active_path());
                    }
                }
            }
        }
    }

    fn reset_session(&mut self) {
        self.flush_undo_buffer();
        if let Some(cancel) = self.extract_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.extract_rx = None;
        self.extracting = false;
        self.extract_stats = ExtractStats::default();
        self.belt.clear();
        self.remaining.clear();
        self.videos.clear();
        self.audios.clear();
        self.docs.clear();
        self.archives.clear();
        self.trashed_count = 0;
        self.kept_count = 0;
        self.paused = true;
        self.lightbox = None;
        self.images.clear();
        self.audio_player.stop();
    }

    pub fn open_path(&mut self, path: PathBuf) {
        if path.is_dir() {
            self.reset_session();
            self.work_dir = Some(path.clone());
            let items = scan_existing_folder(&path);
            let total = items.len();
            for item in items {
                self.push_item(item);
            }
            self.apply_sort();
            self.fill_belt();
            self.status_msg = format!("Loaded {total} goodies from {}", path.display());
        } else if path.is_file() {
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("warc_loot")
                .trim_end_matches(".warc")
                .to_string();
            let out_dir = path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(format!("{name}_loot"));
            self.start_warc_extraction(path, out_dir);
        }
    }

    fn start_warc_extraction(&mut self, warc_path: PathBuf, out_dir: PathBuf) {
        self.reset_session();
        self.work_dir = Some(out_dir.clone());
        self.extracting = true;
        self.status_msg = format!(
            "Extracting {} -> {} ...",
            warc_path.display(),
            out_dir.display()
        );

        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        self.extract_rx = Some(rx);
        self.extract_cancel = Some(cancel.clone());
        let cfg = self.config.clone();

        thread::spawn(move || {
            extract_warc(&warc_path, &out_dir, &cfg, cancel, tx);
        });
    }

    fn push_item(&mut self, item: LootItem) {
        match item.category {
            Category::Images => {
                if self.belt.len() < self.layout.slot_count() {
                    self.belt.push_back(item);
                } else {
                    self.remaining.push_back(item);
                }
            }
            Category::Video => self.videos.push(item),
            Category::Audio => self.audios.push(item),
            Category::Documents => self.docs.push(item),
            Category::Archives => self.archives.push(item),
            Category::Other => {}
        }
    }

    fn fill_belt(&mut self) {
        let target = self.layout.slot_count();
        while self.belt.len() > target {
            if let Some(p) = self.belt.pop_back() {
                self.remaining.push_front(p);
            }
        }
        while self.belt.len() < target {
            if let Some(next) = self.remaining.pop_front() {
                self.belt.push_back(next);
            } else {
                break;
            }
        }
    }

    fn apply_sort(&mut self) {
        let mut all: Vec<LootItem> = self.belt.drain(..).chain(self.remaining.drain(..)).collect();
        let mode = self.sort_mode;
        let desc = self.sort_desc;
        all.sort_by(|a, b| {
            let ord = match mode {
                SortMode::Size => a.size.cmp(&b.size),
                SortMode::Name => a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()),
                SortMode::Host => a.host.to_ascii_lowercase().cmp(&b.host.to_ascii_lowercase()),
            };
            if desc {
                ord.reverse()
            } else {
                ord
            }
        });
        self.remaining = all.into();
        self.fill_belt();
    }

    fn push_trash_batch(&mut self, batch: Vec<LootItem>) {
        if batch.is_empty() {
            return;
        }
        self.trashed_count += batch.iter().filter(|i| !i.is_kept()).count();
        self.undo_stack.push_back(batch);
        while self.undo_stack.len() > 32 {
            if let Some(old_batch) = self.undo_stack.pop_front() {
                if !self.safe_mode {
                    for item in old_batch {
                        if !item.is_kept() {
                            let _ = send_to_trash(item.active_path());
                        }
                    }
                }
            }
        }
    }

    fn advance_one(&mut self) {
        if let Some(out) = self.belt.pop_front() {
            if !out.is_kept() {
                self.push_trash_batch(vec![out]);
            }
            self.fill_belt();
            self.elapsed_secs = 0.0;
        }
    }

    fn nuke_grid_page(&mut self) {
        let count = self.layout.slot_count().min(self.belt.len());
        if count == 0 {
            return;
        }
        let mut batch = Vec::new();
        for _ in 0..count {
            if let Some(item) = self.belt.pop_front() {
                if !item.is_kept() {
                    batch.push(item);
                }
            }
        }
        self.push_trash_batch(batch);
        self.fill_belt();
        self.elapsed_secs = 0.0;
    }

    fn undo_last(&mut self) {
        if let Some(batch) = self.undo_stack.pop_back() {
            let count = batch.len();
            self.trashed_count = self.trashed_count.saturating_sub(count);
            for item in batch.into_iter().rev() {
                self.belt.push_front(item);
            }
            self.fill_belt();
            self.paused = true;
        }
    }

    fn toggle_keep(&mut self, target_orig: &Path) {
        let Some(keep_dir) = self.work_dir.as_ref().map(|d| d.join("_keepers")) else {
            return;
        };
        let all_lists = [
            &mut self.belt as *mut VecDeque<LootItem>,
            &mut self.remaining as *mut VecDeque<LootItem>,
        ];
        for list_ptr in all_lists {
            let list = unsafe { &mut *list_ptr };
            for item in list.iter_mut() {
                if item.original_path == target_orig {
                    Self::flip_item_keep(item, &keep_dir, &mut self.kept_count, &mut self.status_msg);
                    if let Some(lb) = &mut self.lightbox {
                        if lb.original_path == target_orig {
                            *lb = item.clone();
                        }
                    }
                    return;
                }
            }
        }
        for vec in [
            &mut self.videos,
            &mut self.audios,
            &mut self.docs,
            &mut self.archives,
        ] {
            for item in vec.iter_mut() {
                if item.original_path == target_orig {
                    Self::flip_item_keep(item, &keep_dir, &mut self.kept_count, &mut self.status_msg);
                    return;
                }
            }
        }
    }

    fn flip_item_keep(
        item: &mut LootItem,
        keep_dir: &Path,
        kept_count: &mut usize,
        status_msg: &mut String,
    ) {
        if let Some(kept_p) = item.kept_path.take() {
            match restore_from_keepers(&kept_p, &item.original_path) {
                Ok(_) => {
                    *kept_count = kept_count.saturating_sub(1);
                    *status_msg = format!("Restored {}", item.name);
                }
                Err(e) => {
                    item.kept_path = Some(kept_p);
                    *status_msg = format!("Restore failed: {e}");
                }
            }
        } else {
            match move_to_keepers(&item.original_path, keep_dir) {
                Ok(dst) => {
                    item.kept_path = Some(dst);
                    *kept_count += 1;
                    *status_msg = format!("Kept {} -> _keepers/", item.name);
                }
                Err(e) => {
                    *status_msg = format!("Keep failed: {e}");
                }
            }
        }
    }

    fn poll_extractor(&mut self) {
        let mut finished = false;
        if let Some(rx) = &self.extract_rx {
            let mut items = Vec::new();
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    ExtractEvent::Item(item) => items.push(item),
                    ExtractEvent::Progress(st) => self.extract_stats = st,
                    ExtractEvent::Finished(st) => {
                        self.extract_stats = st;
                        finished = true;
                    }
                    ExtractEvent::Error(err) => {
                        self.status_msg = format!("Error: {err}");
                        finished = true;
                    }
                }
            }
            for item in items {
                self.push_item(item);
            }
        }
        if finished {
            self.extracting = false;
            self.extract_rx = None;
            self.status_msg = format!(
                "Done: {} saved, {} dupes, {} skipped ({} records)",
                self.extract_stats.saved,
                self.extract_stats.dupes,
                self.extract_stats.skipped,
                self.extract_stats.records
            );
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        if ctx.wants_keyboard_input() {
            return;
        }
        if self.lightbox.is_some() {
            if ctx.input(|i| i.key_pressed(Key::Escape) || i.key_pressed(Key::F)) {
                self.lightbox = None;
            } else if ctx.input(|i| i.key_pressed(Key::K)) {
                if let Some(lb) = self.lightbox.clone() {
                    self.toggle_keep(&lb.original_path);
                }
            }
            return;
        }

        if self.active_tab != Category::Images {
            return;
        }

        ctx.input(|i| {
            if i.key_pressed(Key::Space) {
                self.paused = !self.paused;
            }
            if i.key_pressed(Key::ArrowRight) || i.key_pressed(Key::N) {
                self.advance_one();
            }
            if i.key_pressed(Key::Enter) && self.layout != LayoutMode::Belt {
                self.nuke_grid_page();
            }
            if i.key_pressed(Key::ArrowLeft) || i.key_pressed(Key::Z) {
                self.undo_last();
            }
            if i.key_pressed(Key::ArrowUp) {
                self.interval_secs = (self.interval_secs - 0.5).max(0.5);
            }
            if i.key_pressed(Key::ArrowDown) {
                self.interval_secs = (self.interval_secs + 0.5).min(15.0);
            }
            if i.key_pressed(Key::G) {
                self.layout = self.layout.next();
                self.fill_belt();
            }
            if i.key_pressed(Key::Num1) {
                self.layout = LayoutMode::Belt;
                self.fill_belt();
            }
            if i.key_pressed(Key::Num2) {
                self.layout = LayoutMode::Grid3;
                self.fill_belt();
            }
            if i.key_pressed(Key::Num3) {
                self.layout = LayoutMode::Grid5;
                self.fill_belt();
            }
            if i.key_pressed(Key::S) {
                self.sort_mode = self.sort_mode.next();
                self.sort_desc = self.sort_mode == SortMode::Size;
                self.apply_sort();
            }
            if i.key_pressed(Key::R) {
                self.sort_desc = !self.sort_desc;
                self.apply_sort();
            }
            if i.key_pressed(Key::F) {
                if let Some(h) = self.hovered_item.clone() {
                    self.lightbox = Some(h);
                } else if self.layout == LayoutMode::Belt {
                    if let Some(c) = self.belt.get(2).cloned() {
                        self.lightbox = Some(c);
                    }
                }
            }
        });
    }

    fn draw_top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("📦 Open WARC").clicked() {
                    if let Some(file) = rfd::FileDialog::new()
                        .add_filter("WARC archives", &["warc", "gz"])
                        .pick_file()
                    {
                        self.open_path(file);
                    }
                }
                if ui.button("📂 Open Folder").clicked() {
                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                        self.open_path(dir);
                    }
                }
                if let Some(wd) = &self.work_dir {
                    if ui.button("📁 Open Loot Dir").clicked() {
                        let _ = open_in_explorer(wd);
                    }
                }

                ui.separator();

                let img_count = self.belt.len() + self.remaining.len();
                let tabs = [
                    (Category::Images, format!("🖼 Images ({img_count})")),
                    (Category::Video, format!("🎬 Video ({})", self.videos.len())),
                    (Category::Audio, format!("🎵 Audio ({})", self.audios.len())),
                    (Category::Documents, format!("📄 Docs ({})", self.docs.len())),
                    (Category::Archives, format!("🗜 Archives ({})", self.archives.len())),
                ];
                for (cat, label) in tabs {
                    if ui.selectable_label(self.active_tab == cat, label).clicked() {
                        self.active_tab = cat;
                    }
                }

                ui.separator();
                ui.checkbox(&mut self.safe_mode, "Safe Mode (no trash)");
                if ui.button("⚙ Filter").clicked() {
                    self.show_settings = !self.show_settings;
                }
            });

            if self.extracting {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!(
                        "Extracting... {} records | {} saved | {} dupes | {} skipped",
                        self.extract_stats.records,
                        self.extract_stats.saved,
                        self.extract_stats.dupes,
                        self.extract_stats.skipped
                    ));
                    if ui.button("⏹ Stop").clicked() {
                        if let Some(c) = &self.extract_cancel {
                            c.store(true, Ordering::Relaxed);
                        }
                    }
                });
            }
        });
    }

    fn draw_settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        let mut open = self.show_settings;
        egui::Window::new("Extractor Filters (applies to next WARC)")
            .open(&mut open)
            .resizable(false)
            .show(ctx, |ui| {
                ui.add(
                    egui::Slider::new(&mut self.config.min_image_dim, 0..=512)
                        .text("Min image width/height (px)"),
                );
                let mut min_kb = self.config.min_bytes / 1024;
                if ui
                    .add(egui::Slider::new(&mut min_kb, 0..=200).text("Min file size (KB)"))
                    .changed()
                {
                    self.config.min_bytes = min_kb * 1024;
                }
                ui.add(
                    egui::Slider::new(&mut self.config.max_aspect_ratio, 2.0..=20.0)
                        .text("Max banner aspect ratio"),
                );
                ui.checkbox(
                    &mut self.config.skip_web_junk,
                    "Skip HTML/JS/CSS/Risky files (don't write to disk)",
                );
                ui.checkbox(
                    &mut self.config.quarantine_risky,
                    "Save risky files to _quarantine/*.risky instead of skipping",
                );
                ui.checkbox(
                    &mut self.config.ffmpeg_thumbs,
                    "Generate video thumbnails via FFmpeg",
                );
            });
        self.show_settings = open;
    }

    fn draw_images_tab(&mut self, ui: &mut egui::Ui) {
        // Controls HUD
        ui.horizontal_wrapped(|ui| {
            let state_label = if self.paused { "⏸ PAUSED" } else { "▶ AUTO" };
            if ui.button(state_label).clicked() {
                self.paused = !self.paused;
            }
            if ui.button("⏭ Step (Right)").clicked() {
                self.advance_one();
            }
            if self.layout != LayoutMode::Belt && ui.button("💥 Nuke Page (Enter)").clicked() {
                self.nuke_grid_page();
            }
            if ui
                .add_enabled(!self.undo_stack.is_empty(), egui::Button::new("↩ Undo (Z)"))
                .clicked()
            {
                self.undo_last();
            }

            ui.separator();
            for mode in [LayoutMode::Belt, LayoutMode::Grid3, LayoutMode::Grid5] {
                if ui.selectable_label(self.layout == mode, mode.label()).clicked() {
                    self.layout = mode;
                    self.fill_belt();
                }
            }

            ui.separator();
            ui.label(format!("{:.1}s/img", self.interval_secs));
            if ui.button(format!("Sort: {} {}", self.sort_mode.label(), if self.sort_desc { "↓" } else { "↑" })).clicked() {
                self.sort_mode = self.sort_mode.next();
                self.sort_desc = self.sort_mode == SortMode::Size;
                self.apply_sort();
            }

            ui.separator();
            ui.label(format!(
                "Kept: {}  |  Trashed: {}  |  Queue: {}  |  Undo buf: {}",
                self.kept_count,
                self.trashed_count,
                self.belt.len() + self.remaining.len(),
                self.undo_stack.len()
            ));
        });
        ui.separator();

        if self.belt.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.heading(if self.extracting {
                    "Scanning WARC for images..."
                } else {
                    "No images in queue. Drop a .warc.gz or folder onto the window!"
                });
            });
            return;
        }

        // Prefetch visible + upcoming
        let prefetch_paths: Vec<PathBuf> = self
            .belt
            .iter()
            .chain(self.remaining.iter().take(10))
            .map(|i| i.active_path().clone())
            .collect();
        self.images.prefetch(&prefetch_paths);

        self.hovered_item = None;
        let avail = ui.available_rect_before_wrap();
        let mut clicked_keep: Option<PathBuf> = None;
        let mut clicked_lightbox: Option<LootItem> = None;

        if let Some(cols) = self.layout.cols() {
            let gap = 8.0;
            let cw = ((avail.width() - gap * (cols as f32 - 1.0)) / cols as f32).max(40.0);
            let ch = ((avail.height() - gap * (cols as f32 - 1.0)) / cols as f32).max(40.0);
            let count = self.belt.len().min(cols * cols);

            for idx in 0..count {
                let row = idx / cols;
                let col = idx % cols;
                let x = avail.left() + col as f32 * (cw + gap);
                let y = avail.top() + row as f32 * (ch + gap);
                let cell_rect = Rect::from_min_size(Pos2::new(x, y), Vec2::new(cw, ch));
                let item = self.belt[idx].clone();
                let is_doomed = idx == 0 && !self.safe_mode;
                self.draw_image_slot(
                    ui,
                    cell_rect,
                    &item,
                    is_doomed,
                    &mut clicked_keep,
                    &mut clicked_lightbox,
                );
            }
        } else {
            // 5-slot Conveyor Belt
            let weights = [0.10_f32, 0.17, 0.42, 0.17, 0.10];
            let heights = [0.34_f32, 0.56, 0.90, 0.56, 0.34];
            let gap = 10.0;
            let usable_w = (avail.width() - gap * 4.0).max(200.0);
            let mut x = avail.left();
            let cy = avail.center().y;

            for i in 0..5 {
                let w = usable_w * weights[i];
                let h = avail.height() * heights[i];
                let slot_rect = Rect::from_center_size(Pos2::new(x + w / 2.0, cy), Vec2::new(w, h));
                if let Some(item) = self.belt.get(i).cloned() {
                    let is_doomed = i == 0 && !self.safe_mode;
                    self.draw_image_slot(
                        ui,
                        slot_rect,
                        &item,
                        is_doomed,
                        &mut clicked_keep,
                        &mut clicked_lightbox,
                    );
                }
                x += w + gap;
            }
        }

        if let Some(orig) = clicked_keep {
            self.toggle_keep(&orig);
        }
        if let Some(lb) = clicked_lightbox {
            self.lightbox = Some(lb);
        }
    }

    fn draw_image_slot(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        item: &LootItem,
        is_doomed: bool,
        clicked_keep: &mut Option<PathBuf>,
        clicked_lightbox: &mut Option<LootItem>,
    ) {
        let resp = ui.allocate_rect(rect, Sense::click());
        if resp.clicked() {
            *clicked_keep = Some(item.original_path.clone());
        }
        if resp.secondary_clicked() {
            *clicked_lightbox = Some(item.clone());
        }
        if resp.hovered() {
            self.hovered_item = Some(item.clone());
        }

        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, CornerRadius::same(4), Color32::from_rgb(26, 26, 30));

        let active_path = item.active_path().clone();
        match self.images.get_or_load(&active_path, false) {
            Some(CachedTex::Ready { textures, .. }) => {
                if let Some((tex, _)) = textures.first() {
                    let tsize = tex.size_vec2();
                    let scale = (rect.width() / tsize.x).min(rect.height() / tsize.y);
                    let draw_size = tsize * scale;
                    let img_rect = Rect::from_center_size(rect.center(), draw_size);
                    painter.image(
                        tex.id(),
                        img_rect,
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );
                }
            }
            Some(CachedTex::Failed) => {
                painter.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "unreadable",
                    egui::FontId::proportional(14.0),
                    Color32::from_rgb(220, 100, 100),
                );
            }
            _ => {
                painter.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "...",
                    egui::FontId::proportional(14.0),
                    Color32::GRAY,
                );
            }
        }

        if item.is_kept() {
            painter.rect_stroke(
                rect.shrink(2.0),
                CornerRadius::same(4),
                Stroke::new(3.0, Color32::from_rgb(60, 220, 90)),
                egui::StrokeKind::Inside,
            );
            painter.text(
                rect.left_top() + Vec2::new(6.0, 4.0),
                egui::Align2::LEFT_TOP,
                "KEPT",
                egui::FontId::proportional(13.0),
                Color32::from_rgb(60, 220, 90),
            );
        } else if is_doomed {
            painter.rect_stroke(
                rect.shrink(1.0),
                CornerRadius::same(4),
                Stroke::new(2.0, Color32::from_rgb(210, 50, 50)),
                egui::StrokeKind::Inside,
            );
        }

        resp.on_hover_ui(|ui| {
            ui.label(egui::RichText::new(&item.name).strong());
            let dims = match (item.width, item.height) {
                (Some(w), Some(h)) => format!("{w}x{h}  |  "),
                _ => String::new(),
            };
            ui.label(format!("{dims}{:.1} KB  |  {}", item.size as f64 / 1024.0, item.host));
            if !item.url.is_empty() {
                ui.label(egui::RichText::new(&item.url).small().weak());
            }
            ui.label(egui::RichText::new("Left-click: Keep  |  Right-click / F: Zoom").small());
        });
    }

    fn draw_lightbox(&mut self, ctx: &egui::Context) {
        let Some(item) = self.lightbox.clone() else {
            return;
        };
        let mut open = true;
        egui::Window::new(format!("🔍 {}", item.name))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([1100.0, 800.0])
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let label = if item.is_kept() { "✅ KEPT (K to undo)" } else { "⭐ Keep (K)" };
                    if ui.button(label).clicked() {
                        self.toggle_keep(&item.original_path);
                    }
                    ui.label(format!("{:.1} KB | {}", item.size as f64 / 1024.0, item.host));
                    if !item.url.is_empty() {
                        ui.label(egui::RichText::new(&item.url).small().weak());
                    }
                });
                ui.separator();

                let avail = ui.available_rect_before_wrap();
                let active_path = item.active_path().clone();
                if let Some(CachedTex::Ready { textures, orig_dims }) =
                    self.images.get_or_load(&active_path, true)
                {
                    let idx = if textures.len() > 1 {
                        ctx.request_repaint_after(std::time::Duration::from_millis(60));
                        let total_ms: u128 = textures.iter().map(|(_, d)| d.as_millis().max(20)).sum();
                        let t = (self.last_tick.elapsed().as_millis()
                            + (std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_millis()))
                            % total_ms.max(1);
                        let mut acc = 0u128;
                        let mut chosen = 0;
                        for (i, (_, d)) in textures.iter().enumerate() {
                            acc += d.as_millis().max(20);
                            if t < acc {
                                chosen = i;
                                break;
                            }
                        }
                        chosen
                    } else {
                        0
                    };

                    if let Some((tex, _)) = textures.get(idx) {
                        let tsize = tex.size_vec2();
                        let scale = (avail.width() / tsize.x).min(avail.height() / tsize.y).min(2.0);
                        let draw_size = tsize * scale;
                        let img_rect = Rect::from_center_size(avail.center(), draw_size);
                        ui.painter().image(
                            tex.id(),
                            img_rect,
                            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                            Color32::WHITE,
                        );
                        if let Some((w, h)) = orig_dims {
                            ui.painter().text(
                                avail.left_bottom() + Vec2::new(8.0, -8.0),
                                egui::Align2::LEFT_BOTTOM,
                                format!("{w}×{h} px"),
                                egui::FontId::proportional(13.0),
                                Color32::LIGHT_GRAY,
                            );
                        }
                    }
                } else {
                    ui.centered_and_justified(|ui| {
                        ui.spinner();
                    });
                }
            });
        if !open {
            self.lightbox = None;
        }
    }

    fn draw_list_tab(&mut self, ui: &mut egui::Ui, cat: Category) {
        let items: Vec<LootItem> = match cat {
            Category::Video => self.videos.clone(),
            Category::Audio => self.audios.clone(),
            Category::Documents => self.docs.clone(),
            Category::Archives => self.archives.clone(),
            _ => Vec::new(),
        };

        if items.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(format!("No {} found yet.", cat.label()));
            });
            return;
        }

        let mut keep_req: Option<PathBuf> = None;
        let mut play_audio_req: Option<PathBuf> = None;
        let mut stop_audio = false;

        egui::ScrollArea::vertical().show(ui, |ui| {
            for item in &items {
                ui.group(|ui| {
                    ui.horizontal(|ui| {
                        // Video thumbnail if available
                        if cat == Category::Video {
                            if let Some(tp) = &item.thumb_path {
                                if let Some(CachedTex::Ready { textures, .. }) =
                                    self.images.get_or_load(tp, false)
                                {
                                    if let Some((tex, _)) = textures.first() {
                                        ui.image((tex.id(), Vec2::new(120.0, 68.0)));
                                    }
                                }
                            }
                        }

                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(&item.name).strong());
                                ui.label(format!(
                                    "({:.1} KB | {})",
                                    item.size as f64 / 1024.0,
                                    item.host
                                ));
                                if item.is_kept() {
                                    ui.colored_label(Color32::from_rgb(60, 220, 90), "KEPT");
                                }
                            });
                            if let Some(peek) = &item.archive_peek {
                                ui.label(egui::RichText::new(peek).color(Color32::LIGHT_BLUE));
                            }
                            if !item.url.is_empty() {
                                ui.label(egui::RichText::new(&item.url).small().weak());
                            }
                            ui.horizontal(|ui| {
                                if ui
                                    .button(if item.is_kept() { "Undo Keep" } else { "⭐ Keep" })
                                    .clicked()
                                {
                                    keep_req = Some(item.original_path.clone());
                                }
                                if cat == Category::Audio {
                                    let playing = self.audio_player.is_playing(item.active_path());
                                    if playing {
                                        if ui.button("⏹ Stop").clicked() {
                                            stop_audio = true;
                                        }
                                    } else if ui.button("▶ Play").clicked() {
                                        play_audio_req = Some(item.active_path().clone());
                                    }
                                }
                                if cat == Category::Video {
                                    if ui.button("▶ Play (ffplay)").clicked() {
                                        let p = item.active_path().clone();
                                        let _ = Command::new("ffplay")
                                            .arg("-autoexit")
                                            .arg(p)
                                            .stdout(Stdio::null())
                                            .stderr(Stdio::null())
                                            .spawn();
                                    }
                                }
                                if ui.button("📂 Show File").clicked() {
                                    if let Some(parent) = item.active_path().parent() {
                                        let _ = open_in_explorer(parent);
                                    }
                                }
                            });
                        });
                    });
                });
            }
        });

        if let Some(orig) = keep_req {
            self.toggle_keep(&orig);
        }
        if stop_audio {
            self.audio_player.stop();
        }
        if let Some(p) = play_audio_req {
            if let Err(e) = self.audio_player.play(&p) {
                self.status_msg = format!("Audio error: {e}");
            }
        }
    }
}

impl eframe::App for StorageWarsApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let now = Instant::now();
        let dt = (now - self.last_tick).as_secs_f32().min(0.2);
        self.last_tick = now;

        // Handle drag-and-drop onto window
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if let Some(file) = dropped.first() {
            if let Some(path) = &file.path {
                self.open_path(path.clone());
            }
        }

        self.poll_extractor();
        self.images.poll(ctx);
        self.handle_keys(ctx);

        if !self.paused && self.active_tab == Category::Images && !self.belt.is_empty() {
            self.elapsed_secs += dt;
            if self.elapsed_secs >= self.interval_secs {
                self.advance_one();
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        } else if self.extracting {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }

        self.draw_top_bar(ctx);
        self.draw_settings_window(ctx);

        egui::TopBottomPanel::bottom("bottom_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(&self.status_msg);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(
                            "Keys: SPACE pause | RIGHT step | ENTER nuke grid | Z undo | 1/2/3 layout | F zoom",
                        )
                        .small()
                        .weak(),
                    );
                });
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| match self.active_tab {
            Category::Images => self.draw_images_tab(ui),
            cat => self.draw_list_tab(ui, cat),
        });

        self.draw_lightbox(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.flush_undo_buffer();
        if let Some(cancel) = self.extract_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

fn open_in_explorer(dir: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        Command::new("explorer").arg(dir).spawn()?;
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open").arg(dir).spawn()?;
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        Command::new("xdg-open").arg(dir).spawn()?;
    }
    Ok(())
}
