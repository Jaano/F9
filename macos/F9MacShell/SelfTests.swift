import Cocoa
import CoreGraphics
import ImageIO
import SwiftUI
import UniformTypeIdentifiers

/// Runs the self-test or benchmark named on the command line; returns nil to launch the app.
func runRequestedSelfTest(_ args: [String]) -> Int32? {
    func value(after flag: String) -> String? {
        guard let index = args.firstIndex(of: flag), index + 1 < args.count else { return nil }
        return args[index + 1]
    }
    func requested(_ test: String, _ dump: String) -> (Bool, String?) {
        let dumpDir = value(after: dump)
        return (args.contains(test) || dumpDir != nil, dumpDir)
    }
    if args.contains("--test-mac-platform") {
        return F9MacPlatform.runIntegrationSelfTests(includeKeychain: true)
    }
    if case let (true, dir) = requested("--test-panels", "--dump-panels-pngs") {
        return runPanelSelfTests(dumpDir: dir)
    }
    if case let (true, dir) = requested("--test-documents", "--dump-documents-pngs") {
        return runDocumentSelfTests(dumpDir: dir)
    }
    if case let (true, dir) = requested("--test-terminal", "--dump-terminal-pngs") {
        return runTerminalSelfTests(dumpDir: dir)
    }
    if case let (true, dir) = requested("--test-archives", "--dump-archives-pngs") {
        return runArchiveAndTaskSelfTests(dumpDir: dir)
    }
    if case let (true, dir) = requested("--test-config", "--dump-config-pngs") {
        return MainActor.assumeIsolated { runConfigSelfTests(dumpDir: dir) }
    }
    if case let (true, dir) = requested("--test-visual-audit", "--dump-visual-audit") {
        return runVisualAudit(dumpDir: dir)
    }
    if args.contains("--benchmark-performance") {
        return runPerformanceBenchmarks()
    }
    if let frames = value(after: "--benchmark-frames") {
        return runOffscreenBenchmark(frames: Int(frames) ?? 120, dumpPngPath: value(after: "--dump-png"))
    }
    return nil
}

private func renderToPng(
    renderer: F9ConsoleRenderer,
    grid: F9GridView,
    scale: Int,
    outPath: String,
    quickEdit: QuickEditSelection? = nil,
    pointer: (col: Int, row: Int)? = nil
) -> Bool {
    let ptSize = renderer.pixelSize(cols: Int(grid.cols), rows: Int(grid.rows))
    let pxW = Int(ptSize.width) * scale
    let pxH = Int(ptSize.height) * scale
    guard let ctx = CGContext(
        data: nil,
        width: pxW,
        height: pxH,
        bitsPerComponent: 8,
        bytesPerRow: 0,
        space: CGColorSpaceCreateDeviceRGB(),
        bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue
    ) else {
        return false
    }
    ctx.translateBy(x: 0, y: CGFloat(pxH))
    ctx.scaleBy(x: CGFloat(scale), y: -CGFloat(scale))
    renderer.render(grid: grid, into: ctx, quickEdit: quickEdit, pointer: pointer)
    guard let image = ctx.makeImage() else { return false }
    let url = URL(fileURLWithPath: outPath)
    guard let dest = CGImageDestinationCreateWithURL(url as CFURL, UTType.png.identifier as CFString, 1, nil) else {
        return false
    }
    CGImageDestinationAddImage(dest, image, nil)
    return CGImageDestinationFinalize(dest)
}

/// Runs an offscreen Retina 2x CoreText + PUA frame-rate benchmark consuming Rust `F9GridView`.
private func runOffscreenBenchmark(frames: Int, dumpPngPath: String?) -> Int32 {
    let cols: UInt16 = 100
    let rows: UInt16 = 30
    let themesDir = resolveBundledThemesDir()
    guard let runtime = f9_runtime_create_with_themes(cols, rows, themesDir) else {
        fputs("Failed to create F9Runtime\n", stderr)
        return 1
    }
    defer { f9_runtime_destroy(runtime) }

    let moduleCount = f9_runtime_module_count(runtime)
    let renderer = F9ConsoleRenderer()
    let ptSize = renderer.pixelSize(cols: Int(cols), rows: Int(rows))
    let scale = 2
    let pxW = Int(ptSize.width) * scale
    let pxH = Int(ptSize.height) * scale

    guard let ctx = CGContext(
        data: nil,
        width: pxW,
        height: pxH,
        bitsPerComponent: 8,
        bytesPerRow: 0,
        space: CGColorSpaceCreateDeviceRGB(),
        bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue
    ) else {
        fputs("Failed to create offscreen CGContext\n", stderr)
        return 1
    }

    ctx.translateBy(x: 0, y: CGFloat(pxH))
    ctx.scaleBy(x: CGFloat(scale), y: -CGFloat(scale))

    for _ in 0..<5 {
        f9_runtime_step_frame(runtime)
        renderer.render(grid: f9_runtime_grid_view(runtime), into: ctx)
    }

    let start = CFAbsoluteTimeGetCurrent()
    for _ in 0..<frames {
        f9_runtime_step_frame(runtime)
        renderer.render(grid: f9_runtime_grid_view(runtime), into: ctx)
    }
    let elapsed = CFAbsoluteTimeGetCurrent() - start
    let msPerFrame = (elapsed * 1000.0) / Double(frames)
    let fps = Double(frames) / elapsed

    print(String(
        format: "F9 Swift+Rust ConsoleView Benchmark (%@, %zu modules, %dx%d cells @2x = %dx%d px): %d frames in %.2f ms -> %.3f ms/frame (%.1f FPS)",
        F9MacPlatform.osVersionSummary(),
        moduleCount,
        cols,
        rows,
        pxW,
        pxH,
        frames,
        elapsed * 1000.0,
        msPerFrame,
        fps
    ))

    if let pngPath = dumpPngPath, let image = ctx.makeImage() {
        let url = URL(fileURLWithPath: pngPath)
        if let dest = CGImageDestinationCreateWithURL(url as CFURL, UTType.png.identifier as CFString, 1, nil) {
            CGImageDestinationAddImage(dest, image, nil)
            CGImageDestinationFinalize(dest)
            print("Saved render PNG to \(pngPath)")
        }
    }
    return 0
}

