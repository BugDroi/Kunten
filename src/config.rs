use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub const FORMATS: &[&str] = &["best", "m4a", "mp3", "flac"];
pub const COOKIE_MODES: &[&str] = &["none", "browser", "file"];
pub const COVER_SOURCES: &[&str] = &["ytmusic", "ytdlp", "none"];

pub const SUPPORTED_LANGUAGES: &[&str] = &[
    "ar", "cs", "de", "en", "es", "fi", "fr", "hi", "hu", "it", "ja", "ko", "nl", "no", "pl", "pt",
    "ru", "sv", "tr", "uk", "ur", "zh_CN", "zh_TW",
];
pub const SUPPORTED_LOCATIONS: &[&str] = &[
    "AE", "AR", "AT", "AU", "AZ", "BA", "BD", "BE", "BG", "BH", "BO", "BR", "BY", "CA", "CH", "CL",
    "CO", "CR", "CY", "CZ", "DE", "DK", "DO", "DZ", "EC", "EE", "EG", "ES", "FI", "FR", "GB", "GE",
    "GH", "GR", "GT", "HK", "HN", "HR", "HU", "ID", "IE", "IL", "IN", "IQ", "IS", "IT", "JM", "JO",
    "JP", "KE", "KH", "KR", "KW", "KZ", "LA", "LB", "LI", "LK", "LT", "LU", "LV", "LY", "MA", "ME",
    "MK", "MT", "MX", "MY", "NG", "NI", "NL", "NO", "NP", "NZ", "OM", "PA", "PE", "PG", "PH", "PK",
    "PL", "PR", "PT", "PY", "QA", "RO", "RS", "RU", "SA", "SE", "SG", "SI", "SK", "SN", "SV", "TH",
    "TN", "TR", "TW", "TZ", "UA", "UG", "US", "UY", "VE", "VN", "YE", "ZA", "ZW",
];

pub fn language_label(code: &str) -> String {
    match code {
        "ja" => "日本語".into(),
        "en" => "English".into(),
        "ko" => "한국어".into(),
        "zh_CN" => "简体中文".into(),
        "zh_TW" => "繁體中文".into(),
        "de" => "Deutsch".into(),
        "es" => "Español".into(),
        "fr" => "Français".into(),
        "it" => "Italiano".into(),
        "pt" => "Português".into(),
        "ru" => "Русский".into(),
        "hi" => "हिन्दी".into(),
        "ar" => "العربية".into(),
        "tr" => "Türkçe".into(),
        "cs" => "Čeština".into(),
        "nl" => "Nederlands".into(),
        "pl" => "Polski".into(),
        "sv" => "Svenska".into(),
        other => other.to_string(),
    }
}

pub fn cover_label(code: &str) -> &'static str {
    match code {
        "ytmusic" => "YouTube Music のアルバムアート",
        "ytdlp" => "yt-dlp が付けるサムネイル",
        "none" => "埋め込まない",
        _ => "不明",
    }
}

pub fn default_download_dir() -> String {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    home.join("Music")
        .join("downloads")
        .to_string_lossy()
        .into_owned()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub download_dir: String,
    pub audio_format: String,
    pub cookies_mode: String,
    pub cookies_browser: String,
    pub cookies_file: String,
    pub fallback_without_cookies: bool,
    pub retries: u32,
    pub language: String,
    pub region: String,
    pub cover_source: String,
    /// Python executable used for `python -m yt_dlp`. Empty means auto-detect.
    pub yume_python: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            download_dir: default_download_dir(),
            audio_format: "best".into(),
            cookies_mode: "browser".into(),
            cookies_browser: "chromium".into(),
            cookies_file: String::new(),
            fallback_without_cookies: true,
            retries: 3,
            language: "ja".into(),
            region: "JP".into(),
            cover_source: "ytmusic".into(),
            yume_python: String::new(),
        }
    }
}

impl Config {
    pub fn sanitize(&mut self) {
        if !FORMATS.contains(&self.audio_format.as_str()) {
            self.audio_format = "best".into();
        }
        if !COOKIE_MODES.contains(&self.cookies_mode.as_str()) {
            self.cookies_mode = "none".into();
        }
        if !COVER_SOURCES.contains(&self.cover_source.as_str()) {
            self.cover_source = "ytmusic".into();
        }
        if !SUPPORTED_LANGUAGES.contains(&self.language.as_str()) {
            self.language = "ja".into();
        }
        if !self.region.is_empty() && !SUPPORTED_LOCATIONS.contains(&self.region.as_str()) {
            self.region.clear();
        }
        self.region = self.region.to_uppercase();
    }

    pub fn validate(&self) -> Vec<&'static str> {
        let mut problems = Vec::new();
        if self.download_dir.trim().is_empty() {
            problems.push("download_dir");
        }
        if !FORMATS.contains(&self.audio_format.as_str()) {
            problems.push("audio_format");
        }
        if !COOKIE_MODES.contains(&self.cookies_mode.as_str()) {
            problems.push("cookies_mode");
        }
        if !SUPPORTED_LANGUAGES.contains(&self.language.as_str()) {
            problems.push("language");
        }
        if !self.region.is_empty() && !SUPPORTED_LOCATIONS.contains(&self.region.as_str()) {
            problems.push("region");
        }
        if !COVER_SOURCES.contains(&self.cover_source.as_str()) {
            problems.push("cover_source");
        }
        problems
    }
}

pub fn cookies_args(config: &Config) -> Vec<String> {
    match config.cookies_mode.as_str() {
        "browser" if !config.cookies_browser.trim().is_empty() => {
            // Map forks (Waterfox/LibreWolf) and validate names before handing
            // them to yt-dlp; fall back to the raw value when no profile exists.
            let browser = crate::cookies::resolve_browser_spec(&config.cookies_browser)
                .unwrap_or_else(|_| config.cookies_browser.clone());
            vec!["--cookies-from-browser".into(), browser]
        }
        "file" if !config.cookies_file.trim().is_empty() => {
            let expanded = if let Some(rest) = config.cookies_file.strip_prefix("~/") {
                dirs::home_dir()
                    .unwrap_or_default()
                    .join(rest)
                    .to_string_lossy()
                    .into_owned()
            } else {
                config.cookies_file.clone()
            };
            vec!["--cookies".into(), expanded]
        }
        _ => Vec::new(),
    }
}

pub fn config_without_cookies(config: &Config) -> Config {
    let mut fallback = config.clone();
    fallback.cookies_mode = "none".into();
    fallback
}

pub fn config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("yume")
        .join("config.json")
}

pub fn load_config(path: &Path) -> Config {
    let mut config = match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
        Err(_) => Config::default(),
    };
    config.sanitize();
    config
}

pub fn save_config(config: &Config, path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("設定ディレクトリを作成できません: {}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(config)?;
    fs::write(path, format!("{text}\n"))
        .with_context(|| format!("設定を保存できません: {}", path.display()))?;
    Ok(())
}
