# Murmur Rune 移行計画

## 1. 目的とゴール

現在の Murmur（Tauri 2 + React 19 / TypeScript + Rust）の UI 層およびウィンドウ管理層を、Rust 製のネイティブ GPU レンダリング UI フレームワーク **Rune**（`anomalyco/rune` + `rune-kit`）へ移行する。

移行によって達成したいこと:
- メインウィンドウ・録音ピル・アノテーションオーバーレイの WebView 3 枚分のメモリ消費と起動オーバーヘッドをなくす
- 録音ピルを Metal + Liquid Glass（`NSGlassEffectView`）+ 120Hz スプリングアニメーションでネイティブ描画し、WebView 由来の固定幅制約を解消する
- `ipc.rs` / `tauri-specta` / `src/ipc/bindings.ts` のシリアライズ境界と TS/Rust の二重管理を廃止し、単一の Rust コードベースに統合する
- Rune のヘッドレス実行を活用し、CI やエージェントから UI の視覚・操作検証を自動化する

## 2. 守るべき制約（Guardrails）

`AGENTS.md` の Guardrails（G1 から G13）は移行中・移行後を通じて維持する。

- **G1**: `crates/murmur-core` は純粋クレートのまま維持する（Rune, wgpu, AppKit, I/O 依存を入れない）
- **G2**: SDK 隔離を維持する（`speech-sys` は `engine.rs` のみ、`objc2-screen-capture-kit` は `screen.rs` のみ）
- **G3**: 設定追加は `SettingKey` + `settings_apply.rs` の網羅マッチを維持する
- **G5**: すべての待機処理にタイムアウトを設ける
- **G6**: プロダクションコードで `unwrap`, `expect`, `panic!`, `todo!`, `unimplemented!` を使わない
- **G7**: 文字起こしテキストをログや `Debug` に出力しない
- **G8**: マイク・アクセシビリティ・画面収録権限は使用直前に `platform/macos.rs` 経由で確認する
- **G9**: 貼付（Cmd+V）より前に重い処理（履歴保存・統計・クリーンアップ）を走らせない
- **G10**: Source of Truth ファイルは `//! SOT:` ヘッダを維持する
- **G11**: ネットワーク通信はモデルダウンロードとアップデータのみに限定する（テレメトリなし）
- **Style**: em dash（U+2014）はリポジトリ全体で禁止（`-` を使う）。`scripts/guardrails.sh` が検証する

## 3. 現状アーキテクチャの棚卸し

### 3.1 そのまま流用できる部分

以下のクレート・モジュールは Tauri に依存しておらず、原則そのまま流用できる。

- `crates/murmur-core`: セッション状態機械、設定、モデルカタログ、テキスト規則、メトリクス、整形・翻訳規則、アノテーション規則
- `crates/speech-sys`: `speech.cpp` FFI
- `crates/murmur-llm`: `llama.cpp` サイドカー（JSON Lines プロトコル）
- `src-tauri/src/adapters/` の大部分:
  - `audio.rs`（cpal 録音・リサンプリング・スプール・レベルメータ）
  - `engine.rs`（speech.cpp 接続）
  - `output.rs`（クリップボード・Cmd+V 貼付）
  - `models.rs`（モデルダウンロード・SHA256 検証）
  - `refiner.rs`（LLM サイドカー管理）
  - `screen.rs` / `pointer.rs` / `frontmost.rs` / `draw.rs` / `image.rs`（アノテーション機能）
  - `settings_file.rs`（設定 JSON 永続化）
- `src-tauri/src/{inference,annotation_session,refine_session,bundles}.rs`

### 3.2 Tauri 依存の置き換えマップ

`src-tauri/src/` 内で `tauri` に依存している 13 ファイルの置き換え方針:

