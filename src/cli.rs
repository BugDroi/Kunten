use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{anyhow, Result};
use clap::{Parser, Subcommand};

use crate::api::YtMusic;
use crate::config::{
    config_path, language_label, load_config, save_config, COVER_SOURCES, FORMATS,
    SUPPORTED_LANGUAGES, SUPPORTED_LOCATIONS,
};
use crate::cookies::{
    default_cookies_file, export_cookies, inspect_cookie_file, verify_premium, CookieReport,
    PremiumCheck, DEFAULT_BROWSER, DEFAULT_PROBE_URL,
};
use crate::downloader::{
    detect_python, ffmpeg_available, probe_track, track_url, which, Downloader,
};
use crate::models::{format_abr, format_duration, format_size, DownloadRequest, Track};

#[derive(Debug, Parser, Clone)]
#[command(
    name = "Kunten",
    version,
    about = "YouTube Music の曲・アルバムを検索して最高音質で保存する TUI/CLI"
)]
pub struct Cli {
    /// 曲名/アーティスト名の言語 (ja, en, ko, ...)
    #[arg(long, global = true, value_name = "CODE")]
    pub language: Option<String>,

    /// 地域コード (JP, US, ...)
    #[arg(long, global = true, value_name = "CODE")]
    pub region: Option<String>,

    /// アルバムアートの取得元 (ytmusic, ytdlp, none)
    #[arg(long, global = true, value_name = "SOURCE", value_parser = clap::builder::PossibleValuesParser::new(COVER_SOURCES))]
    pub cover: Option<String>,

    #[command(subcommand)]
    pub command: Option<Command_>,
}

#[derive(Debug, Subcommand, Clone)]
pub enum Command_ {
    /// 曲またはアルバムを検索
    Search {
        query: String,
        /// songs または albums
        #[arg(long, default_value = "songs", value_parser = ["songs", "albums"])]
        r#type: String,
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
        /// JSON で出力
        #[arg(long)]
        json: bool,
    },
    /// アルバムIDから曲一覧を表示
    Album {
        browse_id: String,
        #[arg(long)]
        json: bool,
    },
    /// 選ばれる音声形式を確認
    Probe { query: String },
    /// 検索してダウンロード
    Download {
        query: String,
        /// アルバム全体を保存
        #[arg(long)]
        album: bool,
        /// query を URL として扱う
        #[arg(long)]
        url: bool,
        /// 保存先ディレクトリ
        #[arg(short, long)]
        output: Option<String>,
        /// 音声形式 (既定: best)
        #[arg(short, long, value_parser = clap::builder::PossibleValuesParser::new(FORMATS))]
        format: Option<String>,
        #[arg(long)]
        cookies_from_browser: Option<String>,
        #[arg(long)]
        cookies: Option<String>,
        #[arg(long)]
        no_cookies: bool,
        /// ブラウザからPremiumアカウントのCookieを書き出してからダウンロード
        #[arg(long)]
        premium: bool,
        /// 書き出したCookieの保存先 (既定: ~/.config/yume/cookies.txt)
        #[arg(long, value_name = "FILE")]
        premium_cookies: Option<String>,
        /// Premium検出の確認を省略（--premium 用）
        #[arg(long)]
        no_premium_check: bool,
        /// アルバム検索の候補数
        #[arg(long, default_value_t = 5)]
        limit: usize,
        #[arg(long)]
        dry_run: bool,
    },
    /// ブラウザのCookieを書き出してPremiumアカウントの認証を確認
    Cookies {
        #[command(subcommand)]
        action: CookieCommand,
    },
    /// 依存関係と設定を確認
    Check {
        /// 検索と品質確認も実行
        #[arg(long)]
        network: bool,
    },
    /// TUI を起動 (引数なしと同じ)
    Tui,
    /// 設定を表示
    Config,
}

