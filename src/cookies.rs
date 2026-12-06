//! Browser cookie export for Premium accounts and cookie-file inspection.
//!
//! Exporting is delegated to `yt-dlp --cookies-from-browser ... --cookies ...`
//! so the browser-specific decryption (Firefox/Waterfox plaintext, Chromium
//! keyring, etc.) stays in one place. Kunten then inspects the resulting
//! Netscape file for YouTube login cookies and verifies Premium detection.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{anyhow, Context, Result};

use crate::downloader::{js_runtime_args, remote_components_args};

pub const DEFAULT_BROWSER: &str = "chromium";
/// Stable public YouTube Music track used for cookie export and Premium probing.
pub const DEFAULT_PROBE_URL: &str = "https://music.youtube.com/watch?v=9RfVp-GhKfs";

/// Cookies that indicate a logged-in YouTube account (Premium or not).
pub const AUTH_COOKIE_NAMES: &[&str] = &[
    "SID",
    "__Secure-1PSID",
    "__Secure-3PSID",
    "SAPISID",
    "__Secure-1PAPISID",
    "__Secure-3PAPISID",
    "LOGIN_INFO",
    "HSID",
    "SSID",
    "APISID",
    "SIDCC",
    "__Secure-1PSIDCC",
    "__Secure-3PSIDCC",
    "__Secure-1PSIDTS",
    "__Secure-3PSIDTS",
];
const SESSION_COOKIE_NAMES: &[&str] = &["SID", "__Secure-1PSID", "__Secure-3PSID"];
const API_COOKIE_NAMES: &[&str] = &["SAPISID", "__Secure-1PAPISID", "__Secure-3PAPISID"];
const YTDLP_BROWSERS: &[&str] = &[
    "brave", "chrome", "chromium", "edge", "firefox", "opera", "safari", "vivaldi", "whale",
];
const PREMIUM_MARKERS: &[&str] = &[
    "detected youtube premium subscription",
    "premium subscription",
];
const DECRYPT_MARKERS: &[&str] = &[
    "cannot decrypt",
    "failed to decrypt",
    "keyring",
    "no key found",
    "could not copy",
];

pub fn default_cookies_file() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("yume")
        .join("cookies.txt")
}