| 現状ファイル | 現在の依存 | 移行先・置換方針 |
|---|---|---|
| `adapters/hotkeys.rs` | `tauri-plugin-global-shortcut` | `global-hotkey` クレートを直接使用 |
| `adapters/store.rs`, `app.rs` | `app.path().app_data_dir()` 等 | 標準 macOS パス解決（`~/Library/Application Support/io.github.naoya5.murmur/`、`MURMUR_DATA_DIR` 上書き互換を維持） |
| `tray.rs` | `tauri::tray`, `tauri::menu` | Rune のトレイ API、または `tray-icon` + `muda` クレート |
| `windows.rs` | `tauri-nspanel`, `WebviewWindowBuilder` | Rune マルチウィンドウ + macOS 向け `NSPanel` / `NSGlassEffectView` / `NSWindowSharingType::None` / Accessory ポリシー / クリック透過 |
| `updater.rs` | `tauri-plugin-updater` | Sparkle 導入、または `reqwest` + `minisign-verify` による自前アップデータ（G11 の許可リスト更新が必要） |
| `lib.rs` | `tauri-plugin-autostart`, `tauri-plugin-single-instance`, `tauri::Builder` | `SMAppService`（`objc2`）による自動起動、ロックファイルによる単一起動チェック、Rune アプリエントリポイント |
| `ipc.rs`, `src/ipc/bindings.ts` | `tauri-specta`, Tauri commands/events | 全面廃止。Rust の型と `tokio::sync::mpsc` / `watch` チャネルで UI とコントローラを直接接続 |
| `controller.rs`, `settings_apply.rs`, `history.rs`, `debug.rs`, `platform/macos.rs` | `tauri::AppHandle` の引き回し | `UiSink` / `WindowController` 等の抽象トレイト（Port）に置き換え、Tauri と Rune の両方から同じランタイムを駆動可能にする |

### 3.3 UI の書き直し対象（`src/` 約 10,000 行）

- 録音ピル: `src/pill/Pill.tsx`（470 行）, `src/pill/countdown.ts`
- アノテーションオーバーレイ: `src/overlay/Overlay.tsx`（185 行）, `src/overlay/ink.ts`
- メイン画面ビュー:
  - `src/views/Settings.tsx`（1,067 行）
  - `src/views/Onboarding.tsx`（358 行）
  - `src/views/History.tsx`（357 行）
  - `src/views/Dictionary.tsx`（327 行）
  - `src/views/Models.tsx`（304 行）
  - `src/views/Home.tsx`（201 行）
- 共通コンポーネント: `Charts.tsx`（311 行）, `KeyRecorder.tsx`（193 行）, `Tabs.tsx`, `Glass.tsx`, `TextField.tsx`, `Segmented.tsx`, `Sheet.tsx`, `Button.tsx`, `Toast.tsx`, `UpdateBanner.tsx`, `Select.tsx`, `Badge.tsx`, `ProgressBar.tsx`, `Toggle.tsx`, `EmptyState.tsx`
- 横断モジュール: `src/i18n.ts`（882 行、SOT: `ui-strings`）, `src/styles.css`（SOT: `design-tokens`）, `src/lib/{format,hotkey}.ts`

## 4. Rune 導入時の技術的注意点

1. **Git 依存と `[patch.crates-io]` の必須設定**
   - Rune はプレリリース段階であり crates.io に公開されていない。`https://github.com/anomalyco/rune` の `dev` ブランチから特定コミット `rev` を固定して依存する。
   - Cargo は git 依存先の `[patch.crates-io]` を自動継承しないため、ワークスペースルートの `Cargo.toml` に upstream と同一 `rev` の `[patch.crates-io]`（`winit`, `sctk-adwaita`, `parley_engine`, `wgpu-hal`, `naga`, `accesskit_windows`, `accesskit_macos`, `accesskit_atspi_common` 等）を必ず転記する。最新の一覧はピン留め対象の `anomalyco/rune` のルート `Cargo.toml` を確認する。
2. **Metal リソースの共存（最重要リスク）**
   - Murmur は `speech.cpp`（音声認識）および `murmur-llm`（LLM サイドカー）で Metal を使用する。Rune も macOS ではネイティブ Metal バックエンドを使うため、録音中・推論中のフレーム落ちやレイテンシ悪化、終了時の Metal アボート（`lib.rs` のシャットダウン順序制約）が起きないか実機検証が必須。
