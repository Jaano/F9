import Foundation
import QuartzCore

/// Runs the runtime's frames: after a wake, and when the delay a frame asked for has passed.
final class FrameScheduler {
    /// Output that keeps waking the app is drawn at most this often.
    private static let minInterval: CFTimeInterval = 1.0 / 120

    /// Runs a frame and returns the milliseconds until the next one, or -1.
    private let frame: () -> Int64
    private var timer: Timer?
    private var lastFrame: CFTimeInterval = 0

    init(frame: @escaping () -> Int64) {
        self.frame = frame
    }

    /// Runs a frame now, or as soon as the last one is far enough back. Call on the main thread
    /// while no runtime call is on the stack.
    func wake() {
        let wait = lastFrame + Self.minInterval - CACurrentMediaTime()
        if wait > 0 {
            schedule(after: wait)
        } else {
            run()
        }
    }

    func stop() {
        timer?.invalidate()
        timer = nil
    }

    /// Keeps an earlier timer that is already set.
    private func schedule(after delay: CFTimeInterval) {
        let due = Date(timeIntervalSinceNow: delay)
        if let timer, timer.isValid, timer.fireDate <= due { return }
        timer?.invalidate()
        let next = Timer(fire: due, interval: 0, repeats: false) { [weak self] _ in self?.run() }
        RunLoop.main.add(next, forMode: .default)
        timer = next
    }

    private func run() {
        stop()
        lastFrame = CACurrentMediaTime()
        let delay = frame()
        if delay >= 0 {
            schedule(after: max(Self.minInterval, Double(delay) / 1000))
        }
    }
}
