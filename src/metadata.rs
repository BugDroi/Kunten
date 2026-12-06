//! Local tag writing and album-art replacement with lofty.

use std::fs::OpenOptions;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use lofty::config::WriteOptions;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::tag::{Accessor, ItemKey, ItemValue, TagItem};
use regex::Regex;

use crate::models::DownloadRequest;

const MAX_COVER_BYTES: usize = 8 * 1024 * 1024;

/// Ask Google's thumbnail server for a larger square image when possible.
pub fn upscale_art_url(url: &str, size: u32) -> String {
    if !url.contains("googleusercontent.com") {
        return url.to_string();
    }
    let Ok(re) = Regex::new(r"=(?:w\d+-h\d+|s\d+)(-[^/?#]*)?") else {
        return url.to_string();
    };
    re.replace(url, |caps: &regex::Captures| {
        format!("=w{size}-h{size}{}", caps.get(1).map_or("", |m| m.as_str()))
    })
    .into_owned()
}

pub fn fetch_art(url: &str) -> Option<(Vec<u8>, MimeType)> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .ok()?;
    let response = client
        .get(upscale_art_url(url, 1200))
        .header("User-Agent", "kunten/0.1")
        .send()
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mime = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)?
        .to_str()
        .ok()?;
    let mime = match mime.split(';').next().unwrap_or("").trim() {
        "image/jpeg" | "image/jpg" => MimeType::Jpeg,
        "image/png" => MimeType::Png,
        _ => return None,
    };
    let data = response.bytes().ok()?;
    if data.is_empty() || data.len() > MAX_COVER_BYTES {
        return None;
    }
    Some((data.to_vec(), mime))
}

fn put_text(tag: &mut lofty::tag::Tag, key: ItemKey, value: &str) {
    if !value.trim().is_empty() {
        tag.insert(TagItem::new(key, ItemValue::Text(value.to_string())));
    }
}

fn clear_pictures(tag: &mut lofty::tag::Tag) {
    while !tag.pictures().is_empty() {
        tag.remove_picture(0);
    }
}

fn apply_cover(tag: &mut lofty::tag::Tag, cover_source: &str, cover_url: Option<&str>) {
    match cover_source {
        "none" => clear_pictures(tag),
        "ytmusic" => {
            if let Some(art) = cover_url.and_then(fetch_art) {
                let picture = Picture::unchecked(art.0)
                    .pic_type(PictureType::CoverFront)
                    .mime_type(art.1)
                    .description("Front cover")
                    .build();
                clear_pictures(tag);
                tag.push_picture(picture);
            }
            // If the download fails we leave yt-dlp's thumbnail in place.
        }
        _ => {} // ytdlp: keep whatever yt-dlp embedded
    }
}

/// Fill localized text tags and choose the embedded cover art. Never propagates errors.
pub fn tag_track(path: &Path, request: &DownloadRequest, cover_source: &str) -> bool {
    let result = (|| -> Result<()> {
        let mut tagged = lofty::read_from_path(path)
            .with_context(|| format!("タグを読み込めません: {}", path.display()))?;
        let tag = match tagged.primary_tag_mut() {
            Some(tag) => tag,
            None => {
                let tag_type = tagged.file_type().primary_tag_type();
                tagged.insert_tag(lofty::tag::Tag::new(tag_type));
                tagged.primary_tag_mut().context("タグを作成できません")?
            }
        };

        let track = &request.track;
        put_text(tag, ItemKey::TrackTitle, &track.title);
        put_text(tag, ItemKey::TrackArtist, &track.artist);
        put_text(
            tag,
            ItemKey::AlbumTitle,
            request.album.as_deref().unwrap_or(&track.album),
        );
        put_text(tag, ItemKey::AlbumArtist, &track.artist);
        if !track.year.is_empty() {
            put_text(tag, ItemKey::Year, &track.year);
        }
        if let (Some(number), Some(total)) = (request.track_number, request.total_tracks) {
            tag.set_track(number as u32);
            tag.set_track_total(total as u32);
        } else if let Some(number) = request.track_number {
            tag.set_track(number as u32);
        }

        apply_cover(
            tag,
            cover_source,
            request.cover_url.as_deref().or(track.thumbnail.as_deref()),
        );

        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .with_context(|| format!("ファイルを開けません: {}", path.display()))?;
        tagged.save_to(&mut file, WriteOptions::default())?;
        Ok(())
    })();

    if let Err(error) = result {
        eprintln!("タグ更新をスキップしました ({}): {error:#}", path.display());
        false
    } else {
        true
    }
}