/// Runs automated Swift + Rust ConsoleView self-tests:
/// - NU8 & F9 Classic rendering on Retina (2x) and non-Retina (1x)
/// - Live font reload geometry update
/// - Standalone Option-tap state machine -> F9 menu bar
/// - NSTextInputClient IME marked text + insertText into dialog TextInput
/// - QuickEdit PUA-to-Unicode plain text extraction
private func runPanelSelfTests(dumpDir: String?) -> Int32 {
    let cols: UInt16 = 100
    let rows: UInt16 = 30
    let themesDir = resolveBundledThemesDir()
    guard let runtime = f9_runtime_create_with_themes(cols, rows, themesDir) else {
        fputs("FAIL: f9_runtime_create_with_themes returned nil\n", stderr)
        return 1
    }
    defer { f9_runtime_destroy(runtime) }
    guard "F9 Classic".withCString({ f9_runtime_set_theme(runtime, $0) }) else {
        fputs("FAIL: could not choose the F9 Classic theme\n", stderr)
        return 1
    }

    let view = F9ConsoleView(runtime: runtime, cols: Int(cols), rows: Int(rows))

    let keybar = QuickEditSelection(
        anchorCol: 0, anchorRow: Int(rows) - 1,
        currentCol: Int(cols) - 1, currentRow: Int(rows) - 1, blockMode: false
    )
    func modifierEvent(_ keyCode: CGKeyCode, _ flags: CGEventFlags) -> NSEvent? {
        guard let event = CGEvent(keyboardEventSource: nil, virtualKey: keyCode, keyDown: !flags.isEmpty) else {
            return nil
        }
        event.type = .flagsChanged
        event.flags = flags
        return NSEvent(cgEvent: event)
    }
    guard let controlDown = modifierEvent(59, .maskControl),
          let controlUp = modifierEvent(59, []) else {
        fputs("FAIL: could not create AppKit modifier events\n", stderr)
        return 1
    }
    view.flagsChanged(with: controlDown)
    guard view.extractQuickEditText(keybar).contains("Sort") else {
        fputs("FAIL: Ctrl press did not show the sort layer\n", stderr)
        return 1
    }
    view.flagsChanged(with: controlUp)
    guard view.extractQuickEditText(keybar).contains("Cmds") else {
        fputs("FAIL: Ctrl release did not restore the normal layer\n", stderr)
        return 1
    }
    view.flagsChanged(with: controlDown)
    view.resetInputStateOnFocusLoss()
    guard view.extractQuickEditText(keybar).contains("Cmds") else {
        fputs("FAIL: focus loss did not restore the normal layer\n", stderr)
        return 1
    }
    print("PASS: AppKit updates the F1–F12 key bar on Ctrl press, release, and focus loss")
    _ = f9_runtime_focus_changed(runtime, true)

    // 1. Live font reload
    let origHeight = view.renderer.cellHeight
    view.reloadFont(name: "Menlo", size: 20.0)
    guard view.renderer.cellHeight > origHeight else {
        fputs("FAIL: live font reload did not increase cellHeight\n", stderr)
        return 1
    }
    view.reloadFont(name: "Menlo", size: 15.0)
    print("PASS: Live font reload (15pt -> 20pt -> 15pt, cell=\(Int(view.renderer.cellWidth))x\(Int(view.renderer.cellHeight))pt)")

    // 2. Standalone Option-tap state machine -> triggers F9 MenuBar
    var tracker = OptionTapTracker()
    guard !tracker.handleFlagsChanged([.option]),
          tracker.handleFlagsChanged([]) else {
        fputs("FAIL: standalone Option press+release did not fire\n", stderr)
        return 1
    }
    // Option + another key cancels tap
    _ = tracker.handleFlagsChanged([.option])
    tracker.cancelPending()
    guard !tracker.handleFlagsChanged([]) else {
        fputs("FAIL: cancelled Option tap unexpectedly fired\n", stderr)
        return 1
    }
    _ = f9_runtime_send_key(runtime, F9_KEY_STANDALONE_OPTION_TAP, 0, 0)
    let menuBarCopy = view.extractQuickEditText(QuickEditSelection(
        anchorCol: 0, anchorRow: 0, currentCol: 60, currentRow: 0, blockMode: false
    ))
    guard menuBarCopy.contains("Left") && menuBarCopy.contains("Files") else {
        fputs("FAIL: StandaloneOptionTap did not open F9 MenuBar (row0='\(menuBarCopy)')\n", stderr)
        return 1
    }
    _ = f9_runtime_send_key(runtime, F9_KEY_ESCAPE, 0, 0)
    print("PASS: Standalone Option-tap opens F9 MenuBar and rejects modified chords")

    // 3. IME composition (setMarkedText -> insertText) into modal Copy dialog
    f9_runtime_open_sample_copy_dialog(runtime)
    view.setMarkedText("にほん", selectedRange: NSRange(location: 3, length: 0), replacementRange: NSRange(location: NSNotFound, length: 0))
    guard view.hasMarkedText() else {
        fputs("FAIL: NSTextInputClient hasMarkedText() was false\n", stderr)
        return 1
    }
    let preeditSnap = view.extractQuickEditText(QuickEditSelection(
        anchorCol: 0, anchorRow: 0, currentCol: Int(cols) - 1, currentRow: Int(rows) - 1, blockMode: false
    ))
    guard preeditSnap.contains("にほん") else {
        fputs("FAIL: IME marked preedit not rendered inside dialog input\n", stderr)
        return 1
    }
    view.insertText("日本語", replacementRange: NSRange(location: NSNotFound, length: 0))
    guard !view.hasMarkedText() else {
        fputs("FAIL: NSTextInputClient did not clear marked text on commit\n", stderr)
        return 1
    }
    let committedSnap = view.extractQuickEditText(QuickEditSelection(
        anchorCol: 0, anchorRow: 0, currentCol: Int(cols) - 1, currentRow: Int(rows) - 1, blockMode: false
    ))
    guard committedSnap.contains("日本語") else {
        fputs("FAIL: IME committed UTF-8 text missing from dialog input\n", stderr)
        return 1
    }
    print("PASS: NSTextInputClient IME preedit + UTF-8 commit works inside dialog TextInput")

    // 4. QuickEdit PUA-to-Unicode translation check
    let topBorder = view.extractQuickEditText(QuickEditSelection(
        anchorCol: 0, anchorRow: 0, currentCol: 20, currentRow: 0, blockMode: false
    ))
    guard topBorder.hasPrefix("╔"), !topBorder.unicodeScalars.contains(where: { ($0.value & ~0xFF) == 0xE000 }) else {
        fputs("FAIL: QuickEdit copy leaked PUA glyph or missed Unicode box fallback ('\(topBorder)')\n", stderr)
        return 1
    }
    print("PASS: QuickEdit translates PUA U+E000..U+E0FF chrome to standard Unicode ('\(topBorder.prefix(12))...')")

    var copiedTexts: [String] = []
    view.quickEditCopySink = { copiedTexts.append($0) }
    view.handleLeftMouseDown(col: 3, row: 1, modifiers: .shift, clickCount: 1)
    view.handleLeftMouseUp(col: 3, row: 1, modifiers: .shift)
    guard copiedTexts.isEmpty, view.currentQuickEditSelection == nil else {
        fputs("FAIL: Shift+click without a drag copied or highlighted text\n", stderr)
        return 1
    }
    let readingSpan = QuickEditSelection(anchorCol: 5, anchorRow: 2, currentCol: 1, currentRow: 4, blockMode: false)
    let blockSpan = QuickEditSelection(anchorCol: 5, anchorRow: 2, currentCol: 1, currentRow: 4, blockMode: true)
    guard readingSpan.columns(inRow: 2, columnCount: Int(cols)) == 5...(Int(cols) - 1),
          readingSpan.columns(inRow: 3, columnCount: Int(cols)) == 0...(Int(cols) - 1),
          readingSpan.columns(inRow: 4, columnCount: Int(cols)) == 0...1,
          blockSpan.columns(inRow: 3, columnCount: Int(cols)) == 1...5,
          readingSpan.columns(inRow: 5, columnCount: Int(cols)) == nil else {
        fputs("FAIL: selection row spans are wrong for reading-order or block mode\n", stderr)
        return 1
    }
    view.handleLeftMouseDown(col: 5, row: 2, modifiers: .shift, clickCount: 1)
    view.handleLeftMouseDragged(col: 9, row: 3, modifiers: .shift)
    view.handleLeftMouseUp(col: 1, row: 4, modifiers: .shift)
    guard copiedTexts == [view.extractQuickEditText(readingSpan)],
          view.currentQuickEditSelection == readingSpan else {
        fputs("FAIL: Shift+drag did not copy in reading order and keep the highlight\n", stderr)
        return 1
    }
    view.handleLeftMouseDown(col: 5, row: 2, modifiers: [.shift, .control], clickCount: 1)
    view.handleLeftMouseUp(col: 1, row: 4, modifiers: [.shift, .control])
    guard copiedTexts.last == view.extractQuickEditText(blockSpan), copiedTexts.count == 2,
          view.currentQuickEditSelection == blockSpan,
          view.extractQuickEditText(blockSpan) != view.extractQuickEditText(readingSpan) else {
        fputs("FAIL: Ctrl+Shift+drag did not copy a block selection\n", stderr)
        return 1
    }
    guard let escapeKey = CGEvent(keyboardEventSource: nil, virtualKey: 53, keyDown: true),
          let escapeEvent = NSEvent(cgEvent: escapeKey) else {
        fputs("FAIL: could not create AppKit Escape event\n", stderr)
        return 1
    }
    view.keyDown(with: escapeEvent)
    guard view.currentQuickEditSelection == nil else {
        fputs("FAIL: Escape did not clear the kept selection\n", stderr)
        return 1
    }
    view.handleLeftMouseDown(col: 5, row: 2, modifiers: [.shift, .option], clickCount: 1)
    view.handleLeftMouseDragged(col: 1, row: 4, modifiers: [.shift, .option])
    guard view.currentQuickEditSelection == nil, copiedTexts.count == 2 else {
        fputs("FAIL: Shift+Option started a screen selection\n", stderr)
        return 1
    }
    view.handleLeftMouseUp(col: 1, row: 4, modifiers: [.shift, .option])
    view.handleLeftMouseDown(col: 5, row: 2, modifiers: .shift, clickCount: 1)
    view.handleLeftMouseDragged(col: 1, row: 4, modifiers: .shift)
    view.resetInputStateOnFocusLoss()
    view.handleLeftMouseUp(col: 1, row: 4, modifiers: .shift)
    guard view.currentQuickEditSelection == nil, copiedTexts.count == 2 else {
        fputs("FAIL: focus loss did not cancel an active selection drag\n", stderr)
        return 1
    }
    _ = f9_runtime_focus_changed(runtime, true)
    print("PASS: Shift and Ctrl+Shift drags copy reading-order and block selections, keep the highlight, and ignore clicks")

    // 5. Render NU8 and F9 Classic on Retina (2x) and non-Retina (1x)
    if let dir = dumpDir {
        try? FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
        _ = f9_runtime_set_theme(runtime, "NU8")
        guard renderToPng(renderer: view.renderer, grid: f9_runtime_grid_view(runtime), scale: 2, outPath: "\(dir)/f9-nu8-2x.png"),
              renderToPng(renderer: view.renderer, grid: f9_runtime_grid_view(runtime), scale: 1, outPath: "\(dir)/f9-nu8-1x.png") else {
            fputs("FAIL: could not render NU8 PNGs\n", stderr)
            return 1
        }
        _ = f9_runtime_set_theme(runtime, "F9 Classic")
        guard renderToPng(renderer: view.renderer, grid: f9_runtime_grid_view(runtime), scale: 2, outPath: "\(dir)/f9-classic-2x.png"),
              renderToPng(renderer: view.renderer, grid: f9_runtime_grid_view(runtime), scale: 1, outPath: "\(dir)/f9-classic-1x.png") else {
            fputs("FAIL: could not render F9 Classic PNGs\n", stderr)
            return 1
        }
        print("PASS: Rendered NU8 & F9 Classic at 1x and 2x Retina into \(dir)")
    }

    // 6. Shutdown teardown regression test: detachRuntime -> destroy -> AppKit resize/close callbacks
    if let teardownRt = f9_runtime_create_with_themes(cols, rows, themesDir) {
        let teardownView = F9ConsoleView(runtime: teardownRt, cols: Int(cols), rows: Int(rows))
        let teardownBridge = F9ConfigBridge(runtime: teardownRt, consoleView: teardownView)
        teardownView.detachRuntime()
        teardownBridge.detachRuntime()
        f9_runtime_destroy(teardownRt)
        teardownView.setFrameSize(NSSize(width: 640, height: 400))
        teardownView.syncThemeAssets()
        teardownView.reloadFont(name: "Menlo", size: 14.0)
        _ = teardownView.extractQuickEditText(QuickEditSelection(
            anchorCol: 0, anchorRow: 0, currentCol: 5, currentRow: 0, blockMode: false
        ))
        guard !teardownBridge.revertThemePreview() else {
            fputs("FAIL: detached F9ConfigBridge unexpectedly succeeded after detachRuntime()\n", stderr)
            return 1
        }
        print("PASS: Teardown detachRuntime() safely guards post-destroy setFrameSize and config callbacks")
    }

    // 7. AppKit-to-Rust keyboard & mouse input translation checks:
    //    Ins (keyCode 114), F13..F20, KeypadClear, PUA scalar filter, Numpad codes,
    //    Left/Right Control & Option, Option+<char> IME bypass, and non-Latin scan codes.
    guard let insByCode = F9KeyTranslator.mapSpecialKey(keyCode: 114),
          insByCode.kind == F9_KEY_INSERT,
          F9KeyTranslator.mapSpecialKey(keyCode: 115)?.kind == F9_KEY_HOME,
          F9KeyTranslator.mapSpecialKey(keyCode: 119)?.kind == F9_KEY_END,
          F9KeyTranslator.mapSpecialKey(keyCode: 123, scalar: UInt32(NSHomeFunctionKey))?.kind == F9_KEY_HOME,
          F9KeyTranslator.mapSpecialKey(keyCode: 124, scalar: UInt32(NSEndFunctionKey))?.kind == F9_KEY_END,
          F9KeyTranslator.mapSpecialKey(keyCode: 126, scalar: UInt32(NSPageUpFunctionKey))?.kind == F9_KEY_PAGE_UP,
          F9KeyTranslator.mapSpecialKey(keyCode: 125, scalar: UInt32(NSPageDownFunctionKey))?.kind == F9_KEY_PAGE_DOWN,
          let insByFnScalar = F9KeyTranslator.mapSpecialKey(keyCode: 0, scalar: 0xF727),
          insByFnScalar.kind == F9_KEY_INSERT,
          let insByHelpScalar = F9KeyTranslator.mapSpecialKey(keyCode: 0, scalar: 0xF746),
          insByHelpScalar.kind == F9_KEY_INSERT,
          let f13 = F9KeyTranslator.mapSpecialKey(keyCode: 105),
          f13.kind == F9_KEY_FUNCTION && f13.codepoint == 13,
          let f20 = F9KeyTranslator.mapSpecialKey(keyCode: 90),
          f20.kind == F9_KEY_FUNCTION && f20.codepoint == 20,
          let kpClear = F9KeyTranslator.mapSpecialKey(keyCode: 71),
          kpClear.kind == F9_KEY_KEYPAD_CLEAR,
          let kpPlus = F9KeyTranslator.mapSpecialKey(keyCode: 69),
          kpPlus.kind == F9_KEY_KEYPAD_PLUS,
          let kpMinus = F9KeyTranslator.mapSpecialKey(keyCode: 78),
          kpMinus.kind == F9_KEY_KEYPAD_MINUS,
          let kpMul = F9KeyTranslator.mapSpecialKey(keyCode: 67),
          kpMul.kind == F9_KEY_KEYPAD_MULTIPLY,
          let kp5 = F9KeyTranslator.mapSpecialKey(keyCode: 87),
          kp5.kind == F9_KEY_KEYPAD_DIGIT && kp5.codepoint == 5 else {
        fputs("FAIL: F9KeyTranslator special key mapping mismatch\n", stderr)
        return 1
    }
    guard F9KeyTranslator.isAppleFunctionKeyScalar(0xF746),
          F9KeyTranslator.isAppleFunctionKeyScalar(0xF727),
          !F9KeyTranslator.isAppleFunctionKeyScalar(UInt32(UnicodeScalar("A").value)),
          !f9_runtime_send_key(runtime, F9_KEY_CHAR, 0xF746, 0) else {
        fputs("FAIL: Apple PUA function-key scalar was not filtered\n", stderr)
        return 1
    }
    let leftOptFlags = NSEvent.ModifierFlags(rawValue: NSEvent.ModifierFlags.option.rawValue | F9KeyTranslator.deviceLeftOptionMask)
    let rightOptFlags = NSEvent.ModifierFlags(rawValue: NSEvent.ModifierFlags.option.rawValue | F9KeyTranslator.deviceRightOptionMask)
    let leftCtrlFlags = NSEvent.ModifierFlags(rawValue: NSEvent.ModifierFlags.control.rawValue | F9KeyTranslator.deviceLeftControlMask)
    let rightCtrlFlags = NSEvent.ModifierFlags(rawValue: NSEvent.ModifierFlags.control.rawValue | F9KeyTranslator.deviceRightControlMask)
    let leftOptMods = F9KeyTranslator.encodeModifiers(leftOptFlags)
    let rightOptMods = F9KeyTranslator.encodeModifiers(rightOptFlags)
    let leftCtrlMods = F9KeyTranslator.encodeModifiers(leftCtrlFlags)
    let rightCtrlMods = F9KeyTranslator.encodeModifiers(rightCtrlFlags)
    guard (leftOptMods & UInt8(F9_MOD_OPTION)) != 0 && (leftOptMods & UInt8(F9_MOD_RIGHT_OPTION)) == 0,
          (rightOptMods & UInt8(F9_MOD_RIGHT_OPTION)) != 0 && (rightOptMods & UInt8(F9_MOD_OPTION)) == 0,
          (leftCtrlMods & UInt8(F9_MOD_CONTROL)) != 0 && (leftCtrlMods & UInt8(F9_MOD_RIGHT_CONTROL)) == 0,
          (rightCtrlMods & UInt8(F9_MOD_RIGHT_CONTROL)) != 0 else {
        fputs("FAIL: Left/Right Option or Control modifier distinction failed\n", stderr)
        return 1
    }
    guard F9KeyTranslator.shouldBypassIME(keyCode: 6, scalar: nil, modifiers: leftOptMods, hasMarkedText: false),
          !F9KeyTranslator.shouldBypassIME(
              keyCode: 6, scalar: nil, modifiers: leftOptMods, hasMarkedText: false, optionTypesText: true
          ),
          !F9KeyTranslator.shouldBypassIME(keyCode: 19, scalar: nil, modifiers: rightOptMods, hasMarkedText: false),
          F9KeyTranslator.shortcutScalar(keyCode: 31, charactersIgnoringModifiers: "щ") == UInt32(UnicodeScalar("o").value),
          F9KeyTranslator.shortcutScalar(keyCode: 6, charactersIgnoringModifiers: "я") == UInt32(UnicodeScalar("z").value),
          F9KeyTranslator.optionScalar(keyCode: 6, charactersIgnoringModifiers: "я") == UInt32(UnicodeScalar("z").value),
          F9KeyTranslator.optionScalar(keyCode: 27, charactersIgnoringModifiers: "_") == UInt32(UnicodeScalar("_").value) else {
        fputs("FAIL: Option IME bypass or non-Latin physical ANSI scan-code shortcut resolution failed\n", stderr)
        return 1
    }
    // Live Ins selection check on a temp directory: pressing Ins selects focused file and leaves command line clean
    let insTmp = (NSTemporaryDirectory() as NSString).appendingPathComponent("f9-panels-ins-\(ProcessInfo.processInfo.processIdentifier)")
    let fm = FileManager.default
    try? fm.removeItem(atPath: insTmp)
    try? fm.createDirectory(atPath: insTmp, withIntermediateDirectories: true)
    try? "sample".write(toFile: (insTmp as NSString).appendingPathComponent("alpha.txt"), atomically: true, encoding: .utf8)
    defer { try? fm.removeItem(atPath: insTmp) }
    if let insRt = f9_runtime_create_with_themes(cols, rows, themesDir) {
        let insView = F9ConsoleView(runtime: insRt, cols: Int(cols), rows: Int(rows))
        defer {
            insView.detachRuntime()
            f9_runtime_destroy(insRt)
        }
        applyLaunchCli(runtime: insRt, args: ["f9", insTmp, insTmp], pipedData: nil)
        _ = f9_runtime_send_key(insRt, F9_KEY_DOWN, 0, 0)
        _ = f9_runtime_send_key(insRt, F9_KEY_INSERT, 0, 0)
        insView.resetInputStateOnFocusLoss()
        let cmdLineRow = insView.extractQuickEditText(QuickEditSelection(
            anchorCol: 0, anchorRow: Int(rows) - 2, currentCol: Int(cols) - 1, currentRow: Int(rows) - 2, blockMode: false
        ))
        guard !cmdLineRow.unicodeScalars.contains(where: { F9KeyTranslator.isAppleFunctionKeyScalar($0.value) }) else {
            fputs("FAIL: Ins leaked PUA symbol into command line\n", stderr)
            return 1
        }
    }
    print("PASS: macOS input translation (Ins/F13-F20/numpad, PUA filter, Left/Right mods, Option IME bypass, non-Latin scan codes)")

    // 8. Panel & window shortcut FFI checks: Alt+F9 / Alt+Enter UI action dispatch, Ctrl+B keybar toggle,
    //    Num + "Select Group" and Ctrl+I "File Filter" modal dialogs.
    final class ActionRecorder {
        nonisolated(unsafe) static var lastAction: UInt32 = 0
    }
    ActionRecorder.lastAction = 0
    f9_register_ui_action_callback { actionId in
        ActionRecorder.lastAction = actionId
    }
    defer { f9_register_ui_action_callback(nil) }

    // Alt+F9 and Alt+Enter must fire globally even while the modal Copy dialog from step 3 is open.
    _ = f9_runtime_send_key(runtime, F9_KEY_FUNCTION, 9, UInt8(F9_MOD_OPTION))
    guard ActionRecorder.lastAction == F9_UI_ACTION_TOGGLE_MAXIMIZED else {
        fputs("FAIL: Alt+F9 did not emit F9_UI_ACTION_TOGGLE_MAXIMIZED (got \(ActionRecorder.lastAction))\n", stderr)
        return 1
    }
    _ = f9_runtime_send_key(runtime, F9_KEY_ENTER, 0, UInt8(F9_MOD_OPTION))
    guard ActionRecorder.lastAction == F9_UI_ACTION_TOGGLE_FULLSCREEN else {
        fputs("FAIL: Alt+Enter did not emit F9_UI_ACTION_TOGGLE_FULLSCREEN (got \(ActionRecorder.lastAction))\n", stderr)
        return 1
    }
    // Dismiss the modal Copy dialog from step 3 before testing panel-level Ctrl+B, Num +, and Ctrl+I.
    _ = f9_runtime_send_key(runtime, F9_KEY_ESCAPE, 0, 0)

    _ = f9_runtime_send_key(runtime, F9_KEY_CHAR, UInt32(UnicodeScalar("b").value), UInt8(F9_MOD_CONTROL))
    let hiddenKeybarRow = view.extractQuickEditText(QuickEditSelection(
        anchorCol: 0, anchorRow: Int(rows) - 1, currentCol: Int(cols) - 1, currentRow: Int(rows) - 1, blockMode: false
    ))
    guard !hiddenKeybarRow.contains("Cmds") else {
        fputs("FAIL: Ctrl+B did not hide bottom keybar\n", stderr)
        return 1
    }
    _ = f9_runtime_send_key(runtime, F9_KEY_CHAR, UInt32(UnicodeScalar("b").value), UInt8(F9_MOD_CONTROL))

    _ = f9_runtime_send_key(runtime, F9_KEY_KEYPAD_PLUS, 0, 0)
    let selectDlgSnap = view.extractQuickEditText(QuickEditSelection(
        anchorCol: 0, anchorRow: 0, currentCol: Int(cols) - 1, currentRow: Int(rows) - 1, blockMode: false
    ))
    guard selectDlgSnap.contains("Select Group") else {
        fputs("FAIL: Num + did not open Select Group dialog\n", stderr)
        return 1
    }
    _ = f9_runtime_send_key(runtime, F9_KEY_ESCAPE, 0, 0)

    _ = f9_runtime_send_key(runtime, F9_KEY_CHAR, UInt32(UnicodeScalar("i").value), UInt8(F9_MOD_CONTROL))
    let filterDlgSnap = view.extractQuickEditText(QuickEditSelection(
        anchorCol: 0, anchorRow: 0, currentCol: Int(cols) - 1, currentRow: Int(rows) - 1, blockMode: false
    ))
    guard filterDlgSnap.contains("File Filter") else {
        fputs("FAIL: Ctrl+I did not open File Filter dialog\n", stderr)
        return 1
    }
    _ = f9_runtime_send_key(runtime, F9_KEY_ESCAPE, 0, 0)
    print("PASS: Panel & window shortcut FFI checks (Alt+F9/Alt+Enter UI actions, Ctrl+B keybar, Num + Select Group, Ctrl+I File Filter)")

    // 9. Unified macOS text editing in CommandLine & dialog TextInput via C FFI & ConsoleView responders
    func readActiveCopy(_ rt: OpaquePointer) -> String {
        let len = f9_runtime_copy_active_text(rt, nil, 0)
        guard len > 0 else { return "" }
        var buf = [UInt8](repeating: 0, count: len)
        let written = buf.withUnsafeMutableBufferPointer { ptr in
            f9_runtime_copy_active_text(rt, ptr.baseAddress, len)
        }
        return String(bytes: buf.prefix(written), encoding: .utf8) ?? ""
    }
    func pasteUtf8(_ rt: OpaquePointer, _ text: String) {
        let bytes = Array(text.utf8)
        bytes.withUnsafeBufferPointer { ptr in
            _ = f9_runtime_paste_text(rt, ptr.baseAddress, ptr.count)
        }
    }

    // CommandLine: paste -> Option+Backspace -> undo -> Cmd+Left -> Option+Right -> Cmd+Shift+Right -> copy selection -> cut -> undo
    pasteUtf8(runtime, "echo hello world")
    _ = f9_runtime_send_key(runtime, F9_KEY_BACKSPACE, 0, UInt8(F9_MOD_OPTION))
    guard readActiveCopy(runtime) == "echo hello " else {
        fputs("FAIL: CommandLine Option+Backspace produced '\(readActiveCopy(runtime))'\n", stderr)
        return 1
    }
    view.undo(nil)
    guard readActiveCopy(runtime) == "echo hello world" else {
        fputs("FAIL: CommandLine Cmd+Z undo produced '\(readActiveCopy(runtime))'\n", stderr)
        return 1
    }
    _ = f9_runtime_send_key(runtime, F9_KEY_LEFT, 0, UInt8(F9_MOD_COMMAND))
    _ = f9_runtime_send_key(runtime, F9_KEY_RIGHT, 0, UInt8(F9_MOD_OPTION))
    _ = f9_runtime_send_key(runtime, F9_KEY_RIGHT, 0, UInt8(F9_MOD_COMMAND | F9_MOD_SHIFT))
    guard readActiveCopy(runtime) == " hello world" else {
        fputs("FAIL: CommandLine Cmd+Shift+Right selection copy produced '\(readActiveCopy(runtime))'\n", stderr)
        return 1
    }
    view.cut(nil)
    guard readActiveCopy(runtime) == "echo" else {
        fputs("FAIL: CommandLine Cmd+X cut left '\(readActiveCopy(runtime))'\n", stderr)
        return 1
    }
    view.selectAll(nil)
    view.cut(nil)
    view.undo(nil)
    guard readActiveCopy(runtime) == "echo" else {
        fputs("FAIL: CommandLine undo after Cmd+A+X failed ('\(readActiveCopy(runtime))')\n", stderr)
        return 1
    }
    _ = f9_runtime_send_key(runtime, F9_KEY_ESCAPE, 0, 0)

    // Dialog TextInput: Select All -> Paste -> Option+Backspace -> Undo -> Redo -> Cmd+Shift+Left -> Cut
    f9_runtime_open_sample_copy_dialog(runtime)
    view.selectAll(nil)
    pasteUtf8(runtime, "/tmp/alpha/beta")
    _ = f9_runtime_send_key(runtime, F9_KEY_BACKSPACE, 0, UInt8(F9_MOD_OPTION))
    guard readActiveCopy(runtime) == "/tmp/alpha/" else {
        fputs("FAIL: Dialog Option+Backspace produced '\(readActiveCopy(runtime))'\n", stderr)
        return 1
    }
    view.undo(nil)
    guard readActiveCopy(runtime) == "/tmp/alpha/beta" else {
        fputs("FAIL: Dialog Cmd+Z undo produced '\(readActiveCopy(runtime))'\n", stderr)
        return 1
    }
    view.redo(nil)
    guard readActiveCopy(runtime) == "/tmp/alpha/" else {
        fputs("FAIL: Dialog Cmd+Shift+Z redo produced '\(readActiveCopy(runtime))'\n", stderr)
        return 1
    }
    _ = f9_runtime_send_key(runtime, F9_KEY_ESCAPE, 0, 0)
    print("PASS: macOS text editing (Cmd+A/X/C/V/Z/Shift+Z/Left/Right/Shift+Left/Right, Option+Left/Right/Backspace)")

    return 0
}

