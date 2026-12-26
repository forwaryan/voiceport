import Foundation
import Translation

@_cdecl("voiceport_translation_available")
public func available() -> Bool {
    if #available(macOS 26, *) { return true }
    return false
}

private final class Job {
    let task: Task<Void, Never>
    init(_ task: Task<Void, Never>) { self.task = task }
}

// The callback owns the Rust sender and runs exactly once, even on cancellation.
@_cdecl("voiceport_translation_start")
public func start(
    _ bytes: UnsafePointer<UInt8>, _ length: Int, _ toChinese: Bool,
    _ context: UInt, _ finish: @escaping @Sendable @convention(c) (UInt, Int32, UnsafePointer<UInt8>?, Int) -> Void
) -> UnsafeMutableRawPointer {
    let original = String(decoding: UnsafeBufferPointer(start: bytes, count: length), as: UTF8.self)
    let task = Task {
        guard #available(macOS 26, *), !Task.isCancelled else {
            finish(context, 1, nil, 0)
            return
        }
        let source = Locale.Language(identifier: toChinese ? "en" : "zh-Hans")
        let target = Locale.Language(identifier: toChinese ? "zh-Hans" : "en")
        guard await LanguageAvailability().status(from: source, to: target) == .installed,
              !Task.isCancelled else {
            finish(context, 1, nil, 0)
            return
        }
        let session = TranslationSession(installedSource: source, target: target)
        guard !session.canRequestDownloads, await session.isReady, !Task.isCancelled else {
            finish(context, 1, nil, 0)
            return
        }
        do {
            let result = try await session.translate(original)
            try Task.checkCancellation()
            let text = Array(result.targetText.utf8)
            text.withUnsafeBufferPointer { finish(context, 0, $0.baseAddress, $0.count) }
        } catch {
            finish(context, 2, nil, 0)
        }
    }
    return Unmanaged.passRetained(Job(task)).toOpaque()
}

@_cdecl("voiceport_translation_cancel")
public func cancel(_ pointer: UnsafeMutableRawPointer) {
    Unmanaged<Job>.fromOpaque(pointer).takeRetainedValue().task.cancel()
}
