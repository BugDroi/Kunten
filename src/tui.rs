//! Ratatui front end: search, album browsing, download queue and settings.

use std::io::{self, Stdout};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Cell, Clear, Gauge, List, ListItem, ListState, Paragraph, Row, Table, Wrap,
};
use ratatui::{Frame, Terminal};

use crate::api::YtMusic;
use crate::config::{
    self, cover_label, language_label, Config, COVER_SOURCES, SUPPORTED_LANGUAGES,
};
use crate::cookies::{
    default_cookies_file, export_cookies, verify_premium, CookieReport, PremiumCheck,
    DEFAULT_BROWSER, DEFAULT_PROBE_URL,
};
use crate::downloader::{detect_python, Downloader};
use crate::models::{format_duration, DownloadEvent, DownloadRequest, Progress, SearchItem, Track};

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Songs,
    Albums,
}

#[derive(Clone, Copy, PartialEq)]
enum Focus {
    Input,
    Results,
    Downloads,
}

struct DownloadRow {
    id: usize,
    batch_id: usize,
    title: String,
    progress: Option<Progress>,
    state: String,
    path: Option<String>,
    error: Option<String>,
    message: Option<String>,
    request: Option<DownloadRequest>,
    failed: bool,
}

struct QueuedDownload {
    id: usize,
    request: DownloadRequest,
}

struct CookieExport {
    report: CookieReport,
    premium: Option<PremiumCheck>,
    path: std::path::PathBuf,
    browser: String,
}

enum CookieOutcome {
    Finished(Box<CookieExport>),
    Failed(String),
}

struct Settings {
    fields: Vec<(&'static str, String)>,
    selected: usize,
    editing: bool,
}

pub fn run(config: Config) -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    let result = app_loop(config, &mut terminal);
    disable_raw_mode()?;
    execute!(io::stdout(), LeaveAlternateScreen)?;
    result
}

fn app_loop(config: Config, terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
    let music = YtMusic::new(&config).ok();
    let python = detect_python(&config);

    let downloader = Arc::new(Downloader::new(config.clone()));
    let (request_tx, request_rx) = mpsc::channel::<QueuedDownload>();
    let (event_tx, event_rx) = mpsc::channel::<DownloadEvent>();

    // Single worker keeps downloads sequential, like the Python version.
    {
        let downloader = downloader.clone();
        let python = python.clone();
        let event_tx = event_tx.clone();
        std::thread::spawn(move || {
            while let Ok(queued) = request_rx.recv() {
                let id = queued.id;
                let title = queued.request.track.title.clone();
                let _ = event_tx.send(DownloadEvent::Started { id, title });
                let tx = event_tx.clone();
                let log_tx = event_tx.clone();
                let result = downloader.download(
                    &queued.request,
                    &python,
                    &move |progress| {
                        let _ = tx.send(DownloadEvent::Progress {
                            id,
                            progress: progress.clone(),
                        });
                    },
                    &move |message| {
                        let _ = log_tx.send(DownloadEvent::Log {
                            id,
                            message: message.to_string(),
                        });
                    },
                );
                match result {
                    Ok(outcome) => {
                        let _ = event_tx.send(DownloadEvent::Finished {
                            id,
                            path: outcome.path,
                            format: outcome.quality.unwrap_or_default(),
                        });
                    }
                    Err(error) => {
                        if error.to_string() == "cancelled" {
                            let _ = event_tx.send(DownloadEvent::Cancelled { id });
                        } else {
                            let _ = event_tx.send(DownloadEvent::Failed {
                                id,
                                error: format!("{error:#}"),
                            });
                        }
                    }
                }
            }
        });
    }

    let mut app = App {
        config,
        music,
        input: String::new(),
        kind: Kind::Songs,
        focus: Focus::Input,
        results: Vec::new(),
        selected: 0,
        album_view: None,
        downloads: Vec::new(),
        download_selected: 0,
        active_download: None,
        current_batch_id: 0,
        next_id: 1,
        python,
        cookie_rx: None,
        cookie_busy: false,
        status: " / 検索 · Enter ダウンロード · a アルバム切替 · C Cookie · s 設定 · q 終了".into(),
        settings: None,
    };

    loop {
        // Drain download events.
        while let Ok(event) = event_rx.try_recv() {
            app.handle_download(event);
        }
        // Drain the background cookie-export result.
        let cookie_event = app.cookie_rx.as_ref().map(|rx| rx.try_recv());
        match cookie_event {
            Some(Ok(outcome)) => {
                app.cookie_rx = None;
                app.cookie_busy = false;
                app.handle_cookie_outcome(outcome);
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                app.cookie_rx = None;
                app.cookie_busy = false;
                app.status = "Cookie書き出しが中断されました。".into();
            }
            Some(Err(mpsc::TryRecvError::Empty)) | None => {}
        }

        terminal.draw(|frame| render(frame, &app))?;

        if !event::poll(Duration::from_millis(80))? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        // Ctrl-C always quits.
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Ok(());
        }
        if app.settings.is_some() {
            app.handle_settings_key(key);
            continue;
        }
        if app.handle_key(key, &request_tx, &downloader)? {
            return Ok(());
        }
    }
}

