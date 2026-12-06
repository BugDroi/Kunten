use std::path::PathBuf;

use serde::Serialize;

#[derive(Clone, Debug, Default, Serialize)]
pub struct Track {
    pub video_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub year: String,
    pub duration: u32,
    pub track_number: Option<usize>,
    pub thumbnail: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct AlbumSummary {
    pub browse_id: String,
    pub title: String,
    pub artist: String,
    pub year: String,
    pub thumbnail: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct AlbumDetail {
    pub browse_id: String,
    pub title: String,
    pub artist: String,
    pub year: String,
    pub thumbnail: Option<String>,
    pub tracks: Vec<Track>,
}

impl From<AlbumSummary> for AlbumDetail {
    fn from(value: AlbumSummary) -> Self {
        Self {
            browse_id: value.browse_id,
            title: value.title,
            artist: value.artist,
            year: value.year,
            thumbnail: value.thumbnail,
            tracks: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum SearchItem {
    Song(Track),
    Album(AlbumSummary),
}

impl SearchItem {
    pub fn title(&self) -> &str {
        match self {
            Self::Song(track) => &track.title,
            Self::Album(album) => &album.title,
        }
    }

    pub fn artist(&self) -> &str {
        match self {
            Self::Song(track) => &track.artist,
            Self::Album(album) => &album.artist,
        }
    }

    pub fn is_album(&self) -> bool {
        matches!(self, Self::Album(_))
    }
}

#[derive(Clone, Debug)]
pub struct DownloadRequest {
    pub track: Track,
    pub dest_root: PathBuf,
    pub album: Option<String>,
    pub track_number: Option<usize>,
    pub total_tracks: Option<usize>,
    pub cover_url: Option<String>,
    /// Direct URL (e.g. a playlist item) that should be passed to yt-dlp as-is.
    pub source_url: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Progress {
    pub percent: f64,
    pub downloaded: u64,
    pub total: u64,
    pub speed: String,
    pub eta: String,
    pub format: String,
}

#[derive(Clone, Debug)]
pub enum DownloadEvent {
    Started {
        id: usize,
        title: String,
    },
    Progress {
        id: usize,
        progress: Progress,
    },
    Log {
        id: usize,
        message: String,
    },
    Finished {
        id: usize,
        path: PathBuf,
        format: String,
    },
    Cancelled {
        id: usize,
    },
    Failed {
        id: usize,
        error: String,
    },
}

pub fn format_duration(seconds: u32) -> String {
    if seconds == 0 {
        return "--:--".into();
    }
    let minutes = seconds / 60;
    let rest = seconds % 60;
    format!("{minutes}:{rest:02}")
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value:.0}{}", UNITS[unit])
    } else {
        format!("{value:.1}{}", UNITS[unit])
    }
}

/// yt-dlp sometimes reports bitrates as `129kk`; normalize to `129.0k`.
pub fn format_abr(raw: &str) -> String {
    let cleaned = raw
        .trim()
        .trim_end_matches('k')
        .trim_end_matches('K')
        .trim();
    let value = match cleaned.parse::<f64>() {
        Ok(value) => value,
        Err(_) => {
            return if cleaned.is_empty() {
                String::new()
            } else {
                cleaned.to_string()
            }
        }
    };
    if value >= 1000.0 {
        format!("{:.1}M", value / 1000.0)
    } else if value.fract() == 0.0 {
        format!("{value:.0}k")
    } else {
        format!("{value:.1}k")
    }
}
