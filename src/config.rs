use std::fs;
use std::path::PathBuf;

use egui::{Color32, CornerRadius, Key, Stroke, Visuals};
use serde::{Deserialize, Serialize};

use crate::types::ExtractConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeMode {
    PitchBlack,
    Dark,
    Light,
}

impl ThemeMode {
    pub fn label(self) -> &'static str {
        match self {
            ThemeMode::PitchBlack => "🌙 Pitch Black",
            ThemeMode::Dark => "🌑 Dark",
            ThemeMode::Light => "☀ Light",
        }
    }

    pub fn next(self) -> Self {
        match self {
            ThemeMode::PitchBlack => ThemeMode::Dark,
            ThemeMode::Dark => ThemeMode::Light,
            ThemeMode::Light => ThemeMode::PitchBlack,
        }
    }

    pub fn apply(self, ctx: &egui::Context) {
        match self {
            ThemeMode::PitchBlack => {
                let mut v = Visuals::dark();
                v.panel_fill = Color32::from_rgb(7, 7, 9);
                v.window_fill = Color32::from_rgb(11, 11, 14);
                v.extreme_bg_color = Color32::from_rgb(3, 3, 4);
                v.faint_bg_color = Color32::from_rgb(14, 14, 18);
                v.code_bg_color = Color32::from_rgb(12, 12, 16);
                v.override_text_color = Some(Color32::from_rgb(196, 200, 208));

                v.widgets.noninteractive.bg_fill = Color32::from_rgb(11, 11, 14);
                v.widgets.noninteractive.weak_bg_fill = Color32::from_rgb(11, 11, 14);
                v.widgets.noninteractive.bg_stroke =
                    Stroke::new(1.0, Color32::from_rgb(28, 28, 35));
                v.widgets.noninteractive.fg_stroke =
                    Stroke::new(1.0, Color32::from_rgb(176, 180, 190));

                v.widgets.inactive.bg_fill = Color32::from_rgb(18, 18, 23);
                v.widgets.inactive.weak_bg_fill = Color32::from_rgb(16, 16, 21);
                v.widgets.inactive.bg_stroke =
                    Stroke::new(1.0, Color32::from_rgb(36, 36, 46));
                v.widgets.inactive.fg_stroke =
                    Stroke::new(1.0, Color32::from_rgb(186, 190, 200));

                v.widgets.hovered.bg_fill = Color32::from_rgb(28, 28, 36);
                v.widgets.hovered.weak_bg_fill = Color32::from_rgb(28, 28, 36);
                v.widgets.hovered.bg_stroke =
                    Stroke::new(1.0, Color32::from_rgb(70, 74, 92));
                v.widgets.hovered.fg_stroke =
                    Stroke::new(1.5, Color32::from_rgb(220, 224, 232));

                v.widgets.active.bg_fill = Color32::from_rgb(38, 38, 50);
                v.widgets.active.weak_bg_fill = Color32::from_rgb(38, 38, 50);
                v.widgets.active.bg_stroke =
                    Stroke::new(1.0, Color32::from_rgb(95, 110, 145));

                v.selection.bg_fill = Color32::from_rgb(32, 58, 92);
                v.selection.stroke = Stroke::new(1.0, Color32::from_rgb(120, 170, 230));
                v.window_stroke = Stroke::new(1.0, Color32::from_rgb(34, 34, 42));
                v.window_corner_radius = CornerRadius::same(6);
                ctx.set_visuals(v);
            }
            ThemeMode::Dark => ctx.set_visuals(Visuals::dark()),
            ThemeMode::Light => ctx.set_visuals(Visuals::light()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    Pause,
    Step,
    Keep,
    Favorite,
    Undo,
    NukePage,
    Faster,
    Slower,
    Zoom,
    CycleLayout,
    LayoutBelt,
    LayoutGrid3,
    LayoutGrid5,
    CycleSort,
    ReverseSort,
    Mute,
}

impl HotkeyAction {
    pub const ALL: &'static [HotkeyAction] = &[
        HotkeyAction::Pause,
        HotkeyAction::Step,
        HotkeyAction::Keep,
        HotkeyAction::Favorite,
        HotkeyAction::Undo,
        HotkeyAction::NukePage,
        HotkeyAction::Faster,
        HotkeyAction::Slower,
        HotkeyAction::Zoom,
        HotkeyAction::CycleLayout,
        HotkeyAction::LayoutBelt,
        HotkeyAction::LayoutGrid3,
        HotkeyAction::LayoutGrid5,
        HotkeyAction::CycleSort,
        HotkeyAction::ReverseSort,
        HotkeyAction::Mute,
    ];

    pub fn label(self) -> &'static str {
        match self {
            HotkeyAction::Pause => "Pause / Resume Auto-Belt",
            HotkeyAction::Step => "Step Forward (Trash Leftmost)",
            HotkeyAction::Keep => "Keep / Unkeep (or Flag Trash in Reverse Polarity)",
            HotkeyAction::Favorite => "Favorite -> _keepers/favorites/",
            HotkeyAction::Undo => "Undo Last Trash / Rewind",
            HotkeyAction::NukePage => "Nuke Grid Page (Keep Marked)",
            HotkeyAction::Faster => "Speed Up Belt (-0.5s)",
            HotkeyAction::Slower => "Slow Down Belt (+0.5s)",
            HotkeyAction::Zoom => "Toggle Lightbox Zoom",
            HotkeyAction::CycleLayout => "Cycle Layout (Belt / 3x3 / 5x5)",
            HotkeyAction::LayoutBelt => "Switch to Belt (5)",
            HotkeyAction::LayoutGrid3 => "Switch to Grid 3x3",
            HotkeyAction::LayoutGrid5 => "Switch to Grid 5x5",
            HotkeyAction::CycleSort => "Cycle Sort (Size / Name / Host)",
            HotkeyAction::ReverseSort => "Reverse Sort Order",
            HotkeyAction::Mute => "Mute / Unmute Conveyor SFX",
        }
    }

    pub fn notes(self) -> &'static str {
        match self {
            HotkeyAction::Step => "Secondary built-in: N",
            HotkeyAction::Keep => "Or Left-click image; in Lightbox: K",
            HotkeyAction::Favorite => "Always sends to _keepers/favorites/ (even in Reverse Polarity)",
            HotkeyAction::Undo => "Secondary built-in: Z",
            HotkeyAction::NukePage => "Works in 3x3 and 5x5 Grid modes",
            HotkeyAction::Faster => "Or click + in the image HUD",
            HotkeyAction::Slower => "Or click - in the image HUD",
            HotkeyAction::Zoom => "Or Right-click any image; Esc closes",
            _ => "",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    pub pause: String,
    pub step: String,
    pub keep: String,
    pub favorite: String,
    pub undo: String,
    pub nuke_page: String,
    pub faster: String,
    pub slower: String,
    pub zoom: String,
    pub cycle_layout: String,
    pub layout_belt: String,
    pub layout_grid3: String,
    pub layout_grid5: String,
    pub cycle_sort: String,
    pub reverse_sort: String,
    pub mute: String,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            pause: Key::Space.name().to_string(),
            step: Key::ArrowRight.name().to_string(),
            keep: Key::ArrowDown.name().to_string(),
            favorite: Key::ArrowUp.name().to_string(),
            undo: Key::ArrowLeft.name().to_string(),
            nuke_page: Key::Enter.name().to_string(),
            faster: Key::Equals.name().to_string(),
            slower: Key::Minus.name().to_string(),
            zoom: Key::F.name().to_string(),
            cycle_layout: Key::G.name().to_string(),
            layout_belt: Key::Num1.name().to_string(),
            layout_grid3: Key::Num2.name().to_string(),
            layout_grid5: Key::Num3.name().to_string(),
            cycle_sort: Key::S.name().to_string(),
            reverse_sort: Key::R.name().to_string(),
            mute: Key::M.name().to_string(),
        }
    }
}