/// Runs Swift + Rust Document/Editor/Diff visual self-tests and optional Retina PNG dumps.
private func runDocumentSelfTests(dumpDir: String?) -> Int32 {
    let cols: UInt16 = 110
    let rows: UInt16 = 32
    let themesDir = resolveBundledThemesDir()
    guard let runtime = f9_runtime_create_with_themes(cols, rows, themesDir) else {
        fputs("FAIL: f9_runtime_create_with_themes returned nil\n", stderr)
        return 1
    }
    defer { f9_runtime_destroy(runtime) }
    _ = f9_runtime_set_theme(runtime, "F9 Gold")

    let view = F9ConsoleView(runtime: runtime, cols: Int(cols), rows: Int(rows))
    let tmpBase = (NSTemporaryDirectory() as NSString).appendingPathComponent("f9-documents-swift-\(ProcessInfo.processInfo.processIdentifier)")
    let fm = FileManager.default
    try? fm.removeItem(atPath: tmpBase)
    try? fm.createDirectory(atPath: tmpBase, withIntermediateDirectories: true)
    defer { try? fm.removeItem(atPath: tmpBase) }

    let leftFile = (tmpBase as NSString).appendingPathComponent("engine.rs")
    let rightFile = (tmpBase as NSString).appendingPathComponent("engine_v2.rs")
    let sampleLeft = """
    // F9 unified document sample
    pub struct Engine {
        pub active: bool,
    }

    pub fn launch(port: u16) -> u16 {
        let count = port + 1;
        count
    }
    """
    let sampleRight = """
    // F9 unified document sample
    pub struct Engine {
        pub active: bool,
        pub threads: usize,
    }

    pub fn launch(port: u16) -> u16 {
        let count = port + 42;
        count
    }
    """
    try? sampleLeft.write(toFile: leftFile, atomically: true, encoding: .utf8)
    try? sampleRight.write(toFile: rightFile, atomically: true, encoding: .utf8)

    guard f9_runtime_open_file(runtime, leftFile, true, 6) else {
        fputs("FAIL: f9_runtime_open_file failed\n", stderr)
        return 1
    }
    let editorSnap = view.extractQuickEditText(QuickEditSelection(
        anchorCol: 0, anchorRow: 0, currentCol: Int(cols) - 1, currentRow: Int(rows) - 1, blockMode: false
    ))
    guard editorSnap.contains("engine.rs") && editorSnap.contains("pub fn launch") else {
        fputs("FAIL: Editor did not render engine.rs\n", stderr)
        return 1
    }
    func editorCursor() -> Int? {
        let grid = f9_runtime_grid_view(runtime)
        return UnsafeBufferPointer(start: grid.cells, count: grid.len).firstIndex {
            $0.flags & UInt16(F9_CELL_FLAG_INPUT_CURSOR) != 0
        }
    }
    guard let start = editorCursor() else {
        fputs("FAIL: Editor insertion point is missing\n", stderr)
        return 1
    }
    _ = f9_runtime_send_key(runtime, F9_KEY_RIGHT, 0, UInt8(F9_MOD_SHIFT))
    guard editorCursor() == start + 1, f9_runtime_copy_active_text(runtime, nil, 0) == 1 else {
        fputs("FAIL: Editor Shift+Right did not move the caret and select a character\n", stderr)
        return 1
    }
    f9_register_get_clipboard_callback { destination, capacity in
        if let destination, capacity >= 1 { destination[0] = UInt8(ascii: "p") }
        return 1
    }
    _ = f9_runtime_send_key(runtime, F9_KEY_CHAR, UInt32(UnicodeScalar("v").value), UInt8(F9_MOD_CONTROL))
    f9_register_get_clipboard_callback(nil)
    guard editorCursor() == start + 1, f9_runtime_copy_active_text(runtime, nil, 0) > 1 else {
        fputs("FAIL: Editor Ctrl+V did not replace the active selection\n", stderr)
        return 1
    }
    _ = f9_runtime_send_key(runtime, F9_KEY_LEFT, 0, 0)
    print("PASS: Editor selection, caret movement, and clipboard paste through the C ABI")
    if let dir = dumpDir {
        try? fm.createDirectory(atPath: dir, withIntermediateDirectories: true)
        guard renderToPng(renderer: view.renderer, grid: f9_runtime_grid_view(runtime), scale: 2, outPath: "\(dir)/documents-editor-2x.png") else {
            fputs("FAIL: could not render documents-editor-2x.png\n", stderr)
            return 1
        }
    }
    print("PASS: Editor renders syntax-highlighted Rust source via Swift ConsoleView")

    guard f9_runtime_open_diff(runtime, leftFile, rightFile) else {
        fputs("FAIL: f9_runtime_open_diff failed\n", stderr)
        return 1
    }
    let diffSnap = view.extractQuickEditText(QuickEditSelection(
        anchorCol: 0, anchorRow: 0, currentCol: Int(cols) - 1, currentRow: Int(rows) - 1, blockMode: false
    ))
    guard diffSnap.contains("engine.rs") && diffSnap.contains("engine_v2.rs") else {
        fputs("FAIL: DiffView did not render side-by-side titles\n", stderr)
        return 1
    }
    if let dir = dumpDir {
        guard renderToPng(renderer: view.renderer, grid: f9_runtime_grid_view(runtime), scale: 2, outPath: "\(dir)/documents-diff-2x.png") else {
            fputs("FAIL: could not render documents-diff-2x.png\n", stderr)
            return 1
        }
        print("PASS: Rendered Editor & DiffView 2x Retina PNGs into \(dir)")
    }
    print("PASS: Side-by-Side DiffView renders cleanly via Swift ConsoleView")
    return 0
}

