import Cocoa
import CoreGraphics
import ImageIO
import SwiftUI
import UniformTypeIdentifiers

/// Resolves the bundled `Themes/` directory inside `f9.app/Contents/Resources/Themes`
/// or falls back to the workspace `themes/` directory during local development.
func resolveBundledThemesDir() -> String? {
    if let resPath = Bundle.main.resourcePath {
        let bundled = (resPath as NSString).appendingPathComponent("Themes")
        if FileManager.default.fileExists(atPath: bundled) {
            return bundled
        }
    }
    let cwdThemes = (FileManager.default.currentDirectoryPath as NSString).appendingPathComponent("themes")
    if FileManager.default.fileExists(atPath: cwdThemes) {
        return cwdThemes
    }
    return nil
}

/// Registers native Swift `F9MacPlatform` (`NSWorkspace`, `LaunchServices`, and `Keychain`) hooks with `f9-ffi`.
func registerNativeOpenWithCallbacks() {
    let appsFn: F9AppsForFileFn = { pathPtr, outBuf, outCap in
        guard let pathPtr = pathPtr else { return 0 }
        let path = String(cString: pathPtr)
        let joined = F9MacPlatform.applicationsForFile(path: path).joined(separator: "\n")
        let bytes = Array(joined.utf8)
        guard let outBuf = outBuf, outCap > 0 else { return bytes.count }
        let copyLen = min(bytes.count, outCap)
        bytes.withUnsafeBufferPointer { src in
            if let base = src.baseAddress {
                outBuf.update(from: base, count: copyLen)
            }
        }
        return copyLen
    }
    let openFn: F9OpenWithAppFn = { appPtr, filePtr in
        guard let appPtr = appPtr, let filePtr = filePtr else { return false }
        return F9MacPlatform.openFiles([String(cString: filePtr)], withApplicationAtPath: String(cString: appPtr))
    }
    let revealFn: F9RevealInFinderFn = { filePtr in
        guard let filePtr = filePtr else { return false }
        F9MacPlatform.revealInFinder(paths: [String(cString: filePtr)])
        return true
    }
    let keychainFn: F9KeychainReadFn = { acctPtr, outBuf, outCap in
        guard let acctPtr = acctPtr else { return 0 }
        let account = String(cString: acctPtr)
        guard let secret = F9MacPlatform.keychainRead(account: account) else { return 0 }
        let bytes = Array(secret.utf8)
        guard let outBuf = outBuf, outCap > 0 else { return bytes.count }
        let copyLen = min(bytes.count, outCap)
        bytes.withUnsafeBufferPointer { src in
            if let base = src.baseAddress {
                outBuf.update(from: base, count: copyLen)
            }
        }
        return copyLen
    }
    let keychainStoreFn: F9KeychainStoreFn = { acctPtr, secretPtr in
        guard let acctPtr = acctPtr, let secretPtr = secretPtr else { return }
        _ = F9MacPlatform.keychainStore(
            account: String(cString: acctPtr),
            secret: String(cString: secretPtr)
        )
    }
    let trashFn: F9TrashItemFn = { pathPtr in
        guard let pathPtr = pathPtr else { return false }
        let path = String(cString: pathPtr)
        return (try? F9MacPlatform.trashItem(atPath: path)) != nil
    }
    let aliasFn: F9CreateAliasFn = { targetPtr, aliasPtr in
        guard let targetPtr = targetPtr, let aliasPtr = aliasPtr else { return false }
        let target = String(cString: targetPtr)
        let alias = String(cString: aliasPtr)
        do {
            try F9MacPlatform.createFinderAlias(targetPath: target, aliasPath: alias)
            return true
        } catch {
            return false
        }
    }
    let spotlightFn: F9SpotlightSearchFn = { rootPtr, maskPtr, maxResults, outBuf, outCap in
        guard let rootPtr = rootPtr, let maskPtr = maskPtr else { return 0 }
        let root = String(cString: rootPtr)
        let mask = String(cString: maskPtr).replacingOccurrences(of: "'", with: "\\'")
        let query = "kMDItemFSName LIKE[c] '\(mask)'"
        let hits = F9MacPlatform.spotlightSearch(
            queryString: query,
            scopeDirectory: root,
            maxResults: max(1, min(maxResults, 2000))
        )
        let joined = hits.joined(separator: "\n")
        let bytes = Array(joined.utf8)
        guard let outBuf = outBuf, outCap > 0 else { return bytes.count }
        let copyLen = min(bytes.count, outCap)
        bytes.withUnsafeBufferPointer { src in
            if let base = src.baseAddress {
                outBuf.update(from: base, count: copyLen)
            }
        }
        return copyLen
    }
    let chooseAppFn: F9ChooseCustomAppFn = { request in
        gActiveAppDelegate?.chooseApplication(request: request)
    }
    let openDefaultFn: F9OpenDefaultFn = { pathPtr in
        guard let pathPtr = pathPtr else { return false }
        let url = URL(fileURLWithPath: String(cString: pathPtr))
        return NSWorkspace.shared.open(url)
    }
    let launchSudoFn: F9LaunchSudoHelperFn = { sockPtr, uid, timeoutSecs in
        guard let sockPtr = sockPtr else { return false }
        return F9MacPlatform.launchSudoHelper(
            socketPath: String(cString: sockPtr),
            allowedUid: uid,
            idleTimeoutSecs: timeoutSecs
        )
    }
    let setClipboardFn: F9SetClipboardFn = { utf8Ptr, utf8Len in
        guard let utf8Ptr = utf8Ptr else { return false }
        let data = Data(bytes: utf8Ptr, count: utf8Len)
        guard let text = String(data: data, encoding: .utf8) else { return false }
        return F9MacPlatform.setClipboardText(text)
    }
    f9_register_open_with_callbacks(appsFn, openFn, revealFn)
    f9_register_keychain_callback(keychainFn, keychainStoreFn)
    f9_register_mac_fs_callbacks(trashFn, aliasFn, spotlightFn)
    f9_register_app_chooser_callbacks(chooseAppFn, openDefaultFn)
    f9_register_sudo_launcher_callback(launchSudoFn)
    f9_register_clipboard_callback(setClipboardFn)
    f9_register_notification_callback { titlePtr, titleLen, bodyPtr, bodyLen in
        guard let titlePtr = titlePtr, let bodyPtr = bodyPtr else { return }
        let title = String(decoding: UnsafeBufferPointer(start: titlePtr, count: titleLen), as: UTF8.self)
        let body = String(decoding: UnsafeBufferPointer(start: bodyPtr, count: bodyLen), as: UTF8.self)
        F9MacPlatform.sendDesktopNotification(title: title, body: body)
    }
    f9_register_get_clipboard_callback { destination, capacity in
        guard let text = F9MacPlatform.getClipboardText() else { return 0 }
        let size = text.utf8.count
        if let destination, size <= capacity {
            Data(text.utf8).copyBytes(to: destination, count: size)
        }
        return size
    }
}