/// Normalize a user-facing browser name into yt-dlp's `BROWSER[:PROFILE]` form.
///
/// Waterfox / LibreWolf / Pale Moon reuse the Firefox profile format, so map
/// them to `firefox:<profile path>` instead of failing with yt-dlp's
/// `unsupported browser` error. Profile selectors accept a directory name,
/// a `profiles.ini` name, a Waterfox/Firefox profile-group name (for example
/// `personal`), or an explicit path.
pub fn resolve_browser_spec(browser: &str) -> Result<String> {
    let mut browser = browser.trim();
    if browser.is_empty() {
        return Err(anyhow!("ブラウザが指定されていません"));
    }
    // Tolerate the `waterfox <personal>` notation used in the TUI settings.
    let mut bracket_profile = None;
    if browser.ends_with('>') {
        if let Some(open) = browser.find('<') {
            let name = browser[..open].trim();
            let profile = browser[open + 1..browser.len() - 1].trim();
            if !name.is_empty() && !profile.is_empty() {
                bracket_profile = Some(profile);
                browser = name;
            }
        }
    }
    let (name, profile) = match browser.split_once(':') {
        Some((name, profile)) => (name.trim(), Some(profile.trim())),
        None => (browser, None),
    };
    let profile = bracket_profile.or(profile);
    let name = name.to_lowercase();
    let (base, alias) = match name.as_str() {
        "waterfox" | "librewolf" | "palemoon" => ("firefox", true),
        other if YTDLP_BROWSERS.contains(&other) => (other, false),
        _ => {
            return Err(anyhow!(
                "未対応のブラウザです: {browser}（chromium / chrome / firefox / waterfox など）"
            ))
        }
    };
    if let Some(profile) = profile.filter(|profile| !profile.is_empty()) {
        if alias {
            let path = resolve_alias_profile(&name, profile)?;
            return Ok(format!("{base}:{}", path.display()));
        }
        return Ok(format!("{base}:{profile}"));
    }
    if !alias {
        return Ok(base.to_string());
    }
    let profile = default_alias_profile(&name).ok_or_else(|| {
        let roots = firefox_profile_roots(&name);
        anyhow!(
            "{browser} のプロファイル（cookies.sqlite）が見つかりません。検索先: {}。`--browser {name}:<プロファイル名>` または `--browser firefox:<プロファイルパス>` で指定してください。",
            roots
                .iter()
                .map(|root| root.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    Ok(format!("{base}:{}", profile.display()))
}

fn firefox_profile_roots(name: &str) -> Vec<PathBuf> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    match name {
        "waterfox" => vec![
            home.join(".waterfox"),
            home.join(".config").join("waterfox"),
            home.join(".var")
                .join("app")
                .join("net.waterfox.waterfox")
                .join(".waterfox"),
        ],
        "librewolf" => vec![
            home.join(".librewolf"),
            home.join(".var")
                .join("app")
                .join("io.gitlab.librewolf-community")
                .join(".librewolf"),
        ],
        "palemoon" => vec![
            home.join(".palemoon"),
            home.join(".var")
                .join("app")
                .join("org.palemoon.PaleMoon")
                .join(".palemoon"),
        ],
        _ => Vec::new(),
    }
}

#[derive(Debug, Clone)]
struct ProfileDir {
    dir: PathBuf,
    names: Vec<String>,
    is_default: bool,
}

fn discover_profiles(alias: &str) -> Vec<ProfileDir> {
    let roots = firefox_profile_roots(alias);
    let mut dirs: Vec<PathBuf> = Vec::new();
    for root in &roots {
        collect_firefox_profiles(root, 3, &mut dirs);
    }
    dirs.sort();
    dirs.dedup();

    let mut default_dirs: Vec<PathBuf> = Vec::new();
    let mut named_dirs: Vec<(PathBuf, String)> = Vec::new();
    for root in &roots {
        // installs.ini's Default points at the last used profile directory.
        for (_, entries) in parse_ini(&root.join("installs.ini")) {
            for (key, value) in entries {
                if key.eq_ignore_ascii_case("Default") {
                    default_dirs.push(root.join(value));
                }
            }
        }
        for (section, entries) in parse_ini(&root.join("profiles.ini")) {
            if !section.to_lowercase().starts_with("profile") {
                continue;
            }
            let get = |key: &str| {
                entries
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(key))
                    .map(|(_, value)| value.clone())
            };
            let Some(path) = get("Path").filter(|path| !path.is_empty()) else {
                continue;
            };
            let dir = if get("IsRelative").map(|value| value == "1").unwrap_or(true) {
                root.join(path)
            } else {
                PathBuf::from(path)
            };
            if let Some(name) = get("Name") {
                named_dirs.push((dir.clone(), name));
            }
            if get("Default").map(|value| value == "1").unwrap_or(false) {
                default_dirs.push(dir);
            }
        }
    }

    dirs.into_iter()
        .map(|dir| ProfileDir {
            names: named_dirs
                .iter()
                .filter(|(named, _)| same_path(named, &dir))
                .map(|(_, name)| name.clone())
                .collect(),
            is_default: default_dirs.iter().any(|default| same_path(default, &dir)),
            dir,
        })
        .collect()
}

fn default_alias_profile(alias: &str) -> Option<PathBuf> {
    let profiles = discover_profiles(alias);
    // `installs.ini` records the profile that was actually used last, so give
    // it priority over `profiles.ini`'s older `Default=1` marker.
    for root in firefox_profile_roots(alias) {
        for (_, entries) in parse_ini(&root.join("installs.ini")) {
            for (key, value) in entries {
                if key.eq_ignore_ascii_case("Default") {
                    let candidate = root.join(value);
                    if let Some(profile) = profiles
                        .iter()
                        .find(|profile| same_path(&candidate, &profile.dir))
                    {
                        return Some(profile.dir.clone());
                    }
                }
            }
        }
    }
    profiles
        .iter()
        .find(|profile| profile.is_default)
        .map(|profile| profile.dir.clone())
        .or_else(|| {
            profiles
                .into_iter()
                .max_by_key(|profile| {
                    fs::metadata(&profile.dir)
                        .and_then(|metadata| metadata.modified())
                        .ok()
                })
                .map(|profile| profile.dir)
        })
}

fn resolve_alias_profile(alias: &str, selector: &str) -> Result<PathBuf> {
    if selector.contains('/') {
        return Ok(expand_tilde(selector));
    }
    let profiles = discover_profiles(alias);
    let needle = selector.to_lowercase();
    if let Some(profile) = profiles.iter().find(|profile| {
        dir_name(profile)
            .map(|name| name.to_lowercase() == needle)
            .unwrap_or(false)
            || profile
                .names
                .iter()
                .any(|name| name.to_lowercase() == needle)
    }) {
        return Ok(profile.dir.clone());
    }

    // Waterfox/Firefox profile groups live in a SQLite database and use a
    // display name such as "personal" that is absent from profiles.ini.
    for (dir_name, display_name) in profile_group_names(alias) {
        if display_name.to_lowercase() != needle && dir_name.to_lowercase() != needle {
            continue;
        }
        if let Some(profile) = profiles.iter().find(|profile| {
            profile
                .dir
                .file_name()
                .and_then(|name| name.to_str())
                .map(|name| name == dir_name)
                .unwrap_or(false)
        }) {
            return Ok(profile.dir.clone());
        }
    }

    let mut available: Vec<String> = Vec::new();
    for profile in &profiles {
        if let Some(name) = dir_name(profile) {
            available.push(name.to_string());
        }
        available.extend(profile.names.iter().cloned());
    }
    available.extend(
        profile_group_names(alias)
            .into_iter()
            .map(|(_, display)| display),
    );
    available.sort();
    available.dedup();
    Err(anyhow!(
        "{alias} のプロファイル「{selector}」が見つかりません。利用可能な名前: {}（例: `{alias}:personal` または絶対パス）",
        available.join(", ")
    ))
}

fn dir_name(profile: &ProfileDir) -> Option<&str> {
    profile.dir.file_name().and_then(|name| name.to_str())
}

fn same_path(left: &Path, right: &Path) -> bool {
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(path)
}

/// Read `name<TAB>path` pairs from a Waterfox/Firefox `Profile Groups` DB.
/// The database is opened read-only and immutable so a running browser's
/// write lock does not block the lookup.
fn profile_group_names(alias: &str) -> Vec<(String, String)> {
    let mut databases: Vec<PathBuf> = Vec::new();
    for root in firefox_profile_roots(alias) {
        let groups = root.join("Profile Groups");
        let Ok(entries) = fs::read_dir(&groups) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) == Some("sqlite") {
                databases.push(path);
            }
        }
    }
    if databases.is_empty() {
        return Vec::new();
    }
    const SCRIPT: &str = r#"
import sqlite3, sys
for path in sys.argv[1:]:
    try:
        con = sqlite3.connect(f"file:{path}?mode=ro&immutable=1", uri=True)
        for path_name, display_name in con.execute("select path, name from Profiles"):
            if isinstance(path_name, str) and isinstance(display_name, str):
                print(f"{path_name}\t{display_name}")
        con.close()
    except Exception:
        pass
"#;
    for python in ["python3", "python"] {
        let Ok(output) = Command::new(python)
            .arg("-c")
            .arg(SCRIPT)
            .args(&databases)
            .output()
        else {
            continue;
        };
        if !output.status.success() && output.stdout.is_empty() {
            continue;
        }
        let mut pairs = Vec::new();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            if let Some((path, name)) = line.split_once('\t') {
                pairs.push((path.to_string(), name.to_string()));
            }
        }
        if !pairs.is_empty() {
            return pairs;
        }
    }
    Vec::new()
}

