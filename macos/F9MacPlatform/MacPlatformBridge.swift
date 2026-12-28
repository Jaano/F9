import AppKit
import CoreFoundation
import CoreServices
import Foundation
import Network
import Security
import UserNotifications

/// Statically linked macOS-only platform adapters (`F9MacPlatform`).
/// Built directly on native Apple frameworks with zero Objective-C++ glue.
public enum F9MacPlatform {
    public static let keychainService = "space.rosin.f9"

    public static func osVersionSummary() -> String {
        let v = ProcessInfo.processInfo.operatingSystemVersion
        return "macOS \(v.majorVersion).\(v.minorVersion).\(v.patchVersion)"
    }

    // MARK: - Trash & Finder Alias

    /// Moves an item to the native macOS Trash, returning the resulting Trash URL path.
    public static func trashItem(atPath path: String) throws -> String {
        let srcURL = URL(fileURLWithPath: path)
        var resulting: NSURL?
        try FileManager.default.trashItem(at: srcURL, resultingItemURL: &resulting)
        return resulting?.path ?? ""
    }

    /// Creates a native macOS Finder Alias bookmark file at `aliasPath` pointing to `targetPath`.
    public static func createFinderAlias(targetPath: String, aliasPath: String) throws {
        let targetURL = URL(fileURLWithPath: targetPath)
        let aliasURL = URL(fileURLWithPath: aliasPath)
        let bookmark = try targetURL.bookmarkData(
            options: [.suitableForBookmarkFile],
            includingResourceValuesForKeys: nil,
            relativeTo: nil
        )
        try URL.writeBookmarkData(bookmark, to: aliasURL)
    }

    /// Resolves a macOS Finder Alias bookmark file back to its target filesystem path.
    public static func resolveFinderAlias(aliasPath: String) throws -> String {
        let aliasURL = URL(fileURLWithPath: aliasPath)
        let bookmark = try URL.bookmarkData(withContentsOf: aliasURL)
        var isStale = false
        let resolved = try URL(
            resolvingBookmarkData: bookmark,
            options: [.withoutUI, .withoutMounting],
            relativeTo: nil,
            bookmarkDataIsStale: &isStale
        )
        return resolved.path
    }

    // MARK: - Clipboard & Notifications

    public static func getClipboardText() -> String? {
        NSPasteboard.general.string(forType: .string)
    }

    public static func setClipboardText(_ text: String) -> Bool {
        let pb = NSPasteboard.general
        pb.clearContents()
        return pb.setString(text, forType: .string)
    }

    public static func setClipboardFilePaths(_ paths: [String]) -> Bool {
        let pb = NSPasteboard.general
        pb.clearContents()
        let urls = paths.map { NSURL(fileURLWithPath: $0) }
        return pb.writeObjects(urls)
    }

    public static func sendDesktopNotification(title: String, body: String) {
        let center = UNUserNotificationCenter.current()
        center.requestAuthorization(options: [.alert, .sound]) { _, _ in }
        let content = UNMutableNotificationContent()
        content.title = title
        content.body = body
        let request = UNNotificationRequest(
            identifier: UUID().uuidString,
            content: content,
            trigger: nil
        )
        center.add(request, withCompletionHandler: nil)
    }

    // MARK: - Keychain (NetFS Secrets)

    public static func keychainStore(account: String, secret: String, service: String = keychainService) -> OSStatus {
        guard let data = secret.data(using: .utf8) else { return errSecParam }
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
        SecItemDelete(query as CFDictionary)
        var addQuery = query
        addQuery[kSecValueData as String] = data
        addQuery[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlocked
        return SecItemAdd(addQuery as CFDictionary, nil)
    }

    public static func keychainRead(account: String, service: String = keychainService) -> String? {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecReturnData as String: true,
            kSecMatchLimit as String: kSecMatchLimitOne,
        ]
        var result: AnyObject?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        guard status == errSecSuccess, let data = result as? Data else { return nil }
        return String(data: data, encoding: .utf8)
    }

    @discardableResult
    public static func keychainDelete(account: String, service: String = keychainService) -> OSStatus {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
        return SecItemDelete(query as CFDictionary)
    }

    // MARK: - LaunchServices ("Open With" & Reveal in Finder)

    public static func applicationsForFile(path: String) -> [String] {
        let url = URL(fileURLWithPath: path)
        return NSWorkspace.shared.urlsForApplications(toOpen: url).map(\.path)
    }

