# egui版とVRオーバーレイ（開発中）

PCの収録・設定・ライブラリをeguiへ移し、同じ収録制御へ接続するSteamVR / Monadoのオーバーレイを追加しています。既存のTauri版も比較・検証用に残しています。Linux x86_64向けには[egui版のAppImage](linux.md)を使用します。Windows x64向けにはZIPの `Virtual Spatial Mic/vsm.exe` を使用します。[Windows版の確認手順](windows-check.md)

## 起動

Rust 1.96.0でリポジトリ直下から実行します。

```sh
cargo run --locked --release -p vsm-egui
```

Windows x64とLinux x86_64が対象です。egui版はWebView2 / WebKitを使いません。Linuxでは[既存のネイティブ依存と専用LGPL FFmpeg](linux.md)に加え、VulkanローダーとGPUドライバーが必要です。Monado接続にはOpenXRローダー（Archでは`openxr`、Debian系では`libopenxr-loader1`）も必要です。OpenVR / OpenXR / Vulkanは利用時に動的ロードします。

設定・OBS設定・動画設定・録音フォルダー・保存記録・OSCの形式を引き継ぎます。同じ設定フォルダーをこのソースのTauri版とegui版で同時に開くことはできません。別設定で比較する場合は、専用のフォルダー内のパスを指定します。

```sh
cargo run --locked -p vsm-egui -- --settings /tmp/vsm-egui-test/settings.json
```

`--settings`のフォルダー内には`obs-link.json`、`video.json`、`vr.json`も保存されます。保存先はPCの「設定」で選びます。

## PCで使える操作

- 音声／動画モード、入力ON/OFF、収録開始・停止、レベル、ゲイン、遅延モニター、カメラプレビュー。
- VRChatと同じマイクの自動選択／手動選択、チャンネル、原音保存、VRChatミュート連動、保存先、OBS連携。
- Spout連動録画と動画の音声同期調整。
- ライブラリ、録音フォルダーを開く、名前変更、原音からの再処理・キャンセル。
- WAV / MP4のネイティブ再生、一時停止、シーク、音量、マイク／VRChat音声の個別ON/OFF。動画のゲーム音は保存済みのM4Aを同じ再生時計で合成します。ライブラリを離れると再生を一時停止します。

再生はWindowsのMedia Foundation / WASAPI、Linuxの専用LGPL FFmpeg / PipeWireを使います。再生時計と音声キューは収録・300 ms遅延モニターから独立しています。全ファイルをメモリーへ読み込みません。名前変更は再生ファイルの解放完了を確認してから行います。

## VRで使う

PCの「設定」→「VR」で有効にし、接続先を選びます。初期値はOFFです。有効化は保存され、起動済みのランタイムへ接続・再接続します。アプリからランタイムを起動したり、既定のOpenXRランタイムや環境変数を変更したりしません。

| 接続先 | 対象 | パネルを開く方法 |
| --- | --- | --- |
| SteamVR | Windows / Linux | SteamVRダッシュボードのVSMアイコン、またはPCの「ダッシュボードを開く」 |
| Monado | Linux | 指定ボタンの2回押し、またはPCの「正面に表示」 |

SteamVRでは登録済みのOpenVRライブラリーを読み、`VRApplication_Overlay`でダッシュボードを作ります。ランタイムが指定するGPUとVulkan拡張を使います。ABIはValveの固定コミットと照合できます。

SteamVR の既存のパネルをフローティングにすると、ダッシュボードを閉じた状態でも収録を開始・停止できます。SteamVR の詳細設定で「ダッシュボード」→「ドッキングしていないダッシュボードのオーバーレイ操作を許可」をオンにします。コントローラーをパネルに向け、トリガーでレーザーポインターを有効にします。

Monadoはサービス版と`XR_EXTX_overlay` / `XR_KHR_vulkan_enable2`が必要です。`monado-service`または`wivrn-server`の起動を確認してから接続します。VSMに指定した`XR_RUNTIME_JSON`を優先し、指定がなければ起動中のVRChat、既定のMonado設定、WayVR等の既知クライアント、同じサービスのビルド／インストール先の順に接続先を調べます。異なる候補が複数ある場合は自動選択を止めます。WiVRnを`--no-manage-active-runtime`で使い、VRChatだけにランタイムを指定する構成にも対応します。