struct App {
    config: Config,
    music: Option<YtMusic>,
    input: String,
    kind: Kind,
    focus: Focus,
    results: Vec<SearchItem>,
    selected: usize,
    album_view: Option<AlbumView>,
    downloads: Vec<DownloadRow>,
    download_selected: usize,
    active_download: Option<usize>,
    current_batch_id: usize,
    next_id: usize,
    python: String,
    cookie_rx: Option<mpsc::Receiver<CookieOutcome>>,
    cookie_busy: bool,
    status: String,
    settings: Option<Settings>,
}

#[allow(dead_code)]
struct AlbumView {
    browse_id: String,
    title: String,
    artist: String,
    thumbnail: Option<String>,
    tracks: Vec<Track>,
    selected: usize,
    cover_url: Option<String>,
}

impl App {
    fn handle_key(
        &mut self,
        key: KeyEvent,
        request_tx: &mpsc::Sender<QueuedDownload>,
        downloader: &Arc<Downloader>,
    ) -> Result<bool> {
        match self.focus {
            Focus::Input => {
                if key.code == KeyCode::Tab {
                    self.focus = Focus::Results;
                    return Ok(false);
                }
                self.handle_input_key(key)?;
                Ok(false)
            }
            Focus::Results => {
                if key.code == KeyCode::Tab {
                    self.focus = Focus::Downloads;
                    return Ok(false);
                }
                self.handle_results_key(key, request_tx, downloader)
            }
            Focus::Downloads => self.handle_downloads_key(key, request_tx, downloader),
        }
    }

    fn handle_downloads_key(
        &mut self,
        key: KeyEvent,
        request_tx: &mpsc::Sender<QueuedDownload>,
        downloader: &Arc<Downloader>,
    ) -> Result<bool> {
        match key.code {
            KeyCode::Char('q') => return Ok(true),
            KeyCode::Tab => self.focus = Focus::Input,
            KeyCode::Esc => self.focus = Focus::Results,
            KeyCode::Char('/') | KeyCode::Char('e') => self.focus = Focus::Input,
            KeyCode::Char('s') => self.open_settings(),
            KeyCode::Char('C') => self.export_cookies_in_background(),
            KeyCode::Char('j') | KeyCode::Down => {
                self.download_selected =
                    (self.download_selected + 1).min(self.downloads.len().saturating_sub(1));
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.download_selected = self.download_selected.saturating_sub(1);
            }
            KeyCode::PageDown => {
                self.download_selected =
                    (self.download_selected + 5).min(self.downloads.len().saturating_sub(1));
            }
            KeyCode::PageUp => self.download_selected = self.download_selected.saturating_sub(5),
            KeyCode::Home | KeyCode::Char('g') => self.download_selected = 0,
            KeyCode::End | KeyCode::Char('G') => {
                self.download_selected = self.downloads.len().saturating_sub(1);
            }
            KeyCode::Char('c') => {
                if self.active_download.is_some() {
                    downloader.cancel();
                    self.status =
                        "実行中の項目をキャンセルします。待機中の項目は継続します。".into();
                } else {
                    self.status = "キャンセルできる実行中の項目はありません。".into();
                }
            }
            KeyCode::Char('r') => self.retry_selected_failed(request_tx),
            _ => {}
        }
        Ok(false)
    }

    fn retry_selected_failed(&mut self, request_tx: &mpsc::Sender<QueuedDownload>) {
        let Some(row) = self.downloads.iter().rev().nth(self.download_selected) else {
            self.status = "ダウンロードはありません。".into();
            return;
        };
        let Some(request) = row.request.clone().filter(|_| row.failed) else {
            self.status = "選択中のダウンロードは失敗していません。".into();
            return;
        };
        let title = row.title.clone();
        self.enqueue(request, title, request_tx);
        self.status = "選択したダウンロードを再試行します。".into();
    }

    fn handle_input_key(&mut self, key: KeyEvent) -> Result<()> {
        match key.code {
            KeyCode::Esc => {
                self.focus = Focus::Results;
            }
            KeyCode::Enter => {
                self.focus = Focus::Results;
                self.run_search()?;
            }
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::Char(c) => self.input.push(c),
            _ => {}
        }
        Ok(())
    }

    fn handle_results_key(
        &mut self,
        key: KeyEvent,
        request_tx: &mpsc::Sender<QueuedDownload>,
        downloader: &Arc<Downloader>,
    ) -> Result<bool> {
        // When an album is open, keys apply to its track list.
        let len = self
            .album_view
            .as_ref()
            .map(|a| a.tracks.len())
            .unwrap_or(self.results.len());
        let selected = self
            .album_view
            .as_ref()
            .map(|a| a.selected)
            .unwrap_or(self.selected);

        match key.code {
            KeyCode::Char('q') => return Ok(true),
            KeyCode::Char('/') | KeyCode::Char('e') => self.focus = Focus::Input,
            KeyCode::Char('a') => {
                self.kind = match self.kind {
                    Kind::Songs => Kind::Albums,
                    Kind::Albums => Kind::Songs,
                };
                self.run_search()?;
            }
            KeyCode::Char('s') => self.open_settings(),
            KeyCode::Char('C') => self.export_cookies_in_background(),
            KeyCode::Esc => {
                if self.album_view.is_some() {
                    self.album_view = None;
                } else {
                    self.focus = Focus::Input;
                }
            }
            KeyCode::Char('j') | KeyCode::Down => {
                let next = (selected + 1).min(len.saturating_sub(1));
                self.set_selected(next);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                let next = selected.saturating_sub(1);
                self.set_selected(next);
            }
            KeyCode::Enter | KeyCode::Char('d') => {
                if self.album_view.is_some() {
                    self.download_album_track(selected, request_tx)?;
                } else if self.kind == Kind::Albums {
                    self.open_album(selected)?;
                } else {
                    self.download_result(selected, request_tx)?;
                }
            }
            KeyCode::Char('x') => self.download_album(request_tx)?,
            KeyCode::Char('c') => {
                if self.active_download.is_some() {
                    downloader.cancel();
                    self.status =
                        "実行中の項目をキャンセルします。待機中の項目は継続します。".into();
                } else {
                    self.status = "キャンセルできる実行中の項目はありません。".into();
                }
            }
            KeyCode::Char('r') => self.retry_failed(request_tx),
            _ => {}
        }
        Ok(false)
    }