fn collect_firefox_profiles(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_firefox_profiles(&path, depth - 1, out);
        } else if path.file_name().and_then(|name| name.to_str()) == Some("cookies.sqlite") {
            if let Some(parent) = path.parent() {
                out.push(parent.to_path_buf());
            }
        }
    }
}

fn parse_ini(path: &Path) -> Vec<(String, Vec<(String, String)>)> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    parse_ini_text(&text)
}

fn parse_ini_text(text: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut sections: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(section) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            sections.push((section.to_string(), Vec::new()));
        } else if let Some((key, value)) = line.split_once('=') {
            if let Some((_, entries)) = sections.last_mut() {
                entries.push((key.trim().to_string(), value.trim().to_string()));
            }
        }
    }
    sections
}

#[derive(Debug, Clone, Default)]
pub struct CookieReport {
    pub path: PathBuf,
    pub browser: String,
    pub youtube_cookies: usize,
    pub present: Vec<String>,
    pub missing: Vec<String>,
    pub authenticated: bool,
    pub notes: Vec<String>,
}

impl CookieReport {
    pub fn status_line(&self) -> String {
        if self.authenticated {
            "認証Cookieあり".into()
        } else if self.youtube_cookies == 0 {
            "YouTube Cookieなし".into()
        } else {
            "認証Cookie不足".into()
        }
    }
}