既定登録のない接続先は、Monado / WiVRnのmanifestにあるライブラリーとOpenXRのランタイム交渉ABIを使ってVSM内で読み込みます。設定済みのランタイムには従来のOpenXR loaderを使います。自動検出経路はAPIレイヤーを読み込まないため、VSMにもAPIレイヤーを適用する場合は起動時に`XR_RUNTIME_JSON`を明示します。OSの既定登録や起動済みゲームの環境は変更しません。

起動直後のパネルは非表示です。呼び出した時点の正面1.2 mに、幅1 mのパネルを表示します。再度の2回押しで隠します。左右どちらの手でも、照準とトリガーで操作し、スティック／タッチパッドでスクロールできます。

パネル下辺の外側にある半透明の白いバーをトリガーでつかむか、パネルに照準を合わせてグリップを握ると移動できます。バーは本体と少し間をあけて置き、周囲は透過します。つかんだ時の手との距離・向きを保って追従し、離すとその場所に固定します。非表示・追跡喪失時は移動とUI押下をキャンセルし、ボタンを離すまで再操作を抑止します。SteamVR側は引き続きダッシュボードとして配置します。

呼び出しの初期値は左手のセカンダリボタン（Steam FrameのView、TouchのY、IndexのB、Vive / Simpleではメニュー）を350 ms以内に2回押す操作です。手・ボタン・間隔は変更できます。Steam Frameネイティブ入力はランタイムが`XR_VALVE_frame_controller_interaction`を提供する場合に有効にします。Touch互換として認識される構成ではTouch側の割り当てを使います。トリガー・グリップはデジタル入力とアナログ値を別々のアクションで受け、アナログ値は押下0.55／解除0.35のしきい値で判定します。Indexの予約済みSystemボタンにはバインドしません。HMD・コントローラーのプロファイルによってボタンがない場合はPCから表示できます。

VRパネル上部の「録音」「録画」で収録モードを切り替えます。青い方が現在のモードで、PC側の収録画面にも切り替えが反映されます。収録中・保存中のゲインやモードの変更は共通制御側で制限します。詳細設定とファイル操作はPCで行います。

Monadoの照準には、パネル上の2D座標に弱いOne Euroフィルターを一段適用します。最低カットオフ20 Hz、速度係数20、速度推定のカットオフ1 Hzとし、パネル幅を1とした座標と実際のサンプル間隔を使います。両軸には同じ速度依存カットオフを使い、ポインター表示・ボタン・移動バーの判定を同じ補正後の位置へそろえます。トリガー／グリップ信号と、つかんだパネルの姿勢は直接扱います。照準がパネルから外れた場合、本体と移動バーの行き来、追跡喪失、手の切り替え、再表示、つかみ操作、100 ms超のサンプル中断では履歴をリセットします。SteamVRのダッシュボード入力にはこの追加フィルターを掛けません。

