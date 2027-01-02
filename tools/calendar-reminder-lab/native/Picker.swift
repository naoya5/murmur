import AppKit

// NSPopUpButton.addItem(withTitle:) silently removes earlier same-title items.
// A menu position or a localized date label is never the selection identity.
func pickerItem(_ title: String, value: Any? = nil) -> NSMenuItem {
    let item = NSMenuItem(title: title, action: nil, keyEquivalent: "")
    item.representedObject = value
    return item
}

func calendarChoice(_ item: NSMenuItem?, in allowed: [CalendarOption]) -> CalendarOption? {
    guard let item, let id = item.representedObject as? String, !id.isEmpty else { return nil }
    let matches = allowed.filter { $0.id == id }
    guard matches.count == 1, let choice = matches.first, choice.label == item.title else { return nil }
    return choice
}

func timeChoice(_ item: NSMenuItem?, in allowed: Set<UInt64>) -> UInt64? {
    guard let n = item?.representedObject as? NSNumber else { return nil }
    let choice = n.uint64Value
    return allowed.contains(choice) ? choice : nil
}