impl Hotkeys {
    pub fn get(&self, action: HotkeyAction) -> &str {
        match action {
            HotkeyAction::Pause => &self.pause,
            HotkeyAction::Step => &self.step,
            HotkeyAction::Keep => &self.keep,
            HotkeyAction::Favorite => &self.favorite,
            HotkeyAction::Undo => &self.undo,
            HotkeyAction::NukePage => &self.nuke_page,
            HotkeyAction::Faster => &self.faster,
            HotkeyAction::Slower => &self.slower,
            HotkeyAction::Zoom => &self.zoom,
            HotkeyAction::CycleLayout => &self.cycle_layout,
            HotkeyAction::LayoutBelt => &self.layout_belt,
            HotkeyAction::LayoutGrid3 => &self.layout_grid3,
            HotkeyAction::LayoutGrid5 => &self.layout_grid5,
            HotkeyAction::CycleSort => &self.cycle_sort,
            HotkeyAction::ReverseSort => &self.reverse_sort,
            HotkeyAction::Mute => &self.mute,
        }
    }

    pub fn set(&mut self, action: HotkeyAction, key: Key) {
        let name = key.name().to_string();
        match action {
            HotkeyAction::Pause => self.pause = name,
            HotkeyAction::Step => self.step = name,
            HotkeyAction::Keep => self.keep = name,
            HotkeyAction::Favorite => self.favorite = name,
            HotkeyAction::Undo => self.undo = name,
            HotkeyAction::NukePage => self.nuke_page = name,
            HotkeyAction::Faster => self.faster = name,
            HotkeyAction::Slower => self.slower = name,
            HotkeyAction::Zoom => self.zoom = name,
            HotkeyAction::CycleLayout => self.cycle_layout = name,
            HotkeyAction::LayoutBelt => self.layout_belt = name,
            HotkeyAction::LayoutGrid3 => self.layout_grid3 = name,
            HotkeyAction::LayoutGrid5 => self.layout_grid5 = name,
            HotkeyAction::CycleSort => self.cycle_sort = name,
            HotkeyAction::ReverseSort => self.reverse_sort = name,
            HotkeyAction::Mute => self.mute = name,
        }
    }