    fn set_selected(&mut self, next: usize) {
        if let Some(album) = &mut self.album_view {
            album.selected = next;
        } else {
            self.selected = next;
        }
    }

    fn run_search(&mut self) -> Result<()> {
        let Some(music) = &self.music else {
            self.status = "YouTube Music クライアントを初期化できません。".into();
            return Ok(());
        };
        let query = self.input.trim().to_string();
        if query.is_empty() {
            return Ok(());
        }
        let limit = 30;
        match self.kind {
            Kind::Songs => match music.search_songs(&query, limit) {
                Ok(tracks) => {
                    self.results = tracks.into_iter().map(SearchItem::Song).collect();
                    self.album_view = None;
                    self.selected = 0;
                    self.status = format!("{} 件見つかりました。", self.results.len());
                }
                Err(error) => self.status = format!("検索エラー: {error:#}"),
            },
            Kind::Albums => match music.search_albums(&query, limit) {
                Ok(albums) => {
                    self.results = albums.into_iter().map(SearchItem::Album).collect();
                    self.album_view = None;
                    self.selected = 0;
                    self.status = format!("{} 件見つかりました。", self.results.len());
                }
                Err(error) => self.status = format!("検索エラー: {error:#}"),
            },
        }
        Ok(())
    }

    fn open_album(&mut self, index: usize) -> Result<()> {
        let Some(SearchItem::Album(summary)) = self.results.get(index).cloned() else {
            return Ok(());
        };
        let Some(music) = &self.music else {
            return Ok(());
        };
        match music.get_album(&summary.browse_id) {
            Ok(detail) => {
                self.album_view = Some(AlbumView {
                    browse_id: detail.browse_id,
                    title: detail.title.clone(),
                    artist: detail.artist.clone(),
                    thumbnail: detail.thumbnail.clone(),
                    tracks: detail.tracks,
                    selected: 0,
                    cover_url: detail.thumbnail,
                });
                self.status = format!("{} — {}", detail.title, detail.artist);
            }
            Err(error) => self.status = format!("アルバム取得エラー: {error:#}"),
        }
        Ok(())
    }

    fn download_result(
        &mut self,
        index: usize,
        request_tx: &mpsc::Sender<QueuedDownload>,
    ) -> Result<()> {
        let Some(SearchItem::Song(track)) = self.results.get(index).cloned() else {
            return Ok(());
        };
        let request = DownloadRequest {
            track: track.clone(),
            dest_root: std::path::PathBuf::from(&self.config.download_dir),
            album: None,
            track_number: None,
            total_tracks: None,
            cover_url: track.thumbnail.clone(),
            source_url: None,
        };
        self.enqueue(request, track.title, request_tx);
        Ok(())
    }

    fn download_album_track(
        &mut self,
        index: usize,
        request_tx: &mpsc::Sender<QueuedDownload>,
    ) -> Result<()> {
        let Some(album) = &self.album_view else {
            return Ok(());
        };
        let Some(track) = album.tracks.get(index).cloned() else {
            return Ok(());
        };
        let request = DownloadRequest {
            track: track.clone(),
            dest_root: std::path::PathBuf::from(&self.config.download_dir),
            album: Some(album.title.clone()),
            track_number: track.track_number.or(Some(index + 1)),
            total_tracks: Some(album.tracks.len()),
            cover_url: album.cover_url.clone().or_else(|| track.thumbnail.clone()),
            source_url: None,
        };
        self.enqueue(request, track.title, request_tx);
        Ok(())
    }

    fn download_album(&mut self, request_tx: &mpsc::Sender<QueuedDownload>) -> Result<()> {
        let Some(album) = &self.album_view else {
            self.status = "まずアルバムを開いてください。".into();
            return Ok(());
        };
        let total = album.tracks.len();
        let title = album.title.clone();
        let cover = album.cover_url.clone();
        let requests: Vec<DownloadRequest> = album
            .tracks
            .iter()
            .enumerate()
            .map(|(index, track)| DownloadRequest {
                track: track.clone(),
                dest_root: std::path::PathBuf::from(&self.config.download_dir),
                album: Some(title.clone()),
                track_number: track.track_number.or(Some(index + 1)),
                total_tracks: Some(total),
                cover_url: cover.clone().or_else(|| track.thumbnail.clone()),
                source_url: None,
            })
            .collect();
        for (index, request) in requests.into_iter().enumerate() {
            let title = request.track.title.clone();
            self.enqueue(request, title, request_tx);
            let _ = index;
        }
        self.status = format!("アルバム全{total}曲をキューに追加しました。");
        Ok(())
    }

