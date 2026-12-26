// AIUsageBar — native SwiftUI menu bar app for ai-usagebar.
//
// A macOS-native counterpart to the GNOME Shell extension and Waybar widget.
// It shows weekly, optional model-specific, and optional
// extra-usage ($) windows in the menu bar with a native dropdown built from
// SwiftUI `Gauge`s — not Unicode text bars. Data still comes from the Rust
// `ai-usagebar` binary (same vendor/OAuth/Keychain logic), so this file is a
// thin, fully native UI over the proven engine.
//
// Build:  swiftc -O -parse-as-library AIUsageBar.swift -o ai-usagebar-menubar
//         (needs the Xcode command-line tools: `xcode-select --install`)
// Run:    ./ai-usagebar-menubar &      (or ./install-agent.sh for login start)
// macOS:  13+ (Ventura) — MenuBarExtra + Gauge are 13.0 APIs.
//
// First, on the Mac: run `claude` once so the OAuth creds land in the login
// Keychain — ai-usagebar reads them there (src/anthropic/keychain.rs).

import SwiftUI
import AppKit
import Darwin
import ServiceManagement

// ─── Settings (persisted in UserDefaults; edit in Preferences) ───────────
let DEF = UserDefaults.standard

let SETTINGS_DEFAULTS: [String: Any] = [
    "vendor": "anthropic",
    "interval": 30.0,
    "showWeekly": true,
    "showSonnet": true,
    "showModelQuotas": true,
    "showBreakdown": true,
    "showExtra": false,
    "colorLow": "#98c379",
    "colorMid": "#e5c07b",
    "colorHigh": "#d19a66",
    "colorCritical": "#e06c75",
    "binaryPath": "",
]

let intervalRange = 5.0...3600.0

func refreshInterval(_ value: Double) -> Double {
    guard value.isFinite, value > 0 else { return 30 }
    return min(max(value, intervalRange.lowerBound), intervalRange.upperBound)
}

// ─── Color helpers ───────────────────────────────────────────────────────
func nsHexColor(_ hex: String) -> NSColor {
    var s = hex
    if s.hasPrefix("#") { s.removeFirst() }
    guard s.count == 6, let v = UInt32(s, radix: 16) else { return .labelColor }
    return NSColor(srgbRed: CGFloat((v >> 16) & 0xff) / 255.0,
                   green: CGFloat((v >> 8) & 0xff) / 255.0,
                   blue: CGFloat(v & 0xff) / 255.0,
                   alpha: 1.0)
}

// Severity → Color, mirroring the GNOME extension thresholds
// (≥90 critical, ≥75 high, ≥50 mid, else low).
func severityColor(_ pct: Int, low: String, mid: String, high: String, critical: String) -> Color {
    let hex: String
    if pct >= 90 { hex = critical }
    else if pct >= 75 { hex = high }
    else if pct >= 50 { hex = mid }
    else { hex = low }
    return Color(nsColor: nsHexColor(hex))
}

// ─── Data model ──────────────────────────────────────────────────────────
struct Window: Equatable { let pct: Int; let reset: String }
struct Snapshot: Equatable {
    let vendor: String
    let plan: String
    let weekly: Window
    let monthly: Window?
    let sonnet: Window?
    let fable: Window?
    let modelQuotas: [ModelQuota]
    let weeklyBreakdown: [Share]
    let extra: Extra?
    let codeReview: Window?
    let creditBalance: String?
    struct ModelQuota: Equatable, Identifiable {
        var id: String { name }
        let name: String
        let window: Window
    }
    struct Extra: Equatable { let pct: Int; let spent: String; let limit: String }
    /// One product's slice of the weekly window (Claude Code, Claude Duet, …).
    struct Share: Equatable, Identifiable {
        var id: String { key }
        let key: String
        let name: String
        let sharePct: Int
        let limitPct: Int
    }

}

func vendorDisplayName(_ vendor: String) -> String {
    switch vendor {
    case "anthropic": return "Claude"
    case "openai": return "Codex"
    case "zai": return "Z.AI"
    case "openrouter": return "OpenRouter"
    case "deepseek": return "DeepSeek"
    case "opencode": return "OpenCode Go"
    default: return vendor
    }
}

func stripMarkup(_ s: String) -> String {
    s.replacingOccurrences(of: "<[^>]*>", with: "", options: .regularExpression)
}

func countdown(_ iso: String?) -> String {
    guard let iso, !iso.isEmpty else { return "" }
    let formatter = ISO8601DateFormatter()
    formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
    let date = formatter.date(from: iso) ?? ISO8601DateFormatter().date(from: iso)
    guard let date else { return "" }
    let seconds = max(0, Int(date.timeIntervalSinceNow))
    let days = seconds / 86400
    let hours = (seconds % 86400) / 3600
    let minutes = (seconds % 3600) / 60
    if days > 0 { return "\(days)d \(hours)h" }
    if hours > 0 { return "\(hours)h \(minutes)m" }
    return "\(minutes)m"
}