方式は[One Euroの原論文](https://gery.casiez.net/publications/CHI2012-casiez.pdf)を参照しています。通常の入力テストで30 / 72 / 90 / 120 Hzの静止時の揺れ・急な移動・斜め移動の追従、履歴のリセット、表示位置と移動バー判定の一致を確認します。手触りの強さはHMD内で調整する対象です。

ボタン／トグルの押下中は、そのボタンの表示領域内に照準がある限り、eguiへの操作位置を押し始めの点に保持します。表示上のポインターは補正後の照準に追従します。VRのトリガー保持にクリックの時間制限を設けず、照準が外れた場合・対象が無効／非表示になった場合・追跡喪失時はキャンセルします。スライダーや移動バーは通常のドラッグ入力を使います。PC側のマウス操作にはこの補正を適用しません。

## 実装の分担

| パス | 所有するもの |
| --- | --- |
| `crates/vsm-app` | 唯一の入力・収録・OBS・保存状態、直列コマンド、最新スナップショット、最新プレビュー、ネイティブプレイヤー |
| `crates/vsm-ui` | 共通のegui部品、日本語フォント、PC／VR向けの配置 |
| `apps/egui` | PCのeframe / wgpu、フォルダー選択、ファイルを開く操作 |
| `crates/vsm-vr` | 別スレッドのegui Context / Vulkan、SteamVR / MonadoのセッションとVR入力 |
| `apps/desktop/src-tauri` | 共通制御を呼ぶ互換ホスト、既存のWeb UIとプレビュー／メディア転送 |

PCとVRのegui Context、テクスチャ、Vulkan / wgpuデバイスは共有しません。VRのUI画像はGPU上で描画し、そのままOpenVRテクスチャ／OpenXR swapchainへ渡します。UI画像のCPU読み戻しは検証用の明示GPUテストだけで使います。カメラ入力の既存BGRA経路はそのままです。

Monadoの描画面は1280×880で、本体1280×800の下に80 pxの透明領域を追加します。本体を中心とするワールド座標を維持し、Quadの中心を透明領域の分だけ補正して画像全体を配置します。下側は移動バーの操作範囲だけ照準を受け付け、透明な背景は無視します。画像は透明色でクリアし、OpenXRの`BLEND_TEXTURE_SOURCE_ALPHA`でpremultiplied alphaを合成します。SteamVR用の描画面は1280×800です。

プレビューはBGRAから縮小済みのeguiピクセルへ直接変換し、画像サイズが同じ間はGPUテクスチャを再利用します。開発ビルドでもUI・VRの描画経路を最適化します。`egui-ash-renderer`の汎用処理は呼出元でも生成されるため、依存クレートに加えて`vsm-vr`自体にも最適化を指定しています。OpenXRへ画像を返す前のGPU完了待ちは維持します。

入力・収録はGUIのフレームループで動かしません。非表示中・最小化中・VR切断中も共通制御が処理を継続し、終了時は保存を終えてからPC画面を閉じます。

プレビュー配信は、共有状態を一時的に取得できない場合と、取得できた状態に映像がない場合を区別します。競合した回は直前の正常なフレームを保持し、次に取得できた新しいフレームへ更新します。映像OFFや受信終了で実際にフレームがなくなった場合は表示用キャッシュを消します。PCで設定・ライブラリを開いていても、状態の取得競合だけでVRの画像を黒くしません。

## 検証

Windows x64 の検証用 exe、合成入力による PC 操作、SteamVR ダッシュボードの実機確認は [Windows 検証手順](windows-check.md) を参照してください。Linux では次を実行します。

```sh
cargo fmt --all -- --check
cargo test --locked --workspace --features vsm-video/linux-native,vsm-live/linux-native
python3 tools/check-openvr-abi.py
```

OpenVRの照合は固定ヘッダーを取得します。取得済みの同一ファイルを使う場合は`--header <openvr_capi.h>`を指定できます。ランタイムやHMDは起動しません。

LinuxのネイティブUI検証は、先に`cargo build --locked -p vsm-egui`を実行し、KWin Waylandを使える環境で次を実行します。出力先は新規フォルダーを指定します。KWinは製品の実行依存ではありません。

```sh
python3 migration/check-egui.py --headless --output out/egui/native-check
python3 migration/check-egui.py --headless --size 820x640 --output out/egui/native-check-small
```

専用の仮想画面・D-Busセッションで、合成音声／映像／口元・カメラ位置の入力、音声収録・動画収録・保存・ライブラリ再生・シーク・入力／VR設定を、実際のeguiポインター入力で確認します。実マイク・VRChat・HMDは使わず、試験再生は無音です。`report.json`、ログ、画面PNGを保存します。レベルメーターは実際に処理した音声から描画し、収録時計は共通制御側の開始時刻を使います。

VR用Vulkan描画だけを検証する明示テストもあります。通常のテストでは実行しません。

起動中のMonado / WiVRnの自動検出と拡張一覧だけを確認する場合は、次を明示実行します。既定ランタイムの登録、インスタンス／セッション作成、描画、マイク入力は行いません。

```sh
cargo test --locked -p vsm-vr running_monado_runtime_can_be_enumerated_without_global_registration -- --ignored --nocapture
```

HMD接続中に、Vulkan・オーバーレイセッション・操作アクションの生成／解放まで確認する場合は、`running_monado_accepts_hidden_vulkan_overlay_session`を同じ形式で明示実行します。セッションをbeginせず、フレームや入力操作は送信しません。この検査の成功はHMD内の描画・呼び出し・クリックの成功を示しません。

接続中のコントローラーへの実際の割り当てとランタイムのフレーム周期を確認する明示テストは`running_monado_resolves_controller_buttons_and_paces_empty_frames`です。独立したオーバーレイセッションで90回の空フレームを送り、現在のプロファイルとトリガー／グリップの割り当てを読み取ります。表示レイヤー・入力操作は送信しません。

VRパネルへのポインター入力から入力ON/OFF・モニターON/OFF・録音開始／停止の状態変更、ボタンから外れた場合・追跡喪失時のキャンセル、スライダーのドラッグは、通常テストの`vr_overlay_`で合成入力を使って確認します。VRランタイム・HMD・実マイクを使いません。モニターの試験先は実在しない名前に固定し、通常の音声出力へ接続しません。

ネイティブ映像機能付きの通常テスト`preview_sampling_keeps_the_last_frame_during_contention_and_clears_on_disable`は、共有状態の競合中も配信画像を保持し、復帰後に新しい画像へ進み、映像OFFで消去することを確認します。PCを設定・ライブラリ画面にしたままVR側だけに映像が残ることは、次の独立したegui Contextを使う明示テストで確認します。合成映像だけを使い、VRランタイム・HMD・実マイクは使いません。

```sh
cargo test --locked -p vsm-vr --features vsm-app/linux-native \
  vr_preview_stays_visible_when_desktop_state_is_busy -- --ignored --nocapture
```

ネイティブ映像依存がある環境では、次の明示テストで同じVRパネルから合成映像の録画開始／停止とMP4保存まで確認できます。

```sh
cargo test --locked -p vsm-vr --features vsm-app/linux-native \
  vr_overlay_video_buttons_record_synthetic_frames -- --ignored --nocapture
```

```sh
VSM_VR_CHECK_OUTPUT="$PWD/out/egui/overlay-vulkan.png" \
  cargo test --locked -p vsm-vr --features vsm-app/linux-native \
  offscreen_vulkan_draws_shared_japanese_controls -- --ignored --nocapture
```

2026-11-16時点で、Linuxの合成入力によるPC実操作、共有制御の多重開始防止・収録中の制限、ネイティブWAV復号・シーク、VRの座標変換・追跡喪失・2回押し・既定OFF、OpenVR ABIを検証しています。VR用Vulkanの日本語UI描画も確認済みですが、この環境で使用できたデバイスはllvmpipeです。Windows MSVC向けはテストコードを含む型チェックであり、Windows実行・HMD内の表示成功を示すものではありません。

2026-11-17に、VRChatだけにWiVRnのランタイムを指定し、既定のOpenXR登録を持たない実環境で接続先の自動検出と必要拡張の列挙を確認しました。Vulkanオーバーレイセッション・操作アクションの生成／解放も成功し、利用者からHMD内の表示とポインター移動の報告を得ています。

同日のクリック・移動・低FPSの修正では、接続中の左右コントローラーがTouch互換プロファイルとなり、両手の`trigger/value`・`squeeze/value`が割り当てられることを実ランタイムで確認しました。空フレームの周期は約90 Hzです。RADVの実GPUを使う単体描画試験では、1080p入力から960×540のプレビューへの変換と画像転送・描画の平均合計が約70 msから約6 msへ短縮しました。後者はHMD表示のFPS測定ではありません。修正後のHMD内クリック・移動・体感上の更新速度は実操作で確認する対象です。

追加の実機報告で、スライダーと移動バーは動く一方、ボタンは押下表示だけで反応しない症状を確認しました。VRパネルへの合成入力でも、照準が10 px程度動く・トリガーを1.2秒保持する操作で、eguiの既定クリック判定によりコマンドが送られない症状を再現しました。上記のボタン押下保持へ変更し、通常テストで入力・モニター・録音の状態変更とキャンセルを検証しています。合成映像の録画開始／停止からMP4保存までの明示テストも通しています。HMD内での修正後のボタン操作は次回の実機確認対象です。

ワークスペースの回帰テストは134件成功・4件明示実行待ちでした。別途、上記のVulkan描画テスト1件、ネイティブUIの収録→保存→再生→シーク→VR設定の一連の操作、共通制御／UI／VR／eguiホストのClippy（依存物を除外、警告をエラー扱い）、Windows向けの共通クレートとeguiホストのテストコードの型チェックを通しています。1120×800と820×640でレイアウト・操作を確認しています。既存TauriホストのWindowsクロスチェックは、このLinux環境のWindowsリソースコンパイラー不足で完了していません。Windows CIでの実ビルドが残っています。

2026-11-22 に Windows CI の OpenVR 照合が日本語を含む Rust ソースの読み込みで停止したため、文字コードを UTF-8 に固定しました。修正後、Windows ビルド 26300 と Rust 1.96.0（MSVC x64）で、OpenVR の 3 テーブル・14 関数と両アプリの依存ライセンス一覧を照合しました。release のワークスペーステストは 161 件成功、失敗 0 件、5 件は明示実行待ちです。egui 版、Tauri 版、CLI の実行ファイルをビルドし、Tauri の開発用パッケージを作成しました。Windows デスクトップでの合成入力による GUI 操作は未確認です。

同日、Windows 上の SteamVR 2.18.4 でヘッドセットとコントローラー 2 台を接続し、VSM をダッシュボードで開きました。OpenVR でアクティブな VSM パネルと 1280×800 のテクスチャを確認しました。HMD 内で「出力ゲイン」をドラッグして dB 表示が変わることは利用者が確認し、その値が Windows 側の設定に保存されることも確認しました。

Windows のライブラリ再生では、Media Foundation が 2 トラック MP4 のゲーム音を最初に列挙し、マイクをオンにしてもゲーム音が出る問題を修正しました。保存済み MP4 の音声を再生時に識別します。合成録画でマイクを 440 Hz、ゲーム音を 997 Hz に分け、シーク後の再生出力で各トラック単独、両方、両方ミュートの 4 通りを確認しました。

次の実機確認が残っています。

- Windows：マイク／Spout入力、WAV / MP4再生・シーク・音声切り替え、再生中の名前変更、終了時保存。
- SteamVR：ダッシュボードを閉じた状態でのフローティングパネルからの収録開始・停止、スクロール、非表示中の収録、再起動からの復帰、複数GPU。Linuxではダッシュボードの表示と操作も確認対象です。
- Monado：ゲームとの同時表示、コントローラープロファイルごとの呼び出しと照準、追跡喪失、パネル再配置、サービス再起動からの復帰。
- 大容量の保存記録・長時間再生の同期、実VRChat録画との回帰比較。

この確認後に既定アプリ・配布スクリプトをeguiへ切り替え、Tauri側を廃止する段階へ進みます。

## 依存物の表記

egui版のWindows依存一覧は[egui用Rust notice](third-party/egui/rust-NOTICES.txt)と[一覧](third-party/egui/rust-dependencies.json)です。埋め込みフォントには[Noto Sans CJKのOFL](../crates/vsm-ui/assets/OFL.txt)、OpenVR ABIには[ValveのBSD-3-Clause](third-party/OpenVR-BSD-3-Clause.txt)を保持します。Linuxの専用FFmpegには`swresample`と再生用のWAV / MOV demuxer、H.264 / AAC / PCM decoderを追加しています。GPL/nonfreeを拒否する方針は同じです。

Windowsのegui版を再配布する際は、共通のHRTF / Spout表記に加えて上記のegui用notice・フォント表記・Valve表記を同梱します。MPL対象の未改変ソースは`python tools/package_sources.py --product vsm-egui --output <新規ZIP>`でまとめられます。既存の`tools/build-product.ps1`はTauri版専用です。

実装の参照元：[egui-ash-renderer](https://github.com/adrien-ben/egui-ash-renderer)、[ValveのVulkan連携](https://github.com/ValveSoftware/openvr/wiki/Vulkan)、[OpenXR overlay session](https://registry.khronos.org/OpenXR/specs/1.1/man/html/XrSessionCreateInfoOverlayEXTX.html)、[Monadoのサービス構成](https://monado.freedesktop.org/getting-started.html)。
