use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Category {
    Images,
    Video,
    Audio,
    Documents,
    Archives,
    Other,
}

impl Category {
    pub fn as_str(self) -> &'static str {
        match self {
            Category::Images => "images",
            Category::Video => "video",
            Category::Audio => "audio",
            Category::Documents => "documents",
            Category::Archives => "archives",
            Category::Other => "other",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Category::Images => "Images",
            Category::Video => "Video",
            Category::Audio => "Audio",
            Category::Documents => "Docs",
            Category::Archives => "Archives",
            Category::Other => "Other",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemMark {
    None,
    Kept,
    Favorite,
    TrashFlag,
}

#[derive(Debug, Clone)]
pub struct LootItem {
    pub path: PathBuf,
    pub original_path: PathBuf,
    pub kept_path: Option<PathBuf>,
    pub mark: ItemMark,
    pub name: String,
    pub url: String,
    pub host: String,
    pub category: Category,
    pub size: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub sha256: String,
    pub archive_peek: Option<String>,
    pub thumb_path: Option<PathBuf>,
    pub risky_flags: Vec<String>,
    pub peculiarities: Vec<String>,
}

impl LootItem {
    pub fn active_path(&self) -> &PathBuf {
        self.kept_path.as_ref().unwrap_or(&self.path)
    }

    pub fn is_kept(&self) -> bool {
        matches!(self.mark, ItemMark::Kept | ItemMark::Favorite)
    }

    pub fn is_favorite(&self) -> bool {
        self.mark == ItemMark::Favorite
    }

    pub fn is_trash_flagged(&self) -> bool {
        self.mark == ItemMark::TrashFlag
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtractConfig {
    pub min_bytes: u64,
    pub max_bytes_mb: u64,
    pub min_image_dim: u32,
    pub max_aspect_ratio: f32,
    pub skip_web_junk: bool,
    pub quarantine_risky: bool,
    pub ffmpeg_thumbs: bool,
    pub trash_warc_with_receipt: bool,
}

impl Default for ExtractConfig {
    fn default() -> Self {
        Self {
            min_bytes: 2048,
            max_bytes_mb: 512,
            min_image_dim: 96,
            max_aspect_ratio: 6.0,
            skip_web_junk: true,
            quarantine_risky: false,
            ffmpeg_thumbs: true,
            trash_warc_with_receipt: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ExtractStats {
    pub bytes_read: u64,
    pub total_bytes: u64,
    pub records: u64,
    pub saved: u64,
    pub quarantined: u64,
    pub dupes: u64,
    pub skipped: u64,
    pub skipped_status: u64,
    pub skipped_junk: u64,
    pub skipped_size: u64,
    pub skipped_dim: u64,
    pub errors: u64,
}

impl ExtractStats {
    pub fn progress_frac(&self) -> f32 {
        if self.total_bytes == 0 {
            0.0
        } else {
            (self.bytes_read as f64 / self.total_bytes as f64).clamp(0.0, 1.0) as f32
        }
    }

    pub fn breakdown(&self) -> String {
        format!(
            "HTTP!=200: {} | web/risky: {} | size: {} | tiny/banner: {}",
            self.skipped_status, self.skipped_junk, self.skipped_size, self.skipped_dim
        )
    }
}

#[derive(Debug, Clone)]
pub enum ExtractEvent {
    Item(LootItem),
    Progress(ExtractStats),
    Finished(ExtractStats),
    Receipt(String),
    Error(String),
}
