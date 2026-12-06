//! yt-dlp invocation, progress parsing, cancellation and cookie fallback.

use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};

use crate::config::{config_without_cookies, cookies_args, Config};
use crate::metadata::tag_track;
use crate::models::{format_abr, format_duration, format_size, DownloadRequest, Progress};

const PROGRESS_PREFIX: &str = "PROGRESS|";
const PROGRESS_TEMPLATE: &str = "download:PROGRESS|%(progress._percent_str)s|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.eta)s|%(info.format_id)s|%(info.acodec)s|%(info.abr)s|%(info.ext)s";
const YOUTUBE_EXTRACTOR_ARGS: &str = "youtube:formats=missing_pot";
const MIN_DOWNLOAD_INTERVAL: Duration = Duration::from_secs(5);
const AUDIO_EXTENSIONS: &[&str] = &["opus", "m4a", "mp3", "flac", "webm", "ogg", "aac", "wav"];
const COOKIE_MARKERS: &[&str] = &[
    "cookie",
    "keyring",
    "decrypt",
    "dpapi",
    "could not copy",
    "failed to open",
];
const AUTH_ERROR_MARKERS: &[&str] = &[
    "sign in to confirm",
    "login required",
    "authentication required",
    "not authorized",
];

pub fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').trim();
    if trimmed.is_empty() {
        "Unknown".into()
    } else {
        trimmed.chars().take(120).collect()
    }
}

pub fn track_url(video_id: &str) -> String {
    format!("https://music.youtube.com/watch?v={video_id}")
}