    pub fn key_for(&self, action: HotkeyAction) -> Option<Key> {
        Key::from_name(self.get(action))
    }

    pub fn pressed(&self, input: &egui::InputState, action: HotkeyAction) -> bool {
        if let Some(k) = self.key_for(action) {
            if input.key_pressed(k) {
                return true;
            }
        }
        // Extra ergonomic aliases for + / =
        if action == HotkeyAction::Faster
            && self.faster == Key::Equals.name()
            && input.key_pressed(Key::Plus)
        {
            return true;
        }
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SfxEvent {
    ConveyorStep,
    Keep,
    Favorite,
    Trash,
    Undo,
    Zoom,
    ExtractDone,
}

impl SfxEvent {
    pub const ALL: &'static [SfxEvent] = &[
        SfxEvent::ConveyorStep,
        SfxEvent::Keep,
        SfxEvent::Favorite,
        SfxEvent::Trash,
        SfxEvent::Undo,
        SfxEvent::Zoom,
        SfxEvent::ExtractDone,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SfxEvent::ConveyorStep => "Conveyor Step",
            SfxEvent::Keep => "Keep / Unkeep",
            SfxEvent::Favorite => "Favorite ★",
            SfxEvent::Trash => "Trash / Nuke",
            SfxEvent::Undo => "Undo",
            SfxEvent::Zoom => "Lightbox Zoom",
            SfxEvent::ExtractDone => "WARC Finished",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundBanks {
    pub conveyor: Vec<PathBuf>,
    pub keep: Vec<PathBuf>,
    pub favorite: Vec<PathBuf>,
    pub trash: Vec<PathBuf>,
    pub undo: Vec<PathBuf>,
    pub zoom: Vec<PathBuf>,
    pub extract_done: Vec<PathBuf>,
}

impl SoundBanks {
    pub fn get(&self, ev: SfxEvent) -> &Vec<PathBuf> {
        match ev {
            SfxEvent::ConveyorStep => &self.conveyor,
            SfxEvent::Keep => &self.keep,
            SfxEvent::Favorite => &self.favorite,
            SfxEvent::Trash => &self.trash,
            SfxEvent::Undo => &self.undo,
            SfxEvent::Zoom => &self.zoom,
            SfxEvent::ExtractDone => &self.extract_done,
        }
    }

    pub fn get_mut(&mut self, ev: SfxEvent) -> &mut Vec<PathBuf> {
        match ev {
            SfxEvent::ConveyorStep => &mut self.conveyor,
            SfxEvent::Keep => &mut self.keep,
            SfxEvent::Favorite => &mut self.favorite,
            SfxEvent::Trash => &mut self.trash,
            SfxEvent::Undo => &mut self.undo,
            SfxEvent::Zoom => &mut self.zoom,
            SfxEvent::ExtractDone => &mut self.extract_done,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub theme: ThemeMode,
    pub hotkeys: Hotkeys,
    pub sound_paths: Vec<PathBuf>,
    pub sound_banks: SoundBanks,
    pub sfx_volume: f32,
    pub sfx_muted: bool,
    pub reverse_polarity: bool,
    pub extract: ExtractConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme: ThemeMode::PitchBlack,
            hotkeys: Hotkeys::default(),
            sound_paths: Vec::new(),
            sound_banks: SoundBanks::default(),
            sfx_volume: 0.75,
            sfx_muted: false,
            reverse_polarity: false,
            extract: ExtractConfig::default(),
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                return dir.join("storagewars_config.json");
            }
        }
        PathBuf::from("storagewars_config.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(mut cfg) = serde_json::from_str::<Self>(&raw) {
                // Migrate legacy sound_paths into sound_banks.conveyor if needed
                if cfg.sound_banks.conveyor.is_empty() && !cfg.sound_paths.is_empty() {
                    cfg.sound_banks.conveyor = cfg.sound_paths.clone();
                }
                return cfg;
            }
        }
        Self::default()
    }

    pub fn save(&self) {
        let path = Self::config_path();
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = fs::write(path, json);
        }
    }
}