private func parseSnapshot(_ snap: [String: Any], vendor: String) -> Snapshot? {
    func int(_ value: Any?) -> Int? {
        if let i = value as? Int { return i }
        if let n = value as? NSNumber { return n.intValue }
        if let s = value as? String { return Int(s) }
        return nil
    }
    func window(_ dict: [String: Any]?) -> Window? {
        guard let dict else { return nil }
        return Window(pct: int(dict["utilization_pct"]) ?? 0,
                      reset: countdown(dict["resets_at"] as? String))
    }

    guard let weekly = window(snap["weekly"] as? [String: Any]) else { return nil }

    let modelQuotas = (snap["model_quotas"] as? [[String: Any]] ?? []).compactMap { quota -> Snapshot.ModelQuota? in
        guard let name = quota["name"] as? String,
              !name.trimmingCharacters(in: .whitespaces).isEmpty,
              let w = window(quota["window"] as? [String: Any]) else { return nil }
        return Snapshot.ModelQuota(name: name, window: w)
    }

    let weeklyBreakdown = (snap["weekly_breakdown"] as? [[String: Any]] ?? []).compactMap { row -> Snapshot.Share? in
        guard let name = row["name"] as? String,
              !name.trimmingCharacters(in: .whitespaces).isEmpty else { return nil }
        return Snapshot.Share(key: row["key"] as? String ?? name,
                              name: name,
                              sharePct: int(row["share_pct"]) ?? 0,
                              limitPct: int(row["limit_pct"]) ?? 0)
    }

    let extraDict = snap["extra"] as? [String: Any]
    let extra = extraDict.flatMap { e -> Snapshot.Extra? in
        guard let pct = int(e["utilization_pct"]) else { return nil }
        return Snapshot.Extra(pct: pct,
                              spent: e["spent"] as? String ?? "",
                              limit: e["limit"] as? String ?? "")
    }

    let creditsDict = snap["credits"] as? [String: Any]
    let creditBalance = creditsDict?["balance"] as? String
    let creditBalanceCleaned = creditBalance?.isEmpty == true ? nil : creditBalance

    return Snapshot(vendor: vendor,
                    plan: snap["plan"] as? String ?? "",
                    weekly: weekly,
                    monthly: window(snap["monthly"] as? [String: Any]),
                    sonnet: window(snap["sonnet"] as? [String: Any]),
                    fable: window(snap["fable"] as? [String: Any]),
                    modelQuotas: modelQuotas,
                    weeklyBreakdown: weeklyBreakdown,
                    extra: extra,
                    codeReview: window(snap["code_review"] as? [String: Any]),
                    creditBalance: creditBalanceCleaned)
}

enum EngineReading: Equatable {
    case snapshot(Snapshot, staleAge: Int?)
    case unavailable(String)
    case credentialsError
    case keychainRequired

    private static let staleLifetime = 120

    private struct Metadata: Decodable {
        struct Failure: Decodable { let status: Int }

        let vendor: String?
        let stale: Bool?
        let cacheAgeSeconds: Int?
        let sessionVerified: Bool?
        let clearSnapshot: Bool?
        let credentialsError: Bool?
        let keychainRequired: Bool?
        let lastError: Failure?
        let text: String?
    }

    static func decode(_ data: Data, vendor: String) -> Self {
        let unavailable = Self.unavailable("\(vendorDisplayName(vendor)) usage is unavailable.")
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        guard let metadata = try? decoder.decode(Metadata.self, from: data) else {
            return unavailable
        }
        guard metadata.vendor == nil || metadata.vendor == vendor,
              metadata.sessionVerified != false else { return unavailable }
        if metadata.clearSnapshot == true {
            if metadata.keychainRequired == true {
                return vendor == "anthropic" ? .keychainRequired : unavailable
            }
            return metadata.credentialsError == true ? .credentialsError : unavailable
        }
        guard metadata.credentialsError != true, metadata.keychainRequired != true,
              let document = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            return unavailable
        }
        guard let payload = document["snapshot"] as? [String: Any] else {
            if document["snapshot"] == nil, let text = metadata.text, !text.isEmpty {
                return .unavailable(stripMarkup(text))
            }
            return unavailable
        }
        guard metadata.vendor == vendor,
              let stale = metadata.stale,
              let snapshot = parseSnapshot(payload, vendor: vendor) else { return unavailable }
        if let status = metadata.lastError?.status,
           status != 429, status != 408, !(500...599).contains(status) {
            return unavailable
        }
        if stale {
            guard metadata.sessionVerified == true,
                  let age = metadata.cacheAgeSeconds, (0..<staleLifetime).contains(age) else {
                return unavailable
            }
            return .snapshot(snapshot, staleAge: age)
        }
        return .snapshot(snapshot, staleAge: nil)
    }

    func validFor(refreshInterval: Double) -> Duration {
        switch self {
        case .snapshot(_, let staleAge?):
            return .seconds(Self.staleLifetime - staleAge)
        case .snapshot:
            return .seconds(refreshInterval + Double(engineTimeout))
        case .unavailable, .credentialsError, .keychainRequired:
            return .zero
        }
    }
}

// ─── Binary / subprocess helpers ─────────────────────────────────────────
private func hasProtectedACL(at path: String) -> Bool {
    guard let acl = acl_get_link_np(path, ACL_TYPE_EXTENDED) else {
        return errno == ENOENT || errno == ENOTSUP
    }
    defer { acl_free(UnsafeMutableRawPointer(acl)) }
    let mutationPermissions = [
        ACL_WRITE_DATA, ACL_APPEND_DATA, ACL_DELETE, ACL_DELETE_CHILD,
        ACL_WRITE_ATTRIBUTES, ACL_WRITE_EXTATTRIBUTES, ACL_WRITE_SECURITY, ACL_CHANGE_OWNER,
    ]
    var index = Int32(ACL_FIRST_ENTRY.rawValue)
    var entry: acl_entry_t?
    while acl_get_entry(acl, index, &entry) == 0 {
        index = ACL_NEXT_ENTRY.rawValue
        var tag = ACL_UNDEFINED_TAG
        guard acl_get_tag_type(entry, &tag) == 0 else { return false }
        if tag != ACL_EXTENDED_ALLOW { continue }
        var permissions: acl_permset_t?
        guard acl_get_permset(entry, &permissions) == 0 else { return false }
        if mutationPermissions.contains(where: { acl_get_perm_np(permissions, $0) != 0 }) {
            return false
        }
    }
    // Darwin reports EINVAL when the last entry has already been returned.
    return errno == EINVAL
}

