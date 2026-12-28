import AppKit
import Darwin
import QuartzCore

/// `--measure-wake`: drives the live window and prints how soon a typed terminal character is
/// drawn and how often the idle app wakes, then quits.
final class WakeMeasurement {
    static var requested = false

    private static let settle = 5.0
    private static let idleSpan = 10.0
    private static let samples = 40
    private static let mark: UInt32 = 0xA7

    private let runtime: OpaquePointer
    private let view: F9ConsoleView
    private var loopWakes = 0
    private var observer: CFRunLoopObserver?
    private var latencies: [Double] = []
    private var missed = 0
    private var sentAt: CFTimeInterval?
    private var marksBefore = 0
    private var round = 0

    private static var active: WakeMeasurement?

    private init(runtime: OpaquePointer, view: F9ConsoleView) {
        self.runtime = runtime
        self.view = view
    }

    static func start(runtime: OpaquePointer, view: F9ConsoleView) {
        let measurement = WakeMeasurement(runtime: runtime, view: view)
        active = measurement
        after(settle) { measurement.measureFocusedIdle() }
    }

    private static func after(_ seconds: Double, _ work: @escaping () -> Void) {
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds, execute: work)
    }

    private func measureFocusedIdle() {
        measureIdle("focused") {
            self.view.resetInputStateOnFocusLoss()
            Self.after(1) {
                self.measureIdle("unfocused") {
                    self.view.notifyFocusGained()
                    self.openTerminal()
                }
            }
        }
    }

    private func measureIdle(_ name: String, then next: @escaping () -> Void) {
        loopWakes = 0
        let observer = CFRunLoopObserverCreateWithHandler(nil, CFRunLoopActivity.afterWaiting.rawValue, true, 0) { [weak self] _, _ in
            self?.loopWakes += 1
        }
        self.observer = observer
        CFRunLoopAddObserver(CFRunLoopGetMain(), observer, .commonModes)
        let before = Self.processWakeups()
        Self.after(Self.idleSpan) {
            let now = Self.processWakeups()
            CFRunLoopRemoveObserver(CFRunLoopGetMain(), self.observer, .commonModes)
            print(String(
                format: "idle %@: %.1f main loop wakeups/s, %.1f process interrupt wakeups/s",
                name,
                Double(self.loopWakes) / Self.idleSpan,
                Double(now - before) / Self.idleSpan
            ))
            next()
        }
    }

    private static func processWakeups() -> UInt64 {
        var info = task_power_info_data_t()
        var count = mach_msg_type_number_t(MemoryLayout<task_power_info_data_t>.size / MemoryLayout<natural_t>.size)
        let status = withUnsafeMutablePointer(to: &info) { pointer in
            pointer.withMemoryRebound(to: integer_t.self, capacity: Int(count)) {
                task_info(mach_task_self_, task_flavor_t(TASK_POWER_INFO), $0, &count)
            }
        }
        return status == KERN_SUCCESS ? info.task_interrupt_wakeups : 0
    }

    private func openTerminal() {
        _ = f9_runtime_send_key(runtime, F9_KEY_CHAR, UInt32(UnicodeScalar("o").value), UInt8(F9_MOD_CONTROL))
        view.needsDisplay = true
        Self.after(3) {
            self.view.onFrameDrawn = { [weak self] grid in self?.frameDrawn(grid) }
            self.typeNext()
        }
    }

    private func marks(in grid: F9GridView) -> Int {
        guard let cells = grid.cells else { return 0 }
        return UnsafeBufferPointer(start: cells, count: grid.len).reduce(0) { $0 + ($1.codepoint == Self.mark ? 1 : 0) }
    }

    private func typeNext() {
        guard round < Self.samples else {
            finish()
            return
        }
        round += 1
        let current = round
        marksBefore = marks(in: f9_runtime_grid_view(runtime))
        sentAt = CACurrentMediaTime()
        let bytes = Array("\u{A7}".utf8)
        _ = bytes.withUnsafeBufferPointer { f9_runtime_send_text(runtime, $0.baseAddress, $0.count) }
        view.needsDisplay = true
        Self.after(1) {
            guard self.round == current, self.sentAt != nil else { return }
            self.sentAt = nil
            self.missed += 1
            self.typeNext()
        }
    }

    private func frameDrawn(_ grid: F9GridView) {
        guard let start = sentAt, marks(in: grid) > marksBefore else { return }
        sentAt = nil
        latencies.append((CACurrentMediaTime() - start) * 1000)
        // A varying pause keeps the samples from lining up with a timer.
        Self.after(0.12 + Double.random(in: 0..<0.08)) { self.typeNext() }
    }

    private func finish() {
        view.onFrameDrawn = nil
        _ = f9_runtime_send_key(runtime, F9_KEY_CHAR, UInt32(UnicodeScalar("u").value), UInt8(F9_MOD_CONTROL))
        let sorted = latencies.sorted()
        if sorted.isEmpty {
            print("echo: no samples (\(missed) missed)")
        } else {
            print(String(
                format: "echo: %d samples, median %.1f ms, p95 %.1f ms, max %.1f ms, %d missed",
                sorted.count,
                sorted[sorted.count / 2],
                sorted[min(sorted.count - 1, sorted.count * 95 / 100)],
                sorted[sorted.count - 1],
                missed
            ))
        }
        fflush(stdout)
        Self.after(0.5) { NSApp.terminate(nil) }
    }
}