    fn retry_failed(&mut self, request_tx: &mpsc::Sender<QueuedDownload>) {
        let failed: Vec<(String, DownloadRequest)> = self
            .downloads
            .iter()
            .filter(|row| row.batch_id == self.current_batch_id && row.failed)
            .filter_map(|row| row.request.clone().map(|req| (row.title.clone(), req)))
            .collect();
        if failed.is_empty() {
            self.status = "失敗したダウンロードはありません。".into();
            return;
        }
        let count = failed.len();
        for (title, request) in failed {
            self.enqueue(request, title, request_tx);
        }
        self.status = format!("{count}件を再試行します。");
    }

    fn enqueue(
        &mut self,
        request: DownloadRequest,
        title: String,
        request_tx: &mpsc::Sender<QueuedDownload>,
    ) {
        let current_batch_is_terminal = self
            .downloads
            .iter()
            .filter(|row| row.batch_id == self.current_batch_id)
            .all(download_row_is_terminal);
        if self.current_batch_id == 0 || current_batch_is_terminal {
            self.current_batch_id += 1;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.downloads.push(DownloadRow {
            id,
            batch_id: self.current_batch_id,
            title,
            progress: None,
            state: "キュー".into(),
            path: None,
            error: None,
            message: None,
            request: Some(request.clone()),
            failed: false,
        });
        self.download_selected = 0;
        let _ = request_tx.send(QueuedDownload { id, request });
    }

    fn handle_download(&mut self, event: DownloadEvent) {
        match event {
            DownloadEvent::Started { id, title } => {
                self.active_download = Some(id);
                if let Some(row) = self.downloads.iter_mut().find(|row| row.id == id) {
                    row.title = title;
                    row.state = "ダウンロード中".into();
                }
            }
            DownloadEvent::Progress { id, progress } => {
                if let Some(row) = self.downloads.iter_mut().find(|row| row.id == id) {
                    row.progress = Some(progress);
                }
            }
            DownloadEvent::Log { id, message } => {
                if let Some(row) = self.downloads.iter_mut().find(|row| row.id == id) {
                    row.message = Some(message);
                }
            }
            DownloadEvent::Finished { id, path, format } => {
                if self.active_download == Some(id) {
                    self.active_download = None;
                }
                if let Some(row) = self.downloads.iter_mut().find(|row| row.id == id) {
                    row.state = "完了".into();
                    row.path = Some(path.to_string_lossy().into_owned());
                    if !format.is_empty() {
                        row.state = format!("完了 {format}");
                    }
                }
            }
            DownloadEvent::Cancelled { id } => {
                if self.active_download == Some(id) {
                    self.active_download = None;
                }
                if let Some(row) = self.downloads.iter_mut().find(|row| row.id == id) {
                    row.state = "キャンセル".into();
                    row.failed = false;
                }
            }
            DownloadEvent::Failed { id, error } => {
                if self.active_download == Some(id) {
                    self.active_download = None;
                }
                if let Some(row) = self.downloads.iter_mut().find(|row| row.id == id) {
                    row.state = "失敗".into();
                    row.error = Some(error);
                    row.failed = true;
                }
            }
        }
    }

    /// Export cookies from the configured browser and verify Premium in the
    /// background so the TUI keeps rendering progress while yt-dlp runs.
    fn export_cookies_in_background(&mut self) {
        if self.cookie_busy {
            self.status = "Cookieを書き出し中です。完了までお待ちください。".into();
            return;
        }
        let browser = if self.config.cookies_browser.trim().is_empty() {
            DEFAULT_BROWSER.to_string()
        } else {
            self.config.cookies_browser.clone()
        };
        let output = if self.config.cookies_file.trim().is_empty() {
            default_cookies_file()
        } else {
            expand_cookie_path(&self.config.cookies_file)
        };
        let python = self.python.clone();
        let (tx, rx) = mpsc::channel();
        self.cookie_rx = Some(rx);
        self.cookie_busy = true;
        self.status = format!(
            "Cookieを書き出してPremiumを確認中: browser={browser} -> {}",
            output.display()
        );
        std::thread::spawn(move || {
            let outcome = match export_cookies(&browser, &output, &python, DEFAULT_PROBE_URL) {
                Ok(report) => {
                    let premium = if report.authenticated {
                        verify_premium(&output, &python, DEFAULT_PROBE_URL).ok()
                    } else {
                        None
                    };
                    CookieOutcome::Finished(Box::new(CookieExport {
                        report,
                        premium,
                        path: output,
                        browser,
                    }))
                }
                Err(error) => CookieOutcome::Failed(format!("{error:#}")),
            };
            let _ = tx.send(outcome);
        });
    }

    fn handle_cookie_outcome(&mut self, outcome: CookieOutcome) {
        match outcome {
            CookieOutcome::Finished(export) => {
                let CookieExport {
                    report,
                    premium,
                    path,
                    browser,
                } = *export;
                if !report.authenticated {
                    self.status = format!(
                        "Cookie書き出し: 認証Cookie不足（{}）。ブラウザでYouTube Musicにログインし直してください。",
                        report.browser
                    );
                    return;
                }
                self.config.cookies_mode = "file".into();
                self.config.cookies_file = path.to_string_lossy().into_owned();
                self.config.cookies_browser = browser;
                let saved = config::save_config(&self.config, &config::config_path());
                let premium_text = match premium {
                    Some(check) if check.premium => {
                        format!("Premium検出{}", quality_suffix(&check.quality))
                    }
                    Some(check) if check.cookies_rejected => "Cookie失効".to_string(),
                    Some(_) => "Premium未検出".to_string(),
                    None => "Premium未確認".to_string(),
                };
                let save_note = match saved {
                    Ok(()) => String::new(),
                    Err(error) => format!(" / 設定保存エラー: {error:#}"),
                };
                self.status = format!(
                    "Cookie書き出し完了: 認証OK / {} / {}{}",
                    premium_text,
                    path.display(),
                    save_note
                );
            }
            CookieOutcome::Failed(error) => {
                self.status = format!("Cookie書き出し失敗: {error}");
            }
        }
    }

    fn open_settings(&mut self) {
        let fields = vec![
            ("download_dir", self.config.download_dir.clone()),
            ("audio_format", self.config.audio_format.clone()),
            ("language", self.config.language.clone()),
            ("region", self.config.region.clone()),
            ("cover_source", self.config.cover_source.clone()),
            ("cookies_mode", self.config.cookies_mode.clone()),
            ("cookies_browser", self.config.cookies_browser.clone()),
            ("cookies_file", self.config.cookies_file.clone()),
            ("retries", self.config.retries.to_string()),
        ];
        self.settings = Some(Settings {
            fields,
            selected: 0,
            editing: false,
        });
    }

    fn handle_settings_key(&mut self, key: KeyEvent) {
        let Some(settings) = &mut self.settings else {
            return;
        };
        if key.code == KeyCode::Esc {
            self.apply_settings();
            self.settings = None;
            return;
        }
        if settings.editing {
            edit_setting_value(settings, key);
            return;
        }
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                settings.selected =
                    (settings.selected + 1).min(settings.fields.len().saturating_sub(1));
            }
            KeyCode::Char('k') | KeyCode::Up => {
                settings.selected = settings.selected.saturating_sub(1);
            }
            KeyCode::Enter => {
                if is_cycle_field(settings.fields[settings.selected].0) {
                    cycle_field(settings, 1);
                } else {
                    settings.editing = true;
                }
            }
            KeyCode::Char(' ') if is_cycle_field(settings.fields[settings.selected].0) => {
                cycle_field(settings, 1);
            }
            _ => {}
        }
    }

    fn apply_settings(&mut self) {
        let Some(settings) = &self.settings else {
            return;
        };
        for (key, value) in &settings.fields {
            match *key {
                "download_dir" => self.config.download_dir = value.clone(),
                "audio_format" => self.config.audio_format = value.clone(),
                "language" => self.config.language = value.clone(),
                "region" => self.config.region = value.trim().to_uppercase(),
                "cover_source" => self.config.cover_source = value.clone(),
                "cookies_mode" => self.config.cookies_mode = value.clone(),
                "cookies_browser" => self.config.cookies_browser = value.clone(),
                "cookies_file" => self.config.cookies_file = value.clone(),
                "retries" => self.config.retries = value.parse().unwrap_or(self.config.retries),
                _ => {}
            }
        }
        self.config.sanitize();
        let path = config::config_path();
        match config::save_config(&self.config, &path) {
            Ok(()) => self.status = format!("設定を保存しました: {}", path.display()),
            Err(error) => self.status = format!("設定保存エラー: {error:#}"),
        }
        // Recreate the YouTube Music client for the new locale.
        self.music = YtMusic::new(&self.config).ok();
    }
}