// Resolve links one component at a time so a trusted-looking entry point cannot
// select an executable through someone else's writable directory.
func trustedExecutable(at path: String, userID: uid_t = geteuid()) -> String? {
    guard path.hasPrefix("/"),
          path.rangeOfCharacter(from: .controlCharacters) == nil else { return nil }

    var remaining = Array(path.split(separator: "/").reversed().map(String.init))
    var resolved: [String] = []
    var links = 0

    while let component = remaining.popLast() {
        if component == "." { continue }
        if component == ".." {
            if !resolved.isEmpty { resolved.removeLast() }
            continue
        }

        let candidate = "/" + (resolved + [component]).joined(separator: "/")
        var info = stat()
        guard lstat(candidate, &info) == 0,
              info.st_uid == 0 || info.st_uid == userID,
              hasProtectedACL(at: candidate) else { return nil }

        switch info.st_mode & S_IFMT {
        case S_IFLNK:
            links += 1
            guard links <= 32,
                  let destination = try? FileManager.default.destinationOfSymbolicLink(atPath: candidate),
                  destination.rangeOfCharacter(from: .controlCharacters) == nil else { return nil }
            if destination.hasPrefix("/") { resolved.removeAll() }
            remaining.append(contentsOf: destination.split(separator: "/").reversed().map(String.init))
        case S_IFDIR:
            guard info.st_mode & 0o022 == 0 else { return nil }
            resolved.append(component)
        case S_IFREG:
            guard remaining.isEmpty, info.st_mode & 0o6022 == 0,
                  access(candidate, X_OK) == 0 else { return nil }
            return candidate
        default:
            return nil
        }
    }
    return nil
}

// A release carries the engine next to the app's own executable. The folders
// above the bundle are not checked: /Applications is writable by every admin,
// and whoever can replace this file there can replace the app itself.
func bundledExecutable(_ name: String, in bundle: URL) -> String? {
    guard bundle.pathExtension == "app" else { return nil }
    let folder = bundle.appendingPathComponent("Contents/MacOS").path
    let path = folder + "/" + name
    var folderInfo = stat()
    var info = stat()
    guard lstat(folder, &folderInfo) == 0, folderInfo.st_mode & S_IFMT == S_IFDIR,
          folderInfo.st_mode & 0o022 == 0,
          lstat(path, &info) == 0, info.st_mode & S_IFMT == S_IFREG,
          info.st_mode & 0o6022 == 0, info.st_uid == folderInfo.st_uid,
          hasProtectedACL(at: folder), hasProtectedACL(at: path),
          access(path, X_OK) == 0 else { return nil }
    return path
}

func resolveBinary(_ name: String, configuredPath: String = "",
                   bundle: URL = Bundle.main.bundleURL) -> String? {
    if !configuredPath.isEmpty {
        return trustedExecutable(at: configuredPath)
    }
    if let executable = bundledExecutable(name, in: bundle) { return executable }
    let home = NSHomeDirectory()
    for path in ["\(home)/.cargo/bin/\(name)", "/opt/homebrew/bin/\(name)", "/usr/local/bin/\(name)"] {
        if let executable = trustedExecutable(at: path) { return executable }
    }
    return nil
}

struct UsageEngine: Equatable {
    let executable: String
    private let device: dev_t
    private let inode: ino_t
    private let modified: TimeSpec
    private let changed: TimeSpec

    private struct TimeSpec: Equatable {
        let seconds: Int
        let nanoseconds: Int

        init(_ time: timespec) {
            seconds = time.tv_sec
            nanoseconds = time.tv_nsec
        }
    }

    init?(configuredPath: String) {
        guard let executable = resolveBinary("ai-usagebar", configuredPath: configuredPath) else {
            return nil
        }
        var info = stat()
        guard lstat(executable, &info) == 0, info.st_mode & S_IFMT == S_IFREG else { return nil }
        self.executable = executable
        device = info.st_dev
        inode = info.st_ino
        modified = TimeSpec(info.st_mtimespec)
        changed = TimeSpec(info.st_ctimespec)
    }
}

let systemPath = "/usr/bin:/bin:/usr/sbin:/sbin"
private let engineTimeout = 30

func readEngineOutput(from fd: Int32, before deadline: DispatchTime, limit: Int) -> Data? {
    var output = Data()
    var chunk = [UInt8](repeating: 0, count: 8192)
    var descriptor = pollfd(fd: fd, events: Int16(POLLIN), revents: 0)

    while true {
        let now = DispatchTime.now().uptimeNanoseconds
        guard now < deadline.uptimeNanoseconds else { return nil }
        let remaining = deadline.uptimeNanoseconds - now
        let timeout: Int32 = deadline == .distantFuture ? -1 : Int32(clamping: (remaining - 1) / 1_000_000 + 1)
        let ready = poll(&descriptor, 1, timeout)
        if ready == -1 && errno == EINTR { continue }
        guard ready > 0 else { return nil }

        let count = read(fd, &chunk, chunk.count)
        if count == -1 && errno == EINTR { continue }
        if count == 0 { return output }
        guard count > 0, count <= limit - output.count else { return nil }
        output.append(contentsOf: chunk.prefix(count))
    }
}

