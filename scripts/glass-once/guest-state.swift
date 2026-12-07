import AppKit
import CoreGraphics
import Foundation

let keys = CGSessionCopyCurrentDictionary() as? [String: Any]
let console = keys?[kCGSessionOnConsoleKey as String] as? Bool == true
let loggedIn = keys?[kCGSessionLoginDoneKey as String] as? Bool == true
let owner = keys?[kCGSessionUserIDKey as String] as? Int == Int(geteuid())
let reduce = NSWorkspace.shared.accessibilityDisplayShouldReduceTransparency
let screens = NSScreen.screens.count
print("console=\(console) logged_in=\(loggedIn) owner=\(owner) screens=\(screens) reduce_transparency=\(reduce)")
if !(console && loggedIn && owner && screens > 0) { exit(78) }