fn expand_cookie_path(path: &str) -> std::path::PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    std::path::PathBuf::from(path)
}

fn quality_suffix(quality: &str) -> String {
    let fields: Vec<&str> = quality.split('|').collect();
    if fields.len() == 4 {
        format!(" ({} / {} / {})", fields[0], fields[1], fields[3])
    } else if quality.is_empty() {
        String::new()
    } else {
        format!(" ({quality})")
    }
}

fn edit_setting_value(settings: &mut Settings, key: KeyEvent) {
    let value = &mut settings.fields[settings.selected].1;
    match key.code {
        KeyCode::Enter => settings.editing = false,
        KeyCode::Backspace => {
            value.pop();
        }
        KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => value.clear(),
        KeyCode::Char(c) => value.push(c),
        _ => {}
    }
}

fn is_cycle_field(name: &str) -> bool {
    matches!(
        name,
        "audio_format" | "language" | "cover_source" | "cookies_mode"
    )
}

fn cycle_field(settings: &mut Settings, step: i32) {
    let name = settings.fields[settings.selected].0;
    let current = settings.fields[settings.selected].1.clone();
    let options: Vec<&str> = match name {
        "audio_format" => config::FORMATS.to_vec(),
        "language" => SUPPORTED_LANGUAGES.to_vec(),
        "cover_source" => COVER_SOURCES.to_vec(),
        "cookies_mode" => config::COOKIE_MODES.to_vec(),
        _ => return,
    };
    let current_index = options.iter().position(|opt| *opt == current).unwrap_or(0) as i32;
    let next = (current_index + step).rem_euclid(options.len() as i32) as usize;
    settings.fields[settings.selected].1 = options[next].to_string();
}