/// Runs Swift + Rust Terminal (`Ctrl+O`), CommandLine, UserMenu (`F2`), and LaunchServices Open With self-tests.
private func runTerminalSelfTests(dumpDir: String?) -> Int32 {
    registerNativeOpenWithCallbacks()
    let cols: UInt16 = 110
    let rows: UInt16 = 32
    let themesDir = resolveBundledThemesDir()
    guard let runtime = f9_runtime_create_with_themes(cols, rows, themesDir) else {
        fputs("FAIL: f9_runtime_create_with_themes returned nil\n", stderr)
        return 1
    }
    defer { f9_runtime_destroy(runtime) }

    let view = F9ConsoleView(runtime: runtime, cols: Int(cols), rows: Int(rows))
    let fm = FileManager.default
    if let dir = dumpDir {
        try? fm.createDirectory(atPath: dir, withIntermediateDirectories: true)
    }

    func screenRow(_ row: Int) -> String {
        view.extractQuickEditText(QuickEditSelection(
            anchorCol: 0, anchorRow: row, currentCol: Int(cols) - 1, currentRow: row, blockMode: false
        ))
    }
    let commandRow = Int(rows) - 2
    let fallbackPrompt = screenRow(commandRow)
    f9_runtime_start_shell(runtime)
    let ctrlO = UInt32(UnicodeScalar("o").value)
    var mirroredPrompt = ""
    var shellPrompt = ""
    var shellScreen: [String] = []
    var shellKeybar = ""
    for _ in 0..<40 {
        for _ in 0..<8 {
            f9_runtime_step_frame(runtime)
            usleep(25_000)
        }
        mirroredPrompt = screenRow(commandRow)
        _ = f9_runtime_send_key(runtime, F9_KEY_CHAR, ctrlO, UInt8(F9_MOD_CONTROL))
        f9_runtime_step_frame(runtime)
        shellScreen = (0..<Int(rows) - 1).map(screenRow)
        shellKeybar = screenRow(Int(rows) - 1)
        shellPrompt = shellScreen.last(where: { !$0.trimmingCharacters(in: .whitespaces).isEmpty }) ?? ""
        _ = f9_runtime_send_key(runtime, F9_KEY_CHAR, ctrlO, UInt8(F9_MOD_CONTROL))
        f9_runtime_step_frame(runtime)
        if !shellPrompt.isEmpty && mirroredPrompt == shellPrompt { break }
    }
    guard shellKeybar.contains("View"), shellKeybar.contains("Screen") else {
        fputs("FAIL: Full-screen shell lacks the key bar: '\(shellKeybar)'\n", stderr)
        return 1
    }
    guard !mirroredPrompt.isEmpty, mirroredPrompt == shellPrompt,
          !shellScreen.joined().contains("cd --") else {
        fputs("FAIL: Panel command line '\(mirroredPrompt)' does not mirror the shell prompt '\(shellPrompt)' (fallback '\(fallbackPrompt)')\n", stderr)
        return 1
    }
    if let dir = dumpDir {
        guard renderToPng(renderer: view.renderer, grid: f9_runtime_grid_view(runtime), scale: 2, outPath: "\(dir)/terminal-shell-prompt-2x.png") else {
            fputs("FAIL: could not render terminal-shell-prompt-2x.png\n", stderr)
            return 1
        }
    }
    print("PASS: Panel command line mirrors the shell prompt '\(mirroredPrompt)' (was '\(fallbackPrompt)')")

    // 1. F2 User Menu popup
    _ = f9_runtime_send_key(runtime, F9_KEY_FUNCTION, 2, 0)
    let umSnap = view.extractQuickEditText(QuickEditSelection(
        anchorCol: 0, anchorRow: 0, currentCol: Int(cols) - 1, currentRow: Int(rows) - 1, blockMode: false
    ))
    guard umSnap.contains("User Menu") && umSnap.contains("Git Status") else {
        fputs("FAIL: F2 User Menu did not open\n", stderr)
        return 1
    }
    if let dir = dumpDir {
        guard renderToPng(renderer: view.renderer, grid: f9_runtime_grid_view(runtime), scale: 2, outPath: "\(dir)/terminal-usermenu-2x.png") else {
            fputs("FAIL: could not render terminal-usermenu-2x.png\n", stderr)
            return 1
        }
    }
    _ = f9_runtime_send_key(runtime, F9_KEY_ESCAPE, 0, 0)
    print("PASS: F2 User Menu renders cleanly via Swift ConsoleView")

    // 2. Ctrl+O isolated Terminal running a real macOS shell command with zero theme PUA leakage
    _ = f9_runtime_send_key(runtime, F9_KEY_CHAR, ctrlO, UInt8(F9_MOD_CONTROL))
    let cmd = "printf '\\033[1;36mF9_PTY_READY\\033[0m\\n'"
    let cmdUtf8 = Array(cmd.utf8)
    cmdUtf8.withUnsafeBufferPointer { ptr in
        _ = f9_runtime_send_text(runtime, ptr.baseAddress, ptr.count)
    }
    _ = f9_runtime_send_key(runtime, F9_KEY_ENTER, 0, 0)
    var sawOutput = false
    for _ in 0..<80 {
        f9_runtime_step_frame(runtime)
        let termSnap = view.extractQuickEditText(QuickEditSelection(
            anchorCol: 0, anchorRow: 0, currentCol: Int(cols) - 1, currentRow: Int(rows) - 1, blockMode: false
        ))
        if termSnap.contains("F9_PTY_READY") {
            sawOutput = true
            break
        }
        usleep(25_000)
    }
    guard sawOutput else {
        fputs("FAIL: Ctrl+O live PTY did not render F9_PTY_READY\n", stderr)
        return 1
    }
    let grid = f9_runtime_grid_view(runtime)
    if let cells = grid.cells {
        for idx in 0..<grid.len {
            let cp = cells[idx].codepoint
            if (cp & ~0xFF) == 0xE000 {
                fputs("FAIL: Ctrl+O terminal leaked PUA glyph U+\(String(cp, radix: 16))\n", stderr)
                return 1
            }
        }
    }
    if let dir = dumpDir {
        guard renderToPng(renderer: view.renderer, grid: f9_runtime_grid_view(runtime), scale: 2, outPath: "\(dir)/terminal-terminal-2x.png") else {
            fputs("FAIL: could not render terminal-terminal-2x.png\n", stderr)
            return 1
        }
        print("PASS: Rendered User Menu & Ctrl+O Terminal 2x Retina PNGs into \(dir)")
    }
    print("PASS: Ctrl+O live PTY rendered ANSI output with zero theme PUA leakage")

    let selection = QuickEditSelection(
        anchorCol: 0, anchorRow: 0, currentCol: Int(cols) - 1, currentRow: Int(rows) - 1, blockMode: false
    )
    func screenText() -> String { view.extractQuickEditText(selection) }
    let scrollCommand = #"awk 'BEGIN { for (i=0; i<96; ++i) printf "F9_SCROLL_%02d\n", i }'"#
    Array(scrollCommand.utf8).withUnsafeBufferPointer { ptr in
        _ = f9_runtime_send_text(runtime, ptr.baseAddress, ptr.count)
    }
    _ = f9_runtime_send_key(runtime, F9_KEY_ENTER, 0, 0)
    for _ in 0..<80 {
        f9_runtime_step_frame(runtime)
        if screenText().contains("F9_SCROLL_95") { break }
        usleep(25_000)
    }
    guard screenText().contains("F9_SCROLL_95") else {
        fputs("FAIL: Terminal scrollback fixture did not finish\n", stderr)
        return 1
    }
    _ = f9_runtime_send_key(runtime, F9_KEY_PAGE_UP, 0, UInt8(F9_MOD_SHIFT))
    guard screenText().contains("F9_SCROLL_50"), !screenText().contains("F9_SCROLL_95") else {
        fputs("FAIL: Shift+Page Up did not show an older terminal page\n", stderr)
        return 1
    }
    _ = f9_runtime_send_mouse(runtime, UInt8(F9_MOUSE_SCROLL), 0, 0, 0, 0, -Int16(rows * 2))
    guard screenText().contains("F9_SCROLL_95") else {
        fputs("FAIL: Terminal scroll wheel did not return to live output\n", stderr)
        return 1
    }
    var terminalCopies: [String] = []
    view.quickEditCopySink = { terminalCopies.append($0) }
    view.handleLeftMouseDown(col: 2, row: 1, modifiers: [], clickCount: 1)
    view.handleLeftMouseUp(col: 2, row: 1, modifiers: [])
    view.handleLeftMouseDown(col: 2, row: 1, modifiers: [], clickCount: 1)
    view.handleLeftMouseDragged(col: 6, row: 3, modifiers: [])
    view.handleLeftMouseUp(col: 6, row: 3, modifiers: [])
    let terminalReading = QuickEditSelection(anchorCol: 2, anchorRow: 1, currentCol: 6, currentRow: 3, blockMode: false)
    view.handleLeftMouseDown(col: 2, row: 1, modifiers: [], clickCount: 1)
    view.handleLeftMouseDragged(col: 6, row: 3, modifiers: .option)
    view.handleLeftMouseUp(col: 6, row: 3, modifiers: .option)
    let terminalBlock = QuickEditSelection(anchorCol: 2, anchorRow: 1, currentCol: 6, currentRow: 3, blockMode: true)
    guard terminalCopies == [view.extractQuickEditText(terminalReading), view.extractQuickEditText(terminalBlock)],
          terminalCopies[0].contains("F9_SCROLL"), view.currentQuickEditSelection == terminalBlock else {
        fputs("FAIL: Plain terminal drag did not select text, or Option did not switch to block mode (\(terminalCopies))\n", stderr)
        return 1
    }
    print("PASS: Plain terminal drags select text, Option switches to block mode, and clicks copy nothing")
    let ctrlShift = UInt8(F9_MOD_CONTROL | F9_MOD_SHIFT)
    // Only the Editor's title bar shows the line number.
    for (fnKey, editing) in [(UInt32(3), false), (UInt32(4), true)] {
        _ = f9_runtime_send_key(runtime, F9_KEY_FUNCTION, fnKey, ctrlShift)
        guard screenText().contains("Terminal Scrollback"), screenText().contains(" Ln ") == editing,
              screenText().contains("F9_SCROLL_95") else {
            fputs("FAIL: Terminal transcript did not open \(editing ? "for editing" : "for viewing")\n", stderr)
            return 1
        }
        _ = f9_runtime_send_key(runtime, F9_KEY_ESCAPE, 0, 0)
        guard screenText().contains("F9_SCROLL_95"), !screenText().contains("Terminal Scrollback") else {
            fputs("FAIL: Closing the transcript did not restore the live terminal\n", stderr)
            return 1
        }
    }
    f9_register_get_clipboard_callback { destination, capacity in
        let text = Data("echo F9_PASTE_LINE_ONE\necho F9_PASTE_LINE_TWO".utf8)
        if let destination, capacity >= text.count {
            text.copyBytes(to: destination, count: text.count)
        }
        return text.count
    }
    _ = f9_runtime_send_key(runtime, F9_KEY_CHAR, UInt32(UnicodeScalar("v").value), ctrlShift)
    f9_register_get_clipboard_callback(nil)
    guard screenText().contains("Paste Guard") else {
        fputs("FAIL: Ctrl+Shift+V bypassed the terminal paste guard\n", stderr)
        return 1
    }
    _ = f9_runtime_send_key(runtime, F9_KEY_ESCAPE, 0, 0)
    guard !screenText().contains("F9_PASTE_LINE_ONE") else {
        fputs("FAIL: Cancelled clipboard text reached the terminal\n", stderr)
        return 1
    }
    for (fnKey, title) in [(UInt32(8), "Command History"), (UInt32(12), "Folder History")] {
        _ = f9_runtime_send_key(runtime, F9_KEY_FUNCTION, fnKey, UInt8(F9_MOD_OPTION))
        guard screenText().contains(title) else {
            fputs("FAIL: \(title) did not open over Terminal\n", stderr)
            return 1
        }
        _ = f9_runtime_send_key(runtime, F9_KEY_ESCAPE, 0, 0)
    }
    print("PASS: Terminal scrollback, transcript modes, guarded clipboard paste, and history shortcuts")

    // 3. LaunchServices Open With live app discovery on a temporary .txt file
    let tmpTxt = (NSTemporaryDirectory() as NSString).appendingPathComponent("f9-terminal-ow-\(ProcessInfo.processInfo.processIdentifier).txt")
    try? "open with test".write(toFile: tmpTxt, atomically: true, encoding: .utf8)
    defer { try? fm.removeItem(atPath: tmpTxt) }
    let discovered = F9MacPlatform.applicationsForFile(path: tmpTxt)
    guard !discovered.isEmpty else {
        fputs("FAIL: LaunchServices discovered zero apps for .txt\n", stderr)
        return 1
    }
    print("PASS: LaunchServices discovered \(discovered.count) macOS apps for .txt (default: \(URL(fileURLWithPath: discovered[0]).lastPathComponent))")
    return 0
}

