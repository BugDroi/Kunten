//! Minimal YouTube Music Web Remix client.
//!
//! ytmusicapi is deliberately not used: this crate talks to the same
//! internal endpoints directly so the whole application stays in Rust.

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use reqwest::blocking::Client;
use serde_json::{json, Value};

use crate::config::Config;
use crate::models::{AlbumDetail, AlbumSummary, Track};

const API_KEY: &str = "AIzaSyC9XL3ZjWddXya6X74dJoCTL-WEYFDNX30";
const SEARCH_SONGS_PARAMS: &str = "EgWKAQIIAWoMEA4QChADEAQQCRAF";
const SEARCH_ALBUMS_PARAMS: &str = "EgWKAQIYAWoMEA4QChADEAQQCRAF";

pub struct YtMusic {
    client: Client,
    language: String,
    region: String,
    visitor_id: Option<String>,
}

impl YtMusic {
    pub fn new(config: &Config) -> Result<Self> {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()?;
        let visitor_id = fetch_visitor_id(&client);
        Ok(Self {
            client,
            language: config.language.clone(),
            region: config.region.clone(),
            visitor_id,
        })
    }

    fn context(&self) -> Value {
        // ytmusicapi builds the version from the current UTC date as well.
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() / 86_400)
            .unwrap_or(0);
        let days = epoch_days_to_ymd(stamp);
        json!({
            "client": {
                "clientName": "WEB_REMIX",
                "clientVersion": format!("1.{days}.01.00"),
                "hl": self.language,
                "gl": self.region,
            },
            "user": {},
        })
    }

    fn post(&self, endpoint: &str, mut body: Value) -> Result<Value> {
        if let Some(visitor) = &self.visitor_id {
            body["context"]["client"]["visitorData"] = json!(visitor);
        }
        let url =
            format!("https://music.youtube.com/youtubei/v1/{endpoint}?alt=json&key={API_KEY}");
        let response = self
            .client
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Origin", "https://music.youtube.com")
            .header("Referer", "https://music.youtube.com/")
            .header(
                "User-Agent",
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/131.0.0.0 Safari/537.36",
            )
            .json(&body)
            .send()
            .with_context(|| format!("{endpoint} リクエストに失敗しました"))?;
        if !response.status().is_success() {
            return Err(anyhow!(
                "{} が HTTP {} を返しました",
                endpoint,
                response.status()
            ));
        }
        response
            .json::<Value>()
            .with_context(|| format!("{endpoint} の応答を解析できませんでした"))
    }

    pub fn search_songs(&self, query: &str, limit: usize) -> Result<Vec<Track>> {
        let body = json!({
            "query": query,
            "params": SEARCH_SONGS_PARAMS,
            "context": self.context(),
        });
        let response = self.post("search", body)?;
        let mut results = Vec::new();
        for item in search_items(&response) {
            if results.len() >= limit {
                break;
            }
            let r = &item["musicResponsiveListItemRenderer"];
            let video_id = video_id(r).ok_or_else(|| anyhow!("videoId のない検索結果"))?;
            let title = column_text(r, 0);
            let secondary = column_runs(r, 1);
            let (artist, album, year) = parse_song_secondary(&secondary);
            results.push(Track {
                video_id,
                title,
                artist,
                album,
                year,
                duration: song_duration(r),
                track_number: None,
                thumbnail: largest_thumbnail(dig(
                    r,
                    &[
                        "thumbnail",
                        "musicThumbnailRenderer",
                        "thumbnail",
                        "thumbnails",
                    ],
                )),
            });
        }
        Ok(results)
    }

    pub fn search_albums(&self, query: &str, limit: usize) -> Result<Vec<AlbumSummary>> {
        let body = json!({
            "query": query,
            "params": SEARCH_ALBUMS_PARAMS,
            "context": self.context(),
        });
        let response = self.post("search", body)?;
        let mut results = Vec::new();
        for item in search_items(&response) {
            if results.len() >= limit {
                break;
            }
            let r = &item["musicResponsiveListItemRenderer"];
            let browse_id = dig(r, &["navigationEndpoint", "browseEndpoint", "browseId"])
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !browse_id.starts_with("MPRE") {
                continue;
            }
            let secondary = column_runs(r, 1);
            let (artist, year) = parse_album_secondary(&secondary);
            results.push(AlbumSummary {
                browse_id: browse_id.to_string(),
                title: column_text(r, 0),
                artist,
                year,
                thumbnail: largest_thumbnail(dig(
                    r,
                    &[
                        "thumbnail",
                        "musicThumbnailRenderer",
                        "thumbnail",
                        "thumbnails",
                    ],
                )),
            });
        }
        Ok(results)
    }

    pub fn get_album(&self, browse_id: &str) -> Result<AlbumDetail> {
        if !browse_id.starts_with("MPRE") {
            return Err(anyhow!(
                "アルバム ID は MPRE で始まる必要があります: {browse_id}"
            ));
        }
        let body = json!({"browseId": browse_id, "context": self.context()});
        let response = self.post("browse", body)?;

        let two_col = dig(&response, &["contents", "twoColumnBrowseResultsRenderer"])
            .ok_or_else(|| anyhow!("アルバム情報が見つかりません"))?;
        let header = dig(
            two_col,
            &[
                "tabs",
                "0",
                "tabRenderer",
                "content",
                "sectionListRenderer",
                "contents",
                "0",
                "musicResponsiveHeaderRenderer",
            ],
        )
        .ok_or_else(|| anyhow!("アルバムのヘッダーが見つかりません"))?;
        let title = text_of(dig(header, &["title"]));
        let artist = text_of(dig(header, &["straplineTextOne"]));
        let year = second_run_text(dig(header, &["subtitle"]));
        let thumbnail = largest_thumbnail(dig(
            header,
            &[
                "thumbnail",
                "musicThumbnailRenderer",
                "thumbnail",
                "thumbnails",
            ],
        ));

        let secondary = dig(
            two_col,
            &["secondaryContents", "sectionListRenderer", "contents"],
        )
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("アルバムの曲一覧が見つかりません"))?;
        let mut tracks = Vec::new();
        for section in secondary {
            let shelf = match dig(section, &["musicShelfRenderer"]) {
                Some(value) => value,
                None => continue,
            };
            let empty: Vec<Value> = Vec::new();
            let rows = shelf["contents"].as_array().unwrap_or(&empty);
            for row in rows {
                let r = &row["musicResponsiveListItemRenderer"];
                let video_id = match video_id(r) {
                    Some(id) => id,
                    None => continue,
                };
                let number = dig(r, &["index", "runs", "0", "text"])
                    .and_then(Value::as_str)
                    .and_then(|s| s.trim().parse::<usize>().ok());
                let duration =
                    parse_duration(&column_text(r, 2)).max(parse_duration(&fixed_text(r)));
                tracks.push(Track {
                    video_id,
                    title: column_text(r, 0),
                    artist: if artist.is_empty() {
                        column_text(r, 1)
                    } else {
                        artist.clone()
                    },
                    album: title.clone(),
                    year: year.clone(),
                    duration,
                    track_number: number,
                    thumbnail: thumbnail.clone(),
                });
            }
        }

        Ok(AlbumDetail {
            browse_id: browse_id.to_string(),
            title,
            artist,
            year,
            thumbnail,
            tracks,
        })
    }
}

