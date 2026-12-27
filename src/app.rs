use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::{
    self, Align2, Area, Color32, CornerRadius, Event, Id, Key, OpenUrl, Order, Pos2, Rect,
    RichText, Sense, Stroke, UiBuilder, Vec2,
};

use crate::config::{AppConfig, HotkeyAction, SfxEvent, ThemeMode};
use crate::docview::{preview_document, DocPreview};
use crate::media::{
    move_to_keepers, restore_from_keepers, AudioPlayer, CachedTex, ImageCache, TrashWorker,
};
use crate::types::{Category, ExtractEvent, ExtractStats, ItemMark, LootItem};
use crate::warc::{extract_warc, generate_ffmpeg_thumb, scan_existing_folder, thumb_key_for_item};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Loot(Category),
    Hotkeys,
    Sounds,
}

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
    app_cfg: AppConfig,
    theme_applied: bool,
    show_settings: bool,
    safe_mode: bool,

    // Extraction state
    extracting: bool,
    extract_rx: Option<Receiver<ExtractEvent>>,
    extract_cancel: Option<Arc<AtomicBool>>,
    extract_stats: ExtractStats,
    status_msg: String,

    // Active tab & hotkey rebinding
    active_tab: ActiveTab,
    rebinding: Option<HotkeyAction>,

    // Image triage state
    belt: VecDeque<Option<LootItem>>,
    remaining: VecDeque<LootItem>,
    filtered_out: Vec<LootItem>,
    search_query: String,
    undo_stack: VecDeque<Vec<LootItem>>,
    trashed_count: usize,
    kept_count: usize,
    fav_count: usize,
    passed_kept_count: usize,
    layout: LayoutMode,
    sort_mode: SortMode,
    sort_desc: bool,
    paused: bool,
    interval_secs: f32,
    elapsed_secs: f32,
    belt_anim: f32,
    departing_item: Option<LootItem>,
    last_tick: Instant,
    hovered_item: Option<LootItem>,
    lightbox: Option<LootItem>,
    doc_viewer: Option<(LootItem, DocPreview)>,

    // Other category items
    videos: Vec<LootItem>,
    audios: Vec<LootItem>,
    docs: Vec<LootItem>,
    archives: Vec<LootItem>,

    // Media & workers
    images: ImageCache,
    audio_player: AudioPlayer,
    sfx_errors: Vec<String>,
    selected_sfx_event: SfxEvent,
    trash_worker: TrashWorker,
    thumb_rx: Option<Receiver<(PathBuf, Option<PathBuf>)>>,
    thumb_reinit_busy: bool,
}

impl StorageWarsApp {
    pub fn new(initial_path: Option<PathBuf>) -> Self {
        let app_cfg = AppConfig::load();
        let mut audio_player = AudioPlayer::new();
        let sfx_errors = audio_player.load_all_sfx(&app_cfg.sound_banks);

        let mut app = Self {
            work_dir: None,
            app_cfg,
            theme_applied: false,
            show_settings: false,
            safe_mode: false,
            extracting: false,
            extract_rx: None,
            extract_cancel: None,
            extract_stats: ExtractStats::default(),
            status_msg: "Drop a .warc / .warc.gz or folder here to start Storage Wars!"
                .to_string(),
            active_tab: ActiveTab::Loot(Category::Images),
            rebinding: None,
            belt: VecDeque::new(),
            remaining: VecDeque::new(),
            filtered_out: Vec::new(),
            search_query: String::new(),
            undo_stack: VecDeque::new(),
            trashed_count: 0,
            kept_count: 0,
            fav_count: 0,
            passed_kept_count: 0,
            layout: LayoutMode::Belt,
            sort_mode: SortMode::Size,
            sort_desc: true,
            paused: true,
            interval_secs: 2.0,
            elapsed_secs: 0.0,
            belt_anim: 0.0,
            departing_item: None,
            last_tick: Instant::now(),
            hovered_item: None,
            lightbox: None,
            doc_viewer: None,
            videos: Vec::new(),
            audios: Vec::new(),
            docs: Vec::new(),
            archives: Vec::new(),
            images: ImageCache::new(),
            audio_player,
            sfx_errors,
            selected_sfx_event: SfxEvent::ConveyorStep,
            trash_worker: TrashWorker::new(),
            thumb_rx: None,
            thumb_reinit_busy: false,
        };

        if let Some(p) = initial_path {
            app.open_path(p);
        }
        app
    }

    fn pending_trash_count(&self) -> usize {
        let queued: usize = self
            .undo_stack
            .iter()
            .flat_map(|b| b.iter())
            .filter(|i| !i.is_kept())
            .count();
        let flagged_on_belt: usize = if self.app_cfg.reverse_polarity {
            self.belt
                .iter()
                .flatten()
                .filter(|i| i.is_trash_flagged())
                .count()
        } else {
            0
        };
        queued + flagged_on_belt
    }

    fn flush_undo_buffer(&mut self) -> usize {
        let mut to_trash = Vec::new();
        while let Some(batch) = self.undo_stack.pop_front() {
            if !self.safe_mode {
                for item in batch {
                    if !item.is_kept() {
                        to_trash.push(item.active_path().clone());
                    }
                }
            }
        }
        if self.app_cfg.reverse_polarity && !self.safe_mode {
            let mut removed_from_belt = 0usize;
            for slot in self.belt.iter_mut() {
                if let Some(item) = slot {
                    if item.is_trash_flagged() {
                        to_trash.push(item.active_path().clone());
                        *slot = None;
                        removed_from_belt += 1;
                    }
                }
            }
            if removed_from_belt > 0 {
                self.trashed_count += removed_from_belt;
                self.fill_belt();
            }
        }
        let count = to_trash.len();
        if count > 0 {
            self.trash_worker.enqueue_batch(to_trash);
        }
        count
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
        self.filtered_out.clear();
        self.search_query.clear();
        self.videos.clear();
        self.audios.clear();
        self.docs.clear();
        self.archives.clear();
        self.trashed_count = 0;
        self.kept_count = 0;
        self.fav_count = 0;
        self.passed_kept_count = 0;
        self.paused = true;
        self.belt_anim = 0.0;
        self.departing_item = None;
        self.lightbox = None;
        self.doc_viewer = None;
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
        let cfg = self.app_cfg.extract.clone();

        thread::spawn(move || {
            extract_warc(&warc_path, &out_dir, &cfg, cancel, tx);
        });
    }

    fn matches_search(&self, item: &LootItem) -> bool {
        let q = self.search_query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        item.name.to_ascii_lowercase().contains(&q)
            || item.host.to_ascii_lowercase().contains(&q)
            || item.url.to_ascii_lowercase().contains(&q)
            || item
                .peculiarities
                .iter()
                .any(|p| p.to_ascii_lowercase().contains(&q))
    }