3. **Taffy レイアウトの落とし穴**
   - `.grow(g)` は `flex-basis: 0` となるため、高さ未確定のカラム内で `.scroll(...)` が高さ 0 に潰れる。親の高さを明示するか `.min_h(...)` を指定する。
   - 入れ子のフレックスカラムには `.min_h(0.0)` を付与して縮小を許可する。
   - `.virtualize(...)` は `.growth(GrowthSpec)` と併用し、スクロールビューポートの最初の子に配置する。

## 5. 段階的移行ロードマップ

既存の Tauri アプリを壊さずに段階的に移行し、各フェーズでビルドとテストが通る状態を保つ。

**現況: Phase 0 から Phase 4B まで完了。** Tauri / React / Node / Vite と Phase 0 の PoC クレートは
撤去済みで、リポジトリは `murmur-core` / `murmur-runtime` / `murmur-app` / `speech-sys` /
`murmur-llm` の純 Rust 構成になっている。残る作業は macOS 実機での手動検証だけ（§8）。

### Phase 0: 技術検証 PoC（Go / No-Go 判定）（完了）

目的: 全面移行前に、Murmur 固有の macOS 要件が Rune で満たせるか最小コストで確認する。

作業内容:
- ワークスペースに実験用バイナリクレート（例: `crates/murmur-rune-poc`）を追加し、既存の `src-tauri/` には手を入れない
- `anomalyco/rune` の `dev` ブランチの最新安定コミットをピン留めし、ビルドが通ることを確認
- 最小構成で以下を実装・検証する:
  1. 非アクティブ `NSPanel` としての録音ピル（フォーカスを奪わない、`orderFrontRegardless`、全 Space 表示、透明丸角 + Liquid Glass、カプセル外のクリック透過、`NSWindowSharingType::None`）
  2. `rune-kit` の `TextInput` を使った日本語 IME 入力・確定・日本語フォント描画
  3. メニューバートレイ + `global-hotkey` の動作確認
  4. `speech.cpp` の Metal 推論と Rune の Metal 描画を同時実行したときのレイテンシ・安定性計測

Go / No-Go 基準:
- 上記 1 から 4 に致命的なブロッカーがないこと（API 不足で `objc2` フックが少量必要になる程度なら Go）

### Phase 1: バックエンドの Tauri 非依存化（`crates/murmur-runtime` 抽出）（完了）

目的: Tauri に依存しないアプリランタイムを独立クレートへ切り出し、Tauri 版と Rune 版の両方から同じサービス層を使えるようにする。

作業内容:
- `crates/murmur-runtime`（仮称）を新設し、以下を移動:
  - `controller.rs`, `inference.rs`, `annotation_session.rs`, `refine_session.rs`, `bundles.rs`, `history.rs`, `settings_apply.rs`, `app.rs`
  - `adapters/` 一式および `platform/macos.rs`
- `tauri::AppHandle` への直接依存を Port トレイトに抽象化:
  - `UiSink`: ピル状態更新、レベルメータ通知、履歴更新、ダウンロード進捗、アップデート通知
  - `WindowHost`: メイン画面表示/非表示、ピル表示/非表示・幅調整、オーバーレイ表示/非表示・クリック透過切替
  - `TrayHost`: トレイメニュー更新
- `adapters/hotkeys.rs` を `global-hotkey` ベースへ書き換え（Tauri プラグイン依存を除去）
- パス解決（`Paths::resolve`）を `AppHandle` 非依存にする
- 既存の `src-tauri/` は `murmur-runtime` の薄い Tauri アダプタとして動作し、`pnpm check` がすべて通る状態を維持する

完了条件:
- `cargo test --workspace` および `pnpm check` がすべて通る
- `crates/murmur-runtime` の依存ツリーに `tauri` / `wry` / `tao` が含まれない

### Phase 2: Rune シェル + 録音ピル + トレイの実装 （完了）

