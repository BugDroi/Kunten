use kunten::config::{self, Config};
use kunten::downloader::{build_download_args, build_probe_args, parse_progress_line, safe_name};
use kunten::metadata::upscale_art_url;
use kunten::models::{format_abr, format_duration, format_size};

#[test]
fn progress_parsing_handles_ten_fields() {
    let line = "download:PROGRESS| 45.2%|1234|5678|NA|9999|3|251|opus|135.255|webm";
    let p = parse_progress_line(line).unwrap();
    assert!((p.percent - 45.2).abs() < 0.01);
    assert_eq!(p.downloaded, 1234);
    assert_eq!(p.total, 5678);
    assert!(p.format.contains("opus"));
    assert!(p.format.contains("135.3k"));
    assert!(p.format.contains("webm"));
}

#[test]
fn progress_parsing_falls_back_to_estimate() {
    let line = "PROGRESS|  0.0%|0|NA|4321|NA|NA|x|aac|129k|m4a";
    let p = parse_progress_line(line).unwrap();
    assert_eq!(p.total, 4321);
    assert!(p.format.contains("129k"));
}

#[test]
fn progress_parsing_rejects_short_lines() {
    assert!(parse_progress_line("PROGRESS| 1.0%|1|2").is_none());
    assert!(parse_progress_line("not progress").is_none());
}

#[test]
fn abr_formatting() {
    assert_eq!(format_abr("135.255"), "135.3k");
    assert_eq!(format_abr("129k"), "129k");
    assert_eq!(format_abr("129kk"), "129k");
    assert_eq!(format_abr("1000"), "1.0M");
}

#[test]
fn safe_name_removes_illegal_characters() {
    assert_eq!(safe_name("a/b\\c:d*e?f\"g<h>i|j"), "a_b_c_d_e_f_g_h_i_j");
    assert_eq!(safe_name("  ..hi..  "), "hi");
    assert_eq!(safe_name(""), "Unknown");
}

#[test]
fn duration_and_size() {
    assert_eq!(format_duration(239), "3:59");
    assert_eq!(format_duration(3661), "61:01");
    assert_eq!(format_duration(0), "--:--");
    assert_eq!(format_size(1024), "1.0KiB");
    assert_eq!(format_size(0), "0B");
}

#[test]
fn art_url_upscaling() {
    let base = "https://yt3.googleusercontent.com/abc";
    assert!(
        upscale_art_url(&format!("{base}=w120-h120-l90-rj"), 1200).ends_with("=w1200-h1200-l90-rj")
    );
    assert!(upscale_art_url(&format!("{base}=s120"), 1200).ends_with("=w1200-h1200"));
    assert_eq!(
        upscale_art_url("https://example.test/a.jpg", 1200),
        "https://example.test/a.jpg"
    );
}

#[test]
fn download_args_shape() {
    let mut config = Config::default();
    config.audio_format = "best".into();
    config.cookies_mode = "none".into();
    config.retries = 3;
    let args = build_download_args(
        "https://music.youtube.com/watch?v=x",
        "/tmp/o.%(ext)s",
        &config,
        "python3",
    );
    assert!(args.iter().any(|a| a == "bestaudio/best"));
    assert!(args.iter().any(|a| a == "--audio-format"));
    assert!(args.iter().any(|a| a == "--embed-thumbnail"));
    assert!(args.iter().any(|a| a == "--embed-metadata"));
    assert!(args.iter().any(|a| a == "--no-playlist"));
    assert!(args.iter().any(|a| a.starts_with("download:PROGRESS|")));
    assert!(args
        .windows(2)
        .any(|pair| { pair[0] == "--extractor-args" && pair[1] == "youtube:formats=missing_pot" }));
    assert!(!args.iter().any(|a| a == "--cookies-from-browser"));
    assert_eq!(args.last().unwrap(), "https://music.youtube.com/watch?v=x");
}

#[test]
fn probe_args_shape() {
    let mut config = Config::default();
    config.cookies_mode = "browser".into();
    config.cookies_browser = "chromium".into();
    let args = build_probe_args("https://x", &config, "python3");
    assert!(args.iter().any(|a| a == "--skip-download"));
    assert!(args.iter().any(|a| a == "--cookies-from-browser"));
    assert!(args.iter().any(|a| a == "chromium"));
    assert!(args.iter().any(|a| a == "bestaudio/best"));
    assert!(args
        .windows(2)
        .any(|pair| { pair[0] == "--extractor-args" && pair[1] == "youtube:formats=missing_pot" }));
}

#[test]
fn config_roundtrip_and_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let mut config = Config::default();
    config.language = "en".into();
    config.region = "US".into();
    config.cover_source = "ytdlp".into();
    config::save_config(&config, &path).unwrap();
    let loaded = config::load_config(&path);
    assert_eq!(loaded.language, "en");
    assert_eq!(loaded.region, "US");
    assert_eq!(loaded.cover_source, "ytdlp");
    assert!(loaded.validate().is_empty());
}

#[test]
fn config_sanitize_unknown_values() {
    let mut config = Config::default();
    config.language = "xx".into();
    config.region = "ZZ".into();
    config.cover_source = "nope".into();
    config.audio_format = "wav".into();
    config.sanitize();
    assert_eq!(config.language, "ja");
    assert_eq!(config.region, "");
    assert_eq!(config.cover_source, "ytmusic");
    assert_eq!(config.audio_format, "best");
}

#[test]
fn config_backward_compatible_with_missing_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(&path, r#"{"download_dir":"/tmp/x","audio_format":"m4a"}"#).unwrap();
    let loaded = config::load_config(&path);
    assert_eq!(loaded.download_dir, "/tmp/x");
    assert_eq!(loaded.audio_format, "m4a");
    assert_eq!(loaded.language, "ja");
    assert_eq!(loaded.cover_source, "ytmusic");
}

#[test]
fn cookie_fallback_detection() {
    assert!(kunten::downloader::looks_like_cookie_error(
        "Cookies from browser keyring failed"
    ));
    assert!(!kunten::downloader::looks_like_cookie_error(
        "network unreachable"
    ));
}

#[test]
fn premium_only_error_is_detected_without_treating_it_as_cookie_failure() {
    let error = "[youtube] KBWWj-QAS-g: This video is only available to Music Premium members";
    assert!(kunten::downloader::is_premium_only_error(error));
    assert!(!kunten::downloader::looks_like_cookie_error(error));
    assert!(!kunten::downloader::is_premium_only_error(
        "network unreachable"
    ));
}