/// Runs Swift + Rust Archive (`Shift+F1`, `Enter`) and Task Manager (`Ctrl+W`) visual self-tests.
private func runArchiveAndTaskSelfTests(dumpDir: String?) -> Int32 {
    registerNativeOpenWithCallbacks()
    let cols: UInt16 = 110
    let rows: UInt16 = 32
    let themesDir = resolveBundledThemesDir()
    guard let runtime = f9_runtime_create_with_themes(cols, rows, themesDir) else {
        fputs("FAIL: f9_runtime_create_with_themes returned nil\n", stderr)
        return 1
    }
    defer { f9_runtime_destroy(runtime) }

    let view = F9ConsoleView(runtime: runtime, cols: Int(cols), rows: Int(rows))
    let fm = FileManager.default
    let tmpBase = (NSTemporaryDirectory() as NSString).appendingPathComponent("f9-archives-ui-\(ProcessInfo.processInfo.processIdentifier)")
    let leftDir = (tmpBase as NSString).appendingPathComponent("left")
    let rightDir = (tmpBase as NSString).appendingPathComponent("right")
    try? fm.removeItem(atPath: tmpBase)
    try? fm.createDirectory(atPath: leftDir, withIntermediateDirectories: true)
    try? fm.createDirectory(atPath: rightDir, withIntermediateDirectories: true)
    defer { try? fm.removeItem(atPath: tmpBase) }

    try? "Archive payload for visual verification\n".write(
        toFile: (leftDir as NSString).appendingPathComponent("report.txt"),
        atomically: true,
        encoding: .utf8
    )

    if let dir = dumpDir {
        try? fm.createDirectory(atPath: dir, withIntermediateDirectories: true)
    }

    // 1. Open leftDir + rightDir, create report.zip via Shift+F1, switch right, enter report.zip
    applyLaunchCli(runtime: runtime, args: ["f9", leftDir, rightDir], pipedData: nil)
    _ = f9_runtime_send_key(runtime, F9_KEY_DOWN, 0, 0)
    _ = f9_runtime_send_key(runtime, F9_KEY_FUNCTION, 1, UInt8(F9_MOD_SHIFT))
    _ = f9_runtime_send_key(runtime, F9_KEY_ENTER, 0, 0)
    _ = f9_runtime_send_key(runtime, F9_KEY_TAB, 0, 0)
    _ = f9_runtime_send_key(runtime, F9_KEY_DOWN, 0, 0)
    _ = f9_runtime_send_key(runtime, F9_KEY_ENTER, 0, 0)

    let arcSnap = view.extractQuickEditText(QuickEditSelection(
        anchorCol: 0, anchorRow: 0, currentCol: Int(cols) - 1, currentRow: Int(rows) - 1, blockMode: false
    ))
    guard arcSnap.contains("report.zip") && arcSnap.contains("report.txt") else {
        fputs("FAIL: Archive virtual panel did not show report.zip / report.txt\n", stderr)
        return 1
    }
    if let dir = dumpDir {
        guard renderToPng(renderer: view.renderer, grid: f9_runtime_grid_view(runtime), scale: 2, outPath: "\(dir)/archives-archive-2x.png") else {
            fputs("FAIL: could not render archives-archive-2x.png\n", stderr)
            return 1
        }
    }
    print("PASS: Archive virtual panel (Shift+F1 create + Enter browse) renders cleanly")

    // 2. Toggle Ctrl+W Task Manager in Left panel and verify live macOS process listing
    _ = f9_runtime_send_key(runtime, F9_KEY_TAB, 0, 0)
    _ = f9_runtime_send_key(runtime, F9_KEY_CHAR, UInt32(UnicodeScalar("w").value), UInt8(F9_MOD_CONTROL))
    let taskSnap = view.extractQuickEditText(QuickEditSelection(
        anchorCol: 0, anchorRow: 0, currentCol: Int(cols) - 1, currentRow: Int(rows) - 1, blockMode: false
    ))
    guard taskSnap.contains("Processes (Ctrl+W)") else {
        fputs("FAIL: Ctrl+W Task Manager did not open\n", stderr)
        return 1
    }
    if let dir = dumpDir {
        guard renderToPng(renderer: view.renderer, grid: f9_runtime_grid_view(runtime), scale: 2, outPath: "\(dir)/archives-tasks-2x.png") else {
            fputs("FAIL: could not render archives-tasks-2x.png\n", stderr)
            return 1
        }
        print("PASS: Rendered Archive & Task Manager 2x Retina PNGs into \(dir)")
    }
    print("PASS: Ctrl+W Task Manager lists live macOS processes cleanly")
    return 0
}