目的: 新しいアプリクレート（例: `crates/murmur-app`）を作成し、Murmur のコア体験（ホットキー -> 録音ピル -> 音声認識 -> Cmd+V 貼付 -> 履歴保存）を Rune で完結させる。

作業内容:
- `crates/murmur-app` を作成し、`murmur-runtime` を組み込む
- 起動・終了シーケンス（`lib.rs` 相当: 単一起動チェック -> ログ -> 設定 -> SQLite + スプール復旧 -> 推論スレッド -> ウィンドウ -> コントローラ -> ホットキー -> トレイ -> アイドルアンロード、終了時のモデル解放）を実装
- 録音ピル UI を Rune で実装:
  - 状態別表示（Recording 波形レベルメータ、Transcribing グロー、Refining / Translating バッジ、Undo カウントダウン、エラー・通知表示）
  - カプセル幅変更のスプリングアニメーション
  - クリック操作（停止・キャンセル・Undo）
- メニューバートレイを実装（録音トグル、言語切替、直近履歴のコピー・整形前/翻訳元テキストコピー、メイン画面を開く、終了）
- `SMAppService` による自動起動（`autostart`）を実装

完了条件:
- Rune バイナリ単体でホットキー録音 -> 文字起こし -> 貼付 -> 履歴保存が一通り動作する
- レイテンシ（G9）が Tauri 版と同等以上である

### Phase 3: メインウィンドウ全画面の Rune 実装 （完了）

目的: `src/views/*` と `src/components/*` の全機能を Rune + `rune-kit` へ移植する。

作業内容:
- デザイントークン（`src/styles.css`）と日英 UI 文字列（`src/i18n.ts`）を Rust モジュールへ移植し、`SOT: design-tokens` / `SOT: ui-strings` の移行計画を整える
- 共通 UI コンポーネント群を構築:
  - Button, Toggle, Segmented, Select, TextField, Tabs, Sheet, Toast, Badge, ProgressBar, EmptyState, UpdateBanner
  - `KeyRecorder`（ホットキー収録入力）
  - `Charts`（Home 画面の日別文字数・節約時間チャート）
- 各画面を順次実装:
  1. サイドバーナビゲーション + Onboarding（権限案内・初期モデル取得）
  2. Home（サマリ統計・チャート・最近の文字起こし）
  3. History（一覧・ページング・検索・コピー・削除・整形/翻訳バッジと原文展開）
  4. Dictionary（単語登録・読み・編集・削除・IME 入力確認）
  5. Models（カタログ一覧・ダウンロード進捗・キャンセル・削除・実験機能モデルの条件表示）
  6. Settings（一般・録音・ホットキー・実験機能: Cleanup / Translation / Annotations の全設定項目）
- Rune のヘッドレスモードを使い、主要画面のレンダリング・操作テスト（スナップショット / 要素ツリー検証）を追加

完了条件:
- 全画面がコントローラ・設定・SQLite と実動作で接続されている
- ヘッドレス UI テストが CI で通る

### Phase 4: アノテーションオーバーレイ・自動更新・配布・Tauri 撤去（完了: 4A / 4B）

目的: 残りの実験機能と配布基盤を移行し、Tauri / Node / Vite 依存を完全に撤去する。

作業内容:
- アノテーション描画オーバーレイを Rune で実装:
  - 対象ディスプレイ全面の透明非アクティブパネル（`NSWindowSharingType::None`）
  - Shift キー押下中のみクリック透過を解除し、ドラッグで自由曲線ストロークを描画（0.65s 保持、0.85s フェード）
  - 0..1 正規化座標を `annotation_session` へ送信
- 自動更新を実装（Sparkle または `reqwest` + `minisign-verify` で `latest.json` を検証・適用）
- macOS 配布パイプラインを Tauri CLI から移行:
  - `.app` バンドル生成（`Info.plist`, アイコン, `murmur-llm` サイドカー + `default.metallib` / `ggml-tensor.metallib` 同梱）
  - コード署名・公証・DMG 作成・リリース自動化（`.agents/skills/murmur-release` および `.github/workflows/` 更新）
