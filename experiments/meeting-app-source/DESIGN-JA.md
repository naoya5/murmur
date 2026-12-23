# 会議音声を「選んだアプリだけ」に限定できるか
設計メモ／実装・録音前。対象: naoya5/murmur, origin/main 822fa0ae4dddcbda6265c7c0da751664ccb76eab。

## 結論と検証対象
初手は2つの自作の無害な音源を使う分離実験（実験のみ、Apple Silicon／macOS 26以上に限定）。本番の Meetings、マイク、履歴、ASR、MCP、出力ファイルには接続しない。「Zoomが使える」「通知が除外できる」は実機合格前に主張しない。製品化は単一のライブプロセスを同定でき、そのプロセスの出音を検証できる対象から。プロセスの出音が一緒なら、そのアプリ内の通知音・別通話・別タブは分離できない。通常のMac全体録音の挙動は変えない。

## 現在地 (固定コミット)
- crates/murmur-runtime/src/adapters/system_audio.rs の open_fenced→create_tap（566行付近）は空リストを除外するglobal tap。private/unmuted、専用aggregate、callback fence、HAL停止ACK処理がある。
- crates/murmur-runtime/src/meetings.rs の start と全体resume（921/1240行付近）は、同じtapが adapters/system_audio/probe.rs の /usr/bin/afplay が出す既知信号を検知しない限りarmしない。対象アプリ限定なら afplay を除外するのが正しい。検証を単に外したり、afplayを恒久的に許可したり、一度全体録音してソフトウェアで後から絞ったりしない。
- 現在の open_fenced は Track::open でscratch書き込み先を用意する。実験ではこの経路をそのまま使わず、メモリ内の合成信号カウンタだけのsinkにする。実際の音声・アプリ一覧・個人情報を収集／出力しない。
- crates/murmur-runtime/src/meetings/{pause_control,mic_control}.rs、meeting_scratch.rs、crates/murmur-app/src/meeting_edge.rs と views/meetings/active.rs は将来の統合箇所であり、今回の変更対象ではない。

## 隔離実験の境界（予定ファイル）
experiments/meeting-app-source/ 以下のみ。既定のCargo workspace、アプリバンドル、ビルド／署名／更新経路から除外する。
- src/coverage.rs：有効フレームの時間カバレッジ・HostTime連続性・音源の実トーン送出差分を純粋に判定。短い無音部分だけの合格を禁止。
- src/policy.rs：純粋な SourceConsent、InstanceKey、ResolveFacts、Reducer と typed effects。OS呼出し不可。実験は AllMac 型／fallback 分岐そのものを持たない。
- native/harness.m（Objective-C／Apple SDK）：選ばれた一個の生存プロセスの同定、固定の包含tap生成、private/unmuted の検証・停止を担う。未知・複数候補・同一bundle IDのみの一致を拒否。
- src/detector.rs：事前に固定した合成音A/Bの直交時系列マーカーを判別。サンプルは固定量の作業メモリだけ、ログはepochごとの検知数・品質・ACKのみ。無音や単純なmeter値を正の証拠にしない。
- native/emitter.m → EmitterA.app / EmitterB.app：別bundle ID・別プロセスで自身の音声APIから出力。同一のafplayプロセスにまとめて再生しない。対象の既知音を外部プロセスで再生しても対象保証にならない。出力先、音量、ユーザーのシステム状態は変更しない。
- src/{policy,detector,teardown,coverage}.rs の組込みテスト、src/lib.rs のC ABI、build.sh、MANUAL-JA.md。通常のテストはfixtureを起動せず、TCC API、HAL tap、マイク、ウィンドウ監視、実画面へ到達することがない。自動テストとビルドだけ実施する。実機実験は未実施。