/// Inspect a Netscape `cookies.txt` and report YouTube auth cookie coverage.
pub fn inspect_cookie_file(path: &Path) -> Result<CookieReport> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("Cookieファイルを読めません: {}", path.display()))?;
    Ok(inspect_cookie_text(&text, path))
}

fn inspect_cookie_text(text: &str, path: &Path) -> CookieReport {
    let mut names: BTreeSet<String> = BTreeSet::new();
    let mut youtube_cookies = 0usize;
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        // Netscape files prefix HttpOnly cookies with `#HttpOnly_`; the marker
        // is not part of the domain and must not hide the row.
        let line = line.strip_prefix("#HttpOnly_").unwrap_or(line);
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() < 7 {
            continue;
        }
        let domain = fields[0].to_ascii_lowercase();
        if !(domain == "youtube.com" || domain.ends_with(".youtube.com")) {
            continue;
        }
        youtube_cookies += 1;
        names.insert(fields[5].to_string());
    }
    let present: Vec<String> = AUTH_COOKIE_NAMES
        .iter()
        .filter(|name| names.contains(**name))
        .map(|name| (*name).to_string())
        .collect();
    let missing: Vec<String> = AUTH_COOKIE_NAMES
        .iter()
        .filter(|name| !names.contains(**name))
        .map(|name| (*name).to_string())
        .collect();
    let authenticated = SESSION_COOKIE_NAMES
        .iter()
        .any(|name| names.contains(*name))
        && API_COOKIE_NAMES.iter().any(|name| names.contains(*name));
    CookieReport {
        path: path.to_path_buf(),
        browser: String::new(),
        youtube_cookies,
        present,
        missing,
        authenticated,
        notes: Vec::new(),
    }
}

pub fn build_export_args(
    browser_spec: &str,
    output: &Path,
    python: &str,
    url: &str,
) -> Vec<String> {
    let mut args = vec![
        python.to_string(),
        "-m".into(),
        "yt_dlp".into(),
        "-v".into(),
        "--no-warnings".into(),
        "--no-playlist".into(),
        "--skip-download".into(),
        "--retries".into(),
        "1".into(),
        "--socket-timeout".into(),
        "20".into(),
        "--cookies-from-browser".into(),
        browser_spec.to_string(),
        "--cookies".into(),
        output.to_string_lossy().into_owned(),
        "--print".into(),
        "cookie-export:%(id)s".into(),
    ];
    let js = js_runtime_args();
    args.extend(js.clone());
    args.extend(remote_components_args(&js));
    args.push(url.to_string());
    args
}

/// Export cookies from `browser` and inspect the resulting Netscape file.
///
/// yt-dlp saves the cookie jar on exit even when metadata extraction fails,
/// so a transient network error does not discard the cookies.
pub fn export_cookies(
    browser: &str,
    output: &Path,
    python: &str,
    url: &str,
) -> Result<CookieReport> {
    let spec = resolve_browser_spec(browser)?;
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Cookie保存先を作成できません: {}", parent.display()))?;
        }
    }
    // Always export to a fresh temp file so a failed run cannot leave stale
    // cookies behind and make them look like a successful export.
    let file_name = output
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("cookies.txt");
    let temp = output.with_file_name(format!(".{file_name}.{}.tmp", std::process::id()));
    let _ = fs::remove_file(&temp);
    let args = build_export_args(&spec, &temp, python, url);
    let result = Command::new(&args[0])
        .args(&args[1..])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .with_context(|| format!("yt-dlp を実行できません: {}", args[0]))?;
    let stderr = String::from_utf8_lossy(&result.stderr);
    if !temp.is_file() {
        let _ = fs::remove_file(&temp);
        return Err(anyhow!(
            "Cookieを書き出せませんでした（{spec}）。\n{}\nヒント: ブラウザでYouTube Musicにログインしたプロファイルを `--browser chromium` / `--browser firefox` / `--browser waterfox` などで指定してください。",
            error_detail(&stderr)
        ));
    }
    restrict_permissions(&temp)?;
    fs::rename(&temp, output)
        .with_context(|| format!("Cookieファイルを保存できません: {}", output.display()))?;
    let mut report = inspect_cookie_file(output)?;
    report.browser = spec;
    if looks_like_browser_decrypt_error(&stderr) {
        report.notes.push(
            "ブラウザCookieの復号に失敗している可能性があります（LinuxのChromium v11 / keyring）。cookies.txtの手動書き出しも検討してください。"
                .into(),
        );
    }
    if report.youtube_cookies == 0 {
        report.notes.push(
            "YouTubeのCookieが1件も書き出されませんでした。ブラウザでYouTube Musicにログインしているか確認してください。"
                .into(),
        );
    } else if !report.authenticated {
        report.notes.push(
            "ログイン用の認証Cookieが不足しています。Premiumアカウントでログインしたプロファイルを指定してください。"
                .into(),
        );
    }
    Ok(report)
}