func applyLaunchCli(runtime: OpaquePointer, args: [String], pipedData: Data?) {
    let cStrings: [UnsafeMutablePointer<CChar>?] = args.map { strdup($0) }
    defer {
        for ptr in cStrings {
            if let p = ptr { free(p) }
        }
    }
    cStrings.withUnsafeBufferPointer { argvBuf in
        let basePtr = UnsafePointer<UnsafePointer<CChar>?>(OpaquePointer(argvBuf.baseAddress))
        if let data = pipedData {
            data.withUnsafeBytes { rawBuf in
                let bytesPtr = rawBuf.bindMemory(to: UInt8.self).baseAddress
                _ = f9_runtime_apply_cli(runtime, basePtr, argvBuf.count, bytesPtr, data.count)
            }
        } else {
            _ = f9_runtime_apply_cli(runtime, basePtr, argvBuf.count, nil, 0)
        }
    }
}

// MARK: - Production AppDelegate with Native macOS Menu Bar & SwiftUI Config Windows

private weak var gActiveAppDelegate: F9AppDelegate?

final class F9AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate {
    /// When set, the app saves its own window as a PNG after it settles, then quits.
    static var liveWindowDumpPath: String?
    static var liveWindowDumpShowsTerminal = false

    private static let frameDefaultsKey = "F9MainWindowFrame"
    private let launchArgs: [String]
    private let pipedStdin: Data?
    private var window: NSWindow?
    private var consoleView: F9ConsoleView?
    private var runtime: OpaquePointer?
    private var configBridge: F9ConfigBridge?
    private var frames: FrameScheduler?
    private var lastGridGeneration: UInt64 = 0
    private let settingsController = F9SettingsWindowController()
    private let sitesController = F9SitesWindowController()
    private let userMenuController = F9UserMenuWindowController()
    private let aboutController = F9AboutWindowController()