    public static func openFiles(_ paths: [String], withApplicationAtPath appPath: String) -> Bool {
        guard !paths.isEmpty else { return false }
        let urls = paths.map { URL(fileURLWithPath: $0) }
        let appURL = URL(fileURLWithPath: appPath)
        let config = NSWorkspace.OpenConfiguration()
        NSWorkspace.shared.open(urls, withApplicationAt: appURL, configuration: config, completionHandler: nil)
        return true
    }

    /// Shows the application picker and returns at once; `completion` gets `nil` if nothing is picked.
    public static func chooseCustomApplication(
        attachedTo window: NSWindow?,
        completion: @escaping (String?) -> Void
    ) {
        let panel = NSOpenPanel()
        panel.title = "Choose Application"
        panel.allowedContentTypes = [.applicationBundle]
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        panel.directoryURL = URL(fileURLWithPath: "/Applications")
        let finish: (NSApplication.ModalResponse) -> Void = { response in
            completion(response == .OK ? panel.url?.path : nil)
        }
        if let window {
            panel.beginSheetModal(for: window, completionHandler: finish)
        } else {
            panel.begin(completionHandler: finish)
        }
    }

    public static func revealInFinder(paths: [String]) {
        let urls = paths.map { URL(fileURLWithPath: $0) }
        NSWorkspace.shared.activateFileViewerSelecting(urls)
    }

    // MARK: - Spotlight (MDQuery)

    /// Executes a synchronous Spotlight `MDQuery` scoped to `scopeDirectory`.
    public static func spotlightSearch(queryString: String, scopeDirectory: String, maxResults: Int = 200) -> [String] {
        guard let query = MDQueryCreate(kCFAllocatorDefault, queryString as CFString, nil, nil) else {
            return []
        }
        let scopes = [scopeDirectory as CFString] as CFArray
        MDQuerySetSearchScope(query, scopes, 0)
        MDQuerySetMaxCount(query, maxResults)

        let ok = MDQueryExecute(query, CFOptionFlags(kMDQuerySynchronous.rawValue))
        guard ok else { return [] }

        let count = MDQueryGetResultCount(query)
        var results: [String] = []
        results.reserveCapacity(min(count, maxResults))
        for i in 0..<min(count, maxResults) {
            guard let raw = MDQueryGetResultAtIndex(query, i) else { continue }
            let item = Unmanaged<MDItem>.fromOpaque(raw).takeUnretainedValue()
            if let path = MDItemCopyAttribute(item, kMDItemPath) as? String {
                results.append(path)
            }
        }
        return results
    }

    // MARK: - Local Network Authorization Probe

    /// Probes macOS Local Network authorization asynchronously with a short timeout.
    public static func probeLocalNetworkAccess(timeoutSeconds: Double = 1.0) -> Bool {
        let params = NWParameters()
        params.includePeerToPeer = true
        let browser = NWBrowser(for: .bonjour(type: "_ssh._tcp", domain: nil), using: params)
        let queue = DispatchQueue(label: "space.rosin.f9.localnet-probe")
        let sem = DispatchSemaphore(value: 0)
        var allowed = true

        browser.stateUpdateHandler = { state in
            switch state {
            case .ready:
                allowed = true
                sem.signal()
            case .failed, .waiting:
                allowed = false
                sem.signal()
            default:
                break
            }
        }
        browser.start(queue: queue)
        _ = sem.wait(timeout: .now() + timeoutSeconds)
        browser.cancel()
        return allowed
    }

    // MARK: - CoreFoundation Legacy Codepage Conversion

    /// Decodes raw bytes from a Windows/DOS codepage (e.g., 1251, 1252, 866, 437) into UTF-8 String.
    public static func decodeCodepage(_ bytes: [UInt8], codepage: UInt32) -> String? {
        let cfEnc = CFStringConvertWindowsCodepageToEncoding(codepage)
        guard cfEnc != kCFStringEncodingInvalidId else { return nil }
        return bytes.withUnsafeBufferPointer { buf -> String? in
            guard let base = buf.baseAddress else { return "" }
            guard let cfStr = CFStringCreateWithBytes(
                kCFAllocatorDefault,
                base,
                buf.count,
                cfEnc,
                false
            ) else {
                return nil
            }
            return cfStr as String
        }
    }

