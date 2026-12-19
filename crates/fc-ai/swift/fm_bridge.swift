import Foundation
import FoundationModels

private final class FmResponseState: @unchecked Sendable {
    private let lock = NSLock()
    private var resultText: String? = nil
    private var failed = false

    func finish(text: String) {
        lock.lock()
        resultText = text
        lock.unlock()
    }

    func fail() {
        lock.lock()
        failed = true
        lock.unlock()
    }

    func snapshot() -> (String?, Bool) {
        lock.lock()
        defer { lock.unlock() }
        return (resultText, failed)
    }
}

@_cdecl("fc_fm_is_available")
public func asFmIsAvailable() -> Int32 {
    switch SystemLanguageModel.default.availability {
    case .available:
        return 1
    default:
        return 0
    }
}

@_cdecl("fc_fm_respond")
public func asFmRespond(
    _ instructionsPtr: UnsafePointer<CChar>?,
    _ promptPtr: UnsafePointer<CChar>?,
    _ outBuf: UnsafeMutablePointer<CChar>?,
    _ outCap: Int,
    _ timeoutMs: Int32
) -> Int32 {
    guard let promptPtr = promptPtr, let outBuf = outBuf, outCap > 1 else {
        return -1
    }
    let prompt = String(cString: promptPtr)
    let instructions = instructionsPtr.map { String(cString: $0) } ?? ""
    guard case .available = SystemLanguageModel.default.availability else {
        return -2
    }

    let effectiveTimeoutMs = max(Int(timeoutMs), 100)
    let sema = DispatchSemaphore(value: 0)
    let state = FmResponseState()

    let task = Task {
        do {
            let session = instructions.isEmpty
                ? LanguageModelSession()
                : LanguageModelSession(instructions: instructions)
            let options = GenerationOptions(temperature: 0.0)
            let resp = try await session.respond(to: prompt, options: options)
            state.finish(text: resp.content)
        } catch {
            state.fail()
        }
        sema.signal()
    }

    let waitResult = sema.wait(timeout: .now() + .milliseconds(effectiveTimeoutMs))
    if waitResult == .timedOut {
        task.cancel()
        return -5
    }

    let (resultText, failed) = state.snapshot()
    if failed {
        return -3
    }
    guard let text = resultText else {
        return -4
    }
    let utf8 = Array(text.utf8)
    let copyLen = min(utf8.count, outCap - 1)
    for i in 0..<copyLen {
        outBuf[i] = CChar(bitPattern: utf8[i])
    }
    outBuf[copyLen] = 0
    return Int32(copyLen)
}
