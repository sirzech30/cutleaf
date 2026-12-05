use std::path::PathBuf;

use crate::CutleafWindow;

#[derive(serde::Serialize, serde::Deserialize)]
pub struct AppSettings {
    pub dark_mode: bool,
    pub zoom_percent: i32,
    pub compress_export: bool,
    pub sidebar_open: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            dark_mode: false,
            zoom_percent: 100,
            compress_export: true,
            sidebar_open: true,
        }
    }
}

pub fn settings_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))?;

    #[cfg(not(target_os = "windows"))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;

    Some(base.join("cutleaf").join("settings.json"))
}

pub fn load_settings() -> AppSettings {
    let Some(path) = settings_path() else {
        return AppSettings::default();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return AppSettings::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

pub fn save_settings(win: &CutleafWindow) {
    let Some(path) = settings_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let settings = AppSettings {
        dark_mode: win.get_dark_mode(),
        zoom_percent: win.get_zoom_percent().clamp(50, 250),
        compress_export: win.get_compress_export(),
        sidebar_open: win.get_sidebar_open(),
    };
    if let Ok(json) = serde_json::to_string_pretty(&settings) {
        let _ = std::fs::write(path, json);
    }
}

#[cfg(test)]
mod tests {
    use super::AppSettings;

    #[test]
    fn app_settings_defaults_and_roundtrip() {
        let def = AppSettings::default();
        assert!(!def.dark_mode);
        assert_eq!(def.zoom_percent, 100);
        assert!(def.compress_export);
        assert!(def.sidebar_open);

        let custom = AppSettings {
            dark_mode: true,
            zoom_percent: 125,
            compress_export: false,
            sidebar_open: false,
        };
        let json = serde_json::to_string(&custom).expect("serialize settings");
        let parsed: AppSettings = serde_json::from_str(&json).expect("deserialize settings");
        assert!(parsed.dark_mode);
        assert_eq!(parsed.zoom_percent, 125);
        assert!(!parsed.compress_export);
        assert!(!parsed.sidebar_open);
    }
}
