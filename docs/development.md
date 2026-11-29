# ビルドと開発

## Windows

egui 版は Windows 用の検証ビルドまたは手元のソースから試せます。合成入力での録画・再生と、マイク・Spout・SteamVR の実機確認は [Windows 検証手順](windows-check.md) を参照してください。

Tauri 版の開発パッケージには Rust 1.96.0、MSVC x64 のリンクツール、Windows SDK、WebView2 Runtime、Git、PowerShell 7 を使います。Rustの版は `rust-toolchain.toml`、クレートは `Cargo.lock` に固定しています。C/C++のライブラリ、CMake、外部SDKのダウンロードは不要です。

リポジトリ直下で実行します。

```powershell
cargo fmt --all -- --check
cargo test --locked --release --workspace
.\tools\build-product.ps1
```

`out/packages/` に単体版・第三者notice・ハッシュ付きmanifestが作られます。既存の出力フォルダーは上書きしません。

音声・ネットワーク機器を使う検証は通常のテストから分離しています。通常の `cargo test` はマイク録音を開始しません。obs-websocketとの連動は、テスト内の偽サーバー（`127.0.0.1`）で検証します。OSCの通信テストを明示実行する場合は、OSの通信許可ダイアログが出ることがあります。

```powershell
cargo test --locked --release -p vsm-live loopback_transport_and_query_discovery -- --ignored
```

## 構成

eguiへの移行版は`cargo run --locked --release -p vsm-egui`で起動できます。[egui / SteamVR / Monadoの構成・検証手順](egui-vr.md)を参照してください。0.3.0は同じegui版をWindows x64にZIPで、Linux x86_64にAppImageで配布します。

| パス | 役割 |
| --- | --- |
| `crates/vsm-core` | 座標処理、HRTFバイノーラル処理（sofar）、WAV、保存記録の再処理 |
| `crates/vsm-live` | WASAPI / PipeWire入力・出力、OSCQuery・OSC受信、リングバッファと記録、obs-websocket連動 |
| `crates/vsm-video` | WindowsのSpout受信 / LinuxのSpout2PW受信、映像プレビュー、Media Foundation / FFmpegのMP4録画 |
| `crates/vsm-app` | PC / VR共通の入力・収録制御、スナップショット、ネイティブ再生 |
| `crates/vsm-ui` | 共通のegui画面・VR部品と日本語フォント |
| `crates/vsm-vr` | VulkanによるSteamVR / Monadoのオーバーレイ（実機検証待ち） |
| `apps/egui` | 移行先のPC版（eframe / wgpu） |
| `apps/desktop` | Rust/Tauriの単体版と静的HTML・CSS・JavaScript |
| `integrations/unity` | 口追跡モジュールのアセットと導入資料 |

音声処理はRust側で動作します。GUIには操作と状態通知を渡し、ブラウザーからマイクを取得しません。画面のビルドにNode.jsは不要です。

既存の保存記録・OSCアドレス・記録イベントには互換性のため旧識別子（`native_obs_*`、`obs.events.jsonl`、`obs_timestamp_ns`、`VBS/Ref` など）が残っています。表示名の変更と同時にこれらを書き換えないでください。

## HRTFデータ

空間処理は `crates/vsm-core/src/dsp.rs` の `Binaural` です。SADIE IIのSOFAファイルをzlib圧縮したものを `include_bytes!` でexeに埋め込み、初回使用時に一度だけ展開・解析します（releaseで約1秒）。単体版は起動時に別スレッドで先読みします。

入手元・ハッシュ・作り直す手順は [crates/vsm-core/assets/hrtf/README.md](../crates/vsm-core/assets/hrtf/README.md) を参照してください。debugビルドでも解析と畳み込みが遅くならないよう、`Cargo.toml` でsofarなどの依存だけ最適化しています。

## Linux

### AppImageの作成

Linux x86_64版はUbuntu 24.04で作成します。`linux-native` CIが使うビルド依存に `patchelf` と `squashfs-tools` を加え、専用FFmpegを構築してから実行します。