fn fetch_visitor_id(client: &Client) -> Option<String> {
    let response = client
        .get("https://music.youtube.com/")
        .header(
            "User-Agent",
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/131.0.0.0 Safari/537.36",
        )
        .send()
        .ok()?;
    let text = response.text().ok()?;
    let marker = "visitorData\":\"";
    let start = text.find(marker)? + marker.len();
    let rest = &text[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn epoch_days_to_ymd(days: u64) -> String {
    let (year, month, day) = civil_from_days(days as i64);
    format!("{year:04}{month:02}{day:02}")
}

// Howard Hinnant's civil_from_days algorithm.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    y += if m <= 2 { 1 } else { 0 };
    (y, m, d)
}

pub fn dig<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut current = value;
    for key in path {
        current = match current {
            Value::Object(map) => map.get(*key)?,
            Value::Array(items) => items.get(key.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(current)
}

fn search_items(response: &Value) -> Vec<&Value> {
    let paths = [
        vec![
            "contents",
            "tabbedSearchResultsRenderer",
            "tabs",
            "0",
            "tabRenderer",
            "content",
            "sectionListRenderer",
            "contents",
        ],
        vec!["contents", "sectionListRenderer", "contents"],
    ];
    for path in paths {
        if let Some(contents) = dig(response, &path).and_then(Value::as_array) {
            let mut rows = Vec::new();
            for section in contents {
                if let Some(items) =
                    dig(section, &["musicShelfRenderer", "contents"]).and_then(Value::as_array)
                {
                    rows.extend(items);
                }
            }
            if !rows.is_empty() {
                return rows;
            }
        }
    }
    Vec::new()
}

fn runs_of(value: Option<&Value>) -> Vec<&Value> {
    value
        .and_then(|v| v.get("runs"))
        .and_then(Value::as_array)
        .map(|items| items.iter().collect::<Vec<_>>())
        .unwrap_or_default()
}

fn text_of(value: Option<&Value>) -> String {
    runs_of(value)
        .iter()
        .filter_map(|run| run.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("")
        .trim()
        .to_string()
}

fn second_run_text(value: Option<&Value>) -> String {
    let runs = runs_of(value);
    if runs.len() > 2 {
        runs[2]
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    } else if runs.len() > 1 {
        runs[1]
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    } else {
        String::new()
    }
}

fn column_value(row: &Value, index: usize) -> Option<&Value> {
    let key = index.to_string();
    dig(
        row,
        &[
            "flexColumns",
            &key,
            "musicResponsiveListItemFlexColumnRenderer",
            "text",
        ],
    )
}

fn column_runs(row: &Value, index: usize) -> Vec<&Value> {
    runs_of(column_value(row, index))
}

fn column_text(row: &Value, index: usize) -> String {
    text_of(column_value(row, index))
}

fn fixed_text(row: &Value) -> String {
    text_of(dig(
        row,
        &[
            "fixedColumns",
            "0",
            "musicResponsiveListItemFixedColumnRenderer",
            "text",
        ],
    ))
}

fn video_id(row: &Value) -> Option<String> {
    let candidates = [
        dig(row, &["playlistItemData", "videoId"]).and_then(Value::as_str),
        dig(
            row,
            &[
                "overlay",
                "musicItemThumbnailOverlayRenderer",
                "content",
                "musicPlayButtonRenderer",
                "playNavigationEndpoint",
                "watchEndpoint",
                "videoId",
            ],
        )
        .and_then(Value::as_str),
        dig(
            row,
            &[
                "flexColumns",
                "0",
                "musicResponsiveListItemFlexColumnRenderer",
                "text",
                "runs",
                "0",
                "navigationEndpoint",
                "watchEndpoint",
                "videoId",
            ],
        )
        .and_then(Value::as_str),
    ];
    candidates.into_iter().flatten().next().map(str::to_string)
}

fn parse_song_secondary(runs: &[&Value]) -> (String, String, String) {
    let mut artist = String::new();
    let mut album = String::new();
    let mut year = String::new();
    let mut saw_separator = false;
    for run in runs {
        let text = run.get("text").and_then(Value::as_str).unwrap_or("").trim();
        if text.is_empty() || text == "•" {
            saw_separator = true;
            continue;
        }
        if parse_duration(text) > 0 {
            continue; // duration token, not a year
        }
        let has_browse = dig(run, &["navigationEndpoint", "browseEndpoint", "browseId"]).is_some();
        if artist.is_empty() && (has_browse || !saw_separator) {
            artist = text.to_string();
        } else if album.is_empty() {
            album = text.to_string();
        } else if year.is_empty() {
            year = text.to_string();
        }
    }
    if artist.is_empty() {
        artist = "Unknown".into();
    }
    (artist, album, year)
}

fn parse_album_secondary(runs: &[&Value]) -> (String, String) {
    let texts: Vec<&str> = runs
        .iter()
        .filter_map(|run| run.get("text").and_then(Value::as_str))
        .map(str::trim)
        .filter(|text| !text.is_empty() && *text != "•")
        .collect();
    // Usually [type, artist, year]; sometimes [artist, year].
    let (artist, year) = if texts.len() >= 3 {
        (texts[1].to_string(), texts[2].to_string())
    } else if texts.len() == 2 {
        (texts[0].to_string(), texts[1].to_string())
    } else {
        (
            texts.first().copied().unwrap_or("Unknown").to_string(),
            String::new(),
        )
    };
    (artist, year)
}

fn song_duration(row: &Value) -> u32 {
    for run in column_runs(row, 1)
        .into_iter()
        .chain(column_runs(row, 2))
        .chain(runs_of(dig(
            row,
            &[
                "fixedColumns",
                "0",
                "musicResponsiveListItemFixedColumnRenderer",
                "text",
            ],
        )))
    {
        let text = run.get("text").and_then(Value::as_str).unwrap_or("").trim();
        let parsed = parse_duration(text);
        if parsed > 0 {
            return parsed;
        }
    }
    0
}

fn parse_duration(text: &str) -> u32 {
    let parts: Vec<u32> = text
        .trim()
        .split(':')
        .filter_map(|part| part.trim().parse::<u32>().ok())
        .collect();
    match parts.as_slice() {
        [minutes, seconds] => minutes * 60 + seconds,
        [hours, minutes, seconds] => hours * 3600 + minutes * 60 + seconds,
        _ => 0,
    }
}

fn largest_thumbnail(value: Option<&Value>) -> Option<String> {
    let items = value?.as_array()?;
    items
        .iter()
        .filter_map(|item| {
            let url = item.get("url")?.as_str()?;
            let width = item.get("width").and_then(Value::as_u64).unwrap_or(0);
            let height = item.get("height").and_then(Value::as_u64).unwrap_or(0);
            Some((width * height, url.to_string()))
        })
        .max_by_key(|(area, _)| *area)
        .map(|(_, url)| url)
}