fn render(frame: &mut Frame, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Min(6),
            Constraint::Length(10),
            Constraint::Length(1),
        ])
        .split(frame.area());

    // Compact ASCII branding and status.
    let header = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(12), Constraint::Min(1)])
        .split(chunks[0]);
    let logo_style = Style::default()
        .fg(Color::Magenta)
        .add_modifier(Modifier::BOLD);
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(Span::styled(" /\\_/\\ ", logo_style)),
            Line::from(Span::styled("( o.o )", logo_style)),
            Line::from(vec![
                Span::styled(" > ^ <", logo_style),
                Span::styled(" Kunten", Style::default().fg(Color::LightMagenta)),
            ]),
        ]),
        header[0],
    );
    let kind = match app.kind {
        Kind::Songs => "曲",
        Kind::Albums => "アルバム",
    };
    let locale = format!(
        "{} / {} / {}",
        app.config.language,
        if app.config.region.is_empty() {
            "auto"
        } else {
            &app.config.region
        },
        app.config.cover_source
    );
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(vec![
                Span::styled(
                    "YouTube Music",
                    Style::default()
                        .fg(Color::LightMagenta)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!("  検索:{kind}  {locale}")),
            ]),
            Line::from(Span::styled(
                app.status.as_str(),
                Style::default().fg(Color::Gray),
            )),
        ])
        .wrap(Wrap { trim: true }),
        header[1],
    );

    // Input
    let input_style = if app.focus == Focus::Input {
        Style::default().fg(Color::LightCyan)
    } else {
        Style::default().fg(Color::Gray)
    };
    frame.render_widget(
        Paragraph::new(app.input.as_str())
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(input_style)
                    .title("検索 (/ e · Tabで移動)"),
            )
            .style(input_style),
        chunks[1],
    );

    // Results / album
    let title = if let Some(album) = &app.album_view {
        format!("{} — {} (x 全曲DL · Esc 戻る)", album.title, album.artist)
    } else {
        format!("結果 ({} 件)", app.results.len())
    };
    let (rows, selected): (Vec<Row>, usize) = if let Some(album) = &app.album_view {
        let rows = album
            .tracks
            .iter()
            .enumerate()
            .map(|(index, track)| {
                Row::new(vec![
                    Cell::from(format!("{}", track.track_number.unwrap_or(index + 1))),
                    Cell::from(track.title.clone()),
                    Cell::from(format_duration(track.duration)),
                ])
            })
            .collect();
        (rows, album.selected)
    } else {
        let rows = app
            .results
            .iter()
            .map(|item| {
                let kind = if item.is_album() {
                    "アルバム"
                } else {
                    "曲"
                };
                let duration = match item {
                    SearchItem::Song(track) => format_duration(track.duration),
                    SearchItem::Album(_) => String::new(),
                };
                Row::new(vec![
                    Cell::from(kind),
                    Cell::from(item.title().to_string()),
                    Cell::from(item.artist().to_string()),
                    Cell::from(duration),
                ])
            })
            .collect();
        (rows, app.selected)
    };
    let results_block = Block::default()
        .borders(Borders::ALL)
        .border_style(if app.focus == Focus::Results {
            Color::LightCyan
        } else {
            Color::DarkGray
        })
        .title(title);
    let table = Table::new(
        rows,
        [
            Constraint::Length(10),
            Constraint::Min(20),
            Constraint::Length(24),
            Constraint::Length(8),
        ],
    )
    .header(
        Row::new(["種別/#", "タイトル", "アーティスト", "時間"])
            .style(Style::default().add_modifier(Modifier::BOLD)),
    )
    .block(results_block)
    .row_highlight_style(
        Style::default()
            .fg(Color::White)
            .bg(Color::Rgb(48, 36, 64))
            .add_modifier(Modifier::BOLD),
    )
    .highlight_symbol("▶ ");
    let mut table_state = ratatui::widgets::TableState::default().with_selected(Some(selected));
    frame.render_stateful_widget(table, chunks[2], &mut table_state);

    render_downloads(frame, app, chunks[3]);

    let help = match app.focus {
        Focus::Input => "Enter 検索 · Tab 結果 · Ctrl-C 終了",
        Focus::Results => {
            "j/k 選択 · Enter DL · a 曲/アルバム · x 全曲 · C Cookie · Tab DL一覧 · s 設定 · q 終了"
        }
        Focus::Downloads => {
            "j/k スクロール · PgUp/PgDn · c 取消 · r 再試行 · C Cookie · Tab 入力 · q 終了"
        }
    };
    frame.render_widget(
        Paragraph::new(Span::styled(help, Style::default().fg(Color::DarkGray))),
        chunks[4],
    );

    if let Some(settings) = &app.settings {
        render_settings(frame, settings);
    }
}