    /// Encodes a UTF-8 String into raw bytes of a Windows/DOS codepage via `CFString`.
    public static func encodeCodepage(_ text: String, codepage: UInt32) -> [UInt8]? {
        let cfEnc = CFStringConvertWindowsCodepageToEncoding(codepage)
        guard cfEnc != kCFStringEncodingInvalidId else { return nil }
        let cfStr = text as CFString
        let range = CFRange(location: 0, length: CFStringGetLength(cfStr))
        var needed: CFIndex = 0
        let converted = CFStringGetBytes(cfStr, range, cfEnc, 0x3F, false, nil, 0, &needed)
        guard converted == range.length else { return nil }
        var out = [UInt8](repeating: 0, count: needed)
        out.withUnsafeMutableBufferPointer { buf in
            _ = CFStringGetBytes(cfStr, range, cfEnc, 0x3F, false, buf.baseAddress, needed, &needed)
        }
        return out
    }

    // MARK: - macOS Administrator Elevation (`f9_sudoapp`)

    /// Resolves the bundled `f9_sudoapp` helper adjacent to the running `f9` executable.
    public static func resolveSudoHelperPath() -> String? {
        let fm = FileManager.default
        if let exeURL = Bundle.main.executableURL {
            let candidate = exeURL.deletingLastPathComponent().appendingPathComponent("f9_sudoapp").path
            if fm.isExecutableFile(atPath: candidate) {
                return candidate
            }
        }
        if let arg0 = CommandLine.arguments.first {
            let resolved = URL(fileURLWithPath: arg0).resolvingSymlinksInPath()
            let candidate = resolved.deletingLastPathComponent().appendingPathComponent("f9_sudoapp").path
            if fm.isExecutableFile(atPath: candidate) {
                return candidate
            }
        }
        return nil
    }

    private static func shellSingleQuote(_ value: String) -> String {
        "'" + value.replacingOccurrences(of: "'", with: "'\\''") + "'"
    }

    private static func appleScriptEscape(_ value: String) -> String {
        value
            .replacingOccurrences(of: "\\", with: "\\\\")
            .replacingOccurrences(of: "\"", with: "\\\"")
    }

    private static let sudoHelperIdentifier = "space.rosin.f9.sudoapp"

    private static func signingInformation(_ code: SecStaticCode) -> [String: Any]? {
        var information: CFDictionary?
        let flags = SecCSFlags(rawValue: kSecCSSigningInformation)
        guard SecCodeCopySigningInformation(code, flags, &information) == errSecSuccess else {
            return nil
        }
        return information as? [String: Any]
    }

    /// The team that signed this app; nil for ad hoc and unsigned builds.
    private static func ownTeamIdentifier() -> String? {
        var code: SecCode?
        var staticCode: SecStaticCode?
        guard SecCodeCopySelf([], &code) == errSecSuccess, let code,
              SecCodeCopyStaticCode(code, [], &staticCode) == errSecSuccess, let staticCode else {
            return nil
        }
        return signingInformation(staticCode)?[kSecCodeInfoTeamIdentifier as String] as? String
    }

    /// Returns the code directory hash of the helper at `path` when its signature holds: intact,
    /// and from this app's team in signed builds.
    public static func verifiedSudoHelperHash(path: String) -> String? {
        var code: SecStaticCode?
        let url = URL(fileURLWithPath: path) as CFURL
        guard SecStaticCodeCreateWithPath(url, [], &code) == errSecSuccess, let code else {
            return nil
        }
        var requirement: SecRequirement?
        if let team = ownTeamIdentifier() {
            let text = "identifier \"\(sudoHelperIdentifier)\" and anchor apple generic "
                + "and certificate leaf[subject.OU] = \"\(team)\""
            guard SecRequirementCreateWithString(text as CFString, [], &requirement) == errSecSuccess else {
                return nil
            }
        }
        let flags = SecCSFlags(rawValue: kSecCSStrictValidate)
        guard SecStaticCodeCheckValidity(code, flags, requirement) == errSecSuccess,
              let hash = signingInformation(code)?[kSecCodeInfoUnique as String] as? Data else {
            return nil
        }
        return hash.map { String(format: "%02x", $0) }.joined()
    }

    /// This process as its audit token names it: PID and image version.
    private static func ownProcessIdentity() -> (pid: Int32, version: UInt32)? {
        var token = audit_token_t()
        var count = mach_msg_type_number_t(MemoryLayout<audit_token_t>.size / MemoryLayout<natural_t>.size)
        let status = withUnsafeMutablePointer(to: &token) { pointer in
            pointer.withMemoryRebound(to: integer_t.self, capacity: Int(count)) {
                task_info(mach_task_self_, task_flavor_t(TASK_AUDIT_TOKEN), $0, &count)
            }
        }
        guard status == KERN_SUCCESS else { return nil }
        return (Int32(bitPattern: token.val.5), token.val.7)
    }