#[derive(Debug, Subcommand, Clone)]
pub enum CookieCommand {
    /// ブラウザにログイン済みのCookieをcookies.txtへ書き出す
    Export {
        /// ブラウザ (chromium, chrome, firefox, waterfox, edge, ...)
        #[arg(long, value_name = "BROWSER")]
        browser: Option<String>,
        /// 出力先 (既定: ~/.config/yume/cookies.txt)
        #[arg(long, value_name = "FILE")]
        output: Option<String>,
        /// 書き出し後の確認に使うURL
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// Premium検出の確認を省略
        #[arg(long)]
        no_verify: bool,
        /// 設定ファイルを cookies_mode=file に更新しない
        #[arg(long)]
        no_save: bool,
    },
    /// 既存のcookies.txtを検査
    Check {
        /// 検査するファイル (既定: 設定の cookies_file)
        #[arg(long, value_name = "FILE")]
        file: Option<String>,
        /// Premium検出の確認に使うURL
        #[arg(long, value_name = "URL")]
        url: Option<String>,
    },
}

pub fn apply_overrides(
    cli: &Cli,
    mut config: crate::config::Config,
) -> Result<crate::config::Config> {
    if let Some(language) = &cli.language {
        if !SUPPORTED_LANGUAGES.contains(&language.as_str()) {
            return Err(anyhow!("未対応の言語です: {language}"));
        }
        config.language = language.clone();
    }
    if let Some(region) = &cli.region {
        let region = region.trim().to_uppercase();
        if region != "AUTO" && region != "NONE" && !SUPPORTED_LOCATIONS.contains(&region.as_str()) {
            return Err(anyhow!("未対応の地域です: {region}"));
        }
        config.region = if region == "AUTO" || region == "NONE" {
            String::new()
        } else {
            region
        };
    }
    if let Some(cover) = &cli.cover {
        config.cover_source = cover.clone();
    }
    Ok(config)
}

