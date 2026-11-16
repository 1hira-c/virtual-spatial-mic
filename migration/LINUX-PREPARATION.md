# VSM Arch移行準備

この文書は2026-11-08時点の作業記録です。以下の未実装・未導入・未公開の記述は当時の状態であり、現在の実装・依存関係・検証結果は[Linux手順](../docs/linux.md)を参照してください。

2026-11-08。対象ソース: `6142803d70c5eab4b212a179682d98eeca950952`。

## 結果

Linux版の完成ではなく、実機や録音を使わない共通処理の移行準備まで完了しました。

- Rust/Cargo 1.96.0、Arch Linux x86-64で検証。
- `vsm-core` / `vsm-live`: 63テスト成功。`vsm-video`の共通処理: 24テスト成功。
- 合計87成功、0失敗。明示的なOSC通信テスト1件は既定どおりignored。
- `cargo fmt --all -- --check`、`git diff --check`、新規シェルスクリプトの`bash -n`成功。
- 通常のClippyは成功（既存の推奨警告あり）。`-D warnings`による厳格Clippyは未変更のvsm-coreにある10件の既存lintで失敗。厳格Clippy全体の合格は未達。
- Windowsビルド/実機回帰、GUIビルド/起動、実マイク、モニター、VRChatカメラ、エンコード、長時間収録は未検証。

## 修正

### プリロール時間の誤判定

初回Linuxテストで`muted_raw_preroll_output_and_reprocessing_keep_the_clock`が失敗しました。
100ns単位のキャプチャ時刻をナノ秒単位の開始時刻から引くと、最初の正常パケットが-58nsになりました。
元の処理は時刻が負であることを「音声なし」とみなし、実際には約1.1秒あるプリロールを0秒と記録していました。

`ring.rs`で時刻の符号と有効性を分離しました。保存済み形式のキー・型・音声なしの-1表記は維持し、元の音声データは変更しません。
追加テストは負/ゼロ/正の時刻、無効タイムスタンプ、原音保存ON/OFFの14組と空の記録を検証します。
修正前の追加テストで再現し、修正後の全体テストで解消を確認しました。

### Linux検証の整備

- Windowsだけで使うモニター変数とCLI returnをOS条件内へ移し、vsm-liveのLinuxコンパイル警告3件を解消。
- Linux CIと開発手順に`vsm-video`を追加。時刻・音声キュー・画素変換・MP4結合の共通テストをLinuxでも継続確認。
- `vsm-video`の非Windows向け未使用コード警告は残っています。実録画のLinux対応を意味しません。

## 再検証

作業コピーのルートで実行します。

```sh
source "$HOME/.local/opt/rust/activate.sh"
export CARGO_TARGET_DIR="$HOME/dev/virtual-spatial-mic-arch-verification/target"
bash migration/check-linux-core.sh
bash migration/check-native-deps.sh
```

`check-linux-core.sh`はRust 1.96.0で書式と87テストを実行します。`rustup run`を`--install`なしで使い、ツールチェーンがない場合に自動取得せず終了コード1で停止することも確認しました。依存は事前にキャッシュされている必要があり、`--locked --offline`で追加インストールを行いません。
テストは合成データを`out/rust-tests`に保存し、一部は偽のlocalhost OBSサーバーを使用します。実マイクや実OBS、VRChatには接続しません。ignoredのOSCテストは実行しません。
`check-native-deps.sh`はpkg-configの読み取りだけを行います。不足がある現在の環境では終了コード1が想定結果です。

## Linux製品化の残件

1. GUI依存: GTK 3.24.52 / libsoup 3.8.1は存在しますが、WebKitGTK 4.1 / JavaScriptCoreGTK 4.1がありません。Archの`webkit2gtk-4.1` 2.54.2-1が該当候補です。システムパッケージ導入は未実施で、GUIは未ビルドです。
2. 実音声: `capture.rs`と`monitor.rs`は非Windowsで未実装を返します。PipeWire 1.6.10 / SPA 0.2 / ALSA 1.2.16.1の開発情報は存在しますが、VSMの入出力実装はありません。デバイス識別、時刻、停止、ミュート、300msモニター予定時刻を共通処理に合わせる必要があります。
3. VRChatマイク自動選択: Windowsの実装とは別にProton環境での方針が必要です。ユーザーの実設定は今回読んでいません。
4. 映像: Spout/D3D11/Media Foundationとプロセス音声取得はWindows専用です。Proton上の撮影カメラ映像を受信できる経路を先に実証し、単なる画面キャプチャで代用できるとは仮定しません。
5. 時刻: `vsm-video::now_ns()`の非Windows実装は0を返す未実装プレースホルダーです。実バックエンドを追加するときは音声と共通の単調時刻基準が必要です。
6. 配布とライセンス: Tauri/LinuxのWebKitGTKパッケージにはGStreamer等の依存があります。既存のGPL/LGPL依存を既定にしない方針との整合、Rust binding、ドライバー、AAC/MP4の構成を配布前に確認してください。GStreamerやSpout2PWを製品へ追加したわけではありません。

次はGUI依存の方針確認と、実機に触れないPipeWireバックエンド境界/時刻契約の設計です。実音声・実カメラ・長時間同期は独立した検証段階として扱います。

## 原本と作業範囲

- Windows C:のOneDrive配下にある実ソースから、Git履歴と追跡対象140ファイルをArchの別ディレクトリにコピーしました。
- コピー開始時の原本はcleanでした。元の140ファイルは終了時もSHA-256一致、HEAD不変、Git status cleanです。
- 元の`.deps`、`target`、`out`、生成物は移動・削除せず残しています。実設定、録音、認証情報はコピーしていません。
- 作業ブランチ: `linux/arch-migration-prep`。変更はローカルのみ、コミット・push・公開・元ソースへの適用は未実施。
- Rustの追加分は既存の`~/.local/opt/rust`内の指定ツールチェーンのrustfmtです。OS設定やマウント、システムパッケージは変更していません。
- 詳細ログとコピー検証表は`~/dev/virtual-spatial-mic-arch-verification`に保存しています。