```sh
export VSM_FFMPEG_PREFIX=/tmp/vsm-ffmpeg
python3 tools/build-linux-ffmpeg.py --prefix "$VSM_FFMPEG_PREFIX"
python3 tools/build-appimage.py --output out/linux-release
(cd out/linux-release && sha256sum -c SHA256SUMS)
```

出力はAppImage・同じ版のLinux用対応ソースZIP・`SHA256SUMS` の3ファイルです。スクリプトはreleaseビルド、同梱ライブラリーの解決先とglibc要求の検査、AppImageからのバージョン照合を行います。同じ出力先への上書きを防ぎます。固定ハッシュのAppImageランタイムとそのソースを `.deps/appimage/` に保存します。入力のキャッシュがそろっていれば `--offline` で作成できます。公開する3ファイルは[実機確認の手順](linux.md#vrchatでの短時間の確認)に使った組を選んでください。

### ネイティブバックエンド

依存関係・Spout2PWの設定・配布条件は[Linux / Proton手順](linux.md)を参照してください。現在のソースは、PipeWireの録音・モニター、Spout2PW映像の受信・プレビュー、専用LGPL FFmpegによるH.264/AAC保存に対応します。独自部分はMITです。デスクトップのLinuxビルドでは`linux-native` featureを自動的に有効にします。

```sh
cargo build --locked --release -p vsm-studio
cargo test --locked --release --workspace --features vsm-video/linux-native,vsm-live/linux-native
```

共通処理だけのテストは、ネイティブ映像・GUI開発ライブラリーがない環境でも実行できます。

```sh
cargo test --locked --release -p vsm-core -p vsm-live -p vsm-video
```

Spout2PWはProton側で別途導入・起動します。対応Protonと同じprefixで送信アプリを実行し、LinuxのVSMとは同じユーザーのPipeWireサーバーで接続してください。通常の画面キャプチャを撮影レンズ映像として代用しません。Linuxの録画はVA-API、NVENCの順にGPUのH.264を試し、使用できない場合だけOpenH264へ切り替えます。選択した方式・GPUデバイス・代替理由をVideoStatusとVideoReportに記録します。実際のVRChatカメラ・実マイクでの同期、長時間録画は追加検証の対象です。

独自部分のMITとWindowsのパッケージ構成を維持します。LinuxにはLGPL FFmpegやSpout2PWの条件も適用されます。GPL構成のFFmpegへのリンクはビルド時・実行時に拒否します。既存のWindows用`tools/build-product.ps1`ではLinuxをパッケージ化しません。

Windowsの録画はMedia Foundationを使い、映像はSpout受信と同じGPUのH.264ハードウェアMFTを優先します。専用D3D11デバイスのmultithread保護を有効にし、DXGI device managerとNV12テクスチャをSink Writerへ渡します。BGRA→NV12変換はCPUで行い、AAC音声の処理方式は変わりません。

複数GPUのドライバーが共存する環境では、device activationが古いMFT DLLを読み込んで最初の入力後に進行しなくなる事例を確認しました。列挙したハードウェアMFTのCLSIDから現在のCOM class factoryを取得し、Sink Writerの初期化中だけプロセス内へ登録して優先します。レジストリ・ドライバー・他アプリの設定は変更しません。初期化は直列化し、登録は解除します。選択されたMFTのhardware属性を確認し、実際の方式・名前・adapter/LUIDをVideoStatusとVideoReportに記録します。初期化に失敗してソフトウェアへ切り替えた場合は理由も保存します。未完了のネイティブ解放が残る場合は再試行しません。

開発用の `video-check record-vrchat <mp4> [seconds] [fps] [bitrate]` は実Spout映像と生成音声だけで収録・停止・デコードを確認します。マイクやOSCは使いません。`record-benchmark` は1080p合成映像を使い、最大3600秒の連続試験に対応します。120秒以上では進捗を30秒ごとに出力し、録画終了とデコード開始の境界を出力します。CPU負荷の比較ではデコード区間を除外し、GPU使用はプロセス別の映像エンジンを確認してください。

録画停止は先に同一のcutoffを予約し、遅延音声の末尾・エンコーダー終了・ファイル結合を保存workerで処理します。Windowsの終了処理はMTAスレッドが所有し、呼出元は30秒で完了を確認できなければ失敗を通知します。未完了のネイティブ資源を強制解放せず保持し、追加の録画開始を防ぎます。後から正常に解放できれば再開始できます。

確認順は、LinuxのGUIと実音声入出力 → 実カメラの映像入力 → 合成映像・音声でエンコードと保存 → VRChatと実マイクで同期・方向・停止復旧 → 長時間録画です。WSLでのビルド・共通テストは、Proton/Wine・GPU・音声機器を使った検証の代わりにしません。Spout2PWの実通信と仮想音声デバイスでの確認手順・結果は[Linux手順](linux.md)に記録しています。

調査元（2026-10-05確認）：[Media FoundationのハードウェアMFT設定](https://learn.microsoft.com/en-us/windows/win32/medfound/mf-readwrite-enable-hardware-transforms)、[Spout2](https://github.com/leadedge/Spout2)、[Spout2PW](https://github.com/hoshinolina/spout2pw)、[PipeWireのCOPYING](https://github.com/PipeWire/pipewire/blob/master/COPYING)、[libvaのCOPYING](https://github.com/intel/libva/blob/master/COPYING)、[RustのMP4 reader/writer候補](https://github.com/alfg/mp4-rust)。候補ライブラリは未採用です。

## 依存物の更新

Rust依存を変更したらnoticeも更新してください。CIは、コミット済みのnoticeが `Cargo.lock` と一致するか確認します。

```powershell
python tools/rust_notices.py docs/third-party
python tools/rust_notices.py docs/third-party/egui --product vsm-egui
```

このスクリプトは、単体版に含まれるクレートのライセンスを確認し、GPL・LGPLなどの選択肢しかないクレートがあれば失敗します。Windowsの製品ビルドではPythonはnotice生成と再配布用パッケージ作成だけに使います。Linuxの専用FFmpegの構築スクリプトにもPythonを使いますが、製品実行時には不要です。

## Windows x64の配布用ZIP

WindowsのMSVC x64環境で、Python 3.11以降を使って作成します。

```powershell
python tools/build-windows-egui.py --output out/windows-release
```

製品ZIPには `Virtual Spatial Mic/vsm.exe`（egui）、`vsm-native.exe`（保存記録の検査・再処理）、ライセンスを同梱します。同じ出力先にWindows用の対応ソースZIPと `SHA256SUMS` を生成します。LinuxでクロスビルドするときはRustターゲット `x86_64-pc-windows-gnullvm` とLLVM-MinGWのUCRT版を使い、ツールチェーンの `bin` をPATHに追加して `--target x86_64-pc-windows-gnullvm --llvm-mingw <ツールチェーンのルート>` を指定します。MinGWランタイムのライセンスもそのビルドから同梱します。

CIの `virtual-spatial-mic-release-candidate` はWindows・Linux両方の配布物とソースZIP、共通の `SHA256SUMS` をまとめたアーティファクトです。

## Tauri互換版のパッケージ

公開用リポジトリの変更をコミットしてから実行します。

```powershell
.\tools\build-product.ps1 -Release
```

`-Release` はnoticeが最新か確認したうえで、バイナリーと一緒に `virtual-spatial-mic-<version>-mpl-sources.zip` を生成します。単体版に含まれるMPL-2.0のクレートを、crates.ioの元の `.crate` ファイルのまま（Cargo.lockのSHA-256で照合）収録します。バイナリーと同じダウンロード場所にこのアーカイブを追加料金なしで置き、`SOURCE.txt` を残してください。

ライセンスの扱いは[依存物とライセンス](dependencies.md)を参照してください。テストで生成した音声、実機の記録、端末固有の設定、アクセス情報はコミットしません。
