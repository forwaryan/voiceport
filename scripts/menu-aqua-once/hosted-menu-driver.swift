import AppKit
import ApplicationServices
import CoreGraphics
import Foundation

let candidateID = "org.voiceport.menu-daily-ci"
let targetID = "org.voiceport.menu-daily-target-ci"
let sample = "Synthetic capture result"
let initial = "A|B"

func require(_ condition: @autoclosure () -> Bool, _ stage: String) {
    guard condition() else { print("unavailable \(stage)"); exit(78) }
}
func aqua() -> Bool {
    guard let s = CGSessionCopyCurrentDictionary() as? [String: Any] else { return false }
    return s[kCGSessionOnConsoleKey as String] as? Bool == true
        && s[kCGSessionLoginDoneKey as String] as? Bool == true
        && s[kCGSessionUserIDKey as String] as? Int == Int(geteuid())
        && s["CGSSessionScreenIsLocked"] as? Bool != true
}
func wait<T>(_ stage: String, _ seconds: TimeInterval = 5, _ observe: () -> T?) -> T {
    let end = ProcessInfo.processInfo.systemUptime + seconds
    repeat {
        if let value = observe() { return value }
        Thread.sleep(forTimeInterval: 0.05)
    } while ProcessInfo.processInfo.systemUptime < end
    print("unavailable \(stage)")
    exit(78)
}
func ax(_ el: AXUIElement, _ name: String) -> CFTypeRef? {
    var v: CFTypeRef?
    guard AXUIElementCopyAttributeValue(el, name as CFString, &v) == .success else { return nil }
    return v
}
func element(_ v: CFTypeRef?) -> AXUIElement? {
    guard let v, CFGetTypeID(v) == AXUIElementGetTypeID() else { return nil }
    return (v as! AXUIElement)
}
func owner(_ e: AXUIElement, _ pid: pid_t) -> Bool {
    var observed: pid_t = 0
    return AXUIElementGetPid(e, &observed) == .success && observed == pid
}
func find(_ root: AXUIElement, _ id: String, _ pid: pid_t) -> AXUIElement? {
    var queue = [root]
    var found = [AXUIElement]()
    var visited = 0
    while let row = queue.popLast(), visited < 128 {
        visited += 1
        guard owner(row, pid) else { continue }
        AXUIElementSetMessagingTimeout(row, 0.12)
        if ax(row, kAXIdentifierAttribute) as? String == id { found.append(row); continue }
        queue.append(contentsOf: ax(row, kAXChildrenAttribute) as? [AXUIElement] ?? [])
    }
    return found.count == 1 && queue.isEmpty ? found[0] : nil
}
func range(_ field: AXUIElement) -> CFRange? {
    guard let value = ax(field, kAXSelectedTextRangeAttribute), CFGetTypeID(value) == AXValueGetTypeID() else { return nil }
    var range = CFRange()
    return AXValueGetValue(value as! AXValue, .cfRange, &range) ? range : nil
}
func frontmost(_ pid: pid_t) -> Bool {
    NSWorkspace.shared.frontmostApplication?.processIdentifier == pid
}
func target(_ dir: URL) {
    require(Bundle.main.bundleIdentifier == targetID && aqua(), "target_identity")
    let app = NSApplication.shared
    require(app.setActivationPolicy(.regular), "target_policy")
    let w = NSWindow(contentRect: NSRect(x: 100, y: 140, width: 360, height: 180), styleMask: [.titled], backing: .buffered, defer: false)
    w.title = "VoicePort Synthetic Input"
    let first = NSTextView(frame: NSRect(x: 20, y: 100, width: 320, height: 50))
    first.setAccessibilityIdentifier("voiceport.synthetic.original")
    first.string = initial
    first.isRichText = false
    first.setSelectedRange(NSRange(location: 1, length: 1))
    let other = NSTextView(frame: NSRect(x: 20, y: 20, width: 320, height: 50))
    other.setAccessibilityIdentifier("voiceport.synthetic.other")
    other.string = "OTHER"
    other.isRichText = false
    w.contentView?.addSubview(first)
    w.contentView?.addSubview(other)
    DispatchQueue.main.async {
        app.activate(ignoringOtherApps: true)
        w.makeKeyAndOrderFront(nil)
        require(w.makeFirstResponder(first), "target_responder")
        first.setSelectedRange(NSRange(location: 1, length: 1))
    }
    let end = Date().addingTimeInterval(120)
    var switched = false
    Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { _ in
        if FileManager.default.fileExists(atPath: dir.appendingPathComponent("done").path) || Date() > end {
            w.orderOut(nil)
            exit(Date() > end ? 78 : 0)
        }
        if !switched && FileManager.default.fileExists(atPath: dir.appendingPathComponent("switch").path) {
            switched = true
            require(w.makeFirstResponder(other), "other_responder")
        }
    }
    app.run()
}
func click(_ item: AXUIElement, _ pid: pid_t, _ prior: pid_t) {
    require(aqua() && frontmost(prior), "status_foreground_guard")
    require(NSRunningApplication(processIdentifier: pid)?.bundleIdentifier == candidateID, "status_owner")
    let system = AXUIElementCreateSystemWide()
    AXUIElementSetMessagingTimeout(system, 0.25)
    guard let p = ax(item, kAXPositionAttribute), let s = ax(item, kAXSizeAttribute),
          CFGetTypeID(p) == AXValueGetTypeID(), CFGetTypeID(s) == AXValueGetTypeID() else {
        require(false, "status_geometry"); return
    }
    var point = CGPoint.zero
    var size = CGSize.zero
    require(AXValueGetValue(p as! AXValue, .cgPoint, &point) && AXValueGetValue(s as! AXValue, .cgSize, &size)
             && size.width > 0 && size.height > 0, "status_geometry")
    point.x += size.width / 2
    point.y += size.height / 2
    var hit: AXUIElement?
    require(AXUIElementCopyElementAtPosition(system, Float(point.x), Float(point.y), &hit) == .success,
            "status_hit")
    require(hit.map { CFEqual($0, item) && owner($0, pid) } == true, "status_exact_hit")
    require(frontmost(prior), "status_foreground_recheck")
    guard let source = CGEventSource(stateID: .privateState),
          let down = CGEvent(mouseEventSource: source, mouseType: .leftMouseDown, mouseCursorPosition: point, mouseButton: .left),
          let up = CGEvent(mouseEventSource: source, mouseType: .leftMouseUp, mouseCursorPosition: point, mouseButton: .left) else {
        require(false, "status_event_creation"); return
    }
    down.post(tap: .cghidEventTap)
    up.post(tap: .cghidEventTap)
    print("assert status_item_click pid=\(pid)")
}
func drive(_ dir: URL, _ appPID: pid_t, _ targetPID: pid_t) {
    require(aqua() && AXIsProcessTrusted() && CGPreflightPostEventAccess(), "driver_permissions")
    let app = AXUIElementCreateApplication(appPID)
    let editor = AXUIElementCreateApplication(targetPID)
    AXUIElementSetMessagingTimeout(app, 0.2)
    AXUIElementSetMessagingTimeout(editor, 0.2)
    require(NSRunningApplication(processIdentifier: targetPID)?.bundleIdentifier == targetID, "target_bundle")
    let original = wait("positive_target_focus") {
        guard frontmost(targetPID),
              let field = element(ax(editor, kAXFocusedUIElementAttribute)), owner(field, targetPID),
              ax(field, kAXIdentifierAttribute) as? String == "voiceport.synthetic.original",
              ax(field, kAXValueAttribute) as? String == initial,
              let selection = range(field), selection.location == 1, selection.length == 1 else { return nil as AXUIElement? }
        return field
    }
    let other = wait("other_target") { find(editor, "voiceport.synthetic.other", targetPID) }
    var writable = DarwinBoolean(false)
    require(AXUIElementIsAttributeSettable(original, kAXSelectedTextRangeAttribute as CFString, &writable) == .success && writable.boolValue,
            "target_writable_selection")
    print("assert original_focus pid=\(targetPID) selection=1:1")
    func state() -> [String: Any]? {
        guard let file = try? Data(contentsOf: dir.appendingPathComponent("state.json")),
              let data = (try? JSONSerialization.jsonObject(with: file)) as? [String: Any],
              data["pid"] as? Int == Int(appPID) else { return nil }
        return data
    }
    func open(_ stage: String, _ title: String) -> AXUIElement {
        let item = wait("status_item_ax") { () -> AXUIElement? in
            guard let extras = element(ax(app, kAXExtrasMenuBarAttribute)) else { return nil }
            return find(extras, "voiceport.menu-bar", appPID)
        }
        click(item, appPID, targetPID)
        return wait("production_popover_\(stage)") { () -> AXUIElement? in
            guard frontmost(appPID), state()?["frontmost"] as? Bool == true,
                  let w = element(ax(app, kAXFocusedWindowAttribute)),
                  let button = find(w, "voiceport.quick.primary", appPID),
                  ax(button, kAXEnabledAttribute) as? Bool == true,
                  ax(button, kAXTitleAttribute) as? String == title else { return nil }
            return button
        }
    }
    func press(_ el: AXUIElement, _ stage: String) {
        require(aqua() && frontmost(appPID) && owner(el, appPID), "button_owner_\(stage)")
        require(AXUIElementPerformAction(el, kAXPressAction as CFString) == .success, stage)
    }
    let initialState = wait("candidate_ready", 10) { state() }
    let trusted = initialState["trusted"] as? Bool == true
    let start = open("start", trusted ? "开始听写" : "首次使用与自检…")
    guard trusted else {
        require(ax(original, kAXValueAttribute) as? String == initial, "permission_zero_write")
        print("assert permission_denied_zero_write")
        return
    }
    var expectedGeneration = initialState["generation"] as? Int ?? 0
    for focusLost in [false, true] {
        let begin = focusLost ? open("start_after_result", "开始听写") : start
        press(begin, "start")
        let recording = wait("recording_and_target_frontmost") { () -> Int? in
            guard frontmost(targetPID), let s = state(), s["phase"] as? String == "Recording",
                  let generation = s["generation"] as? Int, generation > expectedGeneration else { return nil }
            return generation
        }
        expectedGeneration = recording
        if focusLost {
            require(FileManager.default.createFile(atPath: dir.appendingPathComponent("switch").path, contents: nil), "switch_request")
            _ = wait("other_focused") { () -> Bool? in
                guard let current = element(ax(editor, kAXFocusedUIElementAttribute)), CFEqual(current, other) else { return nil }
                return true
            }
        }
        let stop = open("stop", "停止并转写")
        Thread.sleep(forTimeInterval: 0.25)
        press(stop, "stop")
        let ended = wait("settled_result", 10) { () -> [String: Any]? in
            guard let s = state(), s["generation"] as? Int == recording,
                  s["phase"] as? String == "Ready", s["sample_retained"] as? Bool == true,
                  let receipt = s["receipt"] as? [String: Any], let delivery = receipt["delivery"] as? [String: Any] else { return nil }
            return delivery
        }
        require(ended["submittedOperations"] as? Int == (focusLost ? 0 : 1), "submission_count")
        require(ended["confirmedOperations"] as? Int == (focusLost ? 0 : 1), "confirmation_count")
        require(ax(original, kAXValueAttribute) as? String == "A\(sample)B", "original_exact_readback")
        require(ax(other, kAXValueAttribute) as? String == "OTHER", "other_untouched")
        print("assert result submitted=\(focusLost ? 0 : 1) confirmed=\(focusLost ? 0 : 1) target_readback=true")
    }
    _ = open("result", "开始听写")
    func button(_ id: String) -> AXUIElement {
        wait(id) { () -> AXUIElement? in
            guard let w = element(ax(app, kAXFocusedWindowAttribute)) else { return nil }
            return find(w, id, appPID)
        }
    }
    press(button("voiceport.quick.copy-recovery"), "private_copy")
    _ = wait("private_copy_readback") { state()?["copy"] as? Bool == true ? true : nil }
    print("assert explicit_private_copy")
    press(button("voiceport.quick.open"), "workbench")
    _ = wait("owned_workbench") { state()?["workbench"] as? Bool == true ? true : nil }
    print("assert workbench_key")
}

let mode = CommandLine.arguments[1]
switch mode {
case "capabilities":
    let console = aqua()
    let observe = AXIsProcessTrusted()
    let post = CGPreflightPostEventAccess()
    print("capabilities aqua=\(console) ax=\(observe) post=\(post)")
    require(console && observe && post, "capabilities")
case "target": target(URL(fileURLWithPath: CommandLine.arguments[2]))
case "drive":
    drive(URL(fileURLWithPath: CommandLine.arguments[2]), pid_t(CommandLine.arguments[3])!, pid_t(CommandLine.arguments[4])!)
default: exit(2)
}