    /// The `sh` command that starts the helper for this process. It runs a copy that only its
    /// launcher can change, after checking it against the verified hash, so that nothing can
    /// swap the program between the check and the start. It must not use `nohup`, which fails
    /// in the administrator shell and then runs nothing.
    public static func sudoHelperCommand(
        socketPath: String,
        allowedUid: UInt32,
        idleTimeoutSecs: UInt32
    ) -> String? {
        guard !socketPath.isEmpty,
              !socketPath.contains("\0"),
              !socketPath.contains("\n"),
              !socketPath.contains("\r"),
              let helperPath = resolveSudoHelperPath(),
              !helperPath.contains("\n"),
              !helperPath.contains("\r"),
              let hash = verifiedSudoHelperHash(path: helperPath),
              let client = ownProcessIdentity() else {
            return nil
        }
        let arguments = [
            "--socket", shellSingleQuote(socketPath),
            "--allow-uid", "\(allowedUid)",
            "--client-pid", "\(client.pid)",
            "--client-version", "\(client.version)",
            "--idle-timeout", "\(idleTimeoutSecs)",
        ].joined(separator: " ")
        let requirement = shellSingleQuote("=cdhash H\"\(hash)\"")
        return "d=$(/usr/bin/mktemp -d /private/var/tmp/f9-sudo.XXXXXXXX) || exit 1; "
            + "/bin/cp \(shellSingleQuote(helperPath)) \"$d/f9_sudoapp\" && "
            + "/usr/bin/codesign --verify --strict --test-requirement=\(requirement) \"$d/f9_sudoapp\" "
            + "|| { /bin/rm -rf \"$d\"; exit 1; }; "
            + "/bin/sh -c 'trap \"\" HUP; \"$0\" \"$@\"; /bin/rm -rf \"${0%/*}\"' "
            + "\"$d/f9_sudoapp\" \(arguments) >/dev/null 2>&1 </dev/null &"
    }