fn restrict_permissions(path: &Path) -> Result<()> {
    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_mode(0o600);
    fs::set_permissions(path, permissions)
        .with_context(|| format!("Cookieファイルの権限を変更できません: {}", path.display()))
}

pub fn build_verify_args(cookies: &Path, python: &str, url: &str) -> Vec<String> {
    let mut args = vec![
        python.to_string(),
        "-m".into(),
        "yt_dlp".into(),
        "-v".into(),
        "--no-warnings".into(),
        "--no-playlist".into(),
        "--skip-download".into(),
        "-f".into(),
        "bestaudio/best".into(),
        "--cookies".into(),
        cookies.to_string_lossy().into_owned(),
        "--print".into(),
        "%(format_id)s|%(acodec)s|%(abr)s|%(ext)s".into(),
    ];
    let js = js_runtime_args();
    args.extend(js.clone());
    args.extend(remote_components_args(&js));
    args.push(url.to_string());
    args
}

#[derive(Debug, Clone, Default)]
pub struct PremiumCheck {
    pub premium: bool,
    pub account_cookies: bool,
    pub cookies_rejected: bool,
    pub quality: String,
    pub detail: String,
}

/// Probe a track with the exported cookie file and detect a Premium account.
pub fn verify_premium(cookies: &Path, python: &str, url: &str) -> Result<PremiumCheck> {
    let args = build_verify_args(cookies, python, url);
    let output = Command::new(&args[0])
        .args(&args[1..])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .with_context(|| format!("yt-dlp を実行できません: {}", args[0]))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{stdout}\n{stderr}");
    let lowered = combined.to_lowercase();
    let quality = parse_quality(&stdout).unwrap_or_default();
    // yt-dlp logs `Detected YouTube Premium subscription` for Premium accounts;
    // 200k+ audio also only appears with Premium entitlements.
    let premium = looks_like_premium(&combined)
        || quality_abr(&quality)
            .map(|abr| abr >= 200.0)
            .unwrap_or(false);
    Ok(PremiumCheck {
        premium,
        account_cookies: combined.contains("Found YouTube account cookies"),
        cookies_rejected: lowered.contains("no longer valid"),
        quality,
        detail: error_detail(&stderr),
    })
}

pub fn looks_like_premium(text: &str) -> bool {
    let lowered = text.to_lowercase();
    PREMIUM_MARKERS
        .iter()
        .any(|marker| lowered.contains(marker))
}

pub fn looks_like_browser_decrypt_error(text: &str) -> bool {
    let lowered = text.to_lowercase();
    DECRYPT_MARKERS
        .iter()
        .any(|marker| lowered.contains(marker))
}

fn parse_quality(stdout: &str) -> Option<String> {
    stdout.lines().rev().find_map(|line| {
        let line = line.trim();
        let fields: Vec<&str> = line.split('|').collect();
        if fields.len() == 4
            && fields[0]
                .chars()
                .next()
                .map(|first| first.is_ascii_digit())
                .unwrap_or(false)
        {
            Some(line.to_string())
        } else {
            None
        }
    })
}

fn quality_abr(quality: &str) -> Option<f64> {
    quality
        .split('|')
        .nth(2)?
        .trim()
        .trim_end_matches(['k', 'K'])
        .parse()
        .ok()
}