enum EngineRequest: Equatable {
    case poll(String)
    case authorizeClaude

    var vendor: String {
        if case .poll(let name) = self { return name }
        return "anthropic"
    }

    var arguments: [String] {
        var args = ["--vendor", vendor, "--json"]
        // An older engine must reject the new flag before touching Keychain.
        if vendor == "anthropic" {
            args += ["--keychain", self == .authorizeClaude ? "authorize" : "silent"]
        }
        return args
    }

    var deadline: DispatchTime {
        // A person answering the system dialog can take as long as needed.
        self == .authorizeClaude ? .distantFuture : .now() + .seconds(engineTimeout)
    }
}

struct EnginePolls {
    private(set) var pending: [String: EngineRequest] = [:]

    mutating func begin(_ request: EngineRequest) -> Bool {
        guard pending[request.vendor] == nil else { return false }
        pending[request.vendor] = request
        return true
    }

    mutating func finish(_ vendor: String) {
        pending.removeValue(forKey: vendor)
    }
}

func readUsage(from executable: String, request: EngineRequest) -> EngineReading {
    let vendor = request.vendor
    let process = Process()
    process.executableURL = URL(fileURLWithPath: executable)
    process.arguments = request.arguments
    var environment = ProcessInfo.processInfo.environment
    environment["PATH"] = systemPath
    process.environment = environment
    let pipe = Pipe()
    process.standardOutput = pipe
    process.standardError = FileHandle.nullDevice
    let exited = DispatchSemaphore(value: 0)
    process.terminationHandler = { _ in exited.signal() }
    let deadline = request.deadline
    do {
        try process.run()
    } catch {
        return .unavailable("Failed to run ai-usagebar for \(vendorDisplayName(vendor)).")
    }
    guard let data = readEngineOutput(from: pipe.fileHandleForReading.fileDescriptor,
                                      before: deadline, limit: 1_048_576),
          exited.wait(timeout: min(deadline, .now() + .seconds(engineTimeout))) == .success else {
        if process.isRunning { process.terminate() }
        return .unavailable("ai-usagebar exceeded its time or output limit for \(vendorDisplayName(vendor)).")
    }
    guard process.terminationStatus == 0, process.terminationReason == .exit else {
        return .unavailable("ai-usagebar exited unexpectedly for \(vendorDisplayName(vendor)).")
    }
    return EngineReading.decode(data, vendor: vendor)
}

// Pass the path as script data and quote it for Terminal's command shell.
func tuiScriptArguments(for executable: String) -> [String] {
    [
        "-e", "on run argv",
        "-e", "set commandText to \"/usr/bin/env PATH=/usr/bin:/bin:/usr/sbin:/sbin \" & quoted form of (item 1 of argv)",
        "-e", "tell application \"Terminal\"",
        "-e", "do script commandText",
        "-e", "activate",
        "-e", "end tell",
        "-e", "end run",
        executable,
    ]
}

func openTuiInTerminal() {
    guard let tui = resolveBinary("ai-usagebar-tui") else {
        NSSound.beep()
        return
    }
    let p = Process()
    p.executableURL = URL(fileURLWithPath: "/usr/bin/osascript")
    p.arguments = tuiScriptArguments(for: tui)
    do { try p.run() }
    catch { NSSound.beep() }
}

// Native "Open at Login" via ServiceManagement (macOS 13+). Only works when
// running as a bundled `.app` (see bundle.sh); as a bare binary the register
// call throws, which we surface as a soft failure.
enum LoginItem {
    static var isEnabled: Bool { SMAppService.mainApp.status == .enabled }

    @discardableResult
    static func toggle() -> Bool {
        do {
            if isEnabled { try SMAppService.mainApp.unregister() }
            else { try SMAppService.mainApp.register() }
        } catch {
            NSSound.beep()   // e.g. running the un-bundled binary
        }
        return isEnabled
    }
}

// Open the native Settings scene from the menu-bar popover. The selector name
// changed across macOS versions; try the modern one, fall back to the legacy.
func openSettingsWindow() {
    NSApp.activate(ignoringOtherApps: true)
    if !NSApp.sendAction(Selector(("showSettingsWindow:")), to: nil, from: nil) {
        NSApp.sendAction(Selector(("showPreferencesWindow:")), to: nil, from: nil)
    }
}

struct MenuBarEntry: Equatable {
    static let minimumPercent = 2
    let vendor: String
    let pct: Int
    let disconnected: Bool

    var accessibilityLabel: String {
        let name = vendorDisplayName(vendor)
        return disconnected ? "\(name) disconnected, last known \(pct) percent" : "\(name) \(pct) percent"
    }
}

// A vendor has at most one deadline, for either a snapshot or a menu-bar
// percentage. Never retain the full snapshot across a credential failure.
struct UsageReadings {
    private(set) var snapshots: [String: Snapshot] = [:]
    private(set) var failures: [String: String] = [:]
    private(set) var needsClaudeAccess = false
    private var heldPercentages: [String: Int] = [:]
    private var expirations: [String: ContinuousClock.Instant] = [:]