fn render_downloads(frame: &mut Frame, app: &App, area: ratatui::layout::Rect) {
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(1)])
        .split(area);
    let (queue_percent, queue_label) = queue_progress(&app.downloads, app.current_batch_id);
    frame.render_widget(
        Gauge::default()
            .block(Block::default().borders(Borders::ALL).title("キュー全体"))
            .gauge_style(Style::default().fg(Color::LightMagenta).bg(Color::DarkGray))
            .percent(queue_percent)
            .label(queue_label),
        sections[0],
    );

    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
        .split(sections[1]);

    let items = app
        .downloads
        .iter()
        .rev()
        .map(|row| {
            let percent = download_item_percent(row);
            let filled = percent as usize * 8 / 100;
            let mini_bar = format!(
                "[{}{}]",
                "=".repeat(filled),
                ".".repeat(8usize.saturating_sub(filled))
            );
            let bar_color = if row.state.starts_with("失敗") {
                Color::Red
            } else if row.state.starts_with("完了") {
                Color::Green
            } else {
                Color::Cyan
            };
            ListItem::new(vec![
                Line::from(Span::styled(
                    row.title.as_str(),
                    Style::default().add_modifier(Modifier::BOLD),
                )),
                Line::from(vec![
                    Span::styled(
                        format!("● {}  ", row.state),
                        download_state_style(&row.state),
                    ),
                    Span::styled(mini_bar, Style::default().fg(bar_color)),
                    Span::styled(format!(" {percent:3}%"), Style::default().fg(Color::Gray)),
                ]),
            ])
        })
        .collect::<Vec<_>>();
    let batch_count = app
        .downloads
        .iter()
        .filter(|row| row.batch_id == app.current_batch_id)
        .count();
    let list_title = format!(
        "履歴 {} 件 · 今回 {} 件 · j/kで移動",
        app.downloads.len(),
        batch_count
    );
    let list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(if app.focus == Focus::Downloads {
                    Color::LightCyan
                } else {
                    Color::DarkGray
                })
                .title(list_title),
        )
        .highlight_style(
            Style::default()
                .fg(Color::White)
                .bg(Color::Rgb(48, 36, 64))
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▶ ");
    let mut list_state = ListState::default().with_selected(if app.downloads.is_empty() {
        None
    } else {
        Some(app.download_selected.min(app.downloads.len() - 1))
    });
    frame.render_stateful_widget(list, panes[0], &mut list_state);

    render_download_detail(frame, app, panes[1]);
}

fn render_download_detail(frame: &mut Frame, app: &App, area: ratatui::layout::Rect) {
    let Some(row) = app.downloads.iter().rev().nth(app.download_selected) else {
        frame.render_widget(
            Paragraph::new("曲をダウンロードすると、進捗や保存先がここに表示されます。")
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title("ダウンロード詳細"),
                )
                .wrap(Wrap { trim: true }),
            area,
        );
        return;
    };

    let content = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(3),
            Constraint::Min(1),
        ])
        .margin(1)
        .split(area);
    let border_style = if app.focus == Focus::Downloads {
        Color::LightCyan
    } else {
        Color::DarkGray
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .title(format!("詳細 · {}", row.title));
    frame.render_widget(block, area);

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(format!("● {}", row.state), download_state_style(&row.state)),
            row.request
                .as_ref()
                .map(|request| {
                    Span::styled(
                        format!("  ·  {}", request.track.artist),
                        Style::default().fg(Color::Gray),
                    )
                })
                .unwrap_or_else(|| Span::raw("")),
        ])),
        content[0],
    );

    let percent = download_item_percent(row);
    frame.render_widget(
        Gauge::default()
            .block(Block::default().borders(Borders::ALL).title("進捗"))
            .gauge_style(Style::default().fg(Color::Cyan).bg(Color::DarkGray))
            .percent(percent)
            .label(format!("{percent}%")),
        content[1],
    );

    let mut details = Vec::new();
    if let Some(progress) = &row.progress {
        let total = if progress.total > 0 {
            crate::models::format_size(progress.total)
        } else {
            "?".into()
        };
        details.push(Line::from(format!(
            "{} / {}  ·  {}/s  ·  {}  ·  ETA {}",
            crate::models::format_size(progress.downloaded),
            total,
            progress
                .speed
                .parse::<u64>()
                .map(crate::models::format_size)
                .unwrap_or_else(|_| "?".into()),
            progress.format,
            progress.eta
        )));
    }
    if let Some(path) = &row.path {
        details.push(Line::from(Span::styled(
            path.as_str(),
            Style::default().fg(Color::Green),
        )));
    }
    if let Some(message) = &row.message {
        details.push(Line::from(Span::styled(
            message.as_str(),
            Style::default().fg(Color::LightCyan),
        )));
    }
    if let Some(error) = &row.error {
        details.extend(
            error
                .lines()
                .map(|line| Line::from(Span::styled(line, Style::default().fg(Color::LightRed)))),
        );
    }
    frame.render_widget(
        Paragraph::new(details).wrap(Wrap { trim: true }),
        content[2],
    );
}

fn download_item_percent(row: &DownloadRow) -> u16 {
    if row.state.starts_with("完了") {
        return 100;
    }
    row.progress
        .as_ref()
        .map(|progress| {
            if progress.percent.is_finite() {
                progress.percent.clamp(0.0, 100.0).round() as u16
            } else {
                0
            }
        })
        .unwrap_or(0)
}

fn download_row_is_terminal(row: &DownloadRow) -> bool {
    row.state.starts_with("完了")
        || row.state.starts_with("失敗")
        || row.state.starts_with("キャンセル")
}