## PIDの同定・検証・停止契約
1. 現段階ではハーネス自身が起動したEmitterAだけを選べる。将来のUIに接続する際は明示選択された .app の識別子・正規化URLと一致する単一の実行中インスタンスだけ。PIDだけでなくOS上の開始時刻等のインスタンス識別子とbundle identityを確認。URLやPIDはセッションメモリのみ。曖昧な場合は閉じる。helperを名前の類似、署名チーム、親PIDだけで暗黙に追加しない。webタブ/画面、アクセス権の追加、インストール済みアプリ全走査は不要。
2. 選択時・tap生成直前・arm直前にインスタンスを照合。kAudioHardwarePropertyTranslatePIDToProcessObject は pid_t をqualifierに渡す。成功statusでも kAudioObjectUnknown なら不成立。逆に kAudioProcessPropertyPID と必要なbundle情報も照合。AudioObjectIDとPIDは別物。空許可リストを拒否する型を使用。
3. initStereoMixdownOfProcesses に検証された単一のHAL Process Object IDを渡す。isExclusive=false、private=true、unmuted。macOS 26 APIは可用性ガード付きでprocessRestoreEnabled=false、bundleIDs指定なし。kAudioTapPropertyDescription を読み戻し、包含リスト、非除外、非復元が意図どおりであることを検査する。不明なら破棄する。構成読み戻しだけでは音の分離を証明しない。
4. 状態: Idle → Selected → Resolving → VerifyOnly → Verified → Fencing → Closed。異常系は拒否／Fencing → Closed または Quarantined。すべての結果・UIアクション・リスナー・完了通知を世代＋インスタンスに束縛。VerifyOnlyはファイルに音声を保存しない。対象が無音の間は未検証、実験タイムアウトで中止。現在のnative実験は収録へarmせずVerifyOnlyで測定し、停止ACK後に集計値を判定する。検証後の通常の無音は対象消失とも成功証明とも扱わない。
5. 対象終了観測・identity変化・tap無効・既知の経路リセット・停止・古い世代は即時atomic fence。OSの対象プロセス終了通知を登録して、その登録前後でも生存・identityを再確認し、再照合は非RTスレッド。RT callbackではロック／OS照会／ログを行わない。読み始めと結果集計前に世代を再確認。OS通知遅延やPID再利用に対する本当の安全性は、固定包含tap・復元不可の実験と実機で確認する。変更後の音を捕捉するために全Macへ一瞬切替えることも不可。
6. 停止: 取り得た資源ごとに適切な listener cleanup／登録済みcallbackのquiescenceを確認。AudioDeviceStop（start試行済み時）→AudioDeviceDestroyIOProcID（登録済み時）→AudioHardwareDestroyAggregateDevice→AudioHardwareDestroyProcessTap の状態を個別に検査。タイムアウト≠ACK。StopとIOProc破棄確認前にcallbackのメモリを解放しない。登録成否不明、失敗またはclose待ちではfenceを立てたまま所有者を保ち、再オープン／自動再試行禁止。世代違いの遅いACKで新しい対象をarmしない。
7. 同じPID・bundle ID・名前で再起動しても別インスタンス。ユーザーが明示的に再選択して確認し、以前のcloseが確定してから新世代へ。Pause→Resumeも対象が健在であることを再確認し、対象由来の検証に成功しなければ始めない。対象が終了したという事実で全Mac・マイクだけの継続に勝手に切替えない。将来の製品は両トラックを停止して、既存の部分記録を「中断」として残す案。
8. 権限: 無人の既定モードは純粋なシミュレーションだけ。別署名の実験アプリが既存TCC許可を継承するとは限らず、最初のデバイス開始自体がOSプロンプトを表示し得る。事前の無許可／未判定に対する確実な無プロンプト確認ができない場合、厳格な「権限を変更しない」テストは未実施にする。私用TCC DB参照、リセット、ID偽装、権限代理操作はしない。将来ユーザーが明示的に開始・受諾したテスト以外は音声を取得しない。

## 実測受入条件（未実施）
- 自動純粋テスト：現在は候補一覧を持たず自身の単一子プロセスのみに限定。対象の欠如・未知のprocess object・逆引き不一致・再利用PID・同名別アプリ・古い成功イベント・close失敗を合成検証する。global tap作成APIをそもそも呼べない構造にし、正しい対象のみに非空IDを返す。実アプリpickerでの複数候補は将来の未検証課題。遅い認証／stop競合／終了・同一ID再起動時に古い世代がarmされない。既知PCMでA、B、A+B、無音、ノイズ、片チャネルを検証。
- 実機は、後日ユーザーが明示的に参加する隔離Macプロファイル＋ヘッドホン。マイクを開かず、実会議・通知内容は使わない。各音源はAudioQueueへ送ったフレーム累計とコマンド応答を報告し、Bの対照として別回のB包含tapでBを検出できることを先に確認。失敗／消音／Bのplayback未成立は合格でなく「判定不能」。
- A包含tap: Aのみ、Bのみ、A+B同時、無音、BのみでのA終了、古いtap閉鎖後に同じAを再起動（未再選択）、明示再選択。古いtapが物理的に残っている場合のHAL自動復元を実測したという意味ではない。実験前に検出器の閾値・許容ノイズを固定。複数回のA検出、B由来の時系列マーカー検出0件、重畳時にもAが消えないこと、Bのみの入力エネルギーが対照の既定許容内であることを確認。百分率の完全分離を一般化しない。出力は検知・品質数値とOS/commit/ケースだけ。ASRの訳抜け・文章の有無で分離を判定しない。
- 実アプリは別試験。Zoomなどは同意済みダミー通話の相手から既知の音を実際に流す、別アプリから違う無害音を流す。Zoom内のテスト音で音響チャレンジを満たせない場合に afplay で代用しない。単独PIDかhelper構成か判別できなければ未対応。対象アプリだけに限っても、その出音全部が範囲。ブラウザの特定タブ、他アプリの音がスピーカー経由で別マイクに入ることは対象機能の保証外。物理スピーカー利用時には mic とMacトラックを分けて評価。
- 実機確認なし、一般の対応アプリで利用可能な「対象自身による検証」方式がない、復元無効化／停止確認不可、または対象以外の信号検出のいずれかなら通常録音へは接続しない。
- 第1弾の画面端コントロールとは実験段階は無依存。将来は同じ単一のauthoritative snapshotに「全Mac／選択アプリ／対象喪失」を渡し、マイクミュート・全体停止・確認中と直交表示する。確認中／異常状態を録音中と表示しない。共有画面にタイトル／会話内容や個人情報を出さない。v0.4.0のアーティファクト・配布ゲートは変えない。

## 一次資料
- Apple「Capturing system audio with Core Audio taps」 https://developer.apple.com/documentation/coreaudio/capturing-system-audio-with-core-audio-taps
- Apple「initStereoMixdownOfProcesses:」 https://developer.apple.com/documentation/coreaudio/catapdescription/initstereomixdownofprocesses%3A?language=objc
- Apple「isProcessRestoreEnabled」 https://developer.apple.com/documentation/coreaudio/catapdescription/isprocessrestoreenabled
- Hex Labs「Choose meeting audio」 https://anoma.ly/hex/labs/meeting-audio-source