    var nextExpiry: ContinuousClock.Instant? { expirations.values.min() }
    var menuBarEntries: [MenuBarEntry] {
        let live = snapshots.compactMap { vendor, snapshot -> MenuBarEntry? in
            guard snapshot.weekly.pct >= MenuBarEntry.minimumPercent else { return nil }
            return MenuBarEntry(vendor: vendor, pct: snapshot.weekly.pct, disconnected: false)
        }
        let held = heldPercentages.map { MenuBarEntry(vendor: $0.key, pct: $0.value, disconnected: true) }
        return (live + held).sorted { $0.vendor < $1.vendor }
    }

    mutating func apply(_ reading: EngineReading, vendor: String,
                        receivedAt: ContinuousClock.Instant, interval: Double) {
        expire(at: receivedAt)
        if vendor == "anthropic" { needsClaudeAccess = reading == .keychainRequired }
        switch reading {
        case .snapshot(let snapshot, _):
            heldPercentages.removeValue(forKey: vendor)
            snapshots[vendor] = snapshot
            failures.removeValue(forKey: vendor)
            expirations[vendor] = receivedAt + reading.validFor(refreshInterval: interval)
        case .credentialsError, .keychainRequired:
            failures[vendor] = reading == .keychainRequired
                ? "Claude needs Keychain access." : "Check your \(vendorDisplayName(vendor)) sign-in."
            // Only the first failure has a snapshot to consume. Retries cannot extend grace.
            if let snapshot = snapshots.removeValue(forKey: vendor) {
                expirations.removeValue(forKey: vendor)
                if snapshot.weekly.pct >= MenuBarEntry.minimumPercent {
                    heldPercentages[vendor] = snapshot.weekly.pct
                    expirations[vendor] = receivedAt + .seconds(30 * 60)
                }
            }
        case .unavailable(let message):
            heldPercentages.removeValue(forKey: vendor)
            snapshots.removeValue(forKey: vendor)
            expirations.removeValue(forKey: vendor)
            failures[vendor] = message
        }
    }

    mutating func expire(at now: ContinuousClock.Instant) {
        for (vendor, expiry) in expirations where expiry <= now {
            heldPercentages.removeValue(forKey: vendor)
            if snapshots.removeValue(forKey: vendor) != nil {
                failures[vendor] = "\(vendorDisplayName(vendor)) usage has expired."
            }
            expirations.removeValue(forKey: vendor)
        }
    }
}

// ─── Observable usage model ──────────────────────────────────────────────
@MainActor
final class UsageModel: ObservableObject {
    static let shared = UsageModel()

    @Published private var readings = UsageReadings()
    var snapshots: [String: Snapshot] { readings.snapshots }
    var menuBarEntries: [MenuBarEntry] { readings.menuBarEntries }
    @Published private(set) var errorText: String?

    private var timer: Timer?
    private var started = false
    private var binaryPath: String?
    private var engine: UsageEngine?
    private var engineGeneration = UUID()
    @Published private var polls = EnginePolls()
    var needsClaudeAccess: Bool { readings.needsClaudeAccess }
    var authorizingClaude: Bool { polls.pending["anthropic"] == .authorizeClaude }
    var claudeBusy: Bool { polls.pending["anthropic"] != nil }
    private var expirationTask: Task<Void, Never>?
    private let vendors = ["anthropic", "openai"]

    func start() {
        guard !started else { return }
        started = true
        refresh()
        restartTimer()
        NotificationCenter.default.addObserver(
            forName: UserDefaults.didChangeNotification, object: nil, queue: .main
        ) { [weak self] _ in
            Task { @MainActor in
                guard let self else { return }
                let interval = refreshInterval(DEF.double(forKey: "interval"))
                if self.timer?.timeInterval != interval {
                    self.restartTimer()
                    self.refresh()
                    return
                }
                let path = DEF.string(forKey: "binaryPath") ?? ""
                if self.binaryPath != path { self.refresh() }
            }
        }
    }

    func restartTimer() {
        self.timer?.invalidate()
        let timer = Timer(timeInterval: refreshInterval(DEF.double(forKey: "interval")), repeats: true) { [weak self] _ in
            Task { @MainActor in self?.refresh() }
        }
        RunLoop.main.add(timer, forMode: .common)
        self.timer = timer
    }

    func refresh() {
        run(vendors.map(EngineRequest.poll))
    }

    func authorizeClaude() {
        guard needsClaudeAccess else { return }
        run([.authorizeClaude])
    }

    private func run(_ requests: [EngineRequest]) {
        updateEngine()
        guard let engine else {
            errorText = "No trusted ai-usagebar executable found. Check the binary path in Settings."
            return
        }
        let generation = engineGeneration
        for request in requests {
            // Don't transfer an authorization click to a replacement executable.
            if request == .authorizeClaude && !needsClaudeAccess { continue }
            guard polls.begin(request) else { continue }
            if snapshots.isEmpty { errorText = nil }
            let vendor = request.vendor
            DispatchQueue.global(qos: .utility).async { [weak self] in
                let reading = readUsage(from: engine.executable, request: request)
                let receivedAt = ContinuousClock().now
                Task { @MainActor in
                    self?.finish(reading, vendor: vendor, generation: generation, receivedAt: receivedAt)
                }
            }
        }
    }

