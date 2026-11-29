# Linux / Proton の Spout 映像

Windows アプリの Spout2 出力を、Spout2PW が同じ Proton prefix 内で受信し、PipeWire の映像ストリームとして公開します。Linux ネイティブの VSM がそのストリームを受信します。

## AppImageで起動する

Linux x86_64のデスクトップで、配布一覧から `virtual-spatial-mic-0.3.0-linux-x86_64.AppImage` を取得します。録音・録画の保存先は「設定」から選べます。[配布一覧](https://github.com/1hira-c/virtual-spatial-mic/releases)

```sh
chmod +x virtual-spatial-mic-0.3.0-linux-x86_64.AppImage
./virtual-spatial-mic-0.3.0-linux-x86_64.AppImage
```

音声には稼働中のPipeWire、セッションマネージャー（WirePlumber等）、`pw-dump`（Ubuntuでは `pipewire-bin`）を使います。描画にはVulkanローダーと対応ドライバー、映像入力・録画にはEGL/GLES、libdrm、VA-APIライブラリーを使います。録画・再生用のFFmpegとOpenH264はAppImageに同梱しています。FUSEを使えない環境では、同じファイルに `--appimage-extract-and-run` を付けて起動できます。VRオーバーレイを使うときはSteamVRまたはMonado系のランタイムを起動します。[VRの設定](egui-vr.md)

VRChatの映像を使う場合は、下記の「Spout2PWの取得と起動」に従ってProtonの起動オプションを設定します。口追跡モジュールはWindows版と共通です。[アバターへの導入](getting-started.md)

## VRChatでの短時間の確認

1. 配布候補3ファイルを同じフォルダーに置いて `sha256sum -c SHA256SUMS` を実行し、そのAppImageを通常起動します。
2. 口追跡モジュールを入れたアバターでOSCをONにし、VRChatのマイクをアンミュートにします。VSMの入力を有効にして、声のメーターと口元・カメラの追跡を確認します。
3. VRChatのカメラでSpoutをONにし、VSMの「録画」でプレビューを確認します。声とワールド音が入る状態で10秒ほど録画し、途中でカメラを動かして停止します。
4. 「ライブラリ」で映像と左右の音、シーク、マイク／ゲーム音の個別再生を確認します。保存した `video.mp4` を外部プレイヤーでも開き、既定のミックスで両方の音が聴こえることを確認します。同じSHA-256の候補を公開に使います。

## ソースからビルドする場合の依存関係

| 用途 | 必要なもの | Arch Linux のパッケージ |
| --- | --- | --- |
| VSM のビルド | Rust 1.96、C コンパイラー、pkg-config | `base-devel`、本リポジトリ指定の Rust |
| 専用LGPL FFmpegの構築 | Python 3.12以降（製品実行時は不要） | `python` |
| Linux の映像受信 | PipeWire / SPA の開発ファイル | `pipewire` |
| GPU 共有バッファーの読み出し | EGL、OpenGL ES、DRM ヘッダー、対応 GPU ドライバー | `libglvnd libdrm mesa` |
| Linux の H.264 / AAC / MP4 保存 | 専用LGPL FFmpeg、VA-API、OpenH264 | `libva openh264` と下記ビルド手順 |
| デスクトップ GUI | GTK3、WebKitGTK 4.1、libsoup3 | `gtk3 webkit2gtk-4.1 libsoup3` |
| GUI 内での保存メディア再生 | GStreamer の WAV / H.264 / AAC デコーダー | `gst-plugins-good gst-libav` |
| Windows 側の Spout → PipeWire 変換 | Spout2PW 0.4.5、Proton 11、Vulkan ドライバー | 下記の別配布物、Steam、`vulkan-radeon` 等 |

Arch の不足パッケージは、通常の端末で次のように導入します。すでに導入済みのものは `--needed` で省略されます。

```sh
sudo pacman -S --needed base-devel python pipewire libglvnd libdrm mesa libva openh264 gtk3 webkit2gtk-4.1 libsoup3 gst-plugins-good gst-libav
```

WebKitGTK は子プロセスを含む実行環境も必要です。本環境では WebKitGTK / JavaScriptCoreGTK 2.54.2 をシステムへ導入後、通常のユーザー権限で GUI の起動・操作・メディア再生を確認しました。

保存先の初期値は「書類 / Virtual Spatial Mic / Recordings」です。XDG の書類フォルダーが未設定の場合は、アプリのローカルデータディレクトリー内の `Recordings` を使います。GUI から保存先を変更できます。

録画・egui版の再生用FFmpegは、GPL/nonfree/version3を無効化した9.0.2を次のコマンドでビルドします。Python 3.12以降、`make`、Cコンパイラー、`pkg-config`、上記のVA-API / OpenH264開発ファイルが必要です。任意で`nasm`があればCPU処理のアセンブリ最適化も有効になります。再生用の`swresample`、WAV / MOV demuxer、H.264 / AAC / PCM decoderも有効にします。以前の専用FFmpegがある場合も、この構成で再ビルドしてください。

既存のインストール先へ再構築するときは、共有ライブラリーを使用中のVSMや検証プロセスを終了してください。別のインストール先を使う場合は`--prefix`で指定します。

```sh
python3 tools/build-linux-ffmpeg.py
# ソースアーカイブがキャッシュ済みなら通信せず再構築できる
python3 tools/build-linux-ffmpeg.py --offline
```

公式ソースのアーカイブをSHA-256で固定し、`.deps/ffmpeg-lgpl/install`に共有ライブラリーだけを構築します。NVENC用のMITライセンスの`nv-codec-headers`も固定して取得します。システムパッケージやシステムFFmpegは変更しません。別の導入先を使う場合は`VSM_FFMPEG_PREFIX`で指定します。ライブラリー名には`-vsm`を付け、システムのGPL構成へ誤接続しないようにします。ビルド時と実行時にライセンスを確認し、GPL/nonfree構成を拒否します。

OBS と obs-pwvideo は VSM の受信に必要ありません。画面キャプチャを経由しません。Spout2PW と送信アプリは同じ prefix、VSM と Spout2PW は同じユーザーの PipeWire サーバーを使います。

Spout2PW 自体をソースからビルドする場合だけ、Meson、Ninja、MinGW-w64、Wine の開発ファイル、D-Bus、GBM、DRM、Vulkan の開発ファイルが追加で必要です。VSM のビルドには Wine / MinGW は不要です。

## Spout2PW の取得と起動

元の [hoshinolina/spout2pw](https://github.com/hoshinolina/spout2pw) は archived です。[tasokait/spout2pw の v0.4.5](https://github.com/tasokait/spout2pw/releases/tag/v0.4.5) を基準にします。Proton 11 対応を含む継続フォークです。将来独自フォークへ差し替える場合も、VSM 側は同じ PipeWire 通信経路を使えます。

バイナリー、Spout2PW のソース、ライセンスを VSM のソースへ混ぜず、別ディレクトリで管理してください。検証用のダウンロード先は Git 管理対象外の `.deps/` です。

検証に使用した配布物は `spout2pw-bin-0.4.5.tar.gz`、SHA-256 は `362d6654f50303296eea2846fcca7bac31bdf2078c20138c8a9592b965f794aa` です。展開は `tar -xzf ... -C <directory>` で行います（アーカイブ直下にランチャーがあるため `--strip-components` は指定しません）。

Steam の対象アプリの起動オプションは、展開先に合わせて次のように設定します。

```text
/absolute/path/to/spout2pw/spout2pw.sh %command%
```

Spout2PW のインストールは prefix に変更を加えるため、検証には専用の prefix を使います。既存の VRChat prefix の終了や書き換えを検証スクリプトから行わないでください。

サンプル用prefixへのインストールは、実際のVRChat用prefixには反映されません。実VRChatでも、Steamの起動オプションにランチャーを指定し、初回はVRChatを終了してから起動してください。Spout2PWの初回導入・更新は対象prefixのWineサーバーを停止する場合があります。

このリポジトリで`.deps/spout2pw`へ展開済みなら、次のコマンドでSteamへ設定する起動オプションを表示できます。別の展開先は`VSM_SPOUT2PW_DIR`で指定します。ラッパー自身はMITで、Spout2PW本体とは分離しています。

```sh
bash tools/launch-spout2pw.sh --print-launch-option
```

同じprefixのVRChatがすでに動いている場合、このラッパーは導入処理を実行せず終了します。VSM側も、同じprefixのSpout2PWが起動していない場合は「Spout2PWの準備が必要です」と表示します。別prefixのサンプル用ブリッジは準備完了とみなしません。

デスクトップ版は `VRCSender` に数字を続けた送信元だけを自動選択します。他アプリの Spout やウェブカメラを代わりに取り込みません。複数の prefix で同じ送信元名を使うと接続を拒否します。送信元を一つにするか、送信アプリ側で一意の名前を設定してください。

## ビルドと確認

```sh
cargo build --locked --release -p vsm-studio
cargo test --locked --release --workspace --features vsm-video/linux-native,vsm-live/linux-native

# GUIを開かず、Spout2PWの送信元を確認する
cargo run --locked -p vsm-video --features linux-native --example linux-video-check -- senders
cargo run --locked -p vsm-video --features linux-native --example linux-video-check -- preview VRCSender1 3
# 新しい出力ファイルへ実カメラ映像と生成テスト音を保存。マイクは開かない
cargo run --locked -p vsm-video --features linux-native --example linux-video-check -- record out/camera-check.mp4 3 VRCSender1
```

実マイクは GUI の手動選択で PipeWire の入力ノードを指定できます。VRChat の自動選択は、VRChat の入力ストリームから実際につながっている入力デバイスを追跡します。

録画用の「VRChat音声」は、VRChatの再生ストリームをすべてPipeWire内でステレオへ合成します。Proton / Wineが同じVRChatプロセスから複数ストリームを公開しても、そのまま取得します。ユーザーによる出力設定の変更や、1本への絞り込みは不要です。録画開始時にストリームがなくても待機し、途中の追加・削除・再作成に追従します。音声がない区間は録画側で無音として保存し、動画録画を継続します。元の再生先は変更せず、他アプリやデスクトップ全体の音声へ切り替えません。PipeWireへの接続等が失敗した場合は「録画用のVRChat音声キャプチャー」と対象を明示します。

合成入力は同名ノードでも各ポートIDで接続します。取得した音声ブロックはコールバック内ですべて渡し、イベントが重なった際に最新の1ブロックだけを残す処理は行いません。取得時刻には合成入力の共通グラフ時計を使い、再接続で時刻が重なる場合はサンプル列が重複しないよう補正します。接続数と最大補正量は録画レポートの`game_audio_capture.streams`と`max_timestamp_correction_ns`で確認できます。追加パッケージは不要です。

マイクとゲーム音声のトラックは既存の保存形式を使います。Linux でも `qpc_ns` / `qpc_100ns` という既存のキーを維持しますが、値は全クレートで共通の `CLOCK_MONOTONIC` です。映像時刻は受信側で GPU 読み出しを始める前の取得時刻で、VRChat レンダラー自身の描画時刻ではありません。

H.264エンコーダーはVA-APIの各render node、NVENC、OpenH264の順に初期化を試します。AMDの内蔵GPUをDRMのデバイス情報で識別し、見つかれば先に試すことで、ゲームが使う独立GPUから録画処理を分離します。デバイス番号は固定しません。VA-APIの同時送信数は`async_depth=1`に制限します。AMD / Intelの対応GPUではVA-API、NVIDIAの対応GPUではNVENCを使います。ハードウェアが使えない場合だけCPUのOpenH264（BSD-2-Clause）へ切り替え、失敗理由を保存します。実際に選択したエンコーダー名、VA-APIデバイスパス、代替理由は`VideoStatus`と録画レポートの`encoder`に記録します。色変換・GPUへのアップロードとAACはCPU処理が残ります。

明示的な検証には`VSM_VIDEO_ENCODER=vaapi|nvenc|openh264`を指定できます（既定は`auto`）。`vaapi` / `nvenc`を明示した場合は、使用できなければエラーとし、CPUへ切り替えません。複数GPUからVA-APIデバイスを固定する場合は、例として`VSM_VAAPI_DEVICE=/dev/dri/renderD128`を指定します。NVENC用ヘッダー13.0.19の構成はNVIDIAドライバー570以降が必要です。NVIDIA実機での動作は未検証です。

```sh
# 実GPUで640×360と1920×1080を保存・復号する明示テスト
VSM_VIDEO_ENCODER=vaapi cargo test --locked -p vsm-video --features linux-native \
  --test linux_recording native_hardware_encoder_produces_a_decodable_mp4 -- --ignored --exact
```

Linux の保存メディア再生は、WebKitGTK が Tauri の `asset://` から音声・動画を再生できない[上流の制限](https://github.com/tauri-apps/tauri/issues/3725)に対応するため、Rust 側の loopback HTTP 経路を使います。認可済みの WAV / MP4 / M4A だけを開き、プロセスごとのランダムな URL で提供します。127.0.0.1 の動的ポートに限定し、外部の Origin、任意パス、未登録ファイルは拒否します。Range / HEAD と 64 bit のシークをサポートし、64 KiB 単位で転送します。ファイル全体を WebView や Rust のメモリーへ読み込みません。Windows の asset 経路は維持します。

## 再現用の実通信テスト

次のテストは通常の `cargo test` に含めません。Spout2PW と公式 [Spout2 SDK examples](https://github.com/leadedge/Spout2/releases/tag/2.007.018) の `WindowsSender.exe` を別途取得します。復号による検証ツールとしてだけ`ffmpeg` / `ffprobe`を使います。製品はそのコマンドを呼び出しません。

```sh
cargo build --locked -p vsm-video --features linux-native --example linux-video-check
python3 migration/check-spout2pw.py \
  --proton "$HOME/.local/share/Steam/steamapps/common/Proton 11.0" \
  --bridge /absolute/path/to/spout2pw \
  --sender /absolute/path/to/SpoutDX/WindowsSender.exe
```

スクリプトは `.deps/vsm-spout2pw-check-prefix` という専用 prefix だけを初期化・終了します。既存の未管理 prefix が同じ場所にある場合は拒否します。通常の Steam 設定は変更しません。再実行は `--output out/linux/another-check` で新しい出力先を指定してください。生成物を上書きしません。

音声は、一時的な仮想入力・仮想出力と合成テスト音だけで別途確認します。追加のテスト用依存は `pactl`（Arch: `libpulse`）、`pw-cat`、稼働中の `pipewire-pulse` です。

```sh
cargo build --locked -p vsm-live --features linux-native --example linux-audio-check --bin vsm-live-check
python3 migration/check-linux-audio.py --output out/linux/audio-check
```

仮想デバイスとテスト音のプロセスは終了時に除去します。実マイクや物理スピーカーは開きません。音声合成テストはプロセス固有のノード名の接頭辞に限定し、実VRChatが同時に起動していても取り込みません。左右の異なるテスト音を使い、ストリーム数の0→1→2→1→0→1への変化、同名ノード2本の合成と音量、ステレオ分離、他アプリ音声の除外、取得時刻の単調増加を検証します。結果JSONと合成音声は指定した新規出力フォルダーへ保存します。

egui版のライブラリ再生は、専用のPipeWireとWirePlumberを使って確認できます。収録モニターのミュートを復元した状態で、ライブラリ再生のサンプルが仮想出力に届くことを検証します。

```sh
dbus-run-session -- python3 migration/check-linux-audio.py --library-playback
```

## GUI の実操作テスト

GUI 用テストだけ Node.js 22 以降が必要です。製品のビルド・実行に Node.js は不要です。通常のデスクトップと PipeWire が動いている状態で実行します。

```sh
cargo build --locked -p vsm-studio
node migration/check-linux-gui.mjs --output out/linux/gui-check
```

検証用の WebKit プロファイル、設定、保存音声、スクリーンショット、結果 JSON は指定フォルダー内に分離します。仮想音声だけを使い、入力・モニター・録音・合成映像の録画・ライブラリ再生・シーク・入力停止を画面のボタンで確認します。WebKit の検査サーバーは検証プロセスの loopback だけで有効にします。通常起動では有効にしません。

Proton 上の実 Spout2 映像を GUI まで通す場合は、前述の `check-spout2pw.py` に `--gui --output out/linux/spout2pw-gui-check` を追加します。デスクトップ版と `linux-video-check` を debug ビルドしておいてください。このモードでは公式 SDK サンプルの**コピーだけ**を作り、送信元名の文字列を `VRCSender1` へ変更して VSM の自動検出を通します。元の SDK バイナリーと VRChat は変更しません。コピーの変更内容と元/変更後の SHA-256 を `sender-fixture/fixture.json` に記録します。VRChat 本体の検証とは区別してください。

SDK用GUIテストは、テスト音が通常のVRChat録画へ入らないよう、実VRChatやほかのVSMが起動中なら実行を拒否します。合成映像だけのGUIテストと実VRChat用のGUIテストでは、仮想マイクをVRChatのアプリ名に偽装しません。

実際のVRChatをSpout2PW経由で起動し、カメラのSpout出力を有効にした状態では、次のコマンドで実映像のGUI操作も検証できます。このモードでは仮想マイクの名前をVRChatと区別し、ゲーム音声は実VRChatの出力から取得します。物理マイクは開きません。検証用VSMの設定と録画先は通常のVSMから分離します。

```sh
VSM_VIDEO_ENCODER=vaapi node migration/check-linux-gui.mjs \
  --real-vrchat --sender VRCSender1 --output out/linux/real-vrchat-gui-check
```

Spout連動の終了・再開だけを検証する場合は、上記に`--spout-follow --osc-query-port PORT`を追加します。`PORT`は実VRChatのOSCQuery HTTPポートへ置き換えてください。ほかのVSMを終了してから実行します。このモードは[公式のカメラOSC](https://docs.vrchat.com/docs/vrchat-202533#osc-camera-endpoints)でSpout出力をON/OFFし、2回の自動開始・正常保存・再開、警告なし、映像と音声3トラックの復号を検証します。通常の手動録画・再生テストとは別のモードです。カメラモードとSpout出力は検証終了時に元の状態へ戻します。

録画・保存・全トラックの復号だけを検証する場合は`--capture-only`を追加します。GUI再生は実行しません。`--expected-game-streams 2`を追加すると、録画レポートのVRChat音声入力ストリーム数が2であることも確認します。保存する音声トラック数は、入力ストリーム数にかかわらず、既定再生用のミックス・処理済みマイク・VRChat音声の3本です。

## 検証結果と残件（2026-11-16更新）

- Arch Linux x86-64、PipeWire 1.6.11、Proton 11.0、Spout2PW 0.4.5、AMD Radeon RX 7900 XTXと内蔵AMD GPUで確認。
- 公式 Windows Spout2 送信サンプル → Spout2PW → PipeWire DMA-BUF → VSM で 640×360 の実画素を受信。サンプルの内容は静止画です。画面キャプチャや合成映像への置き換えは使っていません。
- 受信した映像を 3.000 秒の H.264 / AAC MP4 に保存し、両トラックをデコード。同一プロセスでプレビューを閉じて録画へ移る切り替え、送信元終了後の MP4 保存、送信元再起動後の再接続・再録画も確認。
- 仮想音声入力は 48,000 フレームとテスト音の振幅を確認。300 ms 遅延モニターは 48,000 フレーム、欠落ブロック 0。ミュートによる待機音声の破棄と、アプリ別出力の取得も確認。
- 共通・Linux バックエンドのテストは 93 成功・2 ignored、デスクトップのテストは 30 成功・1 ignored。通常テストは合計 123 成功。GPU必須のignoredテストも`VSM_VIDEO_ENCODER=vaapi`を指定して明示実行し、1成功。Linux の追加テストは独立した二つの AAC トラックの結合・復号、音声オフセットの符号、共通 cutoff と将来 cutoff の予約、ゲーム音声の無音区間と未確定の末尾の保持、最初の映像の取得時刻の維持、再生のアクセス制限・5 GiB の部分読み出し・一時停止後の転送継続、同じProton prefixのSpout2PW導入判定を検証。
- 音声・映像クレートの Windows MSVC 向けクロスコンパイル確認も成功。Windows 実機での実行回帰は未実施。Windows 用 Rust notice は Linux 上で再生成し、既存の配布用一覧と一致。
- システム WebKitGTK で GUI の通常起動を確認。画面のボタンから PipeWire 入力・モニター・録音・録画・保存・WAV/MP4 再生・シーク・入力停止を検証。上記 SDK コピーを Proton で動かし、Spout2PW の実画素の GUI 表示と H.264 + 独立した AAC 2 トラックの録画・再生も確認。WebView の実行時エラー 0。
- フロントエンドの音声トラック操作・Spout2PW未導入表示テストは 11 成功。Linux のリリースビルドと、書類フォルダー未設定の新規プロファイルでの起動も確認。
- 専用FFmpegの4ライブラリーが全て`LGPL version 2.1 or later`であることと、VSMが`libav*-vsm`へ動的リンクしていることを確認。RX 7900 XTXで`h264_vaapi (hardware)`を選び、640×360の3秒H.264/AAC MP4を保存・復号。640×360と1920×1080の明示GPUテスト、既定`auto`のGPU選択、内蔵AMD GPUへのデバイス指定によるVSM録画・復号も確認。
- 同じLGPL構成でProtonの公式Spout2送信サンプル → Spout2PW → GUIのプレビュー・VA-API録画・別々のAAC 2トラック・再生・シーク・送信元終了・再接続を再検証。GUIの`encoder`は`h264_vaapi (hardware)`、`/dev/dri/renderD128`、`fallback_reason: null`。GPUを使えない場合のOpenH264への切り替え、GPUを明示した場合の失敗、GPLライブラリーの拒否も確認。
- 実VRChatのprefixにSpout2PWが未導入だったことを確認。許可を得てVRChatを終了し、対象のSteam App ID 438100のprefixへ導入。既存の`PROTON_NO_FSYNC=1`とVRランタイムのラッパーを維持したまま、このリポジトリのランチャーをSteamの起動オプションに追加し、通常のSteam経由で再起動。同じprefixのVRChat・Spout2PWと実カメラ`VRCSender1`の接続を確認。変更前の起動オプション値と導入記録は`out/linux/real-vrchat-setup/`へ保存。
- 実VRChatカメラの1920×1080映像を、内蔵AMD GPUの`h264_vaapi (hardware)`で録画。リリース版の5秒・8 Mbpsの検証では152映像フレーム、スキップ0、CPUへの切り替えなし。GUIでも実映像のプレビュー、録画・保存、独立したマイク用/ゲーム用AAC 2トラック、MP4の再生・シークまで成功。物理マイクの代わりに仮想テスト入力を使用。GUIの実行時エラーは0。記録は`out/linux/real-vrchat-capture/auto-gpu.json`と`out/linux/real-vrchat-gui-check-2/report.json`。
- 2026-11-16、同じ実VRChatプロセスが公開する音声出力2本で「一意に特定できません」と録画を拒否する制限を廃止。実VRChatの2本を同時取得し、GUIから1080pのVA-API録画・音声2トラックの保存・全トラック復号を確認。`game_audio_capture.streams: 2`、`error: null`、CPUへの切り替えなし。仮想入力では0→1→2→1→0→1本への変化、同名ノード、左右別周波数の合成と等音量、他アプリ音声の除外、時刻の単調増加も確認。記録は`out/linux/real-vrchat-audio-mix-gui-2/report.json`と`out/linux/audio-mix-check-5/report.json`。
- Spout連動のOFF時に`PipeWire: defined target not found`を映像取得の失敗として扱う競合を修正。受信ノードへ`node.linger=true`を指定し、送信元のregistry削除を終了通知として処理します。対象の固定と`node.dont-fallback=true`は維持し、バッファ読み出し等の実エラーの扱いは変更していません。[WirePlumberの仕様](https://pipewire.pages.freedesktop.org/wireplumber/policies/linking.html#stream-node-linking-properties)に沿った受信ノード単位の変更であり、システム設定は変更しません。実VRChatのSpout出力を2回ON/OFFし、`stop_reason: spout_output_off`、`warning: null`、内蔵GPUでのH.264録画・音声2トラックの保存と復号、次のONでの再開を確認。カメラ設定の復元も確認。記録は`out/linux/real-vrchat-spout-stop-check-4/report.json`。
- Spout終了処理の検証中、別途行った手動録画のGUI再生テストでは、WebKitの動画再生時計が進まないタイムアウトを1回観測（`out/linux/real-vrchat-spout-stop-check-2/report.json`）。保存された全トラックのFFmpeg復号は成功しました。終了・再開の最終回帰試験は専用モードで行い、このGUI再生の不安定さは未解決です。
- 実カメラ3840×2160の短い単体録画は保存・復号できた一方、独立GPU上のGUI録画でAMD VCNのリングタイムアウトとGPUリセットを一度観測。内蔵GPUを優先する変更後の最終検証は1920×1080であり、4Kの安定動作・長時間録画は未確認。GPUドライバーの全体設定は変更していません。
- 実際のVRChatカメラと物理マイクを組み合わせた同期、口追跡、VR/デスクトップ切替、長時間録画、NVIDIA/Intel等の他GPUは未検証。
- Spout2PW の独自フォークの作成・公開、Linux 再配布パッケージの作成・公開は行っていません。

## ライセンスと配布

VSM 独自ソースの MIT 表記は維持します。Spout2PW は LGPL-2.1 系、内部の libfunnel や Spout2 SDK 等にはそれぞれの条件が適用されます。独自フォークの公開時には、対象の正確なソース・変更・ビルド方法・各ライセンスを一緒に提供してください。別リポジトリに置くだけで、組み込んだライブラリーの再配布条件がなくなるわけではありません。

Linuxの録画バックエンドは、GPL/nonfreeを無効にしたFFmpeg（LGPL-2.1-or-later）に動的リンクします。独自コードのMITは維持します。システムのGPL構成FFmpegやlibx264へのリンクは採用しません。[FFmpeg公式の条件](https://ffmpeg.org/legal.html)に沿い、FFmpegを同梱する配布物には、そのバイナリーに対応するソース、設定・ビルド方法、ライセンス本文を提供し、利用者による共有ライブラリーの差し替えを可能にします。`tools/build-linux-ffmpeg.py`は元アーカイブとハッシュ、`build.json`、`config.h`、LGPL本文を保存します。OpenH264のBSD-2-Clause表記と、NVENCヘッダーのMIT表記も保持します。AppImageと同じ配布場所に `-sources.zip` と `SHA256SUMS` を置きます。共有ライブラリーを差し替える場合は `--appimage-extract` で展開し、`squashfs-root/usr/lib/` の同名ファイルを交換して `squashfs-root/AppRun` を起動します。

GTK / WebKitGTK / PipeWire等にも個別のライセンスがあります。同梱の有無と実際のライセンスに従って、必要な表記・対応ソースを提供します。