pub fn run(cli: Cli) -> Result<i32> {
    let cli_for_overrides = cli.clone();
    let command = match cli.command.clone() {
        None | Some(Command_::Tui) => {
            let mut config = load_config(&config_path());
            config = apply_overrides(&cli_for_overrides, config)?;
            return crate::tui::run(config).map(|_| 0);
        }
        Some(command) => command,
    };

    let mut config = apply_overrides(&cli_for_overrides, load_config(&config_path()))?;
    let music = YtMusic::new(&config)?;
    let python = detect_python(&config);

    match command {
        Command_::Search {
            query,
            r#type,
            limit,
            json,
        } => {
            if r#type == "albums" {
                let results = music.search_albums(&query, limit)?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&results)?);
                } else {
                    for (index, album) in results.iter().enumerate() {
                        let year = if album.year.is_empty() {
                            String::new()
                        } else {
                            format!(" ({})", album.year)
                        };
                        println!("{:2}. {}{}", index + 1, album.title, year);
                        println!("    {} — {}", album.artist, album.browse_id);
                    }
                }
                Ok(if results.is_empty() { 1 } else { 0 })
            } else {
                let results = music.search_songs(&query, limit)?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&results)?);
                } else {
                    print_tracks(&results);
                }
                Ok(if results.is_empty() { 1 } else { 0 })
            }
        }
        Command_::Album { browse_id, json } => {
            let album = music.get_album(&browse_id)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&album)?);
            } else {
                let year = if album.year.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", album.year)
                };
                println!(
                    "{} — {}{}  [{} tracks]",
                    album.title,
                    album.artist,
                    year,
                    album.tracks.len()
                );
                for (index, track) in album.tracks.iter().enumerate() {
                    let number = track.track_number.unwrap_or(index + 1);
                    println!(
                        "{number:2}. {} [{}]",
                        track.title,
                        format_duration(track.duration)
                    );
                    println!("    {}", track_url(&track.video_id));
                }
            }
            Ok(0)
        }
        Command_::Probe { query } => {
            let tracks = music.search_songs(&query, 1)?;
            let track = tracks
                .into_iter()
                .next()
                .ok_or_else(|| anyhow!("曲が見つかりません。"))?;
            println!("{} — {}", track.title, track.artist);
            let progress = probe_track(&track_url(&track.video_id), &config, &python, 90)?;
            println!(
                "format={} codec={} bitrate={} ext={} size={}",
                empty_or(&progress.format_id),
                empty_or(&progress.acodec),
                if progress.abr.is_empty() {
                    "?".into()
                } else {
                    format_abr(&progress.abr)
                },
                empty_or(&progress.ext),
                progress
                    .total
                    .map(format_size)
                    .unwrap_or_else(|| "?".into()),
            );
            Ok(0)
        }
        Command_::Download {
            query,
            album,
            url,
            output,
            format,
            cookies_from_browser,
            cookies,
            no_cookies,
            premium,
            premium_cookies,
            no_premium_check,
            limit,
            dry_run,
        } => {
            if premium && (no_cookies || cookies.is_some()) {
                return Err(anyhow!(
                    "--premium は --no-cookies / --cookies と同時に指定できません。"
                ));
            }
            if let Some(format) = &format {
                config.audio_format = format.clone();
            }
            if let Some(output) = &output {
                config.download_dir = expand_tilde(output);
            }
            if no_cookies {
                config.cookies_mode = "none".into();
            } else if let Some(browser) = &cookies_from_browser {
                config.cookies_mode = "browser".into();
                config.cookies_browser = browser.clone();
            } else if let Some(file) = &cookies {
                config.cookies_mode = "file".into();
                config.cookies_file = file.clone();
            }
            if premium {
                let browser = cookies_from_browser
                    .clone()
                    .or_else(|| {
                        (!config.cookies_browser.trim().is_empty())
                            .then(|| config.cookies_browser.clone())
                    })
                    .unwrap_or_else(|| DEFAULT_BROWSER.to_string());
                let cookie_path = premium_cookies
                    .as_deref()
                    .map(|path| PathBuf::from(expand_tilde(path)))
                    .unwrap_or_else(default_cookies_file);
                println!(
                    "Premium Cookieを書き出し中: browser={browser} -> {}",
                    cookie_path.display()
                );
                let report = export_cookies(&browser, &cookie_path, &python, DEFAULT_PROBE_URL)?;
                print_cookie_report(&report);
                if !report.authenticated {
                    return Err(anyhow!(
                        "Premiumアカウントの認証Cookieが見つかりません。ログイン済みのブラウザのプロファイルを `--cookies-from-browser` で指定してください（例: --cookies-from-browser waterfox）。"
                    ));
                }
                config.cookies_mode = "file".into();
                config.cookies_file = cookie_path.to_string_lossy().into_owned();
                config.cookies_browser = browser;
            }
            if !ffmpeg_available() {
                eprintln!("エラー: ffmpeg が見つかりません。");
                return Ok(1);
            }
            let dest = PathBuf::from(&config.download_dir);
            let tracks: Vec<Track>;
            let mut album_title: Option<String> = None;
            let mut album_total: Option<usize> = None;
            let mut album_cover_url: Option<String> = None;
            let mut source_url: Option<String> = None;

            if url {
                let track = resolve_url(&query, &config, &python)?;
                println!("取得: {} — {}", track.title, track.artist);
                source_url = Some(query.clone());
                tracks = vec![track];
            } else if album {
                let albums = music.search_albums(&query, limit)?;
                let summary = albums
                    .into_iter()
                    .next()
                    .ok_or_else(|| anyhow!("アルバムが見つかりません。"))?;
                let detail = music.get_album(&summary.browse_id)?;
                tracks = detail.tracks.clone();
                album_title = Some(detail.title.clone());
                album_total = Some(tracks.len());
                album_cover_url = detail.thumbnail.clone();
                println!(
                    "{} — {} ({} tracks)",
                    detail.title,
                    detail.artist,
                    tracks.len()
                );
            } else {
                let results = music.search_songs(&query, 1)?;
                let track = results
                    .into_iter()
                    .next()
                    .ok_or_else(|| anyhow!("曲が見つかりません。"))?;
                println!("取得: {} — {}", track.title, track.artist);
                tracks = vec![track];
            }

            if !dry_run && premium && !no_premium_check {
                if let Some(first) = tracks.first() {
                    let probe_url = source_url
                        .clone()
                        .unwrap_or_else(|| track_url(&first.video_id));
                    let check =
                        verify_premium(Path::new(&config.cookies_file), &python, &probe_url)?;
                    print_premium_check(&check);
                    if !check.premium {
                        return Err(anyhow!(
                            "Premiumアカウントを検出できませんでした。Cookieの有効期限とログイン状態を確認してください。確認を省略して続行する場合は --no-premium-check を付けてください。"
                        ));
                    }
                }
            }

            if dry_run {
                for track in &tracks {
                    let url = source_url
                        .clone()
                        .unwrap_or_else(|| track_url(&track.video_id));
                    println!("  {} ({})", track.title, url);
                }
                return Ok(0);
            }

            let downloader = Downloader::new(config.clone());
            let total = tracks.len();
            let mut failed_requests: Vec<DownloadRequest> = Vec::new();
            for (index, track) in tracks.iter().enumerate() {
                let number = track.track_number.or(if album_total.is_some() {
                    Some(index + 1)
                } else {
                    None
                });
                let request = DownloadRequest {
                    track: track.clone(),
                    dest_root: dest.clone(),
                    album: album_title.clone(),
                    track_number: number,
                    total_tracks: album_total,
                    cover_url: album_cover_url.clone().or_else(|| track.thumbnail.clone()),
                    source_url: source_url.clone(),
                };
                let prefix = if total > 1 {
                    format!("[{}/{}] ", index + 1, total)
                } else {
                    String::new()
                };
                println!("{prefix}{}", track.title);
                let printed = std::sync::atomic::AtomicBool::new(false);
                let progress_cb = |progress: &crate::models::Progress| {
                    printed.store(true, std::sync::atomic::Ordering::SeqCst);
                    print!("\r{}", progress.display_line());
                    use std::io::Write;
                    let _ = std::io::stdout().flush();
                };
                let log_cb = |line: &str| eprintln!("{line}");
                match downloader.download(&request, &python, &progress_cb, &log_cb) {
                    Ok(outcome) => {
                        if printed.load(std::sync::atomic::Ordering::SeqCst) {
                            println!();
                        }
                        let quality = outcome
                            .quality
                            .map(|q| format!("  [{q}]"))
                            .unwrap_or_default();
                        println!("完了: {}{}", outcome.path.display(), quality);
                    }
                    Err(error) => {
                        eprintln!("失敗: {error:#}");
                        failed_requests.push(request.clone());
                    }
                }
            }
            // Retry failed tracks once (mirrors the TUI `r` retry).
            let mut failures = 0;
            for request in failed_requests {
                println!("再試行: {}", request.track.title);
                match downloader.download(&request, &python, &|_| {}, &|_| {}) {
                    Ok(outcome) => println!("完了: {}", outcome.path.display()),
                    Err(error) => {
                        failures += 1;
                        eprintln!("失敗: {error:#}");
                    }
                }
            }
            Ok(if failures == 0 { 0 } else { 1 })
        }
        Command_::Cookies { action } => match action {
            CookieCommand::Export {
                browser,
                output,
                url,
                no_verify,
                no_save,
            } => {
                let browser = browser
                    .or_else(|| {
                        (!config.cookies_browser.trim().is_empty())
                            .then(|| config.cookies_browser.clone())
                    })
                    .unwrap_or_else(|| DEFAULT_BROWSER.to_string());
                let output = output
                    .as_deref()
                    .map(|path| PathBuf::from(expand_tilde(path)))
                    .unwrap_or_else(default_cookies_file);
                let url = url.unwrap_or_else(|| DEFAULT_PROBE_URL.to_string());
                println!(
                    "Cookieを書き出し中: browser={browser} -> {}",
                    output.display()
                );
                let report = export_cookies(&browser, &output, &python, &url)?;
                print_cookie_report(&report);
                if !report.authenticated {
                    return Err(anyhow!(
                            "ログイン済みのYouTube認証Cookieが見つかりません。Premiumアカウントでログインしたブラウザのプロファイルを `--browser` で指定してください（例: --browser waterfox）。"
                        ));
                }
                if !no_verify {
                    let check = verify_premium(&output, &python, &url)?;
                    print_premium_check(&check);
                }
                if !no_save {
                    config.cookies_mode = "file".into();
                    config.cookies_file = output.to_string_lossy().into_owned();
                    config.cookies_browser = browser;
                    let path = config_path();
                    save_config(&config, &path)?;
                    println!("設定を更新しました: {} (cookies_mode=file)", path.display());
                }
                Ok(0)
            }
            CookieCommand::Check { file, url } => {
                let file = file
                        .or_else(|| {
                            (!config.cookies_file.trim().is_empty())
                                .then(|| config.cookies_file.clone())
                        })
                        .map(|path| PathBuf::from(expand_tilde(&path)))
                        .ok_or_else(|| {
                            anyhow!(
                                "検査するCookieファイルがありません。`--file` か設定の cookies_file を指定してください。"
                            )
                        })?;
                let report = inspect_cookie_file(&file)?;
                print_cookie_report(&report);
                let url = url.unwrap_or_else(|| DEFAULT_PROBE_URL.to_string());
                let check = verify_premium(&file, &python, &url)?;
                print_premium_check(&check);
                Ok(if report.authenticated && check.premium {
                    0
                } else {
                    1
                })
            }
        },
        Command_::Check { network } => {
            println!("Kunten {}", env!("CARGO_PKG_VERSION"));
            println!("python: {python}");
            let version = Command::new(&python)
                .args(["-m", "yt_dlp", "--version"])
                .output()
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
                .unwrap_or_else(|_| "利用不可".into());
            println!(
                "yt-dlp: {}",
                if version.is_empty() {
                    "利用不可".into()
                } else {
                    version
                }
            );
            println!(
                "ffmpeg: {}",
                which("ffmpeg")
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "見つかりません".into())
            );
            println!(
                "config: {} -> {} / {}",
                config_path().display(),
                config.download_dir,
                config.audio_format
            );
            println!(
                "locale: {} / {}  cover: {}",
                config.language,
                if config.region.is_empty() {
                    "auto"
                } else {
                    &config.region
                },
                config.cover_source
            );
            println!(
                "cookies: {}{}",
                config.cookies_mode,
                match config.cookies_mode.as_str() {
                    "file" if !config.cookies_file.is_empty() =>
                        format!(" {}", config.cookies_file),
                    _ if !config.cookies_browser.is_empty() =>
                        format!(" {}", config.cookies_browser),
                    _ => String::new(),
                }
            );
            if network {
                let tracks = music.search_songs("Radiohead Creep", 1)?;
                let track = tracks
                    .into_iter()
                    .next()
                    .ok_or_else(|| anyhow!("検索: 失敗"))?;
                let progress = probe_track(&track_url(&track.video_id), &config, &python, 90)?;
                println!("検索: OK ({} — {})", track.title, track.artist);
                println!(
                    "品質: {} / {} / {} ({})",
                    empty_or(&progress.acodec),
                    if progress.abr.is_empty() {
                        "?".into()
                    } else {
                        format_abr(&progress.abr)
                    },
                    empty_or(&progress.ext),
                    progress
                        .total
                        .map(format_size)
                        .unwrap_or_else(|| "?".into()),
                );
            }
            Ok(0)
        }
        Command_::Tui => unreachable!(),
        Command_::Config => {
            let path = config_path();
            if !path.exists() {
                save_config(&config, &path)?;
            }
            println!("{}", path.display());
            println!("{}", serde_json::to_string_pretty(&config)?);
            println!(
                "language: {} ({})",
                config.language,
                language_label(&config.language)
            );
            Ok(0)
        }
    }
}