    fn push_item(&mut self, item: LootItem) {
        match item.category {
            Category::Images => {
                if self.matches_search(&item) {
                    self.remaining.push_back(item);
                    self.fill_belt();
                } else {
                    self.filtered_out.push(item);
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

        // Compact existing Some items to the left without gaps, keeping order
        let mut live: Vec<LootItem> = self.belt.drain(..).flatten().collect();
        while live.len() > target {
            if let Some(extra) = live.pop() {
                self.remaining.push_front(extra);
            }
        }
        while live.len() < target {
            if let Some(next) = self.remaining.pop_front() {
                live.push(next);
            } else {
                break;
            }
        }

        for item in live {
            self.belt.push_back(Some(item));
        }
        while self.belt.len() < target {
            self.belt.push_back(None);
        }
    }

    fn apply_search_filter(&mut self) {
        let mut all: Vec<LootItem> = self
            .belt
            .drain(..)
            .flatten()
            .chain(self.remaining.drain(..))
            .chain(self.filtered_out.drain(..))
            .collect();

        let q = self.search_query.trim().to_ascii_lowercase();
        if q.is_empty() {
            self.remaining = all.into();
        } else {
            let mut matched = Vec::new();
            let mut hidden = Vec::new();
            for item in all.drain(..) {
                if item.name.to_ascii_lowercase().contains(&q)
                    || item.host.to_ascii_lowercase().contains(&q)
                    || item.url.to_ascii_lowercase().contains(&q)
                    || item
                        .peculiarities
                        .iter()
                        .any(|p| p.to_ascii_lowercase().contains(&q))
                {
                    matched.push(item);
                } else {
                    hidden.push(item);
                }
            }
            self.remaining = matched.into();
            self.filtered_out = hidden;
        }
        self.apply_sort();
    }

    fn apply_sort(&mut self) {
        let mut all: Vec<LootItem> = self
            .belt
            .drain(..)
            .flatten()
            .chain(self.remaining.drain(..))
            .collect();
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

    fn has_belt_items(&self) -> bool {
        self.belt.iter().any(|s| s.is_some())
    }

    fn visible_image_count(&self) -> usize {
        self.belt.iter().filter(|s| s.is_some()).count() + self.remaining.len()
    }

    fn play_sfx(&mut self, ev: SfxEvent) {
        if !self.app_cfg.sfx_muted {
            self.audio_player.play_event(ev, self.app_cfg.sfx_volume);
        }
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
                    let paths: Vec<PathBuf> = old_batch
                        .into_iter()
                        .filter(|i| !i.is_kept())
                        .map(|i| i.active_path().clone())
                        .collect();
                    self.trash_worker.enqueue_batch(paths);
                }
            }
        }
    }

    fn advance_one(&mut self) {
        if !self.has_belt_items() {
            return;
        }
        self.play_sfx(SfxEvent::ConveyorStep);

        if let Some(Some(out)) = self.belt.pop_front() {
            self.departing_item = Some(out.clone());
            if self.app_cfg.reverse_polarity {
                if out.is_trash_flagged() {
                    self.push_trash_batch(vec![out]);
                } else {
                    self.passed_kept_count += 1;
                }
            } else if !out.is_kept() {
                self.push_trash_batch(vec![out]);
            }
        } else {
            self.departing_item = None;
        }

        if let Some(next) = self.remaining.pop_front() {
            self.belt.push_back(Some(next));
        } else {
            self.belt.push_back(None);
        }
        if self.layout == LayoutMode::Belt {
            self.belt_anim = 1.0;
        }
        self.elapsed_secs = 0.0;
    }

    fn nuke_grid_page(&mut self) {
        if !self.has_belt_items() {
            return;
        }
        self.play_sfx(SfxEvent::Trash);
        let count = self.layout.slot_count().min(self.belt.len());
        let mut batch = Vec::new();
        for _ in 0..count {
            if let Some(Some(item)) = self.belt.pop_front() {
                if self.app_cfg.reverse_polarity {
                    if item.is_trash_flagged() {
                        batch.push(item);
                    } else {
                        self.passed_kept_count += 1;
                    }
                } else if !item.is_kept() {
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
            self.play_sfx(SfxEvent::Undo);
            let count = batch.len();
            self.trashed_count = self.trashed_count.saturating_sub(count);
            // Push currently trailing items back to remaining, insert batch at front
            let mut cur_live: Vec<LootItem> = self.belt.drain(..).flatten().collect();
            for item in cur_live.drain(..).rev() {
                self.remaining.push_front(item);
            }
            for item in batch.into_iter().rev() {
                self.remaining.push_front(item);
            }
            self.fill_belt();
            self.paused = true;
            self.belt_anim = 0.0;
            self.departing_item = None;
        }
    }

    fn focused_slot_index(&self) -> Option<usize> {
        match self.layout {
            LayoutMode::Belt => {
                for idx in [2usize, 1, 0, 3, 4] {
                    if matches!(self.belt.get(idx), Some(Some(_))) {
                        return Some(idx);
                    }
                }
                None
            }
            LayoutMode::Grid3 | LayoutMode::Grid5 => {
                (0..self.belt.len()).find(|&idx| matches!(self.belt.get(idx), Some(Some(_))))
            }
        }
    }

    fn target_item(&self) -> Option<LootItem> {
        if let Some(h) = &self.hovered_item {
            return Some(h.clone());
        }
        self.focused_slot_index()
            .and_then(|idx| self.belt.get(idx))
            .and_then(|opt| opt.clone())
    }

    fn toggle_keep(&mut self, target_orig: &Path) {
        let Some(wd) = self.work_dir.clone() else {
            return;
        };
        let keep_dir = wd.join("_keepers");
        let rev = self.app_cfg.reverse_polarity;

        let mut kept_cnt = self.kept_count;
        let mut fav_cnt = self.fav_count;
        let mut msg = std::mem::take(&mut self.status_msg);
        let updated = self.update_item_by_orig(target_orig, |item| {
            if rev {
                // Reverse Polarity: Down/Click flags/unflags for deletion
                match item.mark {
                    ItemMark::TrashFlag => {
                        item.mark = ItemMark::None;
                        msg = format!("Unflagged {} (will keep)", item.name);
                    }
                    ItemMark::Favorite | ItemMark::Kept => {
                        if let Some(kp) = item.kept_path.take() {
                            if restore_from_keepers(&kp, &item.original_path).is_ok() {
                                if item.mark == ItemMark::Favorite {
                                    fav_cnt = fav_cnt.saturating_sub(1);
                                } else {
                                    kept_cnt = kept_cnt.saturating_sub(1);
                                }
                            } else {
                                item.kept_path = Some(kp);
                                return;
                            }
                        }
                        item.mark = ItemMark::TrashFlag;
                        msg = format!("Flagged {} for trash", item.name);
                    }
                    ItemMark::None => {
                        item.mark = ItemMark::TrashFlag;
                        msg = format!("Flagged {} for trash", item.name);
                    }
                }
            } else {
                // Normal Polarity: Down/Click moves to _keepers/
                if let Some(kept_p) = item.kept_path.take() {
                    match restore_from_keepers(&kept_p, &item.original_path) {
                        Ok(_) => {
                            if item.mark == ItemMark::Favorite {
                                fav_cnt = fav_cnt.saturating_sub(1);
                            } else {
                                kept_cnt = kept_cnt.saturating_sub(1);
                            }
                            item.mark = ItemMark::None;
                            msg = format!("Restored {}", item.name);
                        }
                        Err(e) => {
                            item.kept_path = Some(kept_p);
                            msg = format!("Restore failed: {e}");
                        }
                    }
                } else {
                    match move_to_keepers(&item.original_path, &keep_dir) {
                        Ok(dst) => {
                            item.kept_path = Some(dst);
                            item.mark = ItemMark::Kept;
                            kept_cnt += 1;
                            msg = format!("Kept {} -> _keepers/", item.name);
                        }
                        Err(e) => {
                            msg = format!("Keep failed: {e}");
                        }
                    }
                }
            }
        });
        self.kept_count = kept_cnt;
        self.fav_count = fav_cnt;
        self.status_msg = msg;
        if let Some(updated_item) = updated {
            if updated_item.is_trash_flagged() {
                self.play_sfx(SfxEvent::Trash);
            } else {
                self.play_sfx(SfxEvent::Keep);
            }
            if let Some(lb) = &mut self.lightbox {
                if lb.original_path == target_orig {
                    *lb = updated_item;
                }
            }
        }
    }

    fn toggle_favorite(&mut self, target_orig: &Path) {
        let Some(wd) = self.work_dir.clone() else {
            return;
        };
        let fav_dir = wd.join("_keepers").join("favorites");
        let mut kept_cnt = self.kept_count;
        let mut fav_cnt = self.fav_count;
        let mut msg = std::mem::take(&mut self.status_msg);

        let updated = self.update_item_by_orig(target_orig, |item| {
            if item.mark == ItemMark::Favorite {
                if let Some(kept_p) = item.kept_path.take() {
                    match restore_from_keepers(&kept_p, &item.original_path) {
                        Ok(_) => {
                            fav_cnt = fav_cnt.saturating_sub(1);
                            item.mark = ItemMark::None;
                            msg = format!("Removed {} from favorites", item.name);
                        }
                        Err(e) => {
                            item.kept_path = Some(kept_p);
                            msg = format!("Restore failed: {e}");
                        }
                    }
                }
            } else {
                let src = item
                    .kept_path
                    .clone()
                    .unwrap_or_else(|| item.original_path.clone());
                match move_to_keepers(&src, &fav_dir) {
                    Ok(dst) => {
                        if item.mark == ItemMark::Kept {
                            kept_cnt = kept_cnt.saturating_sub(1);
                        }
                        item.kept_path = Some(dst);
                        item.mark = ItemMark::Favorite;
                        fav_cnt += 1;
                        msg = format!("★ Favorited {} -> _keepers/favorites/", item.name);
                    }
                    Err(e) => {
                        msg = format!("Favorite failed: {e}");
                    }
                }
            }
        });
        self.kept_count = kept_cnt;
        self.fav_count = fav_cnt;
        self.status_msg = msg;
        if let Some(updated_item) = updated {
            self.play_sfx(SfxEvent::Favorite);
            if let Some(lb) = &mut self.lightbox {
                if lb.original_path == target_orig {
                    *lb = updated_item;
                }
            }
        }
    }

    fn update_item_by_orig<F: FnMut(&mut LootItem)>(
        &mut self,
        target_orig: &Path,
        mut f: F,
    ) -> Option<LootItem> {
        for slot in self.belt.iter_mut() {
            if let Some(item) = slot {
                if item.original_path == target_orig {
                    f(item);
                    return Some(item.clone());
                }
            }
        }
        for item in self.remaining.iter_mut() {
            if item.original_path == target_orig {
                f(item);
                return Some(item.clone());
            }
        }
        for item in self.filtered_out.iter_mut() {
            if item.original_path == target_orig {
                f(item);
                return Some(item.clone());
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
                    f(item);
                    return Some(item.clone());
                }
            }
        }
        None
    }

    fn poll_extractor(&mut self) {
        let mut finished = false;
        let mut receipt_msg = None;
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
                    ExtractEvent::Receipt(msg) => {
                        receipt_msg = Some(msg);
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
            self.play_sfx(SfxEvent::ExtractDone);
            self.status_msg = if let Some(r) = receipt_msg {
                r
            } else {
                format!(
                    "Done ({:.1}% read): {} saved, {} dupes, {} skipped ({})",
                    self.extract_stats.progress_frac() * 100.0,
                    self.extract_stats.saved,
                    self.extract_stats.dupes,
                    self.extract_stats.skipped,
                    self.extract_stats.breakdown()
                )
            };
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        // Handle hotkey capture if rebinding
        if let Some(action) = self.rebinding {
            let captured = ctx.input(|i| {
                for ev in &i.events {
                    if let Event::Key {
                        key,
                        pressed: true,
                        ..
                    } = ev
                    {
                        return Some(*key);
                    }
                }
                None
            });
            if let Some(key) = captured {
                if key != Key::Escape {
                    self.app_cfg.hotkeys.set(action, key);
                    self.app_cfg.save();
                    self.status_msg =
                        format!("Bound '{}' -> {}", action.label(), key.name());
                }
                self.rebinding = None;
            }
            return;
        }

        if ctx.wants_keyboard_input() {
            return;
        }

        if self.doc_viewer.is_some() {
            if ctx.input(|i| i.key_pressed(Key::Escape)) {
                self.doc_viewer = None;
            }
            return;
        }

        let hk = self.app_cfg.hotkeys.clone();

        if self.lightbox.is_some() {
            let (close, keep, fav) = ctx.input(|i| {
                (
                    i.key_pressed(Key::Escape) || hk.pressed(i, HotkeyAction::Zoom),
                    i.key_pressed(Key::K) || hk.pressed(i, HotkeyAction::Keep),
                    hk.pressed(i, HotkeyAction::Favorite),
                )
            });
            if close {
                self.lightbox = None;
        self.doc_viewer = None;
            } else if fav {
                if let Some(lb) = self.lightbox.clone() {
                    self.toggle_favorite(&lb.original_path);
                }
            } else if keep {
                if let Some(lb) = self.lightbox.clone() {
                    self.toggle_keep(&lb.original_path);
                }
            }
            return;
        }

        // Mute works from anywhere
        if ctx.input(|i| hk.pressed(i, HotkeyAction::Mute)) {
            self.app_cfg.sfx_muted = !self.app_cfg.sfx_muted;
            self.app_cfg.save();
        }

        if self.active_tab != ActiveTab::Loot(Category::Images) {
            return;
        }

        let (
            do_pause,
            do_step,
            do_keep,
            do_fav,
            do_nuke,
            do_undo,
            do_faster,
            do_slower,
            do_cycle_layout,
            do_belt,
            do_grid3,
            do_grid5,
            do_cycle_sort,
            do_rev_sort,
            do_zoom,
        ) = ctx.input(|i| {
            (
                hk.pressed(i, HotkeyAction::Pause),
                hk.pressed(i, HotkeyAction::Step) || i.key_pressed(Key::N),
                hk.pressed(i, HotkeyAction::Keep),
                hk.pressed(i, HotkeyAction::Favorite),
                hk.pressed(i, HotkeyAction::NukePage),
                hk.pressed(i, HotkeyAction::Undo) || i.key_pressed(Key::Z),
                hk.pressed(i, HotkeyAction::Faster),
                hk.pressed(i, HotkeyAction::Slower),
                hk.pressed(i, HotkeyAction::CycleLayout),
                hk.pressed(i, HotkeyAction::LayoutBelt),
                hk.pressed(i, HotkeyAction::LayoutGrid3),
                hk.pressed(i, HotkeyAction::LayoutGrid5),
                hk.pressed(i, HotkeyAction::CycleSort),
                hk.pressed(i, HotkeyAction::ReverseSort),
                hk.pressed(i, HotkeyAction::Zoom),
            )
        });

        if do_pause {
            self.paused = !self.paused;
        }
        if do_step {
            self.advance_one();
        }
        if do_keep {
            if let Some(item) = self.target_item() {
                self.toggle_keep(&item.original_path);
            }
        }
        if do_fav {
            if let Some(item) = self.target_item() {
                self.toggle_favorite(&item.original_path);
            }
        }
        if do_nuke && self.layout != LayoutMode::Belt {
            self.nuke_grid_page();
        }
        if do_undo {
            self.undo_last();
        }
        if do_faster {
            self.interval_secs = (self.interval_secs - 0.5).max(0.5);
        }
        if do_slower {
            self.interval_secs = (self.interval_secs + 0.5).min(15.0);
        }
        if do_cycle_layout {
            self.layout = self.layout.next();
            self.belt_anim = 0.0;
            self.departing_item = None;
            self.fill_belt();
        }
        if do_belt {
            self.layout = LayoutMode::Belt;
            self.belt_anim = 0.0;
            self.departing_item = None;
            self.fill_belt();
        }
        if do_grid3 {
            self.layout = LayoutMode::Grid3;
            self.belt_anim = 0.0;
            self.departing_item = None;
            self.fill_belt();
        }
        if do_grid5 {
            self.layout = LayoutMode::Grid5;
            self.belt_anim = 0.0;
            self.departing_item = None;
            self.fill_belt();
        }
        if do_cycle_sort {
            self.sort_mode = self.sort_mode.next();
            self.sort_desc = self.sort_mode == SortMode::Size;
            self.apply_sort();
        }
        if do_rev_sort {
            self.sort_desc = !self.sort_desc;
            self.apply_sort();
        }
        if do_zoom {
            if let Some(item) = self.target_item() {
                self.play_sfx(SfxEvent::Zoom);
                self.lightbox = Some(item);
            }
        }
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
                if let Some(wd) = self.work_dir.clone() {
                    if ui.button("📁 Loot Dir").clicked() {
                        let _ = open_in_explorer(&wd);
                    }
                    let keepers_dir = wd.join("_keepers");
                    if ui
                        .button(format!(
                            "⭐ Keepers ({})  ★ Favs ({})",
                            self.kept_count, self.fav_count
                        ))
                        .on_hover_text("Open _keepers folder (favorites are in _keepers/favorites/)")
                        .clicked()
                    {
                        let target = if keepers_dir.exists() {
                            keepers_dir
                        } else {
                            wd
                        };
                        let _ = open_in_explorer(&target);
                    }
                }

                ui.separator();

                let img_count = self.visible_image_count();
                let loot_tabs = [
                    (Category::Images, format!("🖼 Images ({img_count})")),
                    (Category::Video, format!("🎬 Video ({})", self.videos.len())),
                    (Category::Audio, format!("🎵 Audio ({})", self.audios.len())),
                    (Category::Documents, format!("📄 Docs ({})", self.docs.len())),
                    (
                        Category::Archives,
                        format!("🗜 Archives ({})", self.archives.len()),
                    ),
                ];
                for (cat, label) in loot_tabs {
                    if ui
                        .selectable_label(self.active_tab == ActiveTab::Loot(cat), label)
                        .clicked()
                    {
                        self.active_tab = ActiveTab::Loot(cat);
                    }
                }
                if ui
                    .selectable_label(self.active_tab == ActiveTab::Hotkeys, "⌨ Hotkeys")
                    .clicked()
                {
                    self.active_tab = ActiveTab::Hotkeys;
                }
                let sfx_count = self.audio_player.total_sfx_count();
                let sfx_tag = if self.app_cfg.sfx_muted {
                    "🔇 Sounds".to_string()
                } else {
                    format!("🔊 Sounds ({sfx_count})")
                };
                if ui
                    .selectable_label(self.active_tab == ActiveTab::Sounds, sfx_tag)
                    .clicked()
                {
                    self.active_tab = ActiveTab::Sounds;
                }

                ui.separator();

                let pending = self.pending_trash_count();
                let trash_btn_label = if self.safe_mode {
                    format!("🗑 Trash Disabled (Safe Mode)")
                } else {
                    format!("🗑 Send to Trash ({pending})")
                };
                let trash_btn = ui
                    .add_enabled(
                        pending > 0 && !self.safe_mode,
                        egui::Button::new(
                            RichText::new(trash_btn_label).color(if pending > 0 && !self.safe_mode {
                                Color32::from_rgb(235, 110, 110)
                            } else {
                                Color32::GRAY
                            }),
                        ),
                    )
                    .on_hover_text(
                        "Immediately send skipped items waiting in the undo buffer to the Recycle Bin",
                    );
                if trash_btn.clicked() {
                    let flushed = self.flush_undo_buffer();
                    if flushed > 0 {
                        self.play_sfx(SfxEvent::Trash);
                    }
                    self.status_msg = format!("Sent {flushed} skipped item(s) to Recycle Bin.");
                }

                let pol_label = if self.app_cfg.reverse_polarity {
                    RichText::new("🔄 Keep Default (Rev)")
                        .color(Color32::from_rgb(100, 210, 255))
                } else {
                    RichText::new("⚡ Trash Default")
                };
                if ui
                    .button(pol_label)
                    .on_hover_text(
                        "Reverse Polarity: Keep by default on step, and use Click/Down to flag files for deletion instead",
                    )
                    .clicked()
                {
                    self.app_cfg.reverse_polarity = !self.app_cfg.reverse_polarity;
                    self.app_cfg.save();
                    self.status_msg = if self.app_cfg.reverse_polarity {
                        "Reverse Polarity ON: items are KEPT by default; click/Down flags for trash."
                            .to_string()
                    } else {
                        "Normal Polarity ON: items are TRASHED on step unless kept.".to_string()
                    };
                }

                ui.checkbox(&mut self.safe_mode, "Safe Mode");

                if ui
                    .button(self.app_cfg.theme.label())
                    .on_hover_text("Cycle theme: Pitch Black (eye-floater friendly) / Dark / Light")
                    .clicked()
                {
                    self.app_cfg.theme = self.app_cfg.theme.next();
                    self.app_cfg.theme.apply(ctx);
                    self.app_cfg.save();
                }

                if ui.button("⚙ Filter").clicked() {
                    self.show_settings = !self.show_settings;
                }
            });

            if self.extracting {
                ui.horizontal(|ui| {
                    let frac = self.extract_stats.progress_frac();
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .desired_width(130.0)
                            .text(format!("{:.1}%", frac * 100.0)),
                    );
                    ui.label(format!(
                        "{} records | {} saved | {} dupes | {} skipped ({})",
                        self.extract_stats.records,
                        self.extract_stats.saved,
                        self.extract_stats.dupes,
                        self.extract_stats.skipped,
                        self.extract_stats.breakdown()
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
        let mut changed = false;
        egui::Window::new("Extractor Filters (applies to next WARC)")
            .open(&mut open)
            .resizable(false)
            .show(ctx, |ui| {
                changed |= ui
                    .add(
                        egui::Slider::new(&mut self.app_cfg.extract.min_image_dim, 0..=512)
                            .text("Min image width/height (px)"),
                    )
                    .changed();
                let mut min_kb = self.app_cfg.extract.min_bytes / 1024;
                if ui
                    .add(egui::Slider::new(&mut min_kb, 0..=200).text("Min file size (KB)"))
                    .changed()
                {
                    self.app_cfg.extract.min_bytes = min_kb * 1024;
                    changed = true;
                }
                changed |= ui
                    .add(
                        egui::Slider::new(&mut self.app_cfg.extract.max_aspect_ratio, 2.0..=20.0)
                            .text("Max banner aspect ratio"),
                    )
                    .changed();
                changed |= ui
                    .checkbox(
                        &mut self.app_cfg.extract.skip_web_junk,
                        "Skip HTML/JS/CSS/Risky files (don't write to disk)",
                    )
                    .changed();
                changed |= ui
                    .checkbox(
                        &mut self.app_cfg.extract.quarantine_risky,
                        "Save risky files to _quarantine/*.risky instead of skipping",
                    )
                    .changed();
                changed |= ui
                    .checkbox(
                        &mut self.app_cfg.extract.ffmpeg_thumbs,
                        "Generate video thumbnails via FFmpeg",
                    )
                    .changed();
                changed |= ui
                    .checkbox(
                        &mut self.app_cfg.extract.trash_warc_with_receipt,
                        "Trash .warc after extraction & write .txt receipt",
                    )
                    .on_hover_text(
                        "When extraction finishes, moves the .warc/.warc.gz to Recycle Bin and creates a matching .txt summary file in the same folder",
                    )
                    .changed();
            });
        if changed {
            self.app_cfg.save();
        }
        self.show_settings = open;
    }

    fn draw_images_tab(&mut self, ui: &mut egui::Ui) {
        // Controls HUD
        ui.horizontal_wrapped(|ui| {
            let state_label = if self.paused { "⏸ PAUSED" } else { "▶ AUTO" };
            if ui.button(state_label).clicked() {
                self.paused = !self.paused;
            }
            if ui.button("⏭ Step").clicked() {
                self.advance_one();
            }
            let keep_btn_text = if self.app_cfg.reverse_polarity {
                "🗑 Flag Trash"
            } else {
                "⭐ Keep"
            };
            if ui
                .button(keep_btn_text)
                .on_hover_text(format!(
                    "{} ({})",
                    if self.app_cfg.reverse_polarity {
                        "Flag/Unflag focused image for deletion"
                    } else {
                        "Keep/Unkeep focused image"
                    },
                    self.app_cfg.hotkeys.keep
                ))
                .clicked()
            {
                if let Some(item) = self.target_item() {
                    self.toggle_keep(&item.original_path);
                }
            }
            if ui
                .button("★ Fav")
                .on_hover_text(format!(
                    "Send focused image to _keepers/favorites/ ({})",
                    self.app_cfg.hotkeys.favorite
                ))
                .clicked()
            {
                if let Some(item) = self.target_item() {
                    self.toggle_favorite(&item.original_path);
                }
            }
            if self.layout != LayoutMode::Belt && ui.button("💥 Nuke Page").clicked() {
                self.nuke_grid_page();
            }
            if ui
                .add_enabled(
                    !self.undo_stack.is_empty(),
                    egui::Button::new(format!("↩ Undo ({})", self.undo_stack.len())),
                )
                .clicked()
            {
                self.undo_last();
            }

            ui.separator();
            for mode in [LayoutMode::Belt, LayoutMode::Grid3, LayoutMode::Grid5] {
                if ui.selectable_label(self.layout == mode, mode.label()).clicked() {
                    self.layout = mode;
                    self.belt_anim = 0.0;
                    self.departing_item = None;
                    self.fill_belt();
                }
            }

            ui.separator();
            if ui
                .small_button("-")
                .on_hover_text("Faster (-0.5s)")
                .clicked()
            {
                self.interval_secs = (self.interval_secs - 0.5).max(0.5);
            }
            ui.label(format!("{:.1}s/img", self.interval_secs));
            if ui
                .small_button("+")
                .on_hover_text("Slower (+0.5s)")
                .clicked()
            {
                self.interval_secs = (self.interval_secs + 0.5).min(15.0);
            }

            if ui
                .button(format!(
                    "Sort: {} {}",
                    self.sort_mode.label(),
                    if self.sort_desc { "↓" } else { "↑" }
                ))
                .clicked()
            {
                self.sort_mode = self.sort_mode.next();
                self.sort_desc = self.sort_mode == SortMode::Size;
                self.apply_sort();
            }

            ui.separator();
            ui.label("🔍");
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.search_query)
                    .desired_width(130.0)
                    .hint_text("filter name/host..."),
            );
            if resp.changed() {
                self.apply_search_filter();
            }
            if !self.search_query.is_empty() && ui.small_button("✖").clicked() {
                self.search_query.clear();
                self.apply_search_filter();
            }

            ui.separator();
            let stats_txt = if self.app_cfg.reverse_polarity {
                format!(
                    "Kept(pass): {}  |  ★ Favs: {}  |  Trashed: {}  |  Queue: {}",
                    self.passed_kept_count,
                    self.fav_count,
                    self.trashed_count,
                    self.visible_image_count()
                )
            } else {
                format!(
                    "Kept: {}  |  ★ Favs: {}  |  Skipped: {}  |  Queue: {}",
                    self.kept_count,
                    self.fav_count,
                    self.trashed_count,
                    self.visible_image_count()
                )
            };
            ui.label(stats_txt);
        });
        ui.separator();

        if !self.has_belt_items() {
            ui.centered_and_justified(|ui| {
                ui.heading(if self.extracting {
                    "Scanning WARC for images..."
                } else if !self.search_query.is_empty() {
                    "No images match your filter."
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
            .flatten()
            .chain(self.remaining.iter().take(12))
            .map(|i| i.active_path().clone())
            .collect();
        self.images.prefetch(&prefetch_paths);

        self.hovered_item = None;
        let avail = ui.available_rect_before_wrap();
        let mut clicked_keep: Option<PathBuf> = None;
        let mut clicked_lightbox: Option<LootItem> = None;
        let focus_idx = self.focused_slot_index();

        if let Some(cols) = self.layout.cols() {
            let gap = 8.0;
            let cw = ((avail.width() - gap * (cols as f32 - 1.0)) / cols as f32).max(40.0);
            let ch = ((avail.height() - gap * (cols as f32 - 1.0)) / cols as f32).max(40.0);
            let count = self.belt.len().min(cols * cols);

            for idx in 0..count {
                if let Some(Some(item)) = self.belt.get(idx).cloned() {
                    let row = idx / cols;
                    let col = idx % cols;
                    let x = avail.left() + col as f32 * (cw + gap);
                    let y = avail.top() + row as f32 * (ch + gap);
                    let cell_rect = Rect::from_min_size(Pos2::new(x, y), Vec2::new(cw, ch));
                    let is_doomed =
                        idx == 0 && !self.safe_mode && !self.app_cfg.reverse_polarity;
                    let is_focus = focus_idx == Some(idx);
                    self.draw_image_slot(
                        ui,
                        cell_rect,
                        &item,
                        is_doomed,
                        is_focus,
                        255,
                        &mut clicked_keep,
                        &mut clicked_lightbox,
                    );
                }
            }
        } else {
            // 5-slot Conveyor Belt with smooth slide animation + center caption
            let caption_h = 26.0;
            let belt_area = Rect::from_min_max(
                avail.min,
                Pos2::new(avail.max.x, (avail.max.y - caption_h).max(avail.min.y + 80.0)),
            );
            let slot_geoms = build_belt_slot_rects(belt_area);

            // Departing item sliding off left edge
            if let Some(dep) = self.departing_item.clone() {
                if self.belt_anim > 0.0 {
                    let t = self.belt_anim; // 1.0 -> 0.0
                    let off_left = Rect::from_center_size(
                        Pos2::new(belt_area.left() - 60.0, belt_area.center().y),
                        Vec2::new(40.0, 80.0),
                    );
                    let r = lerp_rect(off_left, slot_geoms[0], t);
                    let alpha = (255.0 * t).clamp(0.0, 255.0) as u8;
                    self.draw_image_slot(
                        ui,
                        r,
                        &dep,
                        false,
                        false,
                        alpha,
                        &mut clicked_keep,
                        &mut clicked_lightbox,
                    );
                }
            }

            // Draw slots (back-to-front so center hero slot 2 draws on top if animating)
            let draw_order = [0usize, 4, 1, 3, 2];
            for i in draw_order {
                if let Some(Some(item)) = self.belt.get(i).cloned() {
                    let target_rect = slot_geoms[i];
                    let rect = if self.belt_anim > 0.0 {
                        let from_rect = if i + 1 < 5 {
                            slot_geoms[i + 1]
                        } else {
                            Rect::from_center_size(
                                Pos2::new(belt_area.right() + 60.0, belt_area.center().y),
                                Vec2::new(40.0, 80.0),
                            )
                        };
                        lerp_rect(target_rect, from_rect, self.belt_anim)
                    } else {
                        target_rect
                    };
                    let is_doomed =
                        i == 0 && !self.safe_mode && !self.app_cfg.reverse_polarity;
                    let is_focus = focus_idx == Some(i);
                    self.draw_image_slot(
                        ui,
                        rect,
                        &item,
                        is_doomed,
                        is_focus,
                        255,
                        &mut clicked_keep,
                        &mut clicked_lightbox,
                    );
                }
            }

            // Caption under the center hero slot
            if let Some(idx) = focus_idx {
                if let Some(Some(center)) = self.belt.get(idx) {
                    let dims = match (center.width, center.height) {
                        (Some(w), Some(h)) => format!("  •  {w}×{h}"),
                        _ => String::new(),
                    };
                    let meta_note = if !center.peculiarities.is_empty() {
                        format!("  •  [ℹ {}]", center.peculiarities.join(" | "))
                    } else {
                        String::new()
                    };
                    let caption = format!(
                        "{}{}  •  {:.1} KB  •  {}{}",
                        center.name,
                        dims,
                        center.size as f64 / 1024.0,
                        center.host,
                        meta_note
                    );
                    let cap_color = if !center.peculiarities.is_empty() {
                        Color32::from_rgb(235, 195, 110)
                    } else {
                        Color32::from_rgb(175, 182, 196)
                    };
                    ui.painter().text(
                        Pos2::new(avail.center().x, belt_area.bottom() + 14.0),
                        Align2::CENTER_CENTER,
                        caption,
                        egui::FontId::proportional(14.0),
                        cap_color,
                    );
                }
            }
        }

        if let Some(orig) = clicked_keep {
            self.toggle_keep(&orig);
        }
        if let Some(lb) = clicked_lightbox {
            self.lightbox = Some(lb);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_image_slot(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        item: &LootItem,
        is_doomed: bool,
        is_focus: bool,
        alpha: u8,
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

        let slot_bg = match self.app_cfg.theme {
            ThemeMode::PitchBlack => Color32::from_rgb(14, 14, 18),
            ThemeMode::Dark => Color32::from_rgb(26, 26, 30),
            ThemeMode::Light => Color32::from_rgb(228, 228, 234),
        };
        let painter = ui.painter_at(rect);
        painter.rect_filled(
            rect,
            CornerRadius::same(4),
            Color32::from_rgba_unmultiplied(slot_bg.r(), slot_bg.g(), slot_bg.b(), alpha),
        );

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
                        Color32::from_rgba_unmultiplied(255, 255, 255, alpha),
                    );
                }
            }
            Some(CachedTex::Failed) => {
                painter.text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    "unreadable",
                    egui::FontId::proportional(14.0),
                    Color32::from_rgb(220, 100, 100),
                );
            }
            _ => {
                painter.text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    "...",
                    egui::FontId::proportional(14.0),
                    Color32::GRAY,
                );
            }
        }

        if item.is_favorite() {
            painter.rect_stroke(
                rect.shrink(2.0),
                CornerRadius::same(4),
                Stroke::new(3.0, Color32::from_rgb(245, 195, 50)),
                egui::StrokeKind::Inside,
            );
            painter.text(
                rect.left_top() + Vec2::new(6.0, 4.0),
                Align2::LEFT_TOP,
                "★ FAV",
                egui::FontId::proportional(13.0),
                Color32::from_rgb(245, 195, 50),
            );
        } else if item.is_kept() {
            painter.rect_stroke(
                rect.shrink(2.0),
                CornerRadius::same(4),
                Stroke::new(3.0, Color32::from_rgb(60, 220, 90)),
                egui::StrokeKind::Inside,
            );
            painter.text(
                rect.left_top() + Vec2::new(6.0, 4.0),
                Align2::LEFT_TOP,
                "KEPT",
                egui::FontId::proportional(13.0),
                Color32::from_rgb(60, 220, 90),
            );
        } else if item.is_trash_flagged() {
            painter.rect_stroke(
                rect.shrink(2.0),
                CornerRadius::same(4),
                Stroke::new(3.0, Color32::from_rgb(225, 65, 65)),
                egui::StrokeKind::Inside,
            );
            painter.text(
                rect.left_top() + Vec2::new(6.0, 4.0),
                Align2::LEFT_TOP,
                "TRASH",
                egui::FontId::proportional(13.0),
                Color32::from_rgb(225, 65, 65),
            );
        } else if is_doomed {
            painter.rect_stroke(
                rect.shrink(1.0),
                CornerRadius::same(4),
                Stroke::new(2.0, Color32::from_rgb(210, 50, 50)),
                egui::StrokeKind::Inside,
            );
        } else if is_focus {
            painter.rect_stroke(
                rect.shrink(1.0),
                CornerRadius::same(4),
                Stroke::new(1.5, Color32::from_rgb(80, 150, 220)),
                egui::StrokeKind::Inside,
            );
        }

        if !item.peculiarities.is_empty() {
            let has_warn = item.peculiarities.iter().any(|p| p.starts_with('⚠'));
            let badge_color = if has_warn {
                Color32::from_rgb(255, 165, 60)
            } else {
                Color32::from_rgb(100, 200, 240)
            };
            let badge_txt = if has_warn { "⚠ META" } else { "ℹ META" };
            painter.text(
                rect.right_top() + Vec2::new(-6.0, 4.0),
                Align2::RIGHT_TOP,
                badge_txt,
                egui::FontId::proportional(12.0),
                badge_color,
            );
        }

        let keep_key = self.app_cfg.hotkeys.keep.clone();
        let fav_key = self.app_cfg.hotkeys.favorite.clone();
        let zoom_key = self.app_cfg.hotkeys.zoom.clone();
        let click_action = if self.app_cfg.reverse_polarity {
            "Flag Trash"
        } else {
            "Keep"
        };
        resp.on_hover_ui(|ui| {
            ui.label(RichText::new(&item.name).strong());
            let dims = match (item.width, item.height) {
                (Some(w), Some(h)) => format!("{w}×{h}  |  "),
                _ => String::new(),
            };
            ui.label(format!(
                "{dims}{:.1} KB  |  {}",
                item.size as f64 / 1024.0,
                item.host
            ));
            for p in &item.peculiarities {
                ui.colored_label(Color32::from_rgb(240, 195, 95), p);
            }
            if !item.url.is_empty() {
                ui.label(RichText::new(&item.url).small().weak());
            }
            ui.label(
                RichText::new(format!(
                    "Click / {keep_key}: {click_action}  |  {fav_key}: ★ Fav  |  Right-click / {zoom_key}: Zoom"
                ))
                .small(),
            );
        });
    }

    fn draw_lightbox(&mut self, ctx: &egui::Context) {
        let Some(item) = self.lightbox.clone() else {
            return;
        };

        let screen = ctx.screen_rect();
        let card_rect = screen.shrink(28.0);
        let inner_rect = card_rect.shrink(12.0);
        let mut close_requested = false;
        let mut toggle_keep_requested = false;
        let mut toggle_fav_requested = false;

        Area::new(Id::new("lightbox_overlay"))
            .fixed_pos(Pos2::ZERO)
            .order(Order::Foreground)
            .show(ctx, |ui| {
                // Full-screen dim backdrop (clicking outside card closes)
                let bg_resp = ui.allocate_rect(screen, Sense::click());
                ui.painter()
                    .rect_filled(screen, CornerRadius::ZERO, Color32::from_black_alpha(225));
                if bg_resp.clicked() {
                    if let Some(pos) = bg_resp.interact_pointer_pos() {
                        if !card_rect.contains(pos) {
                            close_requested = true;
                        }
                    }
                }

                // Centered card surface
                let card_bg = match self.app_cfg.theme {
                    ThemeMode::PitchBlack => Color32::from_rgb(10, 10, 13),
                    ThemeMode::Dark => Color32::from_rgb(22, 22, 26),
                    ThemeMode::Light => Color32::from_rgb(245, 245, 248),
                };
                ui.painter().rect_filled(card_rect, CornerRadius::same(8), card_bg);
                ui.painter().rect_stroke(
                    card_rect,
                    CornerRadius::same(8),
                    Stroke::new(1.0, Color32::from_rgb(55, 58, 70)),
                    egui::StrokeKind::Inside,
                );

                ui.scope_builder(UiBuilder::new().max_rect(inner_rect), |ui| {
                    // Compact top bar at the TOP of the centered lightbox
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("🔍 {}", item.name)).strong());
                        let label = if self.app_cfg.reverse_polarity {
                            if item.is_trash_flagged() {
                                "🗑 Flagged Trash (K)"
                            } else {
                                "🗑 Flag Trash (K)"
                            }
                        } else if item.is_kept() && !item.is_favorite() {
                            "✅ KEPT (K)"
                        } else {
                            "⭐ Keep (K)"
                        };
                        if ui.button(label).clicked() {
                            toggle_keep_requested = true;
                        }
                        let fav_label = if item.is_favorite() {
                            "★ FAVORITE"
                        } else {
                            "☆ Fav"
                        };
                        if ui.button(fav_label).clicked() {
                            toggle_fav_requested = true;
                        }
                        if !item.url.is_empty() {
                            if ui.button("📋 Copy URL").clicked() {
                                ctx.copy_text(item.url.clone());
                                self.status_msg = "Copied original URL to clipboard.".to_string();
                            }
                            if ui.button("🌐 Wayback").clicked() {
                                let wb = format!("https://web.archive.org/web/*/{}", item.url);
                                ctx.open_url(OpenUrl::new_tab(wb));
                            }
                        }
                        ui.label(format!("{:.1} KB  |  {}", item.size as f64 / 1024.0, item.host));

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("✖ Close (Esc)").clicked() {
                                close_requested = true;
                            }
                        });
                    });
                    if !item.url.is_empty() {
                        ui.label(RichText::new(&item.url).small().weak());
                    }
                    if !item.peculiarities.is_empty() {
                        ui.horizontal_wrapped(|ui| {
                            for p in &item.peculiarities {
                                ui.colored_label(Color32::from_rgb(240, 195, 95), p);
                            }
                        });
                    }
                    ui.separator();

                    // Remaining space strictly bounded inside inner_rect
                    let avail = ui.available_rect_before_wrap();
                    let _ = ui.allocate_rect(avail, Sense::hover());
                    let active_path = item.active_path().clone();

                    if let Some(CachedTex::Ready {
                        textures,
                        orig_dims,
                    }) = self.images.get_or_load(&active_path, true)
                    {
                        let idx = if textures.len() > 1 {
                            ctx.request_repaint_after(Duration::from_millis(60));
                            let total_ms: u128 =
                                textures.iter().map(|(_, d)| d.as_millis().max(20)).sum();
                            let now_ms = SystemTime::now()
                                .duration_since(UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_millis();
                            let t = now_ms % total_ms.max(1);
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
                            let scale =
                                (avail.width() / tsize.x).min(avail.height() / tsize.y).min(2.0);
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
                                    avail.left_bottom() + Vec2::new(8.0, -6.0),
                                    Align2::LEFT_BOTTOM,
                                    format!("{w}×{h} px"),
                                    egui::FontId::proportional(13.0),
                                    Color32::LIGHT_GRAY,
                                );
                            }
                        }
                    } else if matches!(
                        self.images.get_or_load(&active_path, true),
                        Some(CachedTex::Failed)
                    ) {
                        ui.painter().text(
                            avail.center(),
                            Align2::CENTER_CENTER,
                            "Could not decode full image",
                            egui::FontId::proportional(16.0),
                            Color32::from_rgb(220, 100, 100),
                        );
                    } else {
                        ui.painter().text(
                            avail.center(),
                            Align2::CENTER_CENTER,
                            "Loading full-res...",
                            egui::FontId::proportional(16.0),
                            Color32::GRAY,
                        );
                    }
                });
            });

        if toggle_keep_requested {
            self.toggle_keep(&item.original_path);
        }
        if toggle_fav_requested {
            self.toggle_favorite(&item.original_path);
        }
        if close_requested {
            self.lightbox = None;
        self.doc_viewer = None;
        }
    }

    fn draw_hotkeys_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Keyboard Shortcuts & Rebinding");
            ui.separator();
            if ui.button("↺ Reset Defaults").clicked() {
                self.app_cfg.hotkeys = Default::default();
                self.app_cfg.save();
                self.rebinding = None;
                self.status_msg = "Hotkeys reset to defaults.".to_string();
            }
        });
        ui.label(
            RichText::new(
                "Click Rebind on any action and press a new key (press Esc to cancel). Changes save automatically.",
            )
            .weak(),
        );
        ui.separator();

        egui::ScrollArea::vertical().show(ui, |ui| {
            egui::Grid::new("hotkeys_grid")
                .num_columns(4)
                .spacing([18.0, 8.0])
                .striped(true)
                .show(ui, |ui| {
                    ui.label(RichText::new("Action").strong());
                    ui.label(RichText::new("Key").strong());
                    ui.label(RichText::new("Rebind").strong());
                    ui.label(RichText::new("Notes").strong());
                    ui.end_row();

                    for &action in HotkeyAction::ALL {
                        ui.label(action.label());

                        let current_key = self.app_cfg.hotkeys.get(action).to_string();
                        ui.label(
                            RichText::new(format!(" [ {current_key} ] "))
                                .monospace()
                                .color(Color32::from_rgb(130, 185, 245)),
                        );

                        if self.rebinding == Some(action) {
                            ui.label(
                                RichText::new("Press any key... (Esc cancels)")
                                    .color(Color32::from_rgb(240, 190, 80)),
                            );
                        } else if ui.button("Rebind").clicked() {
                            self.rebinding = Some(action);
                        }

                        ui.label(RichText::new(action.notes()).small().weak());
                        ui.end_row();
                    }
                });
        });
    }

    fn draw_sounds_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Action Sound Effects");
        ui.label(
            RichText::new(
                "Assign external .wav / .ogg / .mp3 / .flac files (or folders) to any action. Multiple clips per action are picked at random and overlap cleanly with music.",
            )
            .weak(),
        );
        ui.separator();

        let mut cfg_changed = false;
        let mut reload_needed = false;

        ui.horizontal_wrapped(|ui| {
            if ui
                .checkbox(&mut self.app_cfg.sfx_muted, "🔇 Mute All SFX")
                .changed()
            {
                cfg_changed = true;
            }
            ui.separator();
            ui.label("Volume:");
            if ui
                .add(egui::Slider::new(&mut self.app_cfg.sfx_volume, 0.0..=1.5).show_value(true))
                .changed()
            {
                cfg_changed = true;
            }
            if ui.button("▶ Test Selected Action").clicked() {
                self.audio_player
                    .play_event(self.selected_sfx_event, self.app_cfg.sfx_volume);
            }
        });

        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Action:").strong());
            for &ev in SfxEvent::ALL {
                let count = self
                    .audio_player
                    .banks
                    .get(&ev)
                    .map(|v| v.len())
                    .unwrap_or(0);
                let label = if count > 0 {
                    format!("{} ({count})", ev.label())
                } else {
                    ev.label().to_string()
                };
                if ui
                    .selectable_label(self.selected_sfx_event == ev, label)
                    .clicked()
                {
                    self.selected_sfx_event = ev;
                }
            }
        });

        let active_ev = self.selected_sfx_event;
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            if ui.button("➕ Add Sound File(s)...").clicked() {
                if let Some(files) = rfd::FileDialog::new()
                    .add_filter("Audio files", &["wav", "ogg", "mp3", "flac"])
                    .pick_files()
                {
                    let bank = self.app_cfg.sound_banks.get_mut(active_ev);
                    for f in files {
                        if !bank.contains(&f) {
                            bank.push(f);
                        }
                    }
                    cfg_changed = true;
                    reload_needed = true;
                }
            }
            if ui.button("📂 Add Sound Folder...").clicked() {
                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                    let bank = self.app_cfg.sound_banks.get_mut(active_ev);
                    if !bank.contains(&dir) {
                        bank.push(dir);
                    }
                    cfg_changed = true;
                    reload_needed = true;
                }
            }
            if ui.button("🔄 Reload Sounds").clicked() {
                reload_needed = true;
            }
            if !self.app_cfg.sound_banks.get(active_ev).is_empty()
                && ui.button("🗑 Clear Action Paths").clicked()
            {
                self.app_cfg.sound_banks.get_mut(active_ev).clear();
                cfg_changed = true;
                reload_needed = true;
            }
        });

        if reload_needed {
            self.sfx_errors = self.audio_player.load_all_sfx(&self.app_cfg.sound_banks);
            self.status_msg = format!(
                "Loaded {} sound clip(s) across all actions.",
                self.audio_player.total_sfx_count()
            );
        }
        if cfg_changed {
            self.app_cfg.save();
        }

        if !self.sfx_errors.is_empty() {
            ui.add_space(4.0);
            for err in &self.sfx_errors {
                ui.colored_label(Color32::from_rgb(230, 110, 110), format!("⚠ {err}"));
            }
        }

        ui.separator();
        ui.vertical(|ui| {
            ui.label(RichText::new(format!("Paths for {}:", active_ev.label())).strong());
            let paths = self.app_cfg.sound_banks.get(active_ev).clone();
            if paths.is_empty() {
                let msg = if active_ev == SfxEvent::ConveyorStep {
                    "None set — auto-scanning current folder / exe folder for conveyor* audio files."
                } else {
                    "None set — add file(s) or a folder above to enable random SFX for this action."
                };
                ui.label(RichText::new(msg).small().weak());
            } else {
                let mut remove_idx = None;
                for (idx, p) in paths.iter().enumerate() {
                    ui.horizontal(|ui| {
                        if ui.small_button("✖").clicked() {
                            remove_idx = Some(idx);
                        }
                        ui.label(p.display().to_string());
                    });
                }
                if let Some(idx) = remove_idx {
                    self.app_cfg.sound_banks.get_mut(active_ev).remove(idx);
                    self.app_cfg.save();
                    self.sfx_errors = self.audio_player.load_all_sfx(&self.app_cfg.sound_banks);
                }
            }
        });

        ui.separator();
        let clips = self
            .audio_player
            .banks
            .get(&active_ev)
            .cloned()
            .unwrap_or_default();
        ui.label(RichText::new(format!("Loaded Clips for {} ({}):", active_ev.label(), clips.len())).strong());
        egui::ScrollArea::vertical().show(ui, |ui| {
            let mut preview_idx = None;
            for (idx, clip) in clips.iter().enumerate() {
                ui.horizontal(|ui| {
                    if ui.small_button("▶").clicked() {
                        preview_idx = Some(idx);
                    }
                    ui.label(&clip.name);
                    ui.label(RichText::new(clip.path.display().to_string()).small().weak());
                });
            }
            if let Some(idx) = preview_idx {
                self.audio_player
                    .play_event_index(active_ev, idx, self.app_cfg.sfx_volume);
            }
        });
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

        if cat == Category::Video {
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        !self.thumb_reinit_busy,
                        egui::Button::new(if self.thumb_reinit_busy {
                            "⏳ Reinitializing Thumbnails..."
                        } else {
                            "🔄 Reinit Thumbnails"
                        }),
                    )
                    .on_hover_text(
                        "Regenerate missing or broken video thumbnails via FFmpeg (also re-attaches after reloading a folder)",
                    )
                    .clicked()
                {
                    self.reinit_video_thumbs();
                }
                ui.label(
                    RichText::new(format!("{} video(s)", items.len()))
                        .small()
                        .weak(),
                );
            });
            ui.separator();
        }

        let mut keep_req: Option<PathBuf> = None;
        let mut fav_req: Option<PathBuf> = None;
        let mut trash_req: Option<PathBuf> = None;
        let mut preview_doc_req: Option<LootItem> = None;
        let mut play_audio_req: Option<PathBuf> = None;
        let mut stop_audio = false;

        egui::ScrollArea::vertical().show(ui, |ui| {
            for item in &items {
                ui.group(|ui| {
                    ui.horizontal(|ui| {
                        if cat == Category::Video {
                            let (thumb_rect, _) =
                                ui.allocate_exact_size(Vec2::new(120.0, 68.0), Sense::hover());
                            let p = ui.painter_at(thumb_rect);
                            p.rect_filled(
                                thumb_rect,
                                CornerRadius::same(4),
                                Color32::from_rgb(16, 16, 20),
                            );
                            if let Some(tp) = &item.thumb_path {
                                match self.images.get_or_load(tp, false) {
                                    Some(CachedTex::Ready { textures, .. }) => {
                                        if let Some((tex, _)) = textures.first() {
                                            let ts = tex.size_vec2();
                                            let sc = (thumb_rect.width() / ts.x)
                                                .min(thumb_rect.height() / ts.y);
                                            let ir = Rect::from_center_size(
                                                thumb_rect.center(),
                                                ts * sc,
                                            );
                                            p.image(
                                                tex.id(),
                                                ir,
                                                Rect::from_min_max(
                                                    Pos2::ZERO,
                                                    Pos2::new(1.0, 1.0),
                                                ),
                                                Color32::WHITE,
                                            );
                                        }
                                    }
                                    Some(CachedTex::Failed) => {
                                        p.text(
                                            thumb_rect.center(),
                                            Align2::CENTER_CENTER,
                                            "bad thumb",
                                            egui::FontId::proportional(11.0),
                                            Color32::from_rgb(200, 100, 100),
                                        );
                                    }
                                    _ => {
                                        p.text(
                                            thumb_rect.center(),
                                            Align2::CENTER_CENTER,
                                            "...",
                                            egui::FontId::proportional(12.0),
                                            Color32::GRAY,
                                        );
                                    }
                                }
                            } else {
                                p.text(
                                    thumb_rect.center(),
                                    Align2::CENTER_CENTER,
                                    "no thumb",
                                    egui::FontId::proportional(11.0),
                                    Color32::DARK_GRAY,
                                );
                            }
                        }

                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&item.name).strong());
                                ui.label(format!(
                                    "({:.1} KB | {})",
                                    item.size as f64 / 1024.0,
                                    item.host
                                ));
                                if item.is_favorite() {
                                    ui.colored_label(Color32::from_rgb(245, 195, 50), "★ FAV");
                                } else if item.is_kept() {
                                    ui.colored_label(Color32::from_rgb(60, 220, 90), "KEPT");
                                }
                            });
                            if let Some(peek) = &item.archive_peek {
                                ui.label(RichText::new(peek).color(Color32::LIGHT_BLUE));
                            }
                            if !item.url.is_empty() {
                                ui.label(RichText::new(&item.url).small().weak());
                            }
                            ui.horizontal(|ui| {
                                if ui
                                    .button(if item.is_kept() && !item.is_favorite() {
                                        "Undo Keep"
                                    } else {
                                        "⭐ Keep"
                                    })
                                    .clicked()
                                {
                                    keep_req = Some(item.original_path.clone());
                                }
                                if ui
                                    .button(if item.is_favorite() {
                                        "★ Unfav"
                                    } else {
                                        "☆ Fav"
                                    })
                                    .clicked()
                                {
                                    fav_req = Some(item.original_path.clone());
                                }
                                if ui
                                    .add_enabled(
                                        !self.safe_mode,
                                        egui::Button::new(
                                            RichText::new("🗑 Trash").color(if self.safe_mode {
                                                Color32::GRAY
                                            } else {
                                                Color32::from_rgb(235, 110, 110)
                                            }),
                                        ),
                                    )
                                    .on_hover_text(if self.safe_mode {
                                        "Disabled in Safe Mode"
                                    } else {
                                        "Send this file to the Recycle Bin"
                                    })
                                    .clicked()
                                {
                                    trash_req = Some(item.original_path.clone());
                                }
                                if cat == Category::Documents {
                                    if ui.button("📖 Preview Safely").clicked() {
                                        preview_doc_req = Some(item.clone());
                                    }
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
        if let Some(orig) = fav_req {
            self.toggle_favorite(&orig);
        }
        if let Some(orig) = trash_req {
            self.trash_list_item(cat, &orig);
        }
        if let Some(doc) = preview_doc_req {
            let preview = preview_document(doc.active_path());
            self.doc_viewer = Some((doc, preview));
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

    fn trash_list_item(&mut self, cat: Category, target_orig: &Path) {
        if self.safe_mode {
            return;
        }
        let list = match cat {
            Category::Video => &mut self.videos,
            Category::Audio => &mut self.audios,
            Category::Documents => &mut self.docs,
            Category::Archives => &mut self.archives,
            _ => return,
        };
        if let Some(pos) = list.iter().position(|i| i.original_path == target_orig) {
            let item = list.remove(pos);
            if self.audio_player.current_path.as_deref() == Some(item.active_path().as_path()) {
                self.audio_player.stop();
            }
            if item.is_favorite() {
                self.fav_count = self.fav_count.saturating_sub(1);
            } else if item.is_kept() {
                self.kept_count = self.kept_count.saturating_sub(1);
            }
            self.trashed_count += 1;
            self.play_sfx(SfxEvent::Trash);
            self.trash_worker.enqueue(item.active_path().clone());
            self.status_msg = format!("Sent {} to Recycle Bin.", item.name);
        }
    }

    fn reinit_video_thumbs(&mut self) {
        let Some(wd) = self.work_dir.clone() else {
            return;
        };
        if self.thumb_reinit_busy || self.videos.is_empty() {
            return;
        }
        let thumb_dir = wd.join("_thumbs");
        let jobs: Vec<(PathBuf, PathBuf, String)> = self
            .videos
            .iter()
            .map(|v| {
                if let Some(tp) = &v.thumb_path {
                    self.images.invalidate(tp);
                }
                (
                    v.original_path.clone(),
                    v.active_path().clone(),
                    thumb_key_for_item(v),
                )
            })
            .collect();

        let (tx, rx) = mpsc::channel();
        self.thumb_rx = Some(rx);
        self.thumb_reinit_busy = true;
        self.status_msg = format!("Regenerating thumbnails for {} video(s)...", jobs.len());

        thread::spawn(move || {
            for (orig, active, key) in jobs {
                // Remove old 0-byte or stale thumb if present
                let candidate = thumb_dir.join(format!("{key}.jpg"));
                if candidate.exists()
                    && !candidate.metadata().map(|m| m.len() > 0).unwrap_or(false)
                {
                    let _ = std::fs::remove_file(&candidate);
                }
                let res = generate_ffmpeg_thumb(&active, &thumb_dir, &key);
                if tx.send((orig, res)).is_err() {
                    break;
                }
            }
            // Sentinel empty path to signal completion
            let _ = tx.send((PathBuf::new(), None));
        });
    }

    fn poll_thumb_jobs(&mut self) {
        let mut done = false;
        if let Some(rx) = &self.thumb_rx {
            while let Ok((orig, thumb)) = rx.try_recv() {
                if orig.as_os_str().is_empty() {
                    done = true;
                    break;
                }
                if let Some(tp) = &thumb {
                    self.images.invalidate(tp);
                }
                if let Some(v) = self.videos.iter_mut().find(|v| v.original_path == orig) {
                    v.thumb_path = thumb;
                }
            }
        }
        if done {
            self.thumb_rx = None;
            self.thumb_reinit_busy = false;
            self.status_msg = "Video thumbnails reinitialized.".to_string();
        }
    }

    fn draw_doc_viewer(&mut self, ctx: &egui::Context) {
        let Some((item, preview)) = self.doc_viewer.take() else {
            return;
        };

        let screen = ctx.screen_rect();
        let card_rect = screen.shrink(32.0);
        let inner_rect = card_rect.shrink(14.0);
        let mut close_requested = false;
        let mut keep_req = false;
        let mut fav_req = false;
        let mut trash_req = false;

        Area::new(Id::new("doc_viewer_overlay"))
            .fixed_pos(Pos2::ZERO)
            .order(Order::Foreground)
            .show(ctx, |ui| {
                let bg_resp = ui.allocate_rect(screen, Sense::click());
                ui.painter()
                    .rect_filled(screen, CornerRadius::ZERO, Color32::from_black_alpha(225));
                if bg_resp.clicked() {
                    if let Some(pos) = bg_resp.interact_pointer_pos() {
                        if !card_rect.contains(pos) {
                            close_requested = true;
                        }
                    }
                }

                let card_bg = match self.app_cfg.theme {
                    ThemeMode::PitchBlack => Color32::from_rgb(10, 10, 13),
                    ThemeMode::Dark => Color32::from_rgb(22, 22, 26),
                    ThemeMode::Light => Color32::from_rgb(245, 245, 248),
                };
                ui.painter().rect_filled(card_rect, CornerRadius::same(8), card_bg);
                ui.painter().rect_stroke(
                    card_rect,
                    CornerRadius::same(8),
                    Stroke::new(1.0, Color32::from_rgb(55, 58, 70)),
                    egui::StrokeKind::Inside,
                );

                ui.scope_builder(UiBuilder::new().max_rect(inner_rect), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(format!("📖 {}", item.name)).strong());
                        ui.label(RichText::new(&preview.kind).small().weak());

                        if ui
                            .button(if item.is_kept() && !item.is_favorite() {
                                "✅ KEPT"
                            } else {
                                "⭐ Keep"
                            })
                            .clicked()
                        {
                            keep_req = true;
                        }
                        if ui
                            .button(if item.is_favorite() {
                                "★ FAVORITE"
                            } else {
                                "☆ Fav"
                            })
                            .clicked()
                        {
                            fav_req = true;
                        }
                        if ui
                            .add_enabled(
                                !self.safe_mode,
                                egui::Button::new(
                                    RichText::new("🗑 Trash").color(Color32::from_rgb(235, 110, 110)),
                                ),
                            )
                            .clicked()
                        {
                            trash_req = true;
                        }
                        if ui.button("📋 Copy Text").clicked() {
                            ctx.copy_text(preview.text.clone());
                            self.status_msg = "Copied extracted document text.".to_string();
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("✖ Close (Esc)").clicked() {
                                close_requested = true;
                            }
                        });
                    });

                    if !item.url.is_empty() {
                        ui.label(RichText::new(&item.url).small().weak());
                    }
                    if !preview.warnings.is_empty() {
                        ui.horizontal_wrapped(|ui| {
                            for w in &preview.warnings {
                                ui.colored_label(Color32::from_rgb(255, 170, 70), w);
                            }
                        });
                    }
                    ui.separator();

                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let mut text_ro = preview.text.as_str();
                            ui.add(
                                egui::TextEdit::multiline(&mut text_ro)
                                    .desired_width(f32::INFINITY)
                                    .font(egui::TextStyle::Monospace),
                            );
                        });
                });
            });

        if trash_req {
            self.trash_list_item(Category::Documents, &item.original_path);
            return;
        }
        if !close_requested {
            self.doc_viewer = Some((item.clone(), preview));
        }
        if keep_req {
            self.toggle_keep(&item.original_path);
            if let Some((ref mut d, _)) = self.doc_viewer {
                if let Some(updated) = self
                    .docs
                    .iter()
                    .find(|x| x.original_path == d.original_path)
                    .cloned()
                {
                    *d = updated;
                }
            }
        }
        if fav_req {
            self.toggle_favorite(&item.original_path);
            if let Some((ref mut d, _)) = self.doc_viewer {
                if let Some(updated) = self
                    .docs
                    .iter()
                    .find(|x| x.original_path == d.original_path)
                    .cloned()
                {
                    *d = updated;
                }
            }
        }
    }
}