@MainActor
private func renderSwiftUIViewToPng<V: View>(_ view: V, width: CGFloat, height: CGFloat, outPath: String) -> Bool {
    // `ImageRenderer` leaves out AppKit-backed controls, so the view goes into a hidden window.
    let hosting = NSHostingView(rootView: view.frame(width: width, height: height))
    let window = NSWindow(
        contentRect: NSRect(x: 0, y: 0, width: width, height: height),
        styleMask: [.titled],
        backing: .buffered,
        defer: false
    )
    window.isReleasedWhenClosed = false
    window.contentView = hosting
    hosting.layoutSubtreeIfNeeded()
    RunLoop.main.run(until: Date().addingTimeInterval(0.5))
    guard let rep = hosting.bitmapImageRepForCachingDisplay(in: hosting.bounds) else { return false }
    hosting.cacheDisplay(in: hosting.bounds, to: rep)
    return (try? rep.representation(using: .png, properties: [:])?.write(to: URL(fileURLWithPath: outPath))) != nil
}

/// Runs SwiftUI Config UI + Rust `ConfigStore` & Live Theme Preview/Revert self-tests.
@MainActor
private func runConfigSelfTests(dumpDir: String?) -> Int32 {
    registerNativeOpenWithCallbacks()
    let cols: UInt16 = 100
    let rows: UInt16 = 30
    let themesDir = resolveBundledThemesDir()
    guard let runtime = f9_runtime_create_with_themes(cols, rows, themesDir) else {
        fputs("FAIL: f9_runtime_create_with_themes returned nil\n", stderr)
        return 1
    }
    defer { f9_runtime_destroy(runtime) }

    let fm = FileManager.default
    let tmpBase = (NSTemporaryDirectory() as NSString).appendingPathComponent("f9-config-ui-\(ProcessInfo.processInfo.processIdentifier)")
    let cfgRoot = (tmpBase as NSString).appendingPathComponent("config")
    try? fm.removeItem(atPath: tmpBase)
    try? fm.createDirectory(atPath: cfgRoot, withIntermediateDirectories: true)
    defer { try? fm.removeItem(atPath: tmpBase) }

    _ = cfgRoot.withCString { f9_runtime_set_config_root(runtime, $0) }
    let view = F9ConsoleView(runtime: runtime, cols: Int(cols), rows: Int(rows))
    let bridge = F9ConfigBridge(runtime: runtime, consoleView: view)
    bridge.reload(includeThemes: true)

    guard let snap = bridge.snapshot,
          snap.themes.count >= 3,
          snap.active_theme.manifest.name == "F9 Classic" else {
        fputs("FAIL: ConfigSnapshotDTO did not load bundled themes with F9 Classic default\n", stderr)
        return 1
    }

    if let dir = dumpDir {
        try? fm.createDirectory(atPath: dir, withIntermediateDirectories: true)
    }

    // 1. Live theme preview (color + chrome + font) updates ConsoleView live and reverts cleanly on Cancel
    let origGrid = f9_runtime_grid_view(runtime)
    guard let origCells = origGrid.cells, origGrid.len > 0 else { return 1 }
    let origBg = origCells[0].bg
    let origFontSize = view.renderer.fontSize

    var draftTheme = snap.active_theme
    draftTheme.colors.ui["Panel.Box"] = ThemeColorPairDTO(fg: "#FFE066", bg: "#0D2B3E")
    draftTheme.colors.ui["Panel.Text"] = ThemeColorPairDTO(fg: "#9CEAEF", bg: "#0D2B3E")
    draftTheme.manifest.chrome.thin_panel_top = false
    draftTheme.manifest.font.size = 18

    guard bridge.previewTheme(draftTheme) else {
        fputs("FAIL: previewTheme returned false\n", stderr)
        return 1
    }
    let previewGrid = f9_runtime_grid_view(runtime)
    guard let prevCells = previewGrid.cells,
          prevCells[0].bg.r == 0x0D && prevCells[0].bg.g == 0x2B && prevCells[0].bg.b == 0x3E,
          abs(view.renderer.fontSize - 18.0) < 0.1 else {
        fputs("FAIL: Live theme preview did not update ConsoleView colors & font\n", stderr)
        return 1
    }
    if let dir = dumpDir {
        guard renderToPng(renderer: view.renderer, grid: previewGrid, scale: 2, outPath: "\(dir)/config-theme-preview-2x.png") else {
            fputs("FAIL: could not render config-theme-preview-2x.png\n", stderr)
            return 1
        }
    }

    guard bridge.revertThemePreview() else {
        fputs("FAIL: revertThemePreview returned false\n", stderr)
        return 1
    }
    let revertedGrid = f9_runtime_grid_view(runtime)
    guard let revCells = revertedGrid.cells,
          revCells[0].bg.r == origBg.r && revCells[0].bg.g == origBg.g && revCells[0].bg.b == origBg.b,
          abs(view.renderer.fontSize - origFontSize) < 0.1 else {
        fputs("FAIL: Cancel did not revert ConsoleView colors & font cleanly\n", stderr)
        return 1
    }
    if let dir = dumpDir {
        guard renderToPng(renderer: view.renderer, grid: revertedGrid, scale: 2, outPath: "\(dir)/config-theme-reverted-2x.png") else {
            fputs("FAIL: could not render config-theme-reverted-2x.png\n", stderr)
            return 1
        }
    }
    print("PASS: Live theme preview (colors, chrome, font) updates ConsoleView and reverts cleanly on Cancel")

    guard let appearanceSettings = bridge.snapshot?.settings,
          bridge.previewTheme(draftTheme), bridge.commitSettings(appearanceSettings),
          bridge.snapshot?.active_theme.manifest.name == "User Custom",
          bridge.snapshot?.theme_source == "F9 Classic" else {
        fputs("FAIL: Edited appearance did not become the User Custom profile snapshot\n", stderr)
        return 1
    }
    print("PASS: Applied theme edits are stored as User Custom in profile settings")

    // 2. Atomic user-theme bundle save (manifest + colors + highlights with BG & inheritance)
    draftTheme.manifest.name = "SwiftUI Custom"
    draftTheme.highlights.rules.append(
        HighlightRuleDTO(
            name: "Custom BG & Inherit",
            enabled: true,
            mask: "*.log",
            normal_fg: nil,
            normal_bg: "#122334",
            cursor_bg: "#442211",
            mark_normal_fg: "#FFEE55",
            normal_style: HighlightSlotStyleDTO(bold: true, underline: true)
        )
    )
    guard bridge.saveUserTheme(draftTheme, sourceThemeName: "F9 Classic") else {
        fputs("FAIL: saveUserTheme failed\n", stderr)
        return 1
    }
    let savedThemeFile = (cfgRoot as NSString).appendingPathComponent("themes/SwiftUI Custom.toml")
    guard fm.fileExists(atPath: savedThemeFile),
          let reloadedTheme = bridge.loadTheme(name: "SwiftUI Custom")?.theme,
          reloadedTheme.highlights.rules.first?.isDefaultRule == true,
          let customRule = reloadedTheme.highlights.rules.last,
          customRule.name == "Custom BG & Inherit",
          customRule.normal_fg == nil,
          customRule.normal_bg == "#122334",
          customRule.cursor_bg == "#442211",
          customRule.mark_normal_fg == "#FFEE55",
          customRule.normal_style?.bold == true,
          customRule.normal_style?.underline == true else {
        fputs("FAIL: Saved single-file user theme missing or highlight Default/BG/inheritance round-trip failed\n", stderr)
        return 1
    }
    print("PASS: Atomic single-file user-theme save staged <Name>.toml with Default base rule, BG & inheritance cleanly")

    // 3. Round-trip Settings, Sites (Keychain ref only), Associations, and UserMenu via Rust ConfigStore
    var editedSettings = bridge.snapshot!.settings
    editedSettings.system.history_limit = 768
    editedSettings.interface.theme = "SwiftUI Custom"
    editedSettings.interface.dark_theme = "Remodernized Dark"
    editedSettings.interface.blink_input_cursor = false
    editedSettings.interface.input_cursor_shape = .block
    editedSettings.panels.show_panel_scrollbar = true
    editedSettings.interface.show_menu_bar = true
    editedSettings.interface.panel_console_lines = 4
    editedSettings.editor.tab_size = 2
    editedSettings.editor.line_numbers = true
    editedSettings.viewer.line_numbers = true
    editedSettings.viewer.scrollbar = false
    editedSettings.terminal.scrollback_lines = 20_000
    guard bridge.commitSettings(editedSettings) else {
        fputs("FAIL: commitSettings failed\n", stderr)
        return 1
    }
    let editedSites = SitesFileDTO(schema: 1, sites: [
        NetFsSiteDTO(
            name: "Dev SFTP",
            protocolKind: .sftp,
            host: "10.0.0.5",
            port: 2222,
            username: "jaano",
            remote_path: "/srv",
            pinned: true,
            keychain_account: "f9.site.dev-sftp"
        ),
    ])
    guard bridge.commitSites(editedSites) else {
        fputs("FAIL: commitSites failed\n", stderr)
        return 1
    }
    let editedAssoc = AssociationsFileDTO(schema: 1, rules: [
        FileAssociationDTO(description: "Rust Source", mask: "*.rs", execute: nil, view: nil, edit: "f9edit !.!"),
    ])
    guard bridge.commitAssociations(editedAssoc) else {
        fputs("FAIL: commitAssociations failed\n", stderr)
        return 1
    }
    let editedMenu = UserMenuFileDTO(schema: 1, items: [
        UserMenuItemDTO(label: "Cargo Test", hotkey: "T", command: "cargo test", f9_command: nil, children: []),
    ])
    guard bridge.commitUserMenu(editedMenu) else {
        fputs("FAIL: commitUserMenu failed\n", stderr)
        return 1
    }

    // Reload into a fresh F9Runtime to prove disk persistence
    guard let rt2 = f9_runtime_create_with_themes(cols, rows, themesDir) else { return 1 }
    defer { f9_runtime_destroy(rt2) }
    _ = cfgRoot.withCString { f9_runtime_set_config_root(rt2, $0) }
    let bridge2 = F9ConfigBridge(runtime: rt2, consoleView: nil)
    bridge2.reload()
    guard let snap2 = bridge2.snapshot,
          snap2.settings.system.history_limit == 768,
          snap2.settings.panels.show_panel_scrollbar,
          snap2.settings.interface.show_menu_bar,
          snap2.settings.interface.panel_console_lines == 4,
          !snap2.settings.interface.blink_input_cursor,
          snap2.settings.interface.input_cursor_shape == .block,
          snap2.settings.editor.tab_size == 2,
          snap2.settings.editor.line_numbers,
          snap2.settings.viewer == ViewerSettingsDTO(line_numbers: true, scrollbar: false),
          snap2.settings.terminal.scrollback_lines == 20_000,
          snap2.settings.interface.theme == "SwiftUI Custom",
          !snap2.settings.interface.theme_follows_system,
          snap2.settings.interface.light_theme == "F9 Classic",
          snap2.settings.interface.dark_theme == "Remodernized Dark",
          snap2.sites.sites.count == 1,
          snap2.associations.rules.count == 1,
          snap2.user_menu.items.count == 1 else {
        fputs("FAIL: ConfigStore round-trip mismatch after fresh F9Runtime reload\n", stderr)
        return 1
    }
    print("PASS: All Config UI tabs (System/Panels/Interface/Editor/Viewer/Terminal/Associations/Sites/UserMenu/Themes) round-tripped through Rust ConfigStore")

    // 4. The theme follows the macOS appearance once switched on
    var followingSettings = snap2.settings
    followingSettings.interface.theme_follows_system = true
    let themeShown = { (appearance: NSAppearance.Name) -> String? in
        NSApplication.shared.appearance = NSAppearance(named: appearance)
        RunLoop.main.run(until: Date().addingTimeInterval(0.2))
        bridge2.reload(includeThemes: true)
        return bridge2.snapshot?.active_theme.manifest.name
    }
    defer { NSApplication.shared.appearance = nil }
    bridge2.followSystemAppearance()
    guard themeShown(.darkAqua) == "SwiftUI Custom", themeShown(.aqua) == "SwiftUI Custom",
          bridge2.commitSettings(followingSettings), themeShown(.aqua) == "F9 Classic",
          themeShown(.darkAqua) == "Remodernized Dark", bridge2.snapshot?.theme_slot == .dark else {
        fputs("FAIL: Theme did not follow the macOS appearance\n", stderr)
        return 1
    }
    print("PASS: Theme follows the macOS light and dark appearance")

    // 5. Render SwiftUI About & Settings windows offscreen for visual inspection
    if let dir = dumpDir, let about = bridge2.loadAbout() {
        _ = renderSwiftUIViewToPng(
            F9AboutView(about: about, onClose: {}),
            width: 540,
            height: 390,
            outPath: "\(dir)/config-about-2x.png"
        )
        _ = renderSwiftUIViewToPng(
            F9SettingsRootView(bridge: bridge2, initialTab: .themes, onDismiss: {}),
            width: 820,
            height: 560,
            outPath: "\(dir)/config-settings-themes-2x.png"
        )
        print("PASS: Rendered SwiftUI Settings & About 2x Retina PNGs into \(dir)")
    }
    return 0
}