fn print_cookie_report(report: &CookieReport) {
    println!("cookie file: {}", report.path.display());
    if !report.browser.is_empty() {
        println!("browser: {}", report.browser);
    }
    println!("youtube cookies: {}", report.youtube_cookies);
    println!("auth: {}", report.status_line());
    if !report.present.is_empty() {
        println!("  present: {}", report.present.join(", "));
    }
    if !report.missing.is_empty() {
        println!("  missing: {}", report.missing.join(", "));
    }
    for note in &report.notes {
        eprintln!("注意: {note}");
    }
}

fn print_premium_check(check: &PremiumCheck) {
    println!("Premium: {}", if check.premium { "検出" } else { "未検出" });
    println!(
        "account cookies: {}",
        if check.account_cookies {
            "検出"
        } else {
            "未検出"
        }
    );
    if !check.quality.is_empty() {
        let fields: Vec<&str> = check.quality.split('|').collect();
        if fields.len() == 4 {
            println!(
                "format: {} / {} / {} / {}",
                fields[0],
                fields[1],
                format_abr(fields[2]),
                fields[3]
            );
        } else {
            println!("format: {}", check.quality);
        }
    }
    if check.cookies_rejected {
        eprintln!(
            "警告: Cookieがローテーション等で無効になっています。ブラウザでYouTube Musicを開き直してから再実行してください。"
        );
    } else if !check.premium && check.quality.is_empty() && !check.detail.is_empty() {
        eprintln!("詳細: {}", check.detail);
    }
    if !check.premium && crate::downloader::js_runtime_args().is_empty() {
        eprintln!(
            "ヒント: JSランタイム（deno / node / bun）が見つかりません。Premium高音質の取得には必要です。"
        );
    }
}