    private static func succeeds(_ executable: String, _ arguments: [String]) -> Bool {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: executable)
        process.arguments = arguments
        process.standardOutput = Pipe()
        process.standardError = Pipe()
        do {
            try process.run()
        } catch {
            return false
        }
        process.waitUntilExit()
        return process.terminationStatus == 0
    }

    /// Waits up to 5 seconds for the helper to bind its socket and hand it to this user.
    private static func waitForSudoSocket(_ socketPath: String) -> Bool {
        let deadline = Date().addingTimeInterval(5.0)
        while Date() < deadline {
            if FileManager.default.isWritableFile(atPath: socketPath) {
                return true
            }
            Thread.sleep(forTimeInterval: 0.05)
        }
        return FileManager.default.isWritableFile(atPath: socketPath)
    }

    /// Launches `f9_sudoapp` with macOS administrator privileges via the native macOS
    /// authorization prompt and waits for its Unix domain socket. Call off the main thread:
    /// it blocks while the prompt is open. Returns `false` when nothing was authorized.
    public static func launchSudoHelper(
        socketPath: String,
        allowedUid: UInt32,
        idleTimeoutSecs: UInt32
    ) -> Bool {
        guard let command = sudoHelperCommand(
            socketPath: socketPath,
            allowedUid: allowedUid,
            idleTimeoutSecs: idleTimeoutSecs
        ) else {
            return false
        }

        let sockDir = (socketPath as NSString).deletingLastPathComponent
        try? FileManager.default.createDirectory(
            atPath: sockDir,
            withIntermediateDirectories: true,
            attributes: [.posixPermissions: 0o700]
        )
        try? FileManager.default.removeItem(atPath: socketPath)

        let script = "do shell script \"\(appleScriptEscape(command))\" with administrator privileges with prompt \"F9 requires administrator privileges to run file operations and the shell as root.\""
        let prompt = Process()
        prompt.executableURL = URL(fileURLWithPath: "/usr/bin/osascript")
        prompt.arguments = ["-e", script]
        prompt.standardOutput = Pipe()
        prompt.standardError = Pipe()
        do {
            try prompt.run()
        } catch {
            return false
        }
        // The socket is enough: `osascript` can take long to end after starting the helper.
        while prompt.isRunning {
            if FileManager.default.isWritableFile(atPath: socketPath) {
                return true
            }
            Thread.sleep(forTimeInterval: 0.05)
        }
        guard prompt.terminationStatus == 0 else { return false }
        // A helper that never shows up is reported by the caller's failed connection.
        _ = waitForSudoSocket(socketPath)
        return true
    }

    /// Sends one request to a helper from this process and returns its answer.
    private static func askSudoHelper(socketPath: String, request: String) -> String? {
        let descriptor = socket(AF_UNIX, SOCK_STREAM, 0)
        guard descriptor >= 0 else { return nil }
        defer { close(descriptor) }
        var address = sockaddr_un()
        address.sun_family = sa_family_t(AF_UNIX)
        let path = Array(socketPath.utf8)
        guard path.count < MemoryLayout.size(ofValue: address.sun_path) else { return nil }
        withUnsafeMutableBytes(of: &address.sun_path) { $0.copyBytes(from: path) }
        let connected = withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                connect(descriptor, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        guard connected == 0 else { return nil }
        let payload = Array(request.utf8)
        let frame = withUnsafeBytes(of: UInt32(payload.count).bigEndian, Array.init) + payload
        guard write(descriptor, frame, frame.count) == frame.count else { return nil }
        var answer = [UInt8](repeating: 0, count: 4096)
        let count = read(descriptor, &answer, answer.count)
        guard count > 4 else { return nil }
        return String(bytes: answer[4..<count], encoding: .utf8)
    }

    private static func testSudoHelper(in directory: URL) throws -> Bool {
        let fm = FileManager.default
        guard let helper = resolveSudoHelperPath(), verifiedSudoHelperHash(path: helper) != nil else {
            fputs("FAIL: the bundled helper does not pass its signature check\n", stderr)
            return false
        }
        var bytes = try Data(contentsOf: URL(fileURLWithPath: helper))
        bytes[bytes.count / 3] ^= 0xFF
        let tampered = directory.appendingPathComponent("tampered")
        try bytes.write(to: tampered)
        guard verifiedSudoHelperHash(path: tampered.path) == nil else {
            fputs("FAIL: a changed helper passes the signature check\n", stderr)
            return false
        }

        let socketPath = directory.appendingPathComponent("h.sock").path
        guard let command = sudoHelperCommand(socketPath: socketPath, allowedUid: getuid(), idleTimeoutSecs: 60),
              succeeds("/bin/sh", ["-c", command]),
              waitForSudoSocket(socketPath) else {
            fputs("FAIL: the verified helper did not start\n", stderr)
            return false
        }
        let own = askSudoHelper(socketPath: socketPath, request: #"{"op":"ping"}"#) ?? ""
        let other = Process()
        other.executableURL = URL(fileURLWithPath: "/bin/sh")
        other.arguments = ["-c", #"printf '\000\000\000\015{"op":"ping"}' | /usr/bin/nc -U "$0""#, socketPath]
        let output = Pipe()
        other.standardOutput = output
        try other.run()
        let refusal = String(decoding: output.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
        other.waitUntilExit()
        _ = askSudoHelper(socketPath: socketPath, request: #"{"op":"shutdown"}"#)
        guard own.contains("pong") else {
            fputs("FAIL: the helper did not answer this app: \(own)\n", stderr)
            return false
        }
        guard refusal.contains("unauthorized") else {
            fputs("FAIL: the helper answered another process: \(refusal)\n", stderr)
            return false
        }
        let deadline = Date().addingTimeInterval(2.0)
        while fm.fileExists(atPath: socketPath), Date() < deadline {
            Thread.sleep(forTimeInterval: 0.05)
        }
        print("PASS: Elevation helper signature check, verified launch and caller check")
        return true
    }

    // MARK: - Live Self-Test Suite

    public static func runIntegrationSelfTests(includeKeychain: Bool = true) -> Int32 {
        let fm = FileManager.default
        let tmpDir = URL(fileURLWithPath: NSTemporaryDirectory())
            .appendingPathComponent("f9-mac-platform-test-\(ProcessInfo.processInfo.processIdentifier)")
        try? fm.removeItem(at: tmpDir)
        do {
            try fm.createDirectory(at: tmpDir, withIntermediateDirectories: true)
            defer { try? fm.removeItem(at: tmpDir) }

            // 1. Finder Alias create + resolve round-trip
            let targetFile = tmpDir.appendingPathComponent("alias-target.txt")
            let aliasFile = tmpDir.appendingPathComponent("alias-link")
            try "F9 Finder Alias test".write(to: targetFile, atomically: true, encoding: .utf8)
            try createFinderAlias(targetPath: targetFile.path, aliasPath: aliasFile.path)
            let resolved = try resolveFinderAlias(aliasPath: aliasFile.path)
            guard URL(fileURLWithPath: resolved).standardizedFileURL == targetFile.standardizedFileURL else {
                fputs("FAIL: Finder Alias resolved to \(resolved), expected \(targetFile.path)\n", stderr)
                return 1
            }
            print("PASS: Finder Alias create + resolve (\(resolved))")

            // 2. Native macOS Trash (move file to Trash and clean up trashed copy)
            let trashTarget = tmpDir.appendingPathComponent("f9-trash-test-\(UUID().uuidString).txt")
            try "trash me".write(to: trashTarget, atomically: true, encoding: .utf8)
            let trashedPath = try trashItem(atPath: trashTarget.path)
            guard !fm.fileExists(atPath: trashTarget.path), !trashedPath.isEmpty else {
                fputs("FAIL: Trash did not move \(trashTarget.path)\n", stderr)
                return 1
            }
            try? fm.removeItem(atPath: trashedPath)
            print("PASS: Native macOS Trash (\(trashedPath))")

            // 3. CoreFoundation legacy codepage round-trip (CP1251 Cyrillic + CP866)
            let sample = "Привет F9"
            guard let cp1251 = encodeCodepage(sample, codepage: 1251),
                  let decoded1251 = decodeCodepage(cp1251, codepage: 1251),
                  decoded1251 == sample else {
                fputs("FAIL: CFString CP1251 round-trip mismatch\n", stderr)
                return 1
            }
            guard let cp866 = encodeCodepage(sample, codepage: 866),
                  let decoded866 = decodeCodepage(cp866, codepage: 866),
                  decoded866 == sample else {
                fputs("FAIL: CFString CP866 round-trip mismatch\n", stderr)
                return 1
            }
            print("PASS: CFString legacy codepages (CP1251 + CP866 round-trip)")

            // 4. LaunchServices app discovery
            let apps = applicationsForFile(path: targetFile.path)
            guard !apps.isEmpty else {
                fputs("FAIL: LaunchServices returned zero apps for .txt\n", stderr)
                return 1
            }
            print("PASS: LaunchServices discovered \(apps.count) apps for .txt")

            // 5. Spotlight MDQuery execution against /Applications
            let hits = spotlightSearch(queryString: "kMDItemContentType == 'com.apple.application-bundle'", scopeDirectory: "/Applications", maxResults: 10)
            print("PASS: Spotlight MDQuery executed (\(hits.count) results in /Applications)")

            // 6. Keychain store / read / delete round-trip
            if includeKeychain {
                let testAccount = "f9-self-test-\(UUID().uuidString)"
                let testSecret = "s3cr3t-f9-roundtrip"
                let st = keychainStore(account: testAccount, secret: testSecret)
                if st == errSecSuccess {
                    let readBack = keychainRead(account: testAccount)
                    keychainDelete(account: testAccount)
                    guard readBack == testSecret else {
                        fputs("FAIL: Keychain read mismatch\n", stderr)
                        return 1
                    }
                    print("PASS: Keychain store + read + delete round-trip")
                } else {
                    fputs("FAIL: Keychain SecItemAdd returned OSStatus \(st)\n", stderr)
                    return 1
                }
            }

            guard try testSudoHelper(in: tmpDir) else {
                return 1
            }

            return 0
        } catch {
            fputs("FAIL: F9MacPlatform self-test threw \(error)\n", stderr)
            return 1
        }
    }
}

// MARK: - C-ABI Exports for Statically Linked Rust `f9-platform`

@_cdecl("f9_mac_trash_item")
public func f9_mac_trash_item(_ cPath: UnsafePointer<CChar>?) -> Int32 {
    guard let cPath else { return -1 }
    let path = String(cString: cPath)
    do {
        _ = try F9MacPlatform.trashItem(atPath: path)
        return 0
    } catch {
        return -1
    }
}

@_cdecl("f9_mac_create_alias")
public func f9_mac_create_alias(
    _ cTarget: UnsafePointer<CChar>?,
    _ cAlias: UnsafePointer<CChar>?
) -> Int32 {
    guard let cTarget, let cAlias else { return -1 }
    do {
        try F9MacPlatform.createFinderAlias(
            targetPath: String(cString: cTarget),
            aliasPath: String(cString: cAlias)
        )
        return 0
    } catch {
        return -1
    }
}
