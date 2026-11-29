# Virtual Spatial Mic

**Virtual Spatial Mic (VSM)** は、外部マイクの音をVRChat内のアバターの口元に配置し、撮影カメラの位置で収音したような立体音声を生成する非公式ツールです。

単体アプリで音声を録音でき、VRChatカメラのSpout映像を処理済みマイク音声と一緒にMP4動画へ録る試作機能もあります。処理済み音声をOBSへリアルタイムに渡すことや、原音と位置情報を保存して後から処理し直すこともできます。

## ダウンロード

Linux x86_64版は `virtual-spatial-mic-0.3.0-linux-x86_64.AppImage` です。実行権限を付けて起動します。PipeWireを使用し、VRChatのカメラ映像を取り込む場合はProton側にSpout2PWを導入します。[配布一覧](https://github.com/1hira-c/virtual-spatial-mic/releases)・[Linux版の起動と設定](docs/linux.md)

Windows x64版は `virtual-spatial-mic-0.3.0-standalone-windows-x64.zip` を展開し、`Virtual Spatial Mic/vsm.exe` を起動します。口追跡モジュールは両OS共通の `VSM_Mouth_Tracking_0.2.0-preview.unitypackage` を使います。[Windows・Linux版の配布](https://github.com/1hira-c/virtual-spatial-mic/releases/tag/v0.3.0)・[口追跡モジュールの配布](https://github.com/1hira-c/virtual-spatial-mic/releases/tag/v0.2.0)・[変更履歴](CHANGELOG.md)

## 使い方

Windows・LinuxともにeguiのPC画面で操作します。VRオーバーレイは「設定」→「VR」で有効にします。[SteamVR / Monadoの操作と検証状況](docs/egui-vr.md)

1. アバターに口追跡モジュール（以下、モジュール）を追加します。
2. VRChatでそのアバターを使い、OSCをONにしてカメラを開きます。
3. 単体版の左下の **「設定」** でマイクを確認し（初期値はVRChatと同じマイクを自動選択）、**「音のみ」** タブで入力を有効にして追跡状態と音声を確認します。VRChatでミュート中やミュート状態を確認できない間は、初期設定では無音で記録します。無音で記録した原音は、後から再処理しても元に戻せません。
4. 音だけなら録音を開始します。単体で動画も録る場合は、VSMの「設定」にある「OBS連携」をOFF、VRChatのSpout出力をONにし、**「録画」** タブを開き、自動でカメラ映像につながったら録画を開始します。現在のソースでは「Spout出力に合わせて録画」をONにすると、SpoutのON/OFFで録画を自動で開始・停止します。保存した収録は **「ライブラリ」** タブから確認できます。OBSと一緒に使う場合は、単体版の出力をOBSの音声ソースで取り込み、OBSの録画開始・停止に音声保存を連動させます。

[導入から最初の録音まで](docs/getting-started.md) / [OBSで使う](docs/obs-live.md) / [モジュールの導入](integrations/unity/README.md) / [ソースからビルドする](docs/development.md)

モジュールはModular Avatarで非破壊に追加できます。同期パラメーターの消費は0 bitです。口元の位置合わせはアバターへの導入時に一度行います。録音ごとにカメラを口元へ寄せる校正は不要です。

## VRChatの「Audio from Camera」との違い

VRChat内のワールド音や他の人の声をカメラ位置から聴く用途には、標準のAudio from Cameraが使えます。VSMが空間処理するのは、外部マイクなどから入ってくる音です。

OBSだけでは分からないアバターの口元とカメラの位置関係を使い、演者の声を空間化します。音声だけの録音（WAV）は、この処理済みマイク音声と原音だけです。0.3.0の単体動画には、処理済みマイクとは別の音声トラックに、VRChatのゲーム音（ワールド音・他の人の声を含む）も保存します。ゲーム音には空間化やミュート連動を適用しません。VRChat以外のアプリの音は含みません。公開版0.2.0の動画は処理済みマイク音声だけです。

## 保存と再処理

原音保存は初期状態で有効です。原音・位置・時刻情報を残すことで、VRChatを終了した後にも音声を再処理できます。元の音声は上書きしません。再処理は、録画時の出力とのサンプル単位の一致を保証するものではありません。

単体版の動画は、同じ録音フォルダーの `video.mp4` に保存します。映像は最大30 fps・H.264、音声はAACステレオです。現在のソースでは、外部プレイヤーで既定再生される「VSM mix」と、編集用の「VSM microphone」（処理済みマイク）・「VRChat audio」の3トラックを保存します。VSMでの個別再生用に `vrchat-audio.m4a` も保存します。PCの負荷が高い場合は映像のフレームを間引き、音声と収録時間を維持します。MP4は録画開始後の内容を収録し、プリロールは含めません。音声単体のWAVには従来どおりプリロールを保存します。**「ライブラリ」** タブの **「動画」** から再生できます。

## 必要なものと制限

以下はWindows版の条件です。Linux / Protonのビルド・導入条件は[Linux手順](docs/linux.md)を参照してください。

- Windows x64、音声入力、ヘッドホンまたはイヤホン
- VRChatと、モジュールを導入したアバター
- 単体で動画も録る場合はVRChatのSpout出力（OBS・FFmpeg・Spout SDKのDLLは不要）
- 0.3.0の単体動画録画（VRChat音声を含む）には、Windows 11またはWindows build 20348以降。VRChat音声の取得を開始できない環境では、単体動画の録画を開始できません（マイクだけの録画への自動切替はありません）。音だけの録音とOBSでの録画は使えます
- OBSで録画する場合はOBS Studio 28以降（VSM用プラグインは不要）
- eguiのPC画面には対応するグラフィックスドライバー

初版は1音源・1カメラを対象とします。Linuxのカメラ入力はPipeWireとSpout2PWを使います。[Linux / Protonの導入手順](docs/linux.md)を参照してください。デスクトップモードでも実機動作を確認しており、カメラを使った上半身トラッキングとの併用も利用者による動作確認があります。近接効果の専用処理は未実装です。長時間の安定性、映像との同期、状態変更をまたぐ追従は引き続き検証しています。

WindowsではVRChatの4K映像で自動受信と1分録画、4K合成映像とテスト音で30分連続録画を確認しました。Linuxでは実VRChatの1080p映像と複数のゲーム音声ストリームを、AMD VA-APIで録画・保存・復号しています。Linuxの4K安定性、GUI再生の不安定さを含む[検証結果と残件](docs/linux.md)を確認してください。実VRChatでの長時間の映像・音声同期、色、状態変更をまたぐ収録は引き続き確認しています。

モニター出力の処理済み音声は取得時刻から300 ms後に出力するよう予定します。OBSで映像と合わせる場合は、映像側の遅延を収録環境で調整してください。

Windowsでは入力を有効にした際、ファイアウォールの通信許可ダイアログが表示される場合があります。音声・位置データの受信とOSCQueryのHTTP受付はlocalhostですが、サービス発見用のmDNS広告はネットワークインターフェースから送信します。この表示の解消は未完了です。

## 開発とライセンス

両OSの0.3.0はeguiを使用し、`cargo` でビルドできます。空間処理にはRustで書かれた [sofar](https://github.com/andreiltd/sofar) と、SADIE II DatabaseのHRTFデータを使います。WindowsのSpout受信は公式実装を参考にRustで実装し、MP4の生成にはMedia Foundationを使います。LinuxではSpout2PWのPipeWire出力を独自のRust/Cバックエンドで受信し、専用LGPL FFmpegで録画します。[ビルド手順と構成](docs/development.md)、[依存物とライセンス](docs/dependencies.md)を参照してください。

VSM独自部分は [MIT License](LICENSE) です。第三者コンポーネントにはMIT・Apache-2.0・BSDなどの許容型ライセンスと、MPL-2.0のクレートがあります。LinuxではGPL/nonfreeを無効にした専用FFmpegと、別途導入するSpout2PWにLGPLの条件も適用されます。独自部分のMITは維持します。条件とソースの提供については [ライセンスの適用範囲](LICENSES.md) を参照してください。

Virtual Spatial MicはVRChat Inc.との提携・承認関係にない非公式プロジェクトです。VRChatおよび関連する商標は、それぞれの権利者に帰属します。