pub fn detect_python(config: &Config) -> String {
    let mut candidates: Vec<String> = Vec::new();
    if !config.yume_python.trim().is_empty() {
        candidates.push(config.yume_python.trim().to_string());
    }
    if let Ok(value) = std::env::var("YUME_PYTHON") {
        if !value.trim().is_empty() {
            candidates.push(value);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut dir = exe.parent().map(Path::to_path_buf);
        while let Some(current) = dir {
            for venv in [".venv", "venv"] {
                candidates.push(
                    current
                        .join(venv)
                        .join("bin")
                        .join("python")
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            candidates.push(
                current
                    .join("ytm-tui")
                    .join(".venv")
                    .join("bin")
                    .join("python")
                    .to_string_lossy()
                    .into_owned(),
            );
            dir = current.parent().map(Path::to_path_buf);
        }
    }
    candidates.push("python3".into());
    candidates.push("python".into());

    for candidate in candidates {
        let ok = Command::new(&candidate)
            .args(["-c", "import yt_dlp"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if ok {
            return candidate;
        }
    }
    "python3".into()
}

/// JS runtime (deno/node/bun) needed for YouTube signature/n challenge solving.
pub fn js_runtime_args() -> Vec<String> {
    let home_bin = dirs::home_dir()
        .map(|h| h.join(".local").join("bin"))
        .unwrap_or_default();
    let candidates = [
        ("deno", "deno"),
        ("node", "node"),
        ("bun", "bun"),
        ("qjs", "quickjs"),
    ];
    for (binary, flag) in candidates {
        let on_path = which(binary);
        let in_home = {
            let candidate = home_bin.join(binary);
            if candidate.is_file() {
                Some(candidate)
            } else {
                None
            }
        };
        if let Some(path) = on_path.or(in_home) {
            return vec!["--js-runtimes".into(), format!("{flag}:{}", path.display())];
        }
    }
    Vec::new()
}

/// Challenge-solver scripts; enables signature/n solving when a JS runtime exists.
pub fn remote_components_args(js: &[String]) -> Vec<String> {
    if js.is_empty() {
        Vec::new()
    } else {
        vec!["--remote-components".into(), "ejs:github".into()]
    }
}

pub fn build_download_args(
    url: &str,
    template: &str,
    config: &Config,
    python: &str,
) -> Vec<String> {
    let mut args = vec![
        python.to_string(),
        "-m".into(),
        "yt_dlp".into(),
        "--newline".into(),
        "--no-warnings".into(),
        "--no-playlist".into(),
        "--retries".into(),
        config.retries.to_string(),
        "--fragment-retries".into(),
        config.retries.to_string(),
        "--progress".into(),
        "--progress-template".into(),
        PROGRESS_TEMPLATE.into(),
        "-f".into(),
        "bestaudio/best".into(),
        "-x".into(),
        "--audio-format".into(),
        config.audio_format.clone(),
        "--audio-quality".into(),
        "0".into(),
        "--embed-metadata".into(),
        "--embed-thumbnail".into(),
        "--convert-thumbnails".into(),
        "jpg".into(),
        "--no-overwrites".into(),
        "--ignore-errors".into(),
        "--output".into(),
        template.to_string(),
    ];
    args.extend(["--extractor-args".into(), YOUTUBE_EXTRACTOR_ARGS.into()]);
    let js = js_runtime_args();
    args.extend(js.clone());
    args.extend(remote_components_args(&js));
    args.extend(cookies_args(config));
    args.push(url.to_string());
    args
}

pub fn build_probe_args(url: &str, config: &Config, python: &str) -> Vec<String> {
    let mut args = vec![
        python.to_string(),
        "-m".into(),
        "yt_dlp".into(),
        "--no-warnings".into(),
        "--no-playlist".into(),
        "--skip-download".into(),
        "-f".into(),
        "bestaudio/best".into(),
        "--print".into(),
        "%(format_id)s|%(acodec)s|%(abr)s|%(ext)s|%(filesize,filesize_approx)s".into(),
    ];
    args.extend(["--extractor-args".into(), YOUTUBE_EXTRACTOR_ARGS.into()]);
    let js = js_runtime_args();
    args.extend(js.clone());
    args.extend(remote_components_args(&js));
    args.extend(cookies_args(config));
    args.push(url.to_string());
    args
}

pub fn parse_progress_line(line: &str) -> Option<Progress> {
    let payload = line
        .split_once(PROGRESS_PREFIX)?
        .1
        .trim_end_matches(['\r', '\n']);
    let parts: Vec<&str> = payload.split('|').collect();
    if parts.len() < 10 {
        return None;
    }
    let field = |index: usize| -> Option<&str> {
        let value = parts.get(index)?.trim();
        if value.is_empty() || value == "NA" {
            None
        } else {
            Some(value)
        }
    };
    let percent = field(0)
        .map(|value| value.trim_end_matches('%').parse::<f64>().unwrap_or(0.0))
        .unwrap_or(0.0);
    let downloaded = field(1)
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    let total = field(2)
        .and_then(|value| value.parse::<u64>().ok())
        .or_else(|| field(3).and_then(|value| value.parse::<u64>().ok()))
        .unwrap_or(0);
    let acodec = field(7).unwrap_or("").to_string();
    let abr = field(8).map(format_abr).unwrap_or_default();
    let ext = field(9).unwrap_or("").to_string();
    let mut quality = Vec::new();
    if !acodec.is_empty() && acodec != "none" {
        quality.push(acodec);
    }
    if !abr.is_empty() {
        quality.push(abr);
    }
    if !ext.is_empty() {
        quality.push(ext);
    }
    Some(Progress {
        percent,
        downloaded,
        total,
        speed: field(4).unwrap_or("").to_string(),
        eta: field(5).unwrap_or("").to_string(),
        format: quality.join(" / "),
    })
}

impl Progress {
    pub fn display_line(&self) -> String {
        let mut parts = vec![format!("{:5.1}%", self.percent)];
        if self.total > 0 {
            parts.push(format!(
                "{}/{}",
                format_size(self.downloaded),
                format_size(self.total)
            ));
        } else {
            parts.push(format_size(self.downloaded));
        }
        if !self.speed.is_empty() {
            parts.push(format!(
                "{}/s",
                format_size(self.speed.parse::<u64>().unwrap_or(0))
            ));
        }
        if !self.eta.is_empty() {
            parts.push(format!("ETA {}", human_eta(&self.eta)));
        }
        if !self.format.is_empty() {
            parts.push(self.format.clone());
        }
        parts.join("  ")
    }
}

fn human_eta(value: &str) -> String {
    if value.contains(':') {
        return value.to_string();
    }
    match value.parse::<u64>() {
        Ok(seconds) => format_duration(seconds as u32),
        Err(_) => "--:--".into(),
    }
}

pub fn looks_like_cookie_error(text: &str) -> bool {
    let lowered = text.to_lowercase();
    COOKIE_MARKERS.iter().any(|marker| lowered.contains(marker))
}

pub fn is_premium_only_error(text: &str) -> bool {
    let lowered = text.to_lowercase();
    lowered.contains("only available to")
        && lowered.contains("premium")
        && lowered.contains("member")
}

fn is_authentication_error(text: &str) -> bool {
    let lowered = text.to_lowercase();
    is_premium_only_error(&lowered)
        || AUTH_ERROR_MARKERS
            .iter()
            .any(|marker| lowered.contains(marker))
}

fn should_retry_with_browser_cookies(config: &Config, error: &str) -> bool {
    config.cookies_mode == "file"
        && !config.cookies_browser.trim().is_empty()
        && is_authentication_error(error)
}

fn config_with_browser_cookies(config: &Config) -> Config {
    let mut browser_config = config.clone();
    browser_config.cookies_mode = "browser".into();
    browser_config
}

fn combine_retry_errors(first: anyhow::Error, retry: anyhow::Error) -> anyhow::Error {
    anyhow!("{first:#}\n\nブラウザCookieでの再試行も失敗しました:\n{retry:#}")
}

fn add_premium_access_hint(error: anyhow::Error) -> anyhow::Error {
    let message = error.to_string();
    if is_premium_only_error(&message) {
        anyhow!(
            "{message}\n\nこの動画はYouTube Music Premium会員限定です。Premiumアカウントのログイン済みCookieを設定してください（cookies_mode=file と cookies_file、または --cookies / --cookies-from-browser）。Cookieが有効でもPremium会員でない場合、この動画は取得できません。"
        )
    } else {
        error
    }
}

#[derive(Clone, Debug)]
pub struct ProbeResult {
    pub format_id: String,
    pub acodec: String,
    pub abr: String,
    pub ext: String,
    pub total: Option<u64>,
}

impl ProbeResult {
    pub fn quality(&self) -> String {
        let mut bits = Vec::new();
        if !self.acodec.is_empty() && self.acodec != "none" {
            bits.push(self.acodec.clone());
        }
        bits.push(format_abr(&self.abr));
        bits.push(self.ext.clone());
        bits.join(" / ")
    }
}

fn probe_once(url: &str, config: &Config, python: &str, timeout: u64) -> Result<ProbeResult> {
    let args = build_probe_args(url, config, python);
    let output = Command::new(&args[0])
        .args(&args[1..])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        let detail = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        let lines: Vec<&str> = detail
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect();
        let detail = lines
            .iter()
            .rev()
            .take(6)
            .rev()
            .copied()
            .collect::<Vec<_>>()
            .join("\n");
        return Err(anyhow!(
            "{}",
            if detail.is_empty() {
                "probe failed"
            } else {
                detail.as_str()
            }
        ));
    }
    let line = stdout
        .lines()
        .last()
        .ok_or_else(|| anyhow!("probe 出力がありません"))?;
    let parts: Vec<&str> = line.split('|').collect();
    if parts.len() < 5 {
        return Err(anyhow!("unexpected probe output: {line}"));
    }
    let _ = timeout;
    Ok(ProbeResult {
        format_id: parts[0].to_string(),
        acodec: parts[1].to_string(),
        abr: parts[2].to_string(),
        ext: parts[3].to_string(),
        total: parts[4].parse::<u64>().ok(),
    })
}

pub fn probe_track(url: &str, config: &Config, python: &str, timeout: u64) -> Result<ProbeResult> {
    match probe_once(url, config, python, timeout) {
        Ok(result) => Ok(result),
        Err(error) => {
            if should_retry_with_browser_cookies(config, &error.to_string()) {
                let browser_config = config_with_browser_cookies(config);
                return probe_once(url, &browser_config, python, timeout).map_err(|retry_error| {
                    add_premium_access_hint(combine_retry_errors(error, retry_error))
                });
            }
            let retry = config.cookies_mode != "none"
                && config.fallback_without_cookies
                && looks_like_cookie_error(&error.to_string());
            if !retry {
                Err(add_premium_access_hint(error))
            } else {
                probe_once(url, &config_without_cookies(config), python, timeout)
                    .map_err(add_premium_access_hint)
            }
        }
    }
}

pub fn ffmpeg_available() -> bool {
    which("ffmpeg").is_some()
}

pub fn which(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn output_paths(request: &DownloadRequest) -> (PathBuf, String) {
    let artist = safe_name(&request.track.artist);
    let folder = match &request.album {
        Some(album) if !album.trim().is_empty() => {
            request.dest_root.join(artist).join(safe_name(album))
        }
        _ => request.dest_root.join(artist),
    };
    let stem = match request.track_number {
        Some(number) => format!("{number:02} - {}", safe_name(&request.track.title)),
        None => safe_name(&request.track.title),
    };
    (folder, stem)
}

fn find_output(folder: &Path, stem: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(folder).ok()?;
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .map(|ext| AUDIO_EXTENSIONS.contains(&ext.to_lowercase().as_str()))
                    .unwrap_or(false)
                && path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .map(|name| name == stem)
                    .unwrap_or(false)
        })
        .max_by_key(|path| path.metadata().and_then(|meta| meta.modified()).ok())
}

pub struct DownloadOutcome {
    pub path: PathBuf,
    pub quality: Option<String>,
}

pub struct Downloader {
    config: Config,
    cancelled: Arc<AtomicBool>,
    child_pid: Arc<std::sync::Mutex<Option<i32>>>,
    last_download_finished: Arc<std::sync::Mutex<Option<Instant>>>,
}

impl Downloader {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            cancelled: Arc::new(AtomicBool::new(false)),
            child_pid: Arc::new(std::sync::Mutex::new(None)),
            last_download_finished: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    pub fn cancel_handle(&self) -> Arc<AtomicBool> {
        self.cancelled.clone()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Some(pid) = *self.child_pid.lock().unwrap() {
            unsafe {
                libc::kill(-pid, libc::SIGTERM);
            }
        }
    }

    fn run_with_minimum_interval(
        &self,
        args: &[String],
        request: &DownloadRequest,
        on_progress: &dyn Fn(&Progress),
        on_log: &dyn Fn(&str),
    ) -> Result<DownloadOutcome> {
        let last_finished = self.last_download_finished.lock().unwrap();
        if let Some(last_finished) = *last_finished {
            let wait = MIN_DOWNLOAD_INTERVAL.saturating_sub(last_finished.elapsed());
            if !wait.is_zero() {
                let seconds = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
                on_log(&format!(
                    "連続取得を避けるため、次の取得まで約{seconds}秒待機します。"
                ));
                let deadline = Instant::now() + wait;
                while Instant::now() < deadline {
                    if self.cancelled.load(Ordering::SeqCst) {
                        return Err(anyhow!("cancelled"));
                    }
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    std::thread::sleep(remaining.min(Duration::from_millis(100)));
                }
            }
        }
        drop(last_finished);
        if self.cancelled.load(Ordering::SeqCst) {
            return Err(anyhow!("cancelled"));
        }

        let result = self.run(args, request, on_progress, on_log);
        *self.last_download_finished.lock().unwrap() = Some(Instant::now());
        result
    }

    fn run(
        &self,
        args: &[String],
        request: &DownloadRequest,
        on_progress: &dyn Fn(&Progress),
        on_log: &dyn Fn(&str),
    ) -> Result<DownloadOutcome> {
        let (folder, stem) = output_paths(request);
        fs::create_dir_all(&folder)?;

        let pid_holder = self.child_pid.clone();
        let mut command = Command::new(&args[0]);
        command.args(&args[1..]);
        command.stdout(Stdio::piped());
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        // Keep stderr out of the TUI; capture it for error detail.
        let stderr_path =
            std::env::temp_dir().join(format!("kunten-stderr-{}.log", std::process::id()));
        let stderr_file = fs::File::create(&stderr_path)?;
        command.stderr(Stdio::from(stderr_file));
        let mut child = command.spawn()?;
        *pid_holder.lock().unwrap() = Some(child.id() as i32);

        let mut log: Vec<String> = Vec::new();
        let mut quality: Option<String> = None;
        if let Some(stdout) = child.stdout.take() {
            for line in BufReader::new(stdout).lines() {
                let line = line.unwrap_or_default();
                if let Some(progress) = parse_progress_line(&line) {
                    if !progress.format.is_empty() {
                        quality = Some(progress.format.clone());
                    }
                    on_progress(&progress);
                } else if !line.is_empty() {
                    log.push(line.clone());
                    if log.len() > 80 {
                        log.drain(..40);
                    }
                    if !line.starts_with("[download]") {
                        on_log(&line);
                    }
                }
                if self.cancelled.load(Ordering::SeqCst) {
                    self.cancel();
                    break;
                }
            }
        }
        let status = child.wait()?;
        *pid_holder.lock().unwrap() = None;

        if self.cancelled.load(Ordering::SeqCst) {
            return Err(anyhow!("cancelled"));
        }
        if !status.success() {
            let stderr_text = fs::read_to_string(&stderr_path).unwrap_or_default();
            let mut combined = log.clone();
            for line in stderr_text.lines() {
                if !line.trim().is_empty() {
                    combined.push(line.to_string());
                }
            }
            let _ = fs::remove_file(&stderr_path);
            let detail = if combined.is_empty() {
                format!("yt-dlp exited with {status}")
            } else {
                combined
                    .iter()
                    .rev()
                    .take(6)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            return Err(anyhow!("{detail}"));
        }
        let _ = fs::remove_file(&stderr_path);
        let path = find_output(&folder, &stem).ok_or_else(|| {
            anyhow!(
                "出力ファイルが見つかりません: {}/{}.*",
                folder.display(),
                stem
            )
        })?;
        tag_track(&path, request, &self.config.cover_source);
        Ok(DownloadOutcome { path, quality })
    }

    pub fn download(
        &self,
        request: &DownloadRequest,
        python: &str,
        on_progress: &dyn Fn(&Progress),
        on_log: &dyn Fn(&str),
    ) -> Result<DownloadOutcome> {
        self.cancelled.store(false, Ordering::SeqCst);
        let (folder, stem) = output_paths(request);
        let template = folder
            .join(format!("{stem}.%(ext)s"))
            .to_string_lossy()
            .into_owned();
        let url = request
            .source_url
            .clone()
            .unwrap_or_else(|| track_url(&request.track.video_id));
        let args = build_download_args(&url, &template, &self.config, python);

        match self.run_with_minimum_interval(&args, request, on_progress, on_log) {
            Ok(outcome) => Ok(outcome),
            Err(error) => {
                if should_retry_with_browser_cookies(&self.config, &error.to_string()) {
                    on_log("認証エラーを検出しました。ブラウザCookieで再試行します。");
                    let browser_config = config_with_browser_cookies(&self.config);
                    let browser_downloader = Self {
                        config: browser_config,
                        cancelled: self.cancelled.clone(),
                        child_pid: self.child_pid.clone(),
                        last_download_finished: self.last_download_finished.clone(),
                    };
                    let args =
                        build_download_args(&url, &template, &browser_downloader.config, python);
                    return browser_downloader
                        .run_with_minimum_interval(&args, request, on_progress, on_log)
                        .map_err(|retry_error| {
                            if retry_error.to_string() == "cancelled" {
                                retry_error
                            } else {
                                add_premium_access_hint(combine_retry_errors(error, retry_error))
                            }
                        });
                }
                let retry = self.config.cookies_mode != "none"
                    && self.config.fallback_without_cookies
                    && looks_like_cookie_error(&error.to_string());
                if !retry {
                    Err(add_premium_access_hint(error))
                } else {
                    on_log("cookies を利用できませんでした。cookies なしで再試行します。");
                    let fallback = config_without_cookies(&self.config);
                    let self_without = Self {
                        config: fallback,
                        cancelled: self.cancelled.clone(),
                        child_pid: self.child_pid.clone(),
                        last_download_finished: self.last_download_finished.clone(),
                    };
                    let args = build_download_args(&url, &template, &self_without.config, python);
                    self_without
                        .run_with_minimum_interval(&args, request, on_progress, on_log)
                        .map_err(add_premium_access_hint)
                }
            }
        }
    }
}

pub fn sleep_short() {
    std::thread::sleep(Duration::from_millis(50));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_cookie_retry_requires_file_mode_and_auth_error() {
        let mut config = Config::default();
        config.cookies_mode = "file".into();

        assert!(should_retry_with_browser_cookies(
            &config,
            "This video is only available to Music Premium members"
        ));
        assert!(should_retry_with_browser_cookies(
            &config,
            "Sign in to confirm you're not a bot"
        ));
        assert!(!should_retry_with_browser_cookies(
            &config,
            "network unreachable"
        ));

        config.cookies_mode = "browser".into();
        assert!(!should_retry_with_browser_cookies(
            &config,
            "This video is only available to Music Premium members"
        ));
    }

    #[test]
    fn browser_retry_configuration_preserves_the_selected_browser() {
        let mut config = Config::default();
        config.cookies_mode = "file".into();
        config.cookies_browser = "firefox".into();

        let browser_config = config_with_browser_cookies(&config);
        assert_eq!(browser_config.cookies_mode, "browser");
        assert_eq!(browser_config.cookies_browser, "firefox");
        assert_eq!(config.cookies_mode, "file");
    }
}
