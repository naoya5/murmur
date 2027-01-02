import AppKit

// No NativeSource, visible windows, TCC or real data. NSMenu is tested offscreen.
final class Probe: Source {
    var granted = true, reads = 0
    var after: () -> Void = {}
    func calendars(_ allowed: @escaping () -> Bool) -> [CalendarOption]? { [] }
    func rows(_ id: String, first: Int64, last: Int64, _ allowed: @escaping () -> Bool) -> [OccurrenceRow]? {
        precondition(id == "one" && first == 970 && last == 1300 && allowed()); reads += 1
        after()
        return [OccurrenceRow(series:"test",start:1100,end:1130,eligible:true)]
    }
}
@main struct Tests {
    static func main() {
        let menu = NSMenu()
        let reserved = "カレンダーを選択…"
        let options = [CalendarOption(id:"a",label:"A"), .init(id:"p",label:reserved), .init(id:"b",label:"B")]
        menu.addItem(pickerItem(reserved))
        for o in options { menu.addItem(pickerItem(o.label,value:o.id)) }
        precondition(menu.items.count == 4 && calendarChoice(menu.items[0],in:options) == nil)
        precondition(calendarChoice(menu.items[2],in:options)?.id == "p")
        precondition(calendarChoice(menu.items[3],in:options)?.id == "b")
        precondition(calendarChoice(pickerItem("B",value:"a"),in:options) == nil)
        precondition(calendarChoice(menu.items[3],in:options + [options[2]]) == nil)
        menu.removeAllItems()
        for n: UInt64 in [17,18] { menu.addItem(pickerItem("同一の時刻表示",value:NSNumber(value:n))) }
        precondition(menu.items.count == 2 && timeChoice(menu.items[0],in:[17,18]) == 17)
        precondition(timeChoice(menu.items[1],in:[17,18]) == 18 && timeChoice(menu.items[1],in:[17]) == nil)
        let p = Probe(), w = Window(utc:1000,first:970,last:1300,tick:10)
        var now: (Int64,UInt64) = (1000,10)
        var s = Fence(), o = Fence()
        func read() -> [OccurrenceRow]? { collect(p,id:"one",window:w,now:{now},session:s,operation:o) }
        s.cancel(); precondition(read() == nil && p.reads == 0); s = Fence()
        p.granted = false; precondition(read() == nil && p.reads == 0); p.granted = true
        o.cancel(); precondition(read() == nil && p.reads == 0); o = Fence()
        now.1 += 6; precondition(read() == nil && p.reads == 0); now.1 -= 6
        precondition(read()?.count == 1 && p.reads == 1)
        p.after = { p.granted = false }; precondition(read() == nil && p.reads == 2); p.granted = true
        p.after = { s.cancel() }; precondition(read() == nil); s = Fence()
        p.after = { now.0 -= 1 }; precondition(read() == nil)
        qa_reset(); precondition(qa_begin(0,0,1000,10) == 0)
        qa_select()
        func fill(_ action:UInt8,_ nonce:UInt64, exists:Bool = true) -> Bool {
            let t = qa_begin(action,nonce,1000,10)
            precondition(t != 0 && qa_bound(t,false) == 970 && qa_bound(t,true) == 1300)
            precondition(qa_row(t,1,1100,1300,true))
            return qa_finish(t,true,1000,10,exists)
        }
        precondition(!fill(0,0) && qa_notice() != 0 && qa_choice(0) == 0)
        precondition(!fill(1,qa_notice()) && qa_time(0) == 1100)
        let pick = qa_choice(0); precondition(pick != 0)
        precondition(!fill(2,pick,exists:false) && qa_choice(0) == pick)
        precondition(fill(2,pick) && qa_choice(0) == 0)
        precondition(!fill(0,0) && qa_notice() == 0)
        qa_select(); let expired = qa_begin(0,0,1000,10)
        precondition(qa_row(expired,1,1100,1300,true))
        precondition(!qa_finish(expired,true,1006,16,true) && qa_notice() == 0)
        let stale = qa_begin(0,0,1010,20); qa_changed()
        precondition(!qa_row(stale,1,1100,1300,true) && !qa_finish(stale,true,1010,20,true))
        qa_reset()
        print("PASS: native scoped-read/revoke/deadline probes and Rust ABI notice → picker → fixture link/replay gates")
    }
}
