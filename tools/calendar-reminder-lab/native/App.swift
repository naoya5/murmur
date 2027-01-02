import AppKit
import EventKit

@main
struct Entry {
    static func main() {
        let app = NSApplication.shared
        let controller = Controller()
        app.setActivationPolicy(.regular)
        app.delegate = controller
        withExtendedLifetime(controller) { app.run() }
    }
}

final class Controller: NSObject, NSApplicationDelegate, NSWindowDelegate {
    let window = NSWindow(contentRect: NSRect(x: 0,y: 0,width: 590,height: 385),
                          styleMask: [.titled,.closable,.miniaturizable], backing: .buffered, defer: false)
    let column = NSStackView(), status = NSTextField(wrappingLabelWithString: "")
    let calendars = NSPopUpButton(), times = NSPopUpButton()
    let queue = DispatchQueue(label: "qa.calendar.read")
    var source: Source?, scope = Fence(), operation = Fence(), observer: NSObjectProtocol?
    var options: [CalendarOption] = [], handles: [String: UInt64] = [:], next: UInt64 = 0
    var selected: String?, asking = false, listing = false, busy = false
    var choices: Set<UInt64> = [], visibleNotice: UInt64 = 0, published: (Int64,UInt64)?
    var buttons: [NSButton] = []
    var timer: Timer?, pendingSince: (Int64,UInt64)?