fn empty_or(value: &str) -> String {
    if value.is_empty() {
        "?".into()
    } else {
        value.to_string()
    }
}

fn print_tracks(tracks: &[Track]) {
    for (index, track) in tracks.iter().enumerate() {
        let album = if track.album.is_empty() {
            String::new()
        } else {
            format!(" — {}", track.album)
        };
        println!(
            "{:2}. {} — {}{} [{}]",
            index + 1,
            track.title,
            track.artist,
            album,
            format_duration(track.duration)
        );
        println!("    {}", track_url(&track.video_id));
    }
}

fn expand_tilde(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest).to_string_lossy().into_owned();
        }
    }
    path.to_string()
}

fn resolve_url(url: &str, config: &crate::config::Config, python: &str) -> Result<Track> {
    let run = |cfg: &crate::config::Config| -> Result<(String, String)> {
        let mut args = vec![
            python.to_string(),
            "-m".into(),
            "yt_dlp".into(),
            "--no-warnings".into(),
            "--skip-download".into(),
            "--print".into(),
            "%(id)s|%(title)s|%(artist,uploader,channel)s|%(album)s|%(release_year)s|%(duration)s"
                .into(),
        ];
        let js = crate::downloader::js_runtime_args();
        args.extend(js.clone());
        args.extend(crate::downloader::remote_components_args(&js));
        args.extend(crate::config::cookies_args(cfg));
        args.push(url.to_string());
        let output = Command::new(&args[0]).args(&args[1..]).output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            let detail = if stderr.trim().is_empty() {
                stdout.trim()
            } else {
                stderr.trim()
            };
            return Err(anyhow!(
                "{}",
                detail.lines().last().unwrap_or("URL を解決できません")
            ));
        }
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        Ok((stdout, String::new()))
    };
    let stdout = match run(config) {
        Ok((stdout, _)) => stdout,
        Err(error) => {
            let retry = config.cookies_mode != "none"
                && config.fallback_without_cookies
                && crate::downloader::looks_like_cookie_error(&error.to_string());
            if retry {
                run(&crate::config::config_without_cookies(config))
                    .map(|(out, _)| out)
                    .unwrap_or_else(|_| error.to_string())
            } else {
                return Err(error);
            }
        }
    };
    let line = stdout
        .lines()
        .last()
        .ok_or_else(|| anyhow!("URL を解決できません"))?;
    let parts: Vec<&str> = line.split('|').collect();
    let field = |index: usize| parts.get(index).copied().unwrap_or("");
    Ok(Track {
        video_id: field(0).to_string(),
        title: if field(1).is_empty() {
            "Unknown".into()
        } else {
            field(1).to_string()
        },
        artist: if field(2).is_empty() {
            "Unknown".into()
        } else {
            field(2).to_string()
        },
        album: field(3).to_string(),
        year: field(4).to_string(),
        duration: field(5).parse::<u32>().unwrap_or(0),
        track_number: None,
        thumbnail: None,
    })
}