- Tauri / フロントエンド資産の撤去と整理:
  - `src-tauri/`, `src/`, `index.html`, `pill.html`, `overlay.html`, `package.json`, `pnpm-lock.yaml`, `vite.config.ts`, `biome.json`, `tsconfig*.json` を削除
  - `scripts/guardrails.sh` を更新（G4 の TS bindings チェックを削除し、Rune クレート構成に合わせた G1/G2/G10/G11 チェックへ更新）
  - `AGENTS.md`, `docs/ARCHITECTURE.md`, `README.md`, `README.ja.md`, `CONTRIBUTING.md` を更新

完了条件:
- すべての既存機能（通常ディクテーション・整形・翻訳・アノテーション・設定・モデル管理・自動更新）が Rune 版アプリでエンドツーエンド動作する（G13）
- 配布用署名済み `.app` / DMG が生成でき、権限・アップデートが正常に動作する

## 6. クラウド環境と macOS 実機の作業分担

クラウド環境（Linux 等）で実行する場合、macOS 専用フレームワーク（AppKit / Metal / ScreenCaptureKit）のリンクや実機 UI 検証ができない点に注意し、タスクを以下のように分担する。

### クラウド環境で先行して進められる作業
- **Phase 1 の大部分**: `crates/murmur-runtime` へのコード移動、`AppHandle` のトレイト抽象化、Tauri 非依存ユニットテストの整備（`cfg(target_os = "macos")` の境界を保ちつつ `murmur-core` と共通ロジックを検証）
- **Phase 3 の UI 構造・トークン・文字列移植**: `i18n` / デザイントークン / 状態バインディング / Rune ビュー構造の実装、Linux 上での Rune ヘッドレスビルド・レイアウトテスト（利用可能な場合）
- **ドキュメント・ガードレール更新案の準備**

### macOS（Apple Silicon）実機での検証が必須の作業
- **Phase 0 全体**: Metal バックエンドでの Rune 描画と `speech.cpp` / `llama.cpp` の共存検証、非アクティブ `NSPanel`・Liquid Glass・`NSWindowSharingType::None`・クリック透過・日本語 IME の動作確認
- **Phase 2 / 4 の実機 E2E**: 実マイク録音・グローバルホットキー・Cmd+V 貼付・アノテーション画面収録とストローク描画・`SMAppService` 自動起動
- **署名・公証・`.app` / DMG 配布確認**

## 7. 作業開始時のチェックリスト（クラウドエージェント向け）

1. `git status` とブランチ（`feat/rune-migration`）を確認し、既存の `crates/murmur-core` テストが通ることを確認する
2. まず `anomalyco/rune` の最新 `dev` コミットを確認し、Phase 0（PoC）または Phase 1（`murmur-runtime` 切り出し）のどちらから着手するかを明確にする
   - クラウド環境が Linux の場合は **Phase 1（`crates/murmur-runtime` の Tauri 非依存化）** から先行着手すると手戻りが少ない
   - macOS 環境の場合は **Phase 0（`crates/murmur-rune-poc` の Go/No-Go 検証）** を最優先で実施する
