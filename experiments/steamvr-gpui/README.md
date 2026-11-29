# SteamVR / GPUI 接続試作

VSMのSteamVRダッシュボードにGPUIを使えるか確認する、独立した開発用アプリです。
**操作はすべて模擬動作です。マイク取得・実録音・Spout取得・製品設定の変更はしません。**
PC側のVSMは従来のTauriのままです。本試作の成功だけではGPUI採用を確定しません。

## 構成

- Tauriのイベントループは主スレッド、GPUIは専用スレッド。
- 日本語の操作画面と動くテスト映像をGPUIで描画します。論理サイズは1280×800。
- GPUIのD3D11描画結果をGPUコピーし、OpenVRへテクスチャを渡します。
  通常描画にCPU読み戻し・PNG/JPEG化・ブラウザーへの画像転送はありません。
  テスト映像自体はCPU生成です。実Spoutの経路とは異なります。
- スナップショット操作だけは、明示的な1回のCPU読み戻しでBMPを保存します。
- OpenVRのポインターをGPUIの通常イベントへ変換します。クリック・ドラッグ・スクロールに対応します。
- 模擬録音中は入力切替・モード切替・ゲイン変更をロックします。
- SteamVRを自動起動しません。起動済みランタイムへの接続を約2秒間隔で試みます。
  後から起動した場合・再起動した場合も再接続する実装です。実機確認は別途必要です。
- ダッシュボードが見えない間は連続描画を止めます。初回だけGPU識別のため描画します。
- GPUIとSteamVRのGPUが異なる場合は接続診断を表示します。GPUをまたぐ描画転送は未実装です。

## 固定ソース

- GPUI: [zed-industries/zed](https://github.com/zed-industries/zed/tree/56934ec0560bce8929025497411de7f5322fb6ca)
  commit 56934ec0560bce8929025497411de7f5322fb6ca。
- OpenVR: [ValveSoftware/openvr](https://github.com/ValveSoftware/openvr/tree/0924064316de3effbcd1acf1e309182a2deb1c05)
  commit 0924064316de3effbcd1acf1e309182a2deb1c05。
- 使用ABIは openvr-abi.json と src/openvr_abi.rs に固定しています。
  verify_openvr.py がヘッダーのSHA-256と関数位置を確認します。
- prepare.py は .deps/gpui-source にだけソースを準備します。
  必要なローカルクレートの閉包にワークスペースを絞り、試作専用featureで小さな描画フックを追加します。
  レビュー用差分は patches/gpui-overlay.patch。通常のGPUIでは有効になりません。
  キャッシュを手編集しないでください。同じ固定commitでは準備スクリプトで再生成します。
- 試作は独立したCargoワークスペースとロックファイルを持ちます。
  製品のCargo.lock・ツールチェーン・GUIコード・起動ショートカットは変更しません。

## ビルド・自動確認

リポジトリルートから実行します。初回準備にはネットワーク接続が必要です。
Rust 1.98.1は本試作専用です。Windows x64、WebView2、Windows向けRustビルド環境が必要です。

    rustup toolchain install 1.98.1 --profile minimal
    python experiments/steamvr-gpui/prepare.py
    python experiments/steamvr-gpui/verify_openvr.py
    cargo +1.98.1 test --locked --release --manifest-path experiments/steamvr-gpui/Cargo.toml --target-dir out/steamvr-gpui/target
    cargo +1.98.1 build --locked --release --manifest-path experiments/steamvr-gpui/Cargo.toml --target-dir out/steamvr-gpui/target
    python experiments/steamvr-gpui/audit.py
    python experiments/steamvr-gpui/bench.py --seconds 600

生成物・計測結果は out/steamvr-gpui/ に置き、配布ビルドには入りません。
bench.py は自分で起動した試作だけを監視し、制限時間超過時もそのプロセスだけを停止します。
自動操作は実際のGPUIレイアウト位置へポインターを送ります。
入力・開始停止・操作ロック・モード・ゲインドラッグ・スクロール・モニター・
非表示GPUI描画・Tauri最小化中の描画・WebView応答を確認します。

フレーム時間はCPU処理時間であり、GPU完了時間やVR表示遅延ではありません。
CPUとワーキングセットは試作プロセスだけを計測し、WebView2子プロセスは含みません。
GPU追加計測は gpu_sample.py ＜試作PID＞ ＜秒数＞ ＜出力JSON＞ です。
カウンターを取得できない場合は未取得と記録します。

## SteamVRで試す

通常のVSMとは別に、以下を起動します。

    & ./out/steamvr-gpui/target/release/vsm-steamvr-gpui-probe.exe --overlay --show --seconds 0

1. SteamVRダッシュボードを開き「VSM GPUI Probe」を選びます。
2. 日本語と動く格子映像が見え、文字や画像の上下が正しいか確認します。
3. 入力を有効 → 収録を開始 → 停止を押します。実際の録音はされません。
4. 停止中にゲインをドラッグ・スクロールし、モードとモニターも切り替えます。
5. ダッシュボードを閉じて開き直し、PC側の検証ウィンドウを最小化しても操作できるか確認します。
6. 可能ならSteamVRを終了・起動し直し、ダッシュボードが復帰するか確認します。
7. PC側の「終了」で試作を終了します。日時付きJSONが out/steamvr-gpui/ に残ります。

出ない場合はPC側の診断画面の overlay と errors を確認してください。
PCでGPUI画面を直接見るには --gpui-visible --show --seconds 60 を使えます。
--soak はダッシュボード非表示中も描画を続ける負荷試験専用です。
実HMD・実コントローラーで未確認の項目を自動テスト成功で置き換えません。
現状は VALIDATION.md を参照してください。

実Spout、実収録、SteamVRのアプリ登録・自動起動、手首固定表示、
PC側GUI置換、Linux対応は本試作の範囲外です。

## ライセンス

自作コードは製品と同じMIT、GPUIはApache-2.0、OpenVR SDKはBSD-3-Clauseです。
原文は licenses/ にあります。既存製品のライセンスは変更しません。
audit.py は固定したWindows通常・ビルド依存を製品の既存ルールで検査します。
選択肢のあるライセンス式は許容される選択肢で利用します。
MPL-2.0の依存（cssparser、cssparser-macros、dtoa-short、option-ext、selectors）も含まれます。
本試作ではこれらを改変していません。バイナリ配布時は通知と対象ソースの入手方法を
製品の既存ライセンス処理に追加する必要があります。
依存一覧の検査成功だけで配布準備完了とはしません。
システムの日本語フォントを使い、フォントファイルは再配布しません。