fn queue_progress(downloads: &[DownloadRow], current_batch_id: usize) -> (u16, String) {
    let current_batch = downloads
        .iter()
        .filter(|row| row.batch_id == current_batch_id)
        .collect::<Vec<_>>();
    if current_batch.is_empty() {
        return (0, "キューは空です".into());
    }

    let finished = current_batch
        .iter()
        .filter(|row| row.state.starts_with("完了"))
        .count();
    let failed = current_batch
        .iter()
        .filter(|row| row.state.starts_with("失敗"))
        .count();
    let cancelled = current_batch
        .iter()
        .filter(|row| row.state.starts_with("キャンセル"))
        .count();
    let processed = finished + failed + cancelled;
    let total_progress = current_batch
        .iter()
        .map(|row| {
            if download_row_is_terminal(row) {
                100usize
            } else {
                download_item_percent(row) as usize
            }
        })
        .sum::<usize>();
    let percent = (total_progress / current_batch.len()).min(100) as u16;
    (
        percent,
        format!(
            "{percent}% · 処理済み {processed}/{} · 完了 {finished} · 失敗 {failed} · 取消 {cancelled}",
            current_batch.len()
        ),
    )
}

fn download_state_style(state: &str) -> Style {
    if state.starts_with("ダウンロード中") {
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD)
    } else if state.starts_with("キュー") {
        Style::default().fg(Color::Yellow)
    } else if state.starts_with("完了") {
        Style::default().fg(Color::Green)
    } else if state.starts_with("失敗") {
        Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::Gray)
    }
}

fn render_settings(frame: &mut Frame, settings: &Settings) {
    let area = centered_rect(70, 70, frame.area());
    frame.render_widget(Clear, area);
    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::from(Span::styled(
        "設定 (Esc 保存して閉じる · Enter 編集/切替 · Space 切替)",
        Style::default().add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(""));
    for (index, (name, value)) in settings.fields.iter().enumerate() {
        let marker = if index == settings.selected {
            "▶ "
        } else {
            "  "
        };
        let editing = if index == settings.selected && settings.editing {
            " [編集中]"
        } else {
            ""
        };
        let display = if *name == "language" && !value.is_empty() {
            format!("{value} ({})", language_label(value))
        } else if *name == "cover_source" {
            format!("{value} ({})", cover_label(value))
        } else {
            value.clone()
        };
        let style = if index == settings.selected {
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        lines.push(Line::from(Span::styled(
            format!("{marker}{name}: {display}{editing}"),
            style,
        )));
    }
    frame.render_widget(
        Paragraph::new(lines)
            .block(Block::default().borders(Borders::ALL).title("設定"))
            .wrap(Wrap { trim: true }),
        area,
    );
}

fn centered_rect(
    percent_x: u16,
    percent_y: u16,
    area: ratatui::layout::Rect,
) -> ratatui::layout::Rect {
    let popup = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(popup[1])[1]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_editing_accepts_j_and_k_as_text() {
        let mut settings = Settings {
            fields: vec![("cookies_browser", String::new())],
            selected: 0,
            editing: true,
        };
        edit_setting_value(
            &mut settings,
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        );
        edit_setting_value(
            &mut settings,
            KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE),
        );
        assert_eq!(settings.fields[0].1, "jk");
        assert!(settings.editing);
        assert_eq!(settings.selected, 0);
    }

    #[test]
    fn settings_editing_can_clear_a_value_with_ctrl_a() {
        let mut settings = Settings {
            fields: vec![("cookies_file", "/old/path".into())],
            selected: 0,
            editing: true,
        };
        edit_setting_value(
            &mut settings,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
        );
        assert!(settings.fields[0].1.is_empty());
        assert!(settings.editing);
    }

    #[test]
    fn cookie_quality_suffix_formats_probe_output() {
        assert_eq!(
            quality_suffix("774|opus|263.0|webm"),
            " (774 / opus / webm)"
        );
        assert_eq!(quality_suffix(""), "");
        assert_eq!(quality_suffix("raw"), " (raw)");
    }

    #[test]
    fn queue_progress_uses_only_the_current_batch() {
        let downloads = vec![
            DownloadRow {
                id: 1,
                batch_id: 7,
                title: "done".into(),
                progress: None,
                state: "完了".into(),
                path: None,
                error: None,
                message: None,
                request: None,
                failed: false,
            },
            DownloadRow {
                id: 2,
                batch_id: 7,
                title: "failed".into(),
                progress: None,
                state: "失敗".into(),
                path: None,
                error: Some("failure".into()),
                message: None,
                request: None,
                failed: true,
            },
            DownloadRow {
                id: 3,
                batch_id: 7,
                title: "active".into(),
                progress: Some(Progress {
                    percent: 50.0,
                    downloaded: 5,
                    total: 10,
                    speed: String::new(),
                    eta: String::new(),
                    format: String::new(),
                }),
                state: "ダウンロード中".into(),
                path: None,
                error: None,
                message: None,
                request: None,
                failed: false,
            },
            DownloadRow {
                id: 4,
                batch_id: 6,
                title: "old history".into(),
                progress: None,
                state: "完了".into(),
                path: None,
                error: None,
                message: None,
                request: None,
                failed: false,
            },
        ];

        let (percent, label) = queue_progress(&downloads, 7);
        assert_eq!(percent, 83);
        assert!(label.contains("処理済み 2/3"));
        assert!(label.contains("失敗 1"));
    }
}
