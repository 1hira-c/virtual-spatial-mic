# Windows x64 で egui 版を検証する

## 0.3.0配布候補をVRChatで確認する

配布ZIPを展開して `Virtual Spatial Mic\vsm.exe` を起動します。VRChatのOSCを有効にし、口追跡モジュール入りのアバターでミュートを解除します。撮影レンズを動かし、声に合わせてVSMの入力メーターが動くことを確認します。

VRChatカメラのSpoutを有効にし、プレビューを見ながら声とワールド音を約10秒録画します。停止後にライブラリで映像と音、シーク、マイクとゲーム音の個別再生を確認します。`video.mp4` を外部プレイヤーでも開き、両方の音が聴こえることを確認します。

## SteamVR のダッシュボードで開く

1. Windows PC で SteamVR を起動し、ヘッドセットをその PC に接続します。SteamVR のステータスでヘッドセットとコントローラーが認識されたことを確認します。
2. 配布ZIPの `Virtual Spatial Mic\vsm.exe`（ソースビルド時は `target\release\vsm-egui.exe`）を起動します。PC の VSM で「設定」→「VR」を開き、「VRパネル」の「有効」をオンにして接続先を「SteamVR」にします。
3. 「ダッシュボードを開く」を押すと、HMD に「VSM」と書かれたパネルが開きます。HMD の SteamVR ダッシュボードから VSM のアイコンを選んでも開けます。
4. コントローラーを「出力ゲイン」に向け、トリガーを引いたまま少し動かして離します。dB 表示が変われば、録音を始めずにポインターとドラッグを確認できます。

### ダッシュボードを閉じたまま収録する

SteamVR の設定で「詳細設定」を表示し、「ダッシュボード」→「ドッキングしていないダッシュボードのオーバーレイ操作を許可」をオンにします。この設定は SteamVR のフローティングパネル全体に適用されます。

VSM のパネルをフローティングにしてダッシュボードを閉じます。パネルにコントローラーを向けてトリガーを一度押すとレーザーポインターが有効になります。入力をオンにし、収録できる状態でパネルの開始・停止を押します。PC で選んだ「音のみ」「録画」のどちらでも同じ操作です。

## 実行ファイルを用意する

Windows CI の `build` が成功したコミットでは、Actions の実行結果から `virtual-spatial-mic-windows-egui-check` をダウンロードして展開します。`target\release\vsm-egui.exe` が検証用のアプリです。`virtual-spatial-mic-windows-development` には従来の Tauri 版が入ります。

ソースから試す場合は、Rust 1.96.0 の MSVC x64 ツールチェーン、Visual Studio の C++ x64 ビルドツール、Windows SDK を用意します。`Cargo.toml` があるフォルダーで次を実行すると、同じ場所に実行ファイルができます。

```powershell
cargo build --locked --release -p vsm-egui
```

同じソースで通常の回帰テストを実行するには `cargo test --locked --release --workspace`、固定した OpenVR ヘッダーとの照合には `python tools/check-openvr-abi.py` を使います。

## 合成入力で録画・再生を確認する

Windows にサインインしたデスクトップで、既定の音声出力が使える状態にします。保存先には 1 GiB 以上の空き容量が必要です。展開先かソースのルートで PowerShell を開き、Python 3 で実行します。

```powershell
$check = "out\windows-egui-$(Get-Date -Format yyyyMMdd-HHmmss)"
python migration/check-egui.py --output $check
```

検証ウィンドウが開き、合成した音声・映像・位置情報で音声収録、動画収録、ライブラリ再生、シーク、設定保存を順に操作します。マイク、VRChat、HMD は不要です。設定と収録は毎回新しい `$check` フォルダーに保存します。

成功すると終了コードが 0 になり、`report.json` の `success` が `true` になります。画面の PNG、`app.log`、`takes` 内の収録も同じフォルダーに残ります。途中で止まったときは `report.json` の `stage` と `error` を確認します。レポートが作られる前に終了した場合は `app.log` を確認します。

## 実機で確認する

配布ZIPを展開した場所でPowerShellを開き、実機用の設定を分けて起動します。「設定」で保存先に空の検証用フォルダーを選びます。

```powershell
& ".\Virtual Spatial Mic\vsm.exe" --settings .\out\windows-device\settings.json
```

音声と動画の収録には、VRChat で口追跡モジュール入りのアバターと OSC を有効にします。ミュートを解除して撮影レンズ本体を少し動かし、VSM に位置情報が届いたことを確認します。

| 確認対象 | 操作と確認結果 |
| --- | --- |
| WASAPI マイク | マイクを選び、入力を ON にする。声に合わせてメーターが動き、音声収録を停止してライブラリから WAV を再生できる。 |
| VRChat カメラと音声 | 撮影レンズの Spout 出力を有効にして短い動画を収録する。ライブラリで映像の向きと音の同期を確認し、「マイク」だけなら自分の声、「VRChat音声」だけならゲーム音が聞こえることを確かめる。保存済みの 2 トラック動画でも確認できる。ゲーム音取得には Windows 11 またはビルド 20348 以降を使う。 |
| 再生と終了 | ライブラリで一時停止・シークし、再生中の記録の名前を変更して再度開く。別の短い収録中にウィンドウを閉じ、再起動後もその記録を再生できる。 |
| SteamVR | SteamVR を起動し、PC の「設定」→「VR」で SteamVR を有効にする。ダッシュボードでプレビュー、クリック、スライダー、スクロールを確認する。収録中にダッシュボードを閉じ、再表示して停止・保存できること、SteamVR の再起動後に再接続できることを確認する。 |

結果を記録するときは、使ったコミットまたは ZIP、Windows のビルド、GPU、音声デバイス、成功した項目と最初に失敗した操作を控えます。