fn error_detail(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let important: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| {
            let lowered = line.to_lowercase();
            line.starts_with("ERROR:")
                || line.starts_with("WARNING:")
                || lowered.contains("premium")
                || lowered.contains("cookie")
                || lowered.contains("decrypt")
                || lowered.contains("keyring")
        })
        .collect();
    if important.is_empty() {
        tail_lines(text, 3)
    } else {
        important
            .iter()
            .rev()
            .take(3)
            .rev()
            .copied()
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn tail_lines(text: &str, count: usize) -> String {
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    lines
        .iter()
        .rev()
        .take(count)
        .rev()
        .copied()
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_spec_supports_native_browsers() {
        assert_eq!(resolve_browser_spec("chromium").unwrap(), "chromium");
        assert_eq!(resolve_browser_spec("Firefox").unwrap(), "firefox");
        assert_eq!(
            resolve_browser_spec("chromium <Default>").unwrap(),
            "chromium:Default"
        );
        assert_eq!(
            resolve_browser_spec("firefox:/tmp/profile").unwrap(),
            "firefox:/tmp/profile"
        );
        assert!(resolve_browser_spec("netscape").is_err());
    }

    #[test]
    fn netscape_auth_cookie_detection() {
        let text = "\
# Netscape HTTP Cookie File
.youtube.com\tTRUE\t/\tTRUE\t0\tSID\tabc
#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t0\t__Secure-3PSID\tdef
.youtube.com\tTRUE\t/\tTRUE\t0\t__Secure-3PAPISID\tghi
.example.com\tTRUE\t/\tFALSE\t0\tSID\tignored
";
        let report = inspect_cookie_text(text, Path::new("/tmp/cookies.txt"));
        assert_eq!(report.youtube_cookies, 3);
        assert!(report.authenticated);
        assert!(report.present.contains(&"SID".to_string()));
        assert!(report.present.contains(&"__Secure-3PSID".to_string()));
        assert!(report.missing.contains(&"LOGIN_INFO".to_string()));
    }

    #[test]
    fn netscape_detection_requires_session_and_api_cookies() {
        let text = ".youtube.com\tTRUE\t/\tTRUE\t0\tSID\tabc\n";
        let report = inspect_cookie_text(text, Path::new("/tmp/cookies.txt"));
        assert!(!report.authenticated);
        assert_eq!(report.youtube_cookies, 1);
    }

    #[test]
    fn ini_parser_reads_profile_names() {
        let text = "\
[Install1574EAFA]
Default=dxrs6zji.default-release

[Profile0]
Name=personal
IsRelative=1
Path=dxrs6zji.default-release
Default=1
";
        let sections = parse_ini_text(text);
        assert_eq!(sections.len(), 2);
        assert!(sections.iter().any(|(name, entries)| {
            name == "Profile0"
                && entries
                    .iter()
                    .any(|(key, value)| key == "Name" && value == "personal")
        }));
    }

    #[test]
    fn premium_markers_are_detected() {
        assert!(looks_like_premium(
            "[debug] Detected YouTube Premium subscription"
        ));
        assert!(looks_like_premium(
            "Your YouTube Premium subscription is active"
        ));
        assert!(!looks_like_premium("no account cookies found"));
    }

    #[test]
    fn export_args_dump_cookies_to_file() {
        let args = build_export_args(
            "chromium",
            Path::new("/tmp/opencode/cookies.txt"),
            "python3",
            DEFAULT_PROBE_URL,
        );
        assert!(args.iter().any(|arg| arg == "--skip-download"));
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "--cookies-from-browser" && pair[1] == "chromium"));
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "--cookies" && pair[1] == "/tmp/opencode/cookies.txt"));
        assert_eq!(args.last().unwrap(), DEFAULT_PROBE_URL);
    }

    #[test]
    fn verify_args_use_cookie_file() {
        let args = build_verify_args(
            Path::new("/tmp/opencode/cookies.txt"),
            "python3",
            DEFAULT_PROBE_URL,
        );
        assert!(args.iter().any(|arg| arg == "-v"));
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "--cookies" && pair[1] == "/tmp/opencode/cookies.txt"));
        assert_eq!(args.last().unwrap(), DEFAULT_PROBE_URL);
    }
}