    init(launchArgs: [String] = CommandLine.arguments, pipedStdin: Data? = nil) {
        self.launchArgs = launchArgs
        self.pipedStdin = pipedStdin
        super.init()
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSWindow.allowsAutomaticWindowTabbing = false
        gActiveAppDelegate = self
        registerNativeOpenWithCallbacks()
        f9_register_wake_callback {
            DispatchQueue.main.async { gActiveAppDelegate?.frames?.wake() }
        }
        f9_register_ui_action_callback { actionId in
            DispatchQueue.main.async {
                gActiveAppDelegate?.handleRustUiAction(actionId)
            }
        }
        let cols: UInt16 = 100
        let rows: UInt16 = 30
        let themesDir = resolveBundledThemesDir()
        guard let rt = f9_runtime_create_with_themes(cols, rows, themesDir) else {
            NSApp.terminate(nil)
            return
        }
        self.runtime = rt
        applyLaunchCli(runtime: rt, args: launchArgs, pipedData: pipedStdin)
        f9_runtime_start_shell(rt)

        let view = F9ConsoleView(runtime: rt, cols: Int(cols), rows: Int(rows))
        self.consoleView = view
        let bridge = F9ConfigBridge(runtime: rt, consoleView: view)
        self.configBridge = bridge
        bridge.followSystemAppearance()
        view.syncThemeAssets()

        let win = NSWindow(
            contentRect: view.frame,
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        win.title = "F9"
        win.tabbingMode = .disallowed
        win.contentView = view
        view.limitWindowSize()
        win.delegate = self
        win.setFrameAutosaveName("F9MainWindow")

        if let saved = UserDefaults.standard.string(forKey: Self.frameDefaultsKey) {
            let restored = NSRectFromString(saved)
            if restored.width >= 400 && restored.height >= 240 {
                win.setFrame(restored, display: true)
            } else {
                win.center()
            }
        } else {
            win.center()
        }

        setupMainMenu()
        win.makeFirstResponder(view)
        win.makeKeyAndOrderFront(nil)
        self.window = win
        if let dumpPath = Self.liveWindowDumpPath {
            if Self.liveWindowDumpShowsTerminal {
                DispatchQueue.main.asyncAfter(deadline: .now() + 2.5) {
                    _ = f9_runtime_send_key(rt, F9_KEY_CHAR, UInt32(UnicodeScalar("o").value), UInt8(F9_MOD_CONTROL))
                }
            }
            DispatchQueue.main.asyncAfter(deadline: .now() + 5) {
                let bounds = view.bounds
                var saved = false
                if let rep = view.bitmapImageRepForCachingDisplay(in: bounds) {
                    view.cacheDisplay(in: bounds, to: rep)
                    if let png = rep.representation(using: .png, properties: [:]) {
                        saved = (try? png.write(to: URL(fileURLWithPath: dumpPath))) != nil
                    }
                }
                fputs(saved ? "Saved live window to \(dumpPath)\n" : "FAIL: could not save live window\n", stderr)
                NSApp.terminate(nil)
            }
        }
        self.lastGridGeneration = f9_runtime_grid_view(rt).generation
        let frames = FrameScheduler { [weak self] in
            guard let self = self, let rt = self.runtime, let cv = self.consoleView else { return -1 }
            f9_runtime_step_frame(rt)
            let gen = f9_runtime_grid_view(rt).generation
            if gen != self.lastGridGeneration {
                self.lastGridGeneration = gen
                cv.needsDisplay = true
            }
            return f9_runtime_next_frame_delay_ms(rt)
        }
        self.frames = frames
        // Wakes from before this point found no scheduler.
        frames.wake()
        NSApp.activate(ignoringOtherApps: true)
        if WakeMeasurement.requested {
            WakeMeasurement.start(runtime: rt, view: view)
        }
    }

    private func handleRustUiAction(_ actionId: UInt32) {
        switch actionId {
        case F9_UI_ACTION_OPEN_SETTINGS:
            openSettingsWindow()
        case F9_UI_ACTION_OPEN_THEMES:
            openThemesWindow()
        case F9_UI_ACTION_OPEN_SITES:
            openSitesWindow()
        case F9_UI_ACTION_OPEN_USER_MENU:
            openUserMenuWindow()
        case F9_UI_ACTION_OPEN_ABOUT:
            openAboutWindow()
        case F9_UI_ACTION_QUIT:
            NSApp.terminate(nil)
        case F9_UI_ACTION_TOGGLE_MAXIMIZED:
            window?.zoom(nil)
        case F9_UI_ACTION_TOGGLE_FULLSCREEN:
            window?.toggleFullScreen(nil)
        default:
            break
        }
    }

    func windowDidMove(_ notification: Notification) {
        saveWindowGeometry()
    }

    func windowDidResize(_ notification: Notification) {
        saveWindowGeometry()
    }

    func windowDidResignKey(_ notification: Notification) {
        consoleView?.resetInputStateOnFocusLoss()
    }

    func windowDidBecomeKey(_ notification: Notification) {
        consoleView?.notifyFocusGained()
    }

    func chooseApplication(request: UInt64) {
        F9MacPlatform.chooseCustomApplication(attachedTo: window) { [weak self] path in
            guard let self = self, let rt = self.runtime else { return }
            if let path = path {
                f9_runtime_application_chosen(rt, request, path)
            } else {
                f9_runtime_application_chosen(rt, request, nil)
            }
            self.consoleView?.needsDisplay = true
        }
    }

    func applicationWillTerminate(_ notification: Notification) {
        f9_register_wake_callback(nil)
        frames?.stop()
        frames = nil
        saveWindowGeometry()
        f9_register_ui_action_callback(nil)
        gActiveAppDelegate = nil

        // Detach all AppKit/SwiftUI views and bridges BEFORE destroying F9Runtime,
        // because AppKit runs `_deallocHardCore:` / `_closeForTermination` after
        // `applicationWillTerminate(_:)`, triggering `setFrameSize(_:)` and `windowWillClose(_:)`.
        consoleView?.detachRuntime()
        configBridge?.detachRuntime()
        window?.delegate = nil
        window?.contentView = nil
        consoleView = nil
        configBridge = nil
        window = nil

        if let rt = runtime {
            runtime = nil
            f9_runtime_destroy(rt)
        }
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        mayQuit() ? .terminateNow : .terminateCancel
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        mayQuit()
    }

    /// When F9 has to ask first, shows the window that holds the question.
    private func mayQuit() -> Bool {
        guard let rt = runtime, !f9_runtime_request_quit(rt) else { return true }
        window?.deminiaturize(nil)
        window?.makeKeyAndOrderFront(nil)
        consoleView?.needsDisplay = true
        return false
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        true
    }

    private func saveWindowGeometry() {
        guard let frame = window?.frame else { return }
        UserDefaults.standard.set(NSStringFromRect(frame), forKey: Self.frameDefaultsKey)
    }

    private func setupMainMenu() {
        let mainMenu = NSMenu()

        // F9 Application Menu
        let appItem = NSMenuItem()
        let appMenu = NSMenu(title: "F9")
        let aboutItem = NSMenuItem(title: "About F9", action: #selector(openAboutWindow), keyEquivalent: "")
        aboutItem.target = self
        appMenu.addItem(aboutItem)
        appMenu.addItem(.separator())

        let settingsItem = NSMenuItem(title: "Settings…", action: #selector(openSettingsWindow), keyEquivalent: ",")
        settingsItem.target = self
        appMenu.addItem(settingsItem)

        let sitesItem = NSMenuItem(title: "Sites…", action: #selector(openSitesWindow), keyEquivalent: "s")
        sitesItem.keyEquivalentModifierMask = [.command, .shift]
        sitesItem.target = self
        appMenu.addItem(sitesItem)

        let userMenuItem = NSMenuItem(title: "User Menu…", action: #selector(openUserMenuWindow), keyEquivalent: "u")
        userMenuItem.keyEquivalentModifierMask = [.command, .shift]
        userMenuItem.target = self
        appMenu.addItem(userMenuItem)

        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "Hide F9", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h")
        let hideOthers = appMenu.addItem(withTitle: "Hide Others", action: #selector(NSApplication.hideOtherApplications(_:)), keyEquivalent: "h")
        hideOthers.keyEquivalentModifierMask = [.command, .option]
        appMenu.addItem(withTitle: "Show All", action: #selector(NSApplication.unhideAllApplications(_:)), keyEquivalent: "")
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "Quit F9", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        appItem.submenu = appMenu
        mainMenu.addItem(appItem)

        // Edit Menu (native responder chain for SwiftUI Config UI & F9 clipboard)
        let editItem = NSMenuItem()
        let editMenu = NSMenu(title: "Edit")
        editMenu.addItem(withTitle: "Undo", action: Selector(("undo:")), keyEquivalent: "z")
        let redo = editMenu.addItem(withTitle: "Redo", action: Selector(("redo:")), keyEquivalent: "z")
        redo.keyEquivalentModifierMask = [.command, .shift]
        editMenu.addItem(.separator())
        editMenu.addItem(withTitle: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        editMenu.addItem(withTitle: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        editMenu.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        editMenu.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        editItem.submenu = editMenu
        mainMenu.addItem(editItem)

        // Window Menu
        let windowItem = NSMenuItem()
        let windowMenu = NSMenu(title: "Window")
        windowMenu.addItem(withTitle: "Minimize", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        windowMenu.addItem(withTitle: "Zoom", action: #selector(NSWindow.performZoom(_:)), keyEquivalent: "")
        windowMenu.addItem(.separator())
        windowMenu.addItem(withTitle: "Bring All to Front", action: #selector(NSApplication.arrangeInFront(_:)), keyEquivalent: "")
        windowItem.submenu = windowMenu
        mainMenu.addItem(windowItem)

        NSApp.mainMenu = mainMenu
        NSApp.windowsMenu = windowMenu
    }

    @objc private func openAboutWindow() {
        guard let bridge = configBridge else { return }
        aboutController.show(bridge: bridge)
    }

    @objc private func openSettingsWindow() {
        guard let bridge = configBridge else { return }
        settingsController.show(bridge: bridge, initialTab: .system)
    }

    @objc private func openThemesWindow() {
        guard let bridge = configBridge else { return }
        settingsController.show(bridge: bridge, initialTab: .themes)
    }

    @objc private func openSitesWindow() {
        guard let bridge = configBridge else { return }
        sitesController.show(bridge: bridge)
    }

    @objc private func openUserMenuWindow() {
        guard let bridge = configBridge else { return }
        userMenuController.show(bridge: bridge)
    }
}

@main
enum F9AppMain {
    static func main() {
        let args = CommandLine.arguments
        var appArgs = args

        var i = 1
        while i < args.count {
            if args[i] == "--dump-live-window" || args[i] == "--dump-live-window-terminal", i + 1 < args.count {
                F9AppDelegate.liveWindowDumpPath = args[i + 1]
                F9AppDelegate.liveWindowDumpShowsTerminal = args[i] == "--dump-live-window-terminal"
                appArgs.removeSubrange(i...(i + 1))
                i += 2
            } else {
                i += 1
            }
        }

        WakeMeasurement.requested = args.contains("--measure-wake")
        appArgs.removeAll { $0 == "--measure-wake" }

        if let status = runRequestedSelfTest(args) {
            exit(status)
        }

        let stdinPiped = isatty(STDIN_FILENO) == 0 && (args.contains("-") || args.contains("-v") || args.contains("-e"))
        let pipedData: Data? = stdinPiped ? FileHandle.standardInput.readDataToEndOfFile() : nil

        let app = NSApplication.shared
        NSWindow.allowsAutomaticWindowTabbing = false
        app.setActivationPolicy(.regular)
        let delegate = F9AppDelegate(launchArgs: appArgs, pipedStdin: pipedData)
        app.delegate = delegate
        app.run()
    }
}