    private func updateEngine() {
        let path = DEF.string(forKey: "binaryPath") ?? ""
        let selected = UsageEngine(configuredPath: path)
        guard path != binaryPath || selected != engine else { return }
        binaryPath = path
        engine = selected
        engineGeneration = UUID()
        readings = UsageReadings()
        errorText = nil
        expirationTask?.cancel()
    }

    private func finish(_ reading: EngineReading, vendor: String, generation: UUID,
                        receivedAt: ContinuousClock.Instant) {
        polls.finish(vendor)
        updateEngine()
        guard generation == engineGeneration else {
            refresh()
            return
        }
        let interval = refreshInterval(DEF.double(forKey: "interval"))
        readings.apply(reading, vendor: vendor, receivedAt: receivedAt, interval: interval)
        expireSnapshots()
    }

    private func expireSnapshots() {
        readings.expire(at: ContinuousClock().now)
        errorText = snapshots.isEmpty && polls.pending.isEmpty ? vendors.compactMap { readings.failures[$0] }.last : nil

        expirationTask?.cancel()
        guard let next = readings.nextExpiry else { return }
        expirationTask = Task { @MainActor [weak self] in
            do { try await ContinuousClock().sleep(until: next) }
            catch { return }
            self?.expireSnapshots()
        }
    }
}

// ─── Menu-bar label (compact, native) ────────────────────────────────────
struct MenuBarLabel: View {
    @ObservedObject var model: UsageModel

    var body: some View {
        let entries = model.menuBarEntries
        Group {
            if !entries.isEmpty {
                Image(nsImage: Self.compactStatusImage(entries))
                    .renderingMode(.template)
                    .accessibilityLabel(entries.map(\.accessibilityLabel).joined(separator: ", "))
            } else if model.snapshots.isEmpty {
                HStack(spacing: 4) {
                    Image(systemName: "gauge.with.dots.needle.50percent")
                    Text(model.errorText != nil ? "⚠" : "…")
                }
            } else {
                HStack(spacing: 4) {
                    Image(systemName: "gauge.with.dots.needle.50percent")
                    Text("idle")
                }
            }
        }
        .fixedSize()
    }

    static func compactStatusImage(_ entries: [MenuBarEntry]) -> NSImage {
        // MenuBarExtra drops later sibling views. Compose both marks and their
        // live values into one template image so AppKit sees one label while
        // still applying the native menu-bar tint in every state.
        let font = NSFont.monospacedDigitSystemFont(ofSize: 11, weight: .medium)
        let attributes: [NSAttributedString.Key: Any] = [
            .font: font,
            .foregroundColor: NSColor.black,
        ]
        let markSize = CGFloat(17)
        let markGap = CGFloat(3)
        let separator = " · " as NSString
        let separatorSize = separator.size(withAttributes: attributes)
        let resources = ["anthropic": "ClaudeCodeMark", "openai": "CodexMark"]
        let segments = entries.map { entry in
            let text = "\(entry.pct)%" as NSString
            let image = resources[entry.vendor].flatMap {
                Bundle.main.url(forResource: $0, withExtension: "png")
            }.flatMap(NSImage.init(contentsOf:))
            return (image: image, text: text, textSize: text.size(withAttributes: attributes),
                    disconnected: entry.disconnected)
        }
        let width = segments.enumerated().reduce(CGFloat.zero) { total, item in
            let separatorWidth = item.offset == 0 ? 0 : separatorSize.width
            return total + separatorWidth + markSize + markGap + item.element.textSize.width
        }
        let height = max(markSize, ceil(segments.map(\.textSize.height).max() ?? markSize))
        let image = NSImage(size: NSSize(width: ceil(width), height: height), flipped: false) { _ in
            var x = CGFloat.zero
            for (index, segment) in segments.enumerated() {
                if index > 0 {
                    separator.draw(at: NSPoint(x: x, y: (height - separatorSize.height) / 2),
                                   withAttributes: attributes)
                    x += separatorSize.width
                }
                let mark = NSRect(x: x, y: (height - markSize) / 2, width: markSize, height: markSize)
                segment.image?.draw(in: mark)
                if segment.disconnected { drawWarning(on: mark) }
                x += markSize + markGap
                segment.text.draw(at: NSPoint(x: x, y: (height - segment.textSize.height) / 2),
                                  withAttributes: attributes)
                x += segment.textSize.width
            }
            return true
        }
        image.isTemplate = true
        return image
    }

    // Cut the halo and exclamation out of the template so both follow the
    // menu bar's light, dark and selected appearances without moving the text.
    nonisolated private static func drawWarning(on mark: NSRect) {
        guard let context = NSGraphicsContext.current?.cgContext else { return }
        let badge = CGRect(x: mark.maxX - 8, y: mark.minY, width: 9, height: 9)
        context.saveGState()
        defer { context.restoreGState() }
        context.setBlendMode(.clear)
        context.fillEllipse(in: badge.insetBy(dx: -1, dy: -1))
        context.setBlendMode(.normal)
        context.setFillColor(NSColor.black.cgColor)
        context.fillEllipse(in: badge)
        context.setBlendMode(.clear)
        context.translateBy(x: badge.minX, y: badge.minY)
        context.fillEllipse(in: CGRect(x: 3.65, y: 1.3, width: 1.7, height: 1.7))
        context.addPath(CGPath(roundedRect: CGRect(x: 3.75, y: 3.8, width: 1.5, height: 3.9),
                               cornerWidth: 0.75, cornerHeight: 0.75, transform: nil))
        context.fillPath()
    }
}