impl eframe::App for StorageWarsApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.theme_applied {
            self.app_cfg.theme.apply(ctx);
            self.theme_applied = true;
        }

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
        self.poll_thumb_jobs();
        let discovered_meta = self.images.poll(ctx);
        for (path, meta) in discovered_meta {
            for slot in self.belt.iter_mut() {
                if let Some(item) = slot {
                    if item.active_path() == &path && item.peculiarities.is_empty() {
                        item.peculiarities = meta.clone();
                    }
                }
            }
            for item in self.remaining.iter_mut() {
                if item.active_path() == &path && item.peculiarities.is_empty() {
                    item.peculiarities = meta.clone();
                }
            }
            if let Some(lb) = &mut self.lightbox {
                if lb.active_path() == &path && lb.peculiarities.is_empty() {
                    lb.peculiarities = meta;
                }
            }
        }
        self.handle_keys(ctx);

        if self.belt_anim > 0.0 {
            let slide_dur = (self.interval_secs * 0.45).min(0.16);
            self.belt_anim = (self.belt_anim - dt / slide_dur.max(0.05)).max(0.0);
            if self.belt_anim == 0.0 {
                self.departing_item = None;
            }
            ctx.request_repaint();
        }

        if !self.paused
            && self.active_tab == ActiveTab::Loot(Category::Images)
            && self.has_belt_items()
        {
            self.elapsed_secs += dt;
            if self.elapsed_secs >= self.interval_secs {
                self.advance_one();
            }
            ctx.request_repaint_after(Duration::from_millis(40));
        } else if self.extracting {
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        self.draw_top_bar(ctx);
        self.draw_settings_window(ctx);

        let hk = &self.app_cfg.hotkeys;
        let hint = format!(
            "{} pause | {} step | {} keep | {} undo | {}/{} speed | {} zoom | see Hotkeys tab",
            hk.pause, hk.step, hk.keep, hk.undo, hk.faster, hk.slower, hk.zoom
        );
        egui::TopBottomPanel::bottom("bottom_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(&self.status_msg);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new(hint).small().weak());
                });
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| match self.active_tab {
            ActiveTab::Loot(Category::Images) => self.draw_images_tab(ui),
            ActiveTab::Loot(cat) => self.draw_list_tab(ui, cat),
            ActiveTab::Hotkeys => self.draw_hotkeys_tab(ui),
            ActiveTab::Sounds => self.draw_sounds_tab(ui),
        });

        self.draw_lightbox(ctx);
        self.draw_doc_viewer(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Synchronous flush on exit so pending Recycle Bin deletes finish before process ends
        while let Some(batch) = self.undo_stack.pop_front() {
            if !self.safe_mode {
                for item in batch {
                    if !item.is_kept() {
                        let _ = crate::media::send_to_trash(item.active_path());
                    }
                }
            }
        }
        if let Some(cancel) = self.extract_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.app_cfg.save();
    }
}

fn build_belt_slot_rects(area: Rect) -> [Rect; 5] {
    let weights = [0.10_f32, 0.17, 0.42, 0.17, 0.10];
    let heights = [0.34_f32, 0.56, 0.90, 0.56, 0.34];
    let gap = 10.0;
    let usable_w = (area.width() - gap * 4.0).max(200.0);
    let mut x = area.left();
    let cy = area.center().y;
    let mut out = [Rect::NOTHING; 5];
    for i in 0..5 {
        let w = usable_w * weights[i];
        let h = area.height() * heights[i];
        out[i] = Rect::from_center_size(Pos2::new(x + w / 2.0, cy), Vec2::new(w, h));
        x += w + gap;
    }
    out
}

fn lerp_rect(a: Rect, b: Rect, t: f32) -> Rect {
    let center = a.center().lerp(b.center(), t);
    let sa = a.size();
    let sb = b.size();
    let size = sa + (sb - sa) * t;
    Rect::from_center_size(center, size)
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