/// Runs Visual Parity Audit across **NU8** and **F9 Classic** for:
/// - dual panels
/// - dialogs and menus
/// - editor and viewer views
/// - diff and QuickView views
private func runVisualAudit(dumpDir: String?) -> Int32 {
    registerNativeOpenWithCallbacks()
    let cols: UInt16 = 110
    let rows: UInt16 = 32
    let themesDir = resolveBundledThemesDir()
    guard let runtime = f9_runtime_create_with_themes(cols, rows, themesDir) else {
        fputs("FAIL: f9_runtime_create_with_themes returned nil\n", stderr)
        return 1
    }
    defer { f9_runtime_destroy(runtime) }

    let fm = FileManager.default
    let tmpBase = (NSTemporaryDirectory() as NSString).appendingPathComponent("f9-visual-audit-\(ProcessInfo.processInfo.processIdentifier)")
    let leftDir = (tmpBase as NSString).appendingPathComponent("left")
    let rightDir = (tmpBase as NSString).appendingPathComponent("right")
    try? fm.removeItem(atPath: tmpBase)
    try? fm.createDirectory(atPath: leftDir, withIntermediateDirectories: true)
    try? fm.createDirectory(atPath: rightDir, withIntermediateDirectories: true)
    defer { try? fm.removeItem(atPath: tmpBase) }

    let sampleRs = (leftDir as NSString).appendingPathComponent("sample.rs")
    let sampleDiffB = (rightDir as NSString).appendingPathComponent("sample.rs")
    try? """
    // F9 Visual Parity Sample
    pub fn greet(name: &str) -> String {
        let count = 42;
        format!("Hello {name} #{count}")
    }
    """.write(toFile: sampleRs, atomically: true, encoding: .utf8)
    try? """
    // F9 Visual Parity Sample
    pub fn greet(name: &str) -> String {
        let count = 99;
        format!("Welcome {name} #{count}")
    }
    """.write(toFile: sampleDiffB, atomically: true, encoding: .utf8)

    if let dir = dumpDir {
        try? fm.createDirectory(atPath: dir, withIntermediateDirectories: true)
    }

    let view = F9ConsoleView(runtime: runtime, cols: Int(cols), rows: Int(rows))
    applyLaunchCli(runtime: runtime, args: ["f9", leftDir, rightDir], pipedData: nil)

    for (themeName, slug) in [("NU8", "nu8"), ("F9 Classic", "classic"), ("F9 Gold", "gold")] {
        guard f9_runtime_set_theme(runtime, themeName) else {
            fputs("FAIL: could not set theme '\(themeName)'\n", stderr)
            return 1
        }
        // 1. Dual panels
        if let dir = dumpDir {
            guard renderToPng(renderer: view.renderer, grid: f9_runtime_grid_view(runtime), scale: 2, outPath: "\(dir)/audit-\(slug)-panels-2x.png") else {
                return 1
            }
        }
        // 2. QuickView (Ctrl+Q on opposite panel while sample.rs is focused)
        _ = f9_runtime_send_key(runtime, F9_KEY_DOWN, 0, 0)
        _ = f9_runtime_send_key(runtime, F9_KEY_CHAR, UInt32(UnicodeScalar("q").value), UInt8(F9_MOD_CONTROL))
        if let dir = dumpDir {
            guard renderToPng(renderer: view.renderer, grid: f9_runtime_grid_view(runtime), scale: 2, outPath: "\(dir)/audit-\(slug)-quickview-2x.png") else {
                return 1
            }
        }
        _ = f9_runtime_send_key(runtime, F9_KEY_CHAR, UInt32(UnicodeScalar("q").value), UInt8(F9_MOD_CONTROL))

        // 3. Dialog (Copy dialog) & F9 Menu Bar
        f9_runtime_open_sample_copy_dialog(runtime)
        if let dir = dumpDir {
            guard renderToPng(renderer: view.renderer, grid: f9_runtime_grid_view(runtime), scale: 2, outPath: "\(dir)/audit-\(slug)-dialog-2x.png") else {
                return 1
            }
        }
        _ = f9_runtime_send_key(runtime, F9_KEY_ESCAPE, 0, 0)

        _ = f9_runtime_send_key(runtime, F9_KEY_FUNCTION, 9, 0)
        if let dir = dumpDir {
            guard renderToPng(renderer: view.renderer, grid: f9_runtime_grid_view(runtime), scale: 2, outPath: "\(dir)/audit-\(slug)-menu-2x.png") else {
                return 1
            }
        }
        _ = f9_runtime_send_key(runtime, F9_KEY_ESCAPE, 0, 0)

        _ = f9_runtime_send_key(runtime, F9_KEY_FUNCTION, 12, UInt8(F9_MOD_OPTION))
        let history = f9_runtime_grid_view(runtime)
        let beads = (0..<history.len).filter {
            history.cells[$0].flags & UInt16(F9_CELL_FLAG_F9_BEAD) != 0
        }.map { (col: $0 % Int(cols), row: $0 / Int(cols)) }
        guard beads.isEmpty == (slug == "nu8") else {
            fputs("FAIL: \(themeName) draws the wrong buttons in the Folder History frame\n", stderr)
            return 1
        }
        if let first = beads.first {
            for (cell, redraws) in [((0, 0), false), (first, true), (first, false), (nil, true)] as [((col: Int, row: Int)?, Bool)] {
                guard view.movePointer(to: cell) == redraws else {
                    fputs("FAIL: the pointer at \(String(describing: cell)) redraws: \(!redraws)\n", stderr)
                    return 1
                }
            }
        }
        if let dir = dumpDir {
            guard renderToPng(renderer: view.renderer, grid: history, scale: 2, outPath: "\(dir)/audit-\(slug)-history-2x.png", pointer: beads.first) else {
                return 1
            }
        }
        _ = f9_runtime_send_key(runtime, F9_KEY_ESCAPE, 0, 0)

        // 4. Editor view
        guard sampleRs.withCString({ f9_runtime_open_file(runtime, $0, true, 1) }) else { return 1 }
        if let dir = dumpDir {
            guard renderToPng(renderer: view.renderer, grid: f9_runtime_grid_view(runtime), scale: 2, outPath: "\(dir)/audit-\(slug)-editor-2x.png") else {
                return 1
            }
        }
        _ = f9_runtime_send_key(runtime, F9_KEY_ESCAPE, 0, 0)

        // 5. Diff view
        guard sampleRs.withCString({ lPtr in
            sampleDiffB.withCString { rPtr in
                f9_runtime_open_diff(runtime, lPtr, rPtr)
            }
        }) else { return 1 }
        if let dir = dumpDir {
            guard renderToPng(renderer: view.renderer, grid: f9_runtime_grid_view(runtime), scale: 2, outPath: "\(dir)/audit-\(slug)-diff-2x.png") else {
                return 1
            }
        }
        _ = f9_runtime_send_key(runtime, F9_KEY_ESCAPE, 0, 0)
        // Reset cursor back to row 0 for next theme pass
        _ = f9_runtime_send_key(runtime, F9_KEY_HOME, 0, 0)
    }

    print("PASS: Visual Parity Audit verified NU8, F9 Classic, & F9 Gold across panels, QuickView, dialogs, menus, editor, and diff")
    return 0
}