// ─── Native gauge row ────────────────────────────────────────────────────
struct WindowRow: View {
    let name: String
    let pct: Int
    let value: String
    let reset: String?
    let tint: Color

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack {
                Text(name).font(.system(size: 12, weight: .medium))
                Spacer()
                Text(value).font(.system(size: 12).monospacedDigit()).foregroundStyle(tint)
            }
            Gauge(value: Double(min(100, max(0, pct))) / 100.0) { EmptyView() }
                .gaugeStyle(.accessoryLinearCapacity)
                .tint(tint)
            if let r = reset, !r.isEmpty {
                Text("resets in \(r)")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }
        }
    }
}

struct BreakdownSection: View {
    let rows: [Snapshot.Share]
    let fable: Window?
    let tint: (Int) -> Color

    private func bar(_ name: String, pct: Int) -> some View {
        HStack(spacing: 8) {
            Text(name)
                .font(.system(size: 11))
                .frame(width: 92, alignment: .leading)
                .lineLimit(1)
            Gauge(value: Double(min(100, max(0, pct))) / 100.0) { EmptyView() }
                .gaugeStyle(.accessoryLinearCapacity)
                .tint(tint(pct))
            Text("\(pct)%")
                .font(.system(size: 11).monospacedDigit())
                .frame(width: 34, alignment: .trailing)
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            if !rows.isEmpty {
                Text("This week by product")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                ForEach(rows) { row in
                    bar(row.name, pct: row.limitPct)
                        .help("\(row.name): \(row.sharePct)% of this week's usage, \(row.limitPct)% of the weekly limit")
                }
            }
            // Fable has its own weekly limit and doesn't contribute to the product sum.
            if let fable {
                let reset = fable.reset.isEmpty ? "" : " · resets in \(fable.reset)"
                bar("Fable quota", pct: fable.pct)
                    .help("\(fable.pct)% of Fable’s weekly limit\(reset)")
            }
        }
    }
}

// ─── Popover (dropdown) content ──────────────────────────────────────────
struct UsagePopover: View {
    @ObservedObject var model: UsageModel
    @AppStorage("showWeekly") private var showWeekly = true
    @AppStorage("showSonnet") private var showSonnet = true
    @AppStorage("showModelQuotas") private var showModelQuotas = true
    @AppStorage("showBreakdown") private var showBreakdown = true
    @AppStorage("showExtra") private var showExtra = false
    @AppStorage("colorLow") private var colorLow = "#98c379"
    @AppStorage("colorMid") private var colorMid = "#e5c07b"
    @AppStorage("colorHigh") private var colorHigh = "#d19a66"
    @AppStorage("colorCritical") private var colorCritical = "#e06c75"

    @State private var loginEnabled = false

    private func tint(_ pct: Int) -> Color {
        severityColor(pct, low: colorLow, mid: colorMid, high: colorHigh, critical: colorCritical)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            content
            Divider()
            actions
        }
        .padding(14)
        .frame(width: 300)
        .onAppear { loginEnabled = LoginItem.isEnabled }
    }

    @ViewBuilder private var content: some View {
        let vendors = model.snapshots.keys.sorted()
        let disconnected = model.menuBarEntries.filter(\.disconnected)
        if model.needsClaudeAccess {
            MenuButton(title: model.authorizingClaude ? "Waiting for Keychain…" : "Authorize Claude…",
                       systemImage: "key") { model.authorizeClaude() }
                .disabled(model.claudeBusy)
        }
        if !vendors.isEmpty || !disconnected.isEmpty {
            ForEach(disconnected, id: \.vendor) { entry in
                Label("\(vendorDisplayName(entry.vendor)) disconnected. Showing last known usage for up to 30 minutes.",
                      systemImage: "exclamationmark.circle.fill")
                    .font(.caption)
                    .fixedSize(horizontal: false, vertical: true)
            }
            ForEach(vendors, id: \.self) { key in
                if let s = model.snapshots[key] {
                    vendorSection(s)
                        .padding(.bottom, vendors.last == key ? 0 : 4)
                }
            }
        } else if model.needsClaudeAccess {
            Text("Claude needs Keychain access to read usage.").font(.caption)
        } else if let e = model.errorText {
            Label(e, systemImage: "exclamationmark.triangle.fill")
                .foregroundStyle(.red)
                .font(.system(size: 12))
                .fixedSize(horizontal: false, vertical: true)
        } else {
            HStack(spacing: 8) {
                ProgressView().controlSize(.small)
                Text("Loading…").foregroundStyle(.secondary)
            }
        }
    }

    @ViewBuilder private func vendorSection(_ s: Snapshot) -> some View {
        Text(vendorDisplayName(s.vendor))
            .font(.headline)
        if showWeekly {
            WindowRow(name: "Weekly (7d)", pct: s.weekly.pct,
                      value: "\(s.weekly.pct)%", reset: s.weekly.reset, tint: tint(s.weekly.pct))
        }
        if showWeekly, let m = s.monthly {
            WindowRow(name: "Monthly", pct: m.pct,
                      value: "\(m.pct)%", reset: m.reset, tint: tint(m.pct))
        }
        if showSonnet, let sn = s.sonnet {
            WindowRow(name: "Sonnet (7d)", pct: sn.pct,
                      value: "\(sn.pct)%", reset: sn.reset, tint: tint(sn.pct))
        }
        if showModelQuotas {
            ForEach(s.modelQuotas.filter { $0.name.lowercased() != "fable" }) { quota in
                WindowRow(name: "\(quota.name) (7d)", pct: quota.window.pct,
                          value: "\(quota.window.pct)%", reset: quota.window.reset,
                          tint: tint(quota.window.pct))
            }
        }
        let minimumProductPct = 2
        let products = showBreakdown ? s.weeklyBreakdown.filter { $0.limitPct >= minimumProductPct } : []
        let fable = showModelQuotas ? s.fable.flatMap { $0.pct >= minimumProductPct ? $0 : nil } : nil
        if !products.isEmpty || fable != nil {
            BreakdownSection(rows: products, fable: fable, tint: tint)
        }
        if showExtra, let e = s.extra {
            WindowRow(name: "Extra usage", pct: e.pct,
                      value: "\(e.spent) / \(e.limit)", reset: nil, tint: tint(e.pct))
        }
        if let cr = s.codeReview {
            WindowRow(name: "Code Review (7d)", pct: cr.pct,
                      value: "\(cr.pct)%", reset: cr.reset, tint: tint(cr.pct))
        }
        if let bal = s.creditBalance {
            HStack {
                Text("Credits").font(.system(size: 12, weight: .medium))
                Spacer()
                Text(bal).font(.system(size: 12).monospacedDigit())
            }
        }
    }

    @ViewBuilder private var actions: some View {
        MenuButton(title: "Refresh now", systemImage: "arrow.clockwise") { model.refresh() }
        MenuButton(title: "Open TUI", systemImage: "terminal") { openTuiInTerminal() }
        MenuButton(title: "Open at Login",
                   systemImage: loginEnabled ? "checkmark.circle.fill" : "circle") {
            loginEnabled = LoginItem.toggle()
        }
        Divider()
        MenuButton(title: "Quit", systemImage: "power") { NSApp.terminate(nil) }
    }
}