3. 変更ごとに `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `bash scripts/guardrails.sh` を実行し、G1 から G12 を維持する
4. 未検証の項目（特に macOS 実機が必要な項目）は PR / コミットコメントに明記する（G13）

## 8. 残作業: macOS 実機での手動検証（G13）

コードの移行は完了しており、以下はすべて「実際の Mac（Apple silicon）でアプリを操作して確認する」
項目。1 つでも失敗したら、その項目を直してから完了とする。

### 8.1 ビルドとバンドル

- [ ] `cargo test -p murmur-core` と `bash scripts/check.sh` がローカルの macOS で通る
- [ ] `bash scripts/build-sidecar.sh` が `target/sidecar/` に `murmur-llm`, `default.metallib`,
      `ggml-tensor.metallib` を用意する
- [ ] `SIGN_IDENTITY="Murmur Self-Signed" bash scripts/bundle-macos.sh --dmg --updater-tarball` が
      `target/bundle/Murmur.app`, `Murmur_<version>_aarch64.dmg`,
      `Murmur_<version>_aarch64.app.tar.gz` を作る
- [ ] 生成した `.app` を起動でき、`codesign --verify --deep --strict` が通る
- [ ] DMG をマウントして Applications へドラッグし、初回起動の「このまま開く」が機能する

### 8.2 通常のディクテーション

- [ ] `Option + Space` で録音が始まり、ピルが表示される（フォーカスを奪わない・全 Space 表示・
      カプセル外はクリック透過）
- [ ] もう一度押すと文字起こしが走り、前面アプリのカーソル位置に `Cmd + V` で貼り付く
- [ ] アクセシビリティ未許可・セキュア入力欄では貼り付かず、クリップボードにコピーされる
- [ ] `Esc` で取り消し、3 秒以内の `Esc` で取り消しが戻る
- [ ] 履歴・統計・日別集計に 1 行残り、スプールが消えている（G9: 重い処理は貼付の後）
- [ ] 停止から貼付までのレイテンシが Tauri 版と同等以上（ヒストリの `latency_ms` で確認）

### 8.3 Metal の共存（最重要リスク）

- [ ] `speech.cpp` の推論中にピルの波形が 60/120 Hz で滑らかに動く（フレーム落ちなし）
- [ ] 整形（Cleanup）と翻訳（Translation）を有効にした状態で、サイドカーの推論と描画が同時に走っても
      タイムアウトやフレーム落ちが起きない
- [ ] 終了時に Metal のアボートなくプロセスが終わる（モデル解放の順序）

### 8.4 メインウィンドウ

- [ ] サイドバーの 6 画面（Onboarding / Home / History / Dictionary / Models / Settings）が
      すべて描画され、数値と一覧が実データと一致する
- [ ] History のページング・検索・コピー・削除、整形/翻訳バッジと原文の展開が動く
- [ ] Dictionary で日本語 IME の変換・確定ができ、登録した語が次の録音から反映される
- [ ] Models でダウンロード・進捗・キャンセル・削除が動く
- [ ] Settings の各項目が保存され、次の起動でも残る（実験的な機能のオン/オフを含む）

### 8.5 メニューバー・権限・自動起動

- [ ] トレイメニューの録音トグル、言語切替、最近の履歴のコピー、メイン画面を開く、終了が動く
- [ ] マイク・アクセシビリティ・画面収録の権限が、使用直前にだけ求められる（G8）
- [ ] ログイン時の自動起動（`SMAppService`）をオン/オフでき、実際にログインで起動する

### 8.6 実験的な機能

- [ ] 整形: つなぎ言葉を含む日本語が整えられ、150 文字超と短い文はスキップされる
- [ ] 翻訳: `Option + Shift + E` で日本語を録音し、英語が貼り付く。失敗時は日本語がコピーされる
- [ ] アノテーション: `Option + Shift + S` で声と画面を記録し、`Shift` ドラッグで描画、停止で
      画像と印付きの文が貼り付く。バンドルフォルダが 0700/0600 で作られる
- [ ] 各機能をオフにすると、ホットキー・プロセス・モデル・フォルダのどれも動かない

### 8.7 自動更新

- [ ] 旧バージョンの `.app` から Settings > About でチェックし、新バージョンが見つかる
- [ ] インストール → 再起動 → About のバージョンが上がっている
- [ ] 署名が一致しない `latest.json` ではインストールが拒否される

### 8.8 既知の残課題

- [x] `scripts/e2e.sh` を Rune シェルへ移植した。デバッグ用フック（`SIGUSR1` / `SIGUSR2` /
      `SIGINFO`、`MURMUR_DEBUG_HOTKEY`、`MURMUR_DEBUG_VIEW`）は `crates/murmur-app/src/debug.rs`、
      対象バイナリは `target/debug/murmur-app`。既定のケースは 77/77 が通った。
- [ ] アノテーション群（`scripts/e2e.sh annotations`）は、スクリプトを動かすターミナルに
      「画面収録」の権限がある環境で通るか確かめる
