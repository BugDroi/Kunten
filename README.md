# Kunten

**Kunten** は、YouTube Music の曲・アルバムを検索して **再エンコードなしで最高音質保存** する
Rust 製 TUI/CLI アプリです。元の Python 版 `ytm-tui` (ytm-dlp) の思想を引き継ぎますが、
実装は Rust です。実際のダウンロードは [yt-dlp](https://github.com/yt-dlp/yt-dlp) に任せ、
タグ付けとアルバムアートは Rust ([lofty](https://crates.io/crates/lofty)) で行います。

## なぜ自作したのか

- `-f bestaudio/best -x --audio-format best` … opus / m4a をそのまま保持（音質劣化なし）
- `--cookies-from-browser chromium`（設定で変更可）… プレミアムなら AAC 256kbps が選ばれる
- アルバムDLは `Artist/Album/01 - Title.ext` に曲順どおり保存し、タグとカバーを埋め込み

YouTube Music 自体がロスレス配信ではないため、いわゆる「最高音質」は
**配信形式をそのまま保存すること** が最適です。FLAC 変換は可逆ですが音質は上がりません
（FLAC は明示選択時のみ）。mp3 は明示選択時のみ変換します。

## セットアップ

必要なもの:

- Rust 1.85+ (cargo)
- ffmpeg
- yt-dlp が動く Python 環境（Kunten 自体は Rust ですが、yt-dlp は Python アプリのため）

```bash
cd ~/Music/kunten
cargo build --release
./kunten check --network
```

`yt-dlp` の実行に使う Python は自動検出します（`YUME_PYTHON` 環境変数、または設定の
`yume_python` で上書き可。壊れていた `/usr/local/bin/yt-dlp` は使わず、venv の
`python -m yt_dlp` を使う設計です）。

## 起動

```bash
./kunten                # TUI
./kunten tui
```

TUI 操作:

| キー | 操作 |
|---|---|
| `/` または `e` | 検索入力 |
| `Enter` | 検索実行 / ダウンロード |
| `a` | 曲 ↔ アルバム検索切替 |
| `j`/`k`・↑/↓ | 選択移動 |
| `Tab` | 検索入力 → 結果 → ダウンロード一覧を切替 |
| `x` | アルバム全曲ダウンロード |
| `c` | 実行中の項目だけキャンセル（待機中の項目は継続） |
| `r` | 結果欄では今回の失敗分を一括再試行、ダウンロード欄では選択行を再試行 |
| `PgUp`/`PgDn`・`Home`/`End` | ダウンロード一覧のスクロール（一覧選択中） |
| `C` | 結果/DL一覧で、ブラウザからPremium Cookieを書き出して設定に保存（バックグラウンド） |
| `s` | 設定（保存先 / 形式 / **言語** / **地域** / **アート取得元** / cookies） |
| `q` | 終了 |

ダウンロード欄にはキュー全体の処理進捗バーと各項目のミニ進捗バーを表示します。
全体バーは今回のキューだけを集計し、完了・失敗・キャンセルを処理済みとして数えます。
失敗やキャンセルの件数も表示し、履歴の項目は再試行後も元の状態を保持します。

## CLI

```bash
./kunten search "宇多田ヒカル First Love" --limit 5
./kunten search "宇多田ヒカル First Love" --language en --region US
./kunten search --type albums "Mild High Club Timeline"
./kunten album MPREb_xD0cXp3EV4q
./kunten probe "Radiohead Creep"
./kunten check --network

# 1曲 / アルバム / URL
./kunten download "Radiohead Creep" -o ~/Music/downloads
./kunten download "Radiohead Creep EP" --album -o ~/Music/downloads
./kunten download "https://music.youtube.com/watch?v=..." --url -o ~/Music/downloads

# 形式・cookies・言語/地域・アート取得元の一時上書き
./kunten download "曲名" -f m4a --cookies-from-browser firefox
./kunten download "曲名" --cookies ~/cookies.txt
./kunten download "曲名" --no-cookies --dry-run
./kunten download "曲名" --language ja --region JP --cover ytmusic
./kunten download "曲名" --cover ytdlp
./kunten download "曲名" --cover none

# Premiumアカウント: ブラウザからCookieを書き出して設定に保存
./kunten cookies export --browser waterfox
./kunten cookies check

# Cookie書き出し → Premium確認 → ダウンロードを1回で実行
./kunten download "曲名" --premium --cookies-from-browser waterfox
```

## アルバムアートの取得元 (`cover_source` / `--cover`)

| 値 | 内容 |
|---|---|
| `ytmusic` **（既定）** | YouTube Music のアルバムアート。サムネイル URL を 1200x1200 に拡張して取得 |
| `ytdlp` | yt-dlp が動画から付けたサムネイル（多くは 16:9）を保持 |
| `none` | カバーを埋め込まない |

opus / m4a / mp3 / FLAC すべてに対応。アルバムDLではアルバムアートを全曲に適用。
取得・埋め込みに失敗した場合は yt-dlp のカバーを維持します。

## 曲名・メタデータの言語/地域 (`language` / `region`)

YouTube Music API の `hl` / `gl` を設定します。

- 既定 `language=ja`, `region=JP`
- `ja` / `en` / `ko` / `zh_CN` / `zh_TW` など
- `region` は `JP` / `US` / `GB` など。空欄でサーバー判定
- 検索結果の曲名・アーティスト名・アルバム名と、保存タグ `title`/`artist`/`album`/`albumartist`
  にも反映（例 `宇多田ヒカル` ↔ `Hikaru Utada`）

CLI `--language` / `--region`、TUI 設定、または設定ファイルで指定。未対応コードはエラー。

## 音質・形式

- `best` **（既定）**: `bestaudio/best` を `-x --audio-format best` で再エンコードなし保存
- `m4a` / `mp3` / `flac`: 明示指定時のみ変換。FLAC は可逆ですが**音質は上がりません**
- 保存先: `~/Music/downloads`、`Artist/Album/01 - Title.ext`
- 進捗・ETA・速度表示、キャンセル・再試行
- yt-dlp には `youtube:formats=missing_pot` を渡し、POTなし扱いで除外される形式も候補に含めます。Premium会員限定などのアクセス制限を解除する設定ではありません。

## Cookies（プレミアム音質）

`cookies_mode=browser`, `cookies_browser=chromium`（既定）。`none` / `file` も可。
`fallback_without_cookies=true` のとき、cookies 抽出失敗なら cookies なしで自動再試行。
`cookies_mode=file` でPremium限定やログイン要求が返った場合、設定した `cookies_browser` からCookieを読み直して1回再試行します。ブラウザCookieでの再試行状況はダウンロード詳細に表示されます。
yt-dlpの起動間隔は最低5秒空けます。通常ブラウザのCookieはYouTubeにローテーションされる場合があるため、Cookie失効が続く場合は[yt-dlp公式手順](https://github.com/yt-dlp/yt-dlp/wiki/Extractors#exporting-youtube-cookies)を確認してください。シークレットセッションでのログイン・Cookie書き出しは対話操作が必要なため、Kuntenでは自動化しません。

**重要 — プレミアム高音質を実際に取るには3点セットが必要**（Kunten が自動で渡しますが前提条件あり）:

1. **読める認証 cookies**: `cookies_mode=file` + `cookies_file=...cookies.txt`（Netscape）。ログイン済み・
   Premium アカウントから書き出す。`.youtube.com` の `SAPISID`, `__Secure-1PAPISID`, `__Secure-3PAPISID`,
   `SID`, `__Secure-1PSID`, `__Secure-3PSID`, `LOGIN_INFO`, `SIDCC`, `__Secure-1PSIDTS`, `__Secure-3PSIDTS` …
   が**平文で入っている**こと。
   - `cookies_mode=browser` + Chromium は、**Linux で v11 暗号化 cookies を keyring から復号できず**
     （`cannot decrypt v11 cookies` / `Chosen keyring: BASICTEXT` / `no key found`）認証 cookie が抽出されず
     未ログイン扱いになり得る。→ **`cookies.txt` を推奨**。
2. **JS ランタイム**: `deno`（または node/bun/quickjs）。YouTube が SABR + signature/n challenge を要求するため。
   Kunten は `deno`/`node`/`bun`/`qjs` を PATH か `~/.local/bin` で探し、見つけたら `--js-runtimes` を付与。
   例: `deno` を `~/.local/bin/deno` に置く。ないと `Only images are available` / `Requested format is not available`
   になり、`fallback_without_cookies=true` なら**静かに cookies なし**で `opus 135k` に落ちる。
3. **`--remote-components ejs:github`**: Kunten は JS ランタイムが見つかると自動付与。challenge-solver を取得。
   （network 必要。`ejs:npm` も可だが Kunten は `ejs:github`。）

満たすと `yt-dlp` が `Detected YouTube Premium subscription`、**format `774` opus ~263k（high, TV-S）** か
**`141` m4a AAC ~258k（high, TV-S）** を選ぶ。`bestaudio/best` + `-x --audio-format best` で**無再エンコード**。
通常は `251` opus 135k。**FLAC 変換で音質は上がらない**。

**確認**: `./kunten check --network`（`品質: opus / 263.3k / webm`）、`./kunten probe ...`、または
`./scripts/verify-cookies.sh`（Premium 検出・認証 cookie・JS ランタイム・選ばれる format を一括表示）。

> 注: `fallback_without_cookies=true` は便利だが、cookies 経路が失敗すると**静かに非premium**へ落ちる。
> 確実に確かめるなら一時的に `fallback_without_cookies=false` で `check --network` を見る。

`This video is only available to Music Premium members` が出る場合、その動画はPremium会員限定です。
Premiumアカウントの有効なログイン済みCookieを設定してください（例: `./kunten download "URL" --cookies ~/cookies.txt`、
または `--cookies-from-browser chromium`）。有効なCookieとPremium会員資格がない場合はダウンロードできません。

### Premium Cookieを自動で書き出す

ブラウザにログイン済みのPremiumアカウントから Cookie を抜いて `cookies.txt` を作り、
そのままダウンロードできます。

```bash
# 設定の cookies_browser（未設定なら chromium）から書き出し
./kunten cookies export

# ブラウザ / 出力先を明示（Waterfox・LibreWolf は Firefox プロファイルとして自動解決）
./kunten cookies export --browser waterfox --output ~/cookies.txt
./kunten cookies export --browser waterfox:personal   # プロファイル名/グループ名で指定
./kunten cookies export --browser firefox:/path/to/profile

# 既存 cookies.txt の認証CookieとPremium検出を確認
./kunten cookies check --file ~/cookies.txt

# 書き出し → Premium検出 → ダウンロード
./kunten download "曲名" --premium --cookies-from-browser waterfox
```

- 書き出しは `yt-dlp --cookies-from-browser <browser> --cookies <file>` に委譲します。
  Chromium の v11 復号に失敗する環境では `注意:` が表示され、認証Cookieが不足していれば終了します。
- Waterfox / LibreWolf / Pale Moon は `~/.waterfox` などの通常パスに加えて
  Flatpak の `~/.var/app/net.waterfox.waterfox/.waterfox` も検索します。
  プロファイルは `profiles.ini`、`installs.ini`、Firefox の Profile Groups
  （`personal` など）の名前で指定できます。`waterfox <personal>` 表記も受け付けます。
- 書き出したファイルは `0600` にし、Cookieの内容（認証Cookie名・不足名）と
  Premium検出（`Detected YouTube Premium subscription` または 200kbps 以上の音声）を表示します。
- `cookies export` は成功時に設定を `cookies_mode=file` / `cookies_file=<出力先>` に更新します
  （`--no-save` で抑止）。
- `--premium` は毎回Cookieを書き出し直してからダウンロードします。Premiumを検出できない場合は
  そのまま失敗します（`--no-premium-check` で確認だけ省略可）。書き出し先は
  `--premium-cookies <file>`、既定は `~/.config/yume/cookies.txt`。
- Cookieはブラウザ側でローテーションされることがあります。失効したらブラウザで
  YouTube Music を開き直して `cookies export` を再実行してください。
- TUI では結果一覧またはダウンロード一覧で `C` を押すと、同じ書き出し＋Premium確認を
  バックグラウンドで実行し、成功時に設定を保存します（UIは止まりません）。

## 設定ファイル

`~/.config/yume/config.json`（既存 `ytm-dlp` の `~/.config/ytm-dlp/config.json` とは別。
フィールド欠落は既定値で補完、未知の値は sanitize）。

```json
{
  "download_dir": "/home/ikuma/Music/downloads",
  "audio_format": "best",
  "cookies_mode": "browser",
  "cookies_browser": "chromium",
  "cookies_file": "",
  "fallback_without_cookies": true,
  "retries": 3,
  "language": "ja",
  "region": "JP",
  "cover_source": "ytmusic",
  "yume_python": ""
}
```

## 開発

```bash
cargo fmt
cargo clippy -- -D warnings
cargo test
```

## 既存 Python 版との併存

`~/Music/ytm-tui` (`ytm-dlp`) は変更せずそのまま残しています。Rust 版 `Kunten` は別プロジェクトで、
設定パス (`~/.config/yume/config.json` vs `~/.config/ytm-dlp/config.json`) も分離しています。