// A borderless, full-width menu-style button row.
struct MenuButton: View {
    let title: String
    let systemImage: String
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Label(title, systemImage: systemImage)
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }
}

// ─── Preferences (native SwiftUI Settings scene) ─────────────────────────
extension Color {
    init(hexString: String) { self.init(nsColor: nsHexColor(hexString)) }
    var hexString: String {
        let ns = NSColor(self).usingColorSpace(.sRGB) ?? .black
        return String(format: "#%02x%02x%02x",
                      Int((ns.redComponent * 255).rounded()),
                      Int((ns.greenComponent * 255).rounded()),
                      Int((ns.blueComponent * 255).rounded()))
    }
}

struct HexColorPicker: View {
    let title: String
    @Binding var hex: String
    var body: some View {
        ColorPicker(title, selection: Binding(
            get: { Color(hexString: hex) },
            set: { hex = $0.hexString }
        ), supportsOpacity: false)
    }
}

struct SettingsView: View {
    @AppStorage("interval") private var interval = 30.0
    @AppStorage("showWeekly") private var showWeekly = true
    @AppStorage("showSonnet") private var showSonnet = true
    @AppStorage("showModelQuotas") private var showModelQuotas = true
    @AppStorage("showBreakdown") private var showBreakdown = true
    @AppStorage("showExtra") private var showExtra = false
    @AppStorage("colorLow") private var colorLow = "#98c379"
    @AppStorage("colorMid") private var colorMid = "#e5c07b"
    @AppStorage("colorHigh") private var colorHigh = "#d19a66"
    @AppStorage("colorCritical") private var colorCritical = "#e06c75"
    @AppStorage("binaryPath") private var binaryPath = ""

    var body: some View {
        Form {
            Section("Display") {
                Toggle("Show weekly (7d)", isOn: $showWeekly)
                Toggle("Show Sonnet (7d)", isOn: $showSonnet)
                Toggle("Show model quotas (7d)", isOn: $showModelQuotas)
                Toggle("Show weekly usage by product", isOn: $showBreakdown)
                Toggle("Show extra usage ($)", isOn: $showExtra)
            }
            Section("Severity colors") {
                HexColorPicker(title: "Low (<50%)", hex: $colorLow)
                HexColorPicker(title: "Mid (50–74%)", hex: $colorMid)
                HexColorPicker(title: "High (75–89%)", hex: $colorHigh)
                HexColorPicker(title: "Critical (≥90%)", hex: $colorCritical)
            }
            Section("Data") {
                Text("Fetching Claude + Codex usage")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Stepper("Refresh interval: \(Int(refreshInterval(interval)))s", value: $interval, in: intervalRange, step: 5)
                TextField("Absolute binary path (empty = auto)", text: $binaryPath)
            }
        }
        .formStyle(.grouped)
        .frame(width: 420, height: 460)
    }
}

// ─── App entry point ─────────────────────────────────────────────────────
final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.accessory)   // menu-bar agent, no Dock icon
        UsageModel.shared.start()               // fetch immediately, not on first click
    }
}

#if !SECURITY_TESTS
@main
struct AIUsageBarApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    @StateObject private var model = UsageModel.shared

    init() { DEF.register(defaults: SETTINGS_DEFAULTS) }

    var body: some Scene {
        MenuBarExtra {
            UsagePopover(model: model)
        } label: {
            MenuBarLabel(model: model)
        }
        .menuBarExtraStyle(.window)

        Settings {
            SettingsView()
        }
    }
}

#endif
