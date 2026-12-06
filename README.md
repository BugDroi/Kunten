# Kunten

YouTube Music の曲・アルバムを検索し、再エンコードなしで最高音質のまま保存する Rust 製 TUI/CLI です。ダウンロードは [yt-dlp](https://github.com/yt-dlp/yt-dlp) に、タグ付けとカバーは [lofty](https://crates.io/crates/lofty) に任せます。

## 必要なもの

- Rust 1.85+
- ffmpeg
- yt-dlp が動く Python 環境（`YUME_PYTHON` で指定可）

## 使い方

```bash
cargo build --release
./kunten                       # TUI
./kunten search "Radiohead Creep"
./kunten download "Radiohead Creep" -o ~/Music/downloads
./kunten cookies export        # Premium 用 Cookie を書き出し
./kunten check --network       # 依存関係と音質の確認
```

全コマンド・オプションは `./kunten --help` を参照してください。

## 設定

- 設定: `~/.config/yume/config.json`
- Cookie: `~/.config/yume/cookies.txt`
- Python 指定: `YUME_PYTHON` 環境変数、または設定の `yume_python`

> 設定パス・キー名は旧名 `yume` のままです（互換性のため）。

## 開発

```bash
cargo fmt
cargo test
```