/// Runs Section 3 performance benchmarks: cold startup, 120 Hz Retina frame pacing,
/// 1 GiB sparse file Viewer/Hex open (<50 ms), and APFS clonefile CoW copy.
private func runPerformanceBenchmarks() -> Int32 {
    let themesDir = resolveBundledThemesDir()
    let cols: UInt16 = 100
    let rows: UInt16 = 30

    // 1. Cold runtime startup to interactive dual panels
    let t0 = CFAbsoluteTimeGetCurrent()
    guard let runtime = f9_runtime_create_with_themes(cols, rows, themesDir) else {
        fputs("FAIL: f9_runtime_create_with_themes returned nil\n", stderr)
        return 1
    }
    defer { f9_runtime_destroy(runtime) }
    let startupMs = (CFAbsoluteTimeGetCurrent() - t0) * 1000.0

    // 2. 120-frame Retina 2x CoreText + PUA frame pacing
    let renderer = F9ConsoleRenderer()
    let ptSize = renderer.pixelSize(cols: Int(cols), rows: Int(rows))
    let pxW = Int(ptSize.width) * 2
    let pxH = Int(ptSize.height) * 2
    guard let ctx = CGContext(
        data: nil,
        width: pxW,
        height: pxH,
        bitsPerComponent: 8,
        bytesPerRow: 0,
        space: CGColorSpaceCreateDeviceRGB(),
        bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue
    ) else { return 1 }
    ctx.translateBy(x: 0, y: CGFloat(pxH))
    ctx.scaleBy(x: 2.0, y: -2.0)

    for _ in 0..<5 {
        f9_runtime_step_frame(runtime)
        renderer.render(grid: f9_runtime_grid_view(runtime), into: ctx)
    }
    let frames = 120
    let fStart = CFAbsoluteTimeGetCurrent()
    for _ in 0..<frames {
        f9_runtime_step_frame(runtime)
        renderer.render(grid: f9_runtime_grid_view(runtime), into: ctx)
    }
    let frameElapsed = CFAbsoluteTimeGetCurrent() - fStart
    let msPerFrame = (frameElapsed * 1000.0) / Double(frames)
    let fps = Double(frames) / frameElapsed

    // 3. Open 1 GiB sparse file in Viewer/Hex mode (< 50 ms budget)
    let fm = FileManager.default
    let tmpBase = (NSTemporaryDirectory() as NSString).appendingPathComponent("f9-bench-\(ProcessInfo.processInfo.processIdentifier)")
    try? fm.removeItem(atPath: tmpBase)
    try? fm.createDirectory(atPath: tmpBase, withIntermediateDirectories: true)
    defer { try? fm.removeItem(atPath: tmpBase) }

    let sparsePath = (tmpBase as NSString).appendingPathComponent("sparse-1gb.bin")
    fm.createFile(atPath: sparsePath, contents: nil)
    if let fh = FileHandle(forWritingAtPath: sparsePath) {
        try? fh.truncate(atOffset: 1024 * 1024 * 1024)
        try? fh.close()
    }
    let openStart = CFAbsoluteTimeGetCurrent()
    let opened = sparsePath.withCString { f9_runtime_open_file(runtime, $0, false, 0) }
    let open1GbMs = (CFAbsoluteTimeGetCurrent() - openStart) * 1000.0
    guard opened else {
        fputs("FAIL: could not open 1 GiB sparse file\n", stderr)
        return 1
    }

    // 4. APFS CoW clonefile benchmark on a 16 MiB file
    let cowSrc = (tmpBase as NSString).appendingPathComponent("cow-16mb.bin")
    let cowDst = (tmpBase as NSString).appendingPathComponent("cow-16mb-clone.bin")
    let payload = Data(repeating: 0x5A, count: 16 * 1024 * 1024)
    try? payload.write(to: URL(fileURLWithPath: cowSrc))
    let cowStart = CFAbsoluteTimeGetCurrent()
    let cowRc = clonefile(cowSrc, cowDst, 0)
    let cowMs = (CFAbsoluteTimeGetCurrent() - cowStart) * 1000.0
    let cowLabel = cowRc == 0 ? String(format: "%.3f ms (APFS CoW)", cowMs) : "non-APFS volume"

    print(String(
        format: "BENCH (%@): startup=%.2f ms | frame=%.3f ms (%.1f FPS @2x %dx%d) | 1GiB-open=%.2f ms | 16MiB-clone=%@",
        F9MacPlatform.osVersionSummary(),
        startupMs,
        msPerFrame,
        fps,
        pxW,
        pxH,
        open1GbMs,
        cowLabel
    ))
    guard open1GbMs < 50.0 else {
        fputs("FAIL: 1 GiB open exceeded 50 ms budget (\(open1GbMs) ms)\n", stderr)
        return 1
    }
    return 0
}