    func applicationDidFinishLaunching(_ notification: Notification) {
        window.title = "Murmur  •  Calendar QA"; window.delegate = self; window.isRestorable = false
        column.orientation = .vertical; column.alignment = .leading; column.spacing = 11
        column.edgeInsets = NSEdgeInsets(top: 22,left: 24,bottom: 22,right: 24)
        window.contentView = column
        let title = NSTextField(labelWithString: "会議のカレンダー候補"); title.font = .boldSystemFont(ofSize: 22)
        column.addArrangedSubview(title)
        column.addArrangedSubview(NSTextField(labelWithString: "QA 専用  /  自動録音・通知センターへの送信・履歴への保存なし"))
        let connect = NSStackView()
        for (name,action) in [("サンプルで試す",#selector(sample)),("実カレンダーに接続…",#selector(connectLive)),("切断",#selector(disconnect))] {
            connect.addArrangedSubview(NSButton(title: name,target:self,action:action))
        }
        column.addArrangedSubview(connect)
        var row = NSStackView()
        row.addArrangedSubview(calendars); addButton("このカレンダーを選択",#selector(selectCalendar),to:row)
        column.addArrangedSubview(row)
        row = NSStackView(); addButton("候補を確認",#selector(refresh),to:row)
        addButton("候補のお知らせを開く",#selector(openNotice),to:row); column.addArrangedSubview(row)
        row = NSStackView(); row.addArrangedSubview(times)
        addButton("この時刻を「QA会議」に関連付け",#selector(link),to:row); column.addArrangedSubview(row)
        column.addArrangedSubview(status)
        disconnect(); window.center(); window.makeKeyAndOrderFront(nil); NSApp.activate(ignoringOtherApps:true)
        timer = .scheduledTimer(withTimeInterval: 0.5, repeats:true) { [weak self] _ in self?.check() }
    }
    func addButton(_ title:String,_ action:Selector,to row:NSStackView) {
        let b = NSButton(title:title,target:self,action:action); row.addArrangedSubview(b); buttons.append(b)
    }
    func clearView() {
        choices = []; visibleNotice = 0; published = nil; times.removeAllItems()
        times.menu?.addItem(pickerItem("時刻を選択…")); times.isEnabled = false
    }
    func controls() {
        calendars.isEnabled = selected == nil && !options.isEmpty
        buttons[0].isEnabled = calendars.isEnabled
        buttons[1].isEnabled = selected != nil && !busy
        buttons[2].isEnabled = visibleNotice != 0 && !busy
        times.isEnabled = !choices.isEmpty && !busy
        buttons[3].isEnabled = times.isEnabled
    }
    @objc func disconnect() { reset("未接続です。サンプルでは macOS の許可は不要です。") }
    func reset(_ message:String) {
        scope.cancel(); operation.cancel(); scope = Fence(); operation = Fence()
        if let observer { NotificationCenter.default.removeObserver(observer) }; observer = nil
        qa_reset(); handles.removeAll(); next = 0; options = []; selected = nil; source = nil
        asking = false; listing = false; busy = false; pendingSince = nil; clearView()
        calendars.removeAllItems(); calendars.addItem(withTitle:"未選択"); status.stringValue = message; controls()
    }
    func windowWillClose(_ notification: Notification) { disconnect(); NSApp.terminate(nil) }
    func windowDidMiniaturize(_ notification: Notification) { disconnect() }
    func applicationDidResignActive(_ notification: Notification) {
        if !asking { reset("画面を離れたため切断しました。もう一度接続してください。") }
    }
    func applicationDidBecomeActive(_ notification: Notification) { check() }
    func check() {
        guard let source, !asking else { return }
        if !scope.open || !source.granted {
            reset("アクセスまたはカレンダーが変わりました。再接続してください。"); return
        }
        if let (wall,mono) = pendingSince {
            let now = sampleClocks()
            if now.0 < wall || now.1 < mono || now.0 > wall + 5 || now.1 > mono + 5 {
                reset("照合の有効期限が切れました。再接続してください。"); return
            }
        }
        if let (wall,mono) = published {
            let now = sampleClocks()
            if now.0 < wall || now.1 < mono || now.0 > wall + 30 || now.1 > mono + 30 {
                operation.cancel(); qa_changed(); clearView(); controls()
                status.stringValue = "表示の有効期限が切れました。「候補を確認」で更新してください。"
            }
        }
    }
    @objc func sample() {
        reset("サンプル"); source = Fixture(sampleClocks().0 + 120); list()
    }
    @objc func connectLive() {
        disconnect()
        let alert = NSAlert()
        alert.messageText = "macOS の全カレンダーへのアクセスを許可しますか？"
        alert.informativeText = "macOS の読取許可はカレンダー単位ではなく、書き込みも含みます。このQAアプリは書き込みません。選択用にカレンダー名を表示し、選んだ1件の直近の予定だけを確認します。予定名・住所・出席者名は使用しません。個人の予定ではなく専用の検証カレンダーをお使いください。"
        alert.addButton(withTitle:"キャンセル"); alert.addButton(withTitle:"許可の確認に進む")
        guard alert.runModal() == .alertSecondButtonReturn else { return }
        let native = NativeSource(), fence = scope
        source = native; asking = true; status.stringValue = "macOS の許可を確認中…"
        native.store.requestFullAccessToEvents { [weak self] ok, _ in
            DispatchQueue.main.async {
                guard let self, self.scope === fence, fence.open else { return }
                self.asking = false
                guard ok, native.granted else { self.reset("読み取り許可なし。サンプルは引き続き使用できます。"); return }
                guard NSApp.isActive else { self.reset("画面が非アクティブです。戻って再接続してください。"); return }
                self.observer = NotificationCenter.default.addObserver(forName:.EKEventStoreChanged,
                    object:native.store, queue:nil) { [weak self] _ in
                        fence.cancel()
                        DispatchQueue.main.async {
                            guard let self, self.scope === fence else { return }
                            self.reset("カレンダー情報が変わりました。もう一度接続してください。")
                        }
                    }
                self.list()
            }
        }
    }
    func list() {
        guard let source else { return }
        let fence = scope
        listing = true; status.stringValue = "カレンダーを選択してください。"
        queue.async {
            let result = source.calendars { fence.open && source.granted }
            DispatchQueue.main.async {
                guard self.scope === fence, fence.open, self.listing, NSApp.isActive, source.granted else { return }
                self.options = result ?? []; self.listing = false
                self.calendars.removeAllItems(); self.calendars.menu?.addItem(pickerItem("カレンダーを選択…"))
                for option in self.options { self.calendars.menu?.addItem(pickerItem(option.label,value:option.id)) }
                if self.options.isEmpty { self.status.stringValue = "特定できるカレンダーがありません（同名は非表示）。" }
                self.controls()
            }
        }
    }
    @objc func selectCalendar() {
        guard NSApp.isActive, scope.open, source?.granted == true,
              let choice = calendarChoice(calendars.selectedItem, in: options) else { return }
        selected = choice.id; let label = choice.label; options = []
        calendars.removeAllItems(); calendars.addItem(withTitle:label)
        qa_select(); controls(); status.stringValue = "選択済みです。「候補を確認」を押してください。"
    }
    @objc func refresh() { perform(0, 0) }
    @objc func openNotice() { perform(1, visibleNotice) }
    @objc func link() {
        guard let choice = timeChoice(times.selectedItem, in: choices) else {
            status.stringValue = "先に時刻を選んでください。"; return
        }
        perform(2, choice)
    }
    func perform(_ action:UInt8,_ nonce:UInt64) {
        check()
        guard !busy, NSApp.isActive, let source, let selected, scope.open, source.granted else { return }
        let (utc,tick) = sampleClocks(), t = qa_begin(action,nonce,utc,tick)
        guard t != 0 else { clearView(); controls(); status.stringValue = "候補は無効です。更新してください。"; return }
        operation.cancel(); operation = Fence(); let op = operation, s = scope
        let w = Window(utc:utc, first:qa_bound(t,false),last:qa_bound(t,true),tick:tick)
        clearView(); pendingSince = (utc,tick); busy = true; controls(); status.stringValue = "候補を照合中…"
        queue.async {
            let rows = collect(source,id:selected,window:w,now:sampleClocks,session:s,operation:op)
            DispatchQueue.main.async {
                guard self.scope === s, self.operation === op, s.open, op.open else { return }
                guard NSApp.isActive, source.granted else { self.disconnect(); return }
                let (wall,mono) = sampleClocks(); var valid = rows != nil && w.fresh(wall,mono)
                // Stable across disappearing/reappearing rows in one foreground connection.
                // Never recycle IDs; disconnect rather than grow the session map without bound.
                var current = self.handles
                if valid, let rows {
                    for r in rows {
                        var handle = current[r.series]
                        if handle == nil {
                            guard current.count < 512, self.next < UInt64.max else { self.reset("セッション上限です。再接続してください。"); return }
                            self.next += 1; handle = self.next
                        }
                        guard let handle, qa_row(t,handle,r.start,r.end,r.eligible) else { valid = false; break }
                        current[r.series] = handle
                    }
                }
                if valid { self.handles = current }
                // One fixed fictitious meeting exists for this process, not a real database row.
                let linked = qa_finish(t,valid,wall,mono,true)
                guard s.open, source.granted else { self.disconnect(); return }
                self.busy = false; self.pendingSince = nil; self.visibleNotice = qa_notice()
                var i: UInt32 = 0
                while qa_choice(i) != 0 {
                    let choice = qa_choice(i); self.choices.insert(choice)
                    let date = Date(timeIntervalSince1970:Double(qa_time(i)))
                    let label = DateFormatter.localizedString(from:date,dateStyle:.short,timeStyle:.medium)
                    self.times.menu?.addItem(pickerItem(label,value:NSNumber(value:choice)))
                    i += 1
                }
                self.published = (wall,mono)
                self.status.stringValue = linked ? "QA会議に関連付けました（このセッション内のみ）。録音は開始しません。"
                    : !valid ? "読み取りが完了しませんでした。もう一度確認してください。"
                    : !self.choices.isEmpty ? "本人用の候補一覧です。時刻を選んでから関連付けてください。"
                    : self.visibleNotice != 0 ? "会議の候補があります。お知らせを開いて確認してください。"
                    : "対象の候補はありません。"
                self.controls()
            }
        }
    }
}
