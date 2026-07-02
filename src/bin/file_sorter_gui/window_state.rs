//! ウィンドウの位置・サイズをサイドカー JSON に永続化（全 GUI 共通ルール）。

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowState {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Default for WindowState {
    fn default() -> Self {
        Self { x: 200.0, y: 150.0, w: 920.0, h: 640.0 }
    }
}

impl WindowState {
    pub fn sidecar_path() -> PathBuf {
        let dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."));
        dir.join("file_sorter_gui.state.json")
    }

    pub fn load() -> Self {
        std::fs::read_to_string(Self::sidecar_path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let p = Self::sidecar_path();
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let tmp = p.with_extension("json.tmp");
            if std::fs::write(&tmp, s).is_ok() {
                let _ = std::fs::rename(&tmp, &p);
            }
        }
    }
}

#[allow(dead_code)]
fn _unused(_: &Path) {}
