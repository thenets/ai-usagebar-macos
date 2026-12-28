import Foundation

@main
struct SecurityChecks {
    static func main() throws {
        // This system executable is inspected without running it.
        assert(trustedExecutable(at: "/usr/bin/true") == "/usr/bin/true")
        assert(trustedExecutable(at: "usr/bin/true") == nil)
        assert(trustedExecutable(at: "/usr/bin") == nil)
        assert(trustedExecutable(at: "/usr/bin/true\u{0}") == nil)

        let fm = FileManager.default
        let fixtureRoot = CommandLine.arguments.dropFirst().first.map { URL(fileURLWithPath: $0) }
            ?? fm.temporaryDirectory
        let temp = fixtureRoot.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try fm.createDirectory(at: temp, withIntermediateDirectories: false,
                               attributes: [.posixPermissions: 0o700])
        defer { try? fm.removeItem(at: temp) }
        let executable = temp.appendingPathComponent("usage engine")
        try Data("synthetic fixture".utf8).write(to: executable)
        try fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: executable.path)
        let link = temp.appendingPathComponent("usage tool")
        try fm.createSymbolicLink(atPath: link.path, withDestinationPath: executable.lastPathComponent)
        if CommandLine.arguments.count > 1 {
            // An explicitly supplied fixture directory must have protected ancestry.
            let canonicalPath = executable.resolvingSymlinksInPath().path
            let systemPath = canonicalPath.hasPrefix("/var/") ? "/private" + canonicalPath : canonicalPath
            assert(trustedExecutable(at: executable.path) == systemPath)
            assert(trustedExecutable(at: link.path) == systemPath)

            let original = UsageEngine(configuredPath: link.path)
            assert(original?.executable == systemPath)
            try Data("replacement fixture".utf8).write(to: executable, options: .atomic)
            try fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: executable.path)
            let replacement = UsageEngine(configuredPath: link.path)
            assert(replacement?.executable == systemPath)
            assert(replacement != original)
        }

        // Exercise the real subprocess and pipe with synthetic responses.
        let script = """
        #!/bin/sh
        case "$*" in
          "--vendor anthropic --json --keychain silent")
            echo '{"clear_snapshot":true,"keychain_required":true}' ;;
          "--vendor anthropic --json --keychain authorize")
            echo '{"vendor":"anthropic","stale":false,"snapshot":{"weekly":{"utilization_pct":42}}}' ;;
          *) exit 1 ;;
        esac
        """
        try Data(script.utf8).write(to: executable)
        assert(readUsage(from: executable.path, request: .poll("anthropic")) == .keychainRequired)
        guard case .snapshot(let granted, _) = readUsage(from: executable.path, request: .authorizeClaude) else {
            preconditionFailure("Authorized response was rejected")
        }
        assert(granted.weekly.pct == 42)

        try testStatusLine(in: temp)
        try fm.setAttributes([.posixPermissions: 0o770], ofItemAtPath: temp.path)
        assert(trustedExecutable(at: link.path) == nil)

        let literalPath = "/Applications/Usage & Reports' Tools/ai-usagebar-tui"
        let scriptArguments = tuiScriptArguments(for: literalPath)
        assert(scriptArguments.last == literalPath)
        assert(!scriptArguments.dropLast().contains { $0.contains(literalPath) })
        assert(scriptArguments.contains { $0.contains("quoted form of (item 1 of argv)") })

        let output = Pipe()
        let payload = Data("fixture".utf8)
        try output.fileHandleForWriting.write(contentsOf: payload)
        try output.fileHandleForWriting.close()
        assert(readEngineOutput(from: output.fileHandleForReading.fileDescriptor,
                                before: .now() + .seconds(1), limit: 7) == payload)
        let tooLarge = Pipe()
        try tooLarge.fileHandleForWriting.write(contentsOf: payload)
        try tooLarge.fileHandleForWriting.close()
        assert(readEngineOutput(from: tooLarge.fileHandleForReading.fileDescriptor,
                                before: .now() + .seconds(1), limit: 6) == nil)
        let idle = Pipe()
        assert(readEngineOutput(from: idle.fileHandleForReading.fileDescriptor,
                                before: .now() + .milliseconds(10), limit: 7) == nil)

        assert(refreshInterval(.nan) == 30)
        assert(refreshInterval(.infinity) == 30)
        assert(refreshInterval(0) == 30)
        assert(refreshInterval(0.01) == 5)
        assert(refreshInterval(30) == 30)
        assert(refreshInterval(100_000) == 3600)

        try testBundledEngine(in: temp)
        testKeychainRequests()
        try testEngineReadings()
        try testCredentialGrace()
        try testHybridQuotas()
    }

    // The parent folder is group-writable here (0o770, set above), as
    // /Applications is: a release must still find the engine it carries.
    static func testBundledEngine(in parent: URL) throws {
        let fm = FileManager.default
        let app = parent.appendingPathComponent("Fixture.app", isDirectory: true)
        let folder = app.appendingPathComponent("Contents/MacOS", isDirectory: true)
        try fm.createDirectory(at: folder, withIntermediateDirectories: true,
                               attributes: [.posixPermissions: 0o755])
        let engine = folder.appendingPathComponent("fixture-engine")
        let found = { resolveBinary("fixture-engine", bundle: app) }
        assert(found() == nil)
        try Data("synthetic fixture".utf8).write(to: engine)
        try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: engine.path)
        assert(found() == engine.path)
        // An explicit path always wins, and a bad one never falls back.
        assert(resolveBinary("fixture-engine", configuredPath: "/usr/bin/true", bundle: app) == "/usr/bin/true")
        assert(resolveBinary("fixture-engine", configuredPath: "/usr/bin/missing", bundle: app) == nil)
        // Only inside an app bundle, not beside a bare executable.
        assert(bundledExecutable("fixture-engine", in: parent) == nil)

        try fm.setAttributes([.posixPermissions: 0o775], ofItemAtPath: engine.path)
        assert(found() == nil)
        try fm.setAttributes([.posixPermissions: 0o644], ofItemAtPath: engine.path)
        assert(found() == nil)
        try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: engine.path)
        try fm.setAttributes([.posixPermissions: 0o775], ofItemAtPath: folder.path)
        assert(found() == nil)
        try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: folder.path)
        assert(found() == engine.path)
        try fm.removeItem(at: engine)
        try fm.createSymbolicLink(atPath: engine.path, withDestinationPath: "/usr/bin/true")
        assert(found() == nil)
    }

    static func testStatusLine(in folder: URL) throws {
        assert(ClaudeSource.statusLine.backgroundRequests == [.poll("openai")])
        assert(ClaudeSource.keychain.backgroundRequests == [.poll("anthropic"), .poll("openai")])
        let fm = FileManager.default
        let sample = folder.appendingPathComponent("sample.json")
        let data = Data(#"{"observed_at":100,"seven_day":{"used_percentage":41.7,"resets_at":5000},"five_hour":{"used_percentage":0,"resets_at":200}}"#.utf8)
        func read(_ time: Int) -> ClaudeStatus? {
            ClaudeStatus.read(from: sample, now: Date(timeIntervalSince1970: Double(time)))
        }
        func write(_ input: Data) throws {
            try input.write(to: sample)
            try fm.setAttributes([.posixPermissions: 0o600], ofItemAtPath: sample.path)
        }
        assert(read(100) == nil)
        try write(data)
        assert(read(99) == nil)
        assert(read(100)?.weekly == Window(pct: 42, reset: "1h 21m"))
        assert(read(100)?.fiveHour == Window(pct: 0, reset: "1m"))
        assert(read(100)?.nextChange.timeIntervalSince1970 == 200)
        assert(read(200)?.fiveHour == nil)
        let readings = UsageReadings(claudeSource: .statusLine)
        assert(readings.statusWeekly(read(200))?.menuEntry == MenuBarEntry(vendor: "anthropic", pct: 42, disconnected: false))
        assert(read(1899)?.nextChange.timeIntervalSince1970 == 1900)
        assert(read(1900) == nil)
        try write(Data(#"{"observed_at":100,"five_hour":{"used_percentage":75,"resets_at":201}}"#.utf8))
        assert(read(200)?.fiveHour?.pct == 75)
        assert(readings.statusWeekly(read(200)) == nil)
        assert(read(201) == nil)
        for invalid in [
            "{}", "invalid", #"{"observed_at":100,"seven_day":{"used_percentage":101,"resets_at":500}}"#,
            #"{"observed_at":100,"seven_day":{"used_percentage":true,"resets_at":500}}"#,
            String(repeating: " ", count: 4096) + String(decoding: data, as: UTF8.self),
        ] {
            try write(Data(invalid.utf8))
            assert(read(100) == nil)
        }
        try write(data)
        let alias = folder.appendingPathComponent("alias")
        try fm.createSymbolicLink(at: alias, withDestinationURL: sample)
        assert(ClaudeStatus.read(from: alias, now: Date(timeIntervalSince1970: 100)) == nil)
        try fm.setAttributes([.posixPermissions: 0o644], ofItemAtPath: sample.path)
        assert(read(100) == nil)

        // Verify the original multiline shell program still sees stdin once,
        // including when the user moves or uninstalls the helper.
        let engine = folder.appendingPathComponent("AI Bar's $helper")
        try Data("#!/bin/sh\n[ \"$1\" = --claude-statusline-passthrough ] || exit 1\n/bin/cat\n".utf8).write(to: engine)
        try fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: engine.path)
        let setup = ClaudeStatusSetup(executable: engine.path)
        assert(setup.supportsFilter())
        assert(!ClaudeStatusSetup(executable: "/Volumes/AI Usage Bar/AI Usage Bar.app/Contents/MacOS/ai-usagebar").isInstalled())
        let settings = folder.appendingPathComponent("settings.json")
        let existing = Data(#"{"other":{"keep":true},"statusLine":{"type":"command","padding":4,"command":"input=$(/bin/cat)\nprintf '<%s>' \"$input\" # end"}}"#.utf8)
        try existing.write(to: settings)
        try setup.update(at: settings, enable: true)
        let wrapped = try Data(contentsOf: settings)
        let again = try setup.edited(wrapped, enable: true)
        assert(again == wrapped)
        let root = try JSONSerialization.jsonObject(with: wrapped) as! [String: Any]
        let line = root["statusLine"] as! [String: Any]
        assert(line["padding"] as? Int == 4)
        for state in ["current", "downgraded", "removed"] {
            if state == "downgraded" {
                try Data("#!/bin/sh\nexit 2\n".utf8).write(to: engine)
                assert(!setup.supportsFilter())
            }
            if state == "removed" { try fm.removeItem(at: engine) }
            let process = Process()
            process.executableURL = URL(fileURLWithPath: "/bin/sh")
            process.arguments = ["-c", line["command"] as! String]
            process.environment = ["PATH": systemPath]
            let input = Pipe(), output = Pipe()
            process.standardInput = input
            process.standardOutput = output
            try process.run()
            try input.fileHandleForWriting.write(contentsOf: Data("test $(echo)".utf8))
            try input.fileHandleForWriting.close()
            let result = output.fileHandleForReading.readDataToEndOfFile()
            process.waitUntilExit()
            assert(process.terminationStatus == 0 && result == Data("<test $(echo)>".utf8))
        }
        try setup.update(at: settings, enable: false)
        let restored = try Data(contentsOf: settings)
        assert(restored == existing)
        let empty = Data("{}".utf8)
        let standalone = try setup.edited(empty, enable: true)
        let removed = try setup.edited(standalone, enable: false)
        let document = try JSONSerialization.jsonObject(with: removed) as? [String: Any]
        assert(document?.isEmpty == true)
        for bad in ["invalid", #"{"statusLine":{"type":"unrecognized"}}"#] {
            assert((try? setup.edited(Data(bad.utf8), enable: true)) == nil)
        }
        assert((try? setup.update(at: alias, enable: true)) == nil)
    }

    static func testKeychainRequests() {
        let poll = EngineRequest.poll("anthropic")
        let authorize = EngineRequest.authorizeClaude
        assert(poll.arguments == ["--vendor", "anthropic", "--json", "--keychain", "silent"])
        assert(poll.deadline != .distantFuture)
        assert(authorize.arguments == ["--vendor", "anthropic", "--json", "--keychain", "authorize"])
        assert(authorize.deadline == .distantFuture)
        var requests = EnginePolls()
        assert(requests.begin(authorize))
        for _ in 0..<25 {
            assert(!requests.begin(poll))
            assert(!requests.begin(authorize))
            assert(requests.begin(.poll("openai")))
            assert(requests.pending["openai"]?.arguments == ["--vendor", "openai", "--json"])
            requests.finish("openai")
        }
        requests.finish("anthropic")
        assert(requests.begin(poll))
        assert(requests.pending["anthropic"] == poll)
    }

    static func testEngineReadings() throws {
        let vendor = "anthropic"
        let payload: [String: Any] = [
            "vendor": vendor,
            "stale": false,
            "cache_age_seconds": 0,
            "snapshot": ["weekly": ["utilization_pct": 24], "credits": ["balance": "50"]],
        ]
        func decode(_ fields: [String: Any]) throws -> EngineReading {
            EngineReading.decode(try JSONSerialization.data(withJSONObject: fields), vendor: vendor)
        }

        let fresh = try decode(payload)
        guard case .snapshot(let snapshot, staleAge: nil) = fresh else {
            preconditionFailure("A valid fresh snapshot was rejected")
        }
        assert(snapshot.weekly.pct == 24)
        assert(snapshot.creditBalance == "50")
        assert(fresh.validFor(refreshInterval: 3600) == .seconds(3630))

        let marker = ["clear_snapshot": true, "text": "⚠"] as [String: Any]
        let unavailable: EngineReading = .unavailable("Claude usage is unavailable.")
        let rejected: [[String: Any]] = [
            marker,
            payload.merging(marker) { _, new in new },
            payload.merging(["credentials_error": true]) { _, new in new },
            payload.merging(["vendor": "openai"]) { _, new in new },
            payload.merging(["session_verified": false]) { _, new in new },
            payload.merging(["last_error": ["status": 401]]) { _, new in new },
            payload.merging(["last_error": ["status": 403]]) { _, new in new },
            payload.merging(["stale": true]) { _, new in new },
            payload.merging(["stale": true, "session_verified": true, "cache_age_seconds": 120]) { _, new in new },
            payload.merging(["stale": true, "session_verified": true, "cache_age_seconds": -1]) { _, new in new },
            payload.merging(["stale": true, "session_verified": true, "cache_age_seconds": "119"]) { _, new in new },
        ]
        for fixture in rejected {
            let reading = try decode(fixture)
            assert(reading == unavailable)
            assert(reading.validFor(refreshInterval: 30) == .zero)
        }
        let noOutput = EngineReading.decode(Data(), vendor: vendor)
        assert(noOutput == unavailable)
        let rawOutput = EngineReading.decode(Data("invalid account snapshot".utf8), vendor: vendor)
        assert(rawOutput == unavailable)
        let fallback = try decode(["text": "<span>⚠</span>"])
        assert(fallback == .unavailable("⚠"))

        let stale = payload.merging(["stale": true, "session_verified": true]) { _, new in new }
        let first = try decode(stale.merging(["cache_age_seconds": 90]) { _, new in new })
        let second = try decode(stale.merging(["cache_age_seconds": 115, "last_error": ["status": 429]]) { _, new in new })
        assert(first == .snapshot(snapshot, staleAge: 90))
        assert(second == .snapshot(snapshot, staleAge: 115))
        let firstReceived = ContinuousClock().now
        let secondReceived = firstReceived + .seconds(25)
        assert(firstReceived + first.validFor(refreshInterval: 3600)
               == secondReceived + second.validFor(refreshInterval: 3600))

        var readings = UsageReadings()
        let codexData = try JSONSerialization.data(withJSONObject: payload.merging([
            "vendor": "openai", "session_verified": true,
        ]) { _, new in new })
        let codex = EngineReading.decode(codexData, vendor: "openai")
        readings.apply(codex, vendor: "openai", receivedAt: firstReceived, interval: 30)
        readings.apply(fresh, vendor: vendor, receivedAt: firstReceived, interval: 30)
        assert(readings.snapshots.count == 2)
        let blockedData = try JSONSerialization.data(withJSONObject: ["clear_snapshot": true, "keychain_required": true])
        let blocked = EngineReading.decode(blockedData, vendor: vendor)
        assert(blocked == .keychainRequired)
        assert(EngineReading.decode(blockedData, vendor: "openai") != .keychainRequired)
        readings.apply(blocked, vendor: vendor, receivedAt: firstReceived, interval: 30)
        assert(readings.needsClaudeAccess)
        assert(readings.snapshots[vendor] == nil)
        readings.apply(codex, vendor: "openai", receivedAt: firstReceived, interval: 30)
        assert(readings.needsClaudeAccess)
        assert(readings.snapshots["openai"]?.weekly.pct == 24)
        readings.apply(fresh, vendor: vendor, receivedAt: firstReceived, interval: 30)
        assert(!readings.needsClaudeAccess)
        readings.apply(unavailable, vendor: vendor, receivedAt: firstReceived, interval: 30)
        assert(readings.snapshots[vendor] == nil)
        assert(readings.failures[vendor] != nil)
        assert(readings.snapshots["openai"]?.weekly.pct == 24)
        readings.apply(first, vendor: vendor, receivedAt: firstReceived, interval: 30)
        assert(readings.failures[vendor] == nil)
        readings.apply(second, vendor: vendor, receivedAt: secondReceived, interval: 30)
        assert(readings.nextExpiry == firstReceived + .seconds(30))
        readings.expire(at: firstReceived + .seconds(29))
        assert(readings.snapshots.count == 2)
        readings.expire(at: firstReceived + .seconds(30))
        assert(readings.snapshots[vendor] == nil)
        assert(readings.nextExpiry == firstReceived + .seconds(60))
        readings.expire(at: firstReceived + .seconds(60))
        assert(readings.snapshots.isEmpty)
        assert(readings.nextExpiry == nil)
    }

    static func testHybridQuotas() throws {
        let requests = ClaudeSource.hybrid.backgroundRequests
        assert(requests == [.poll("anthropic"), .poll("openai")])
        assert(requests.first?.arguments == ["--vendor", "anthropic", "--json", "--keychain", "silent"])
        assert(!requests.contains(.authorizeClaude))
        let start = ContinuousClock().now
        let claude = "anthropic"
        var readings = UsageReadings(claudeSource: .hybrid)
        let status = ClaudeStatus(observedAt: .distantPast, weekly: Window(pct: 68, reset: "23h 9m"),
                                  fiveHour: nil, nextChange: .distantFuture)
        func update(_ reading: EngineReading, at seconds: Int) {
            readings.apply(reading, vendor: claude, receivedAt: start + .seconds(seconds), interval: 30)
            // Hybrid mode never uses the engine's aggregate weekly value.
            assert(readings.snapshots[claude] == nil)
            assert(readings.menuBarEntries.allSatisfy { $0.vendor != claude })
        }

        let payload: [String: Any] = [
            "vendor": claude, "session_verified": true, "stale": false,
            "snapshot": [
                "weekly": ["utilization_pct": 99],
                "sonnet": ["utilization_pct": 12],
                "fable": ["utilization_pct": 1],
                "model_quotas": [["name": "Fable", "window": ["utilization_pct": 1]]],
                "weekly_breakdown": [
                    ["key": "claude_duet", "name": "Claude Duet", "limit_pct": 1, "share_pct": 2],
                    ["key": "claude_code", "name": "Claude Code", "limit_pct": 90, "share_pct": 98],
                ],
            ],
        ]
        let live = EngineReading.decode(try JSONSerialization.data(withJSONObject: payload), vendor: claude)
        let denied = EngineReading.decode(Data(#"{"clear_snapshot":true,"keychain_required":true}"#.utf8), vendor: claude)
        update(denied, at: 0)
        assert(readings.needsClaudeAccess && readings.claudeDetails == nil && readings.nextExpiry == nil)
        assert(readings.statusWeekly(status)?.pct == 68)
        for (product, expected) in [
            (#"{"key":"chats","name":"Chats","limit_pct":12}"#, 68),
            (#"{"key":"claude_code","name":"Claude Code","share_pct":100}"#, 68),
            (#"{"key":"claude_code","name":"Claude Code","limit_pct":0}"#, 0),
        ] {
            let data = Data("""
            {"vendor":"anthropic","stale":false,"snapshot":{
                "weekly":{"utilization_pct":99},"weekly_breakdown":[\(product)]}}
            """.utf8)
            update(EngineReading.decode(data, vendor: claude), at: 1)
            assert(readings.claudeDetails != nil)
            assert(readings.statusWeekly(status)?.pct == expected)
            assert(readings.statusWeekly(status)?.menuEntry?.pct == (expected == 0 ? nil : expected))
        }
        update(live, at: 1)
        let weekly = readings.statusWeekly(status)
        assert(weekly?.name == "Claude Code (7d)" && weekly?.pct == 90 && weekly?.reset == "23h 9m")
        assert(weekly?.menuEntry == MenuBarEntry(vendor: claude, pct: 90, disconnected: false))
        assert(readings.statusWeekly(nil) == nil)
        let details = readings.claudeDetails
        assert(details?.weeklyBreakdown.first?.name == "Claude Duet")
        assert(details?.weeklyBreakdown.first?.limitPct == 1 && details?.fable?.pct == 1)
        assert(!readings.needsClaudeAccess && !readings.detailsAreStale)

        update(denied, at: 10)
        assert(readings.needsClaudeAccess && readings.detailsAreStale && readings.claudeDetails == details)
        assert(readings.statusWeekly(status)?.menuEntry?.pct == 68)
        update(denied, at: 1809)
        assert(readings.claudeDetails == details && readings.nextExpiry == start + .seconds(1810))
        readings.expire(at: start + .seconds(1810))
        assert(readings.claudeDetails == nil && readings.needsClaudeAccess && !readings.detailsAreStale)
        update(live, at: 1811)
        update(denied, at: 1812)
        update(live, at: 1813)
        assert(readings.claudeDetails == details && !readings.needsClaudeAccess && !readings.detailsAreStale)
        assert(readings.statusWeekly(status)?.pct == 90)
        assert(readings.nextExpiry == start + .seconds(1873))

        for error in [EngineReading.credentialsError, .unavailable("Session changed")] {
            update(live, at: 1814)
            update(denied, at: 1815)
            update(error, at: 1816)
            assert(readings.claudeDetails == nil && readings.nextExpiry == nil && !readings.needsClaudeAccess)
        }

        // An upstream network fallback keeps its original 120-second limit.
        guard case .snapshot(let snapshot, _) = live else { preconditionFailure() }
        update(.snapshot(snapshot, staleAge: 110), at: 1820)
        assert(readings.statusWeekly(status)?.pct == 68)
        update(denied, at: 1821)
        assert(readings.detailsAreStale && readings.nextExpiry == start + .seconds(1830))
        readings.expire(at: start + .seconds(1830))
        assert(readings.claudeDetails == nil)

        let codex = EngineReading.decode(Data(#"{"vendor":"openai","stale":false,"snapshot":{"weekly":{"utilization_pct":27}}}"#.utf8), vendor: "openai")
        readings.apply(codex, vendor: "openai", receivedAt: start + .seconds(1840), interval: 30)
        update(live, at: 1840)
        readings.switchClaude(to: .statusLine)
        assert(readings.statusWeekly(status)?.pct == 68)
        update(live, at: 1841)
        update(denied, at: 1842)
        assert(readings.claudeDetails == nil && !readings.needsClaudeAccess)
        readings.switchClaude(to: .keychain)
        readings.apply(live, vendor: claude, receivedAt: start + .seconds(1843), interval: 30)
        assert(readings.snapshots[claude]?.weekly.pct == 99)
        readings.switchClaude(to: .hybrid)
        assert(readings.menuBarEntries == [MenuBarEntry(vendor: "openai", pct: 27, disconnected: false)])
        assert(readings.snapshots[claude] == nil && readings.claudeDetails == nil)
    }

    static func testCredentialGrace() throws {
        let start = ContinuousClock().now
        let claude = "anthropic", codex = "openai"
        func success(_ vendor: String, _ pct: Int) throws -> EngineReading {
            let data = try JSONSerialization.data(withJSONObject: [
                "vendor": vendor, "stale": false, "session_verified": true,
                "snapshot": ["weekly": ["utilization_pct": pct]],
            ])
            return EngineReading.decode(data, vendor: vendor)
        }
        let errorData = Data(#"{"clear_snapshot":true,"credentials_error":true}"#.utf8)
        let rejected = EngineReading.decode(errorData, vendor: codex)
        assert(rejected == .credentialsError)
        for invalid in [
            #"{"credentials_error":true}"#,
            #"{"clear_snapshot":true,"credentials_error":"yes"}"#,
            #"{"clear_snapshot":true,"credentials_error":true,"vendor":"anthropic"}"#,
            #"{"clear_snapshot":true,"credentials_error":true,"session_verified":false}"#,
        ] {
            assert(EngineReading.decode(Data(invalid.utf8), vendor: codex) != .credentialsError)
        }

        var readings = UsageReadings()
        func apply(_ reading: EngineReading, _ vendor: String, _ seconds: Int) {
            readings.apply(reading, vendor: vendor, receivedAt: start + .seconds(seconds), interval: 3600)
        }
        // Neither a cold start nor a previously hidden value creates a label.
        apply(rejected, codex, 0)
        assert(readings.menuBarEntries.isEmpty && readings.nextExpiry == nil)
        apply(try success(codex, 1), codex, 1)
        apply(rejected, codex, 2)
        assert(readings.menuBarEntries.isEmpty && readings.nextExpiry == nil)

        apply(try success(claude, 58), claude, 3)
        apply(try success(codex, 34), codex, 4)
        apply(rejected, codex, 10)
        let held = MenuBarEntry(vendor: codex, pct: 34, disconnected: true)
        assert(readings.menuBarEntries == [
            MenuBarEntry(vendor: claude, pct: 58, disconnected: false), held,
        ])
        assert(held.accessibilityLabel.contains("last known"))
        assert(readings.snapshots[codex] == nil && readings.snapshots[claude] != nil)

        // Both logos can be badged even when no detailed snapshots remain.
        apply(.keychainRequired, claude, 20)
        assert(readings.needsClaudeAccess && readings.snapshots.isEmpty)
        assert(readings.menuBarEntries == [
            MenuBarEntry(vendor: claude, pct: 58, disconnected: true), held,
        ])
        apply(rejected, codex, 1809)
        assert(readings.nextExpiry == start + .seconds(1810))
        assert(readings.menuBarEntries.last == held)
        readings.expire(at: start + .seconds(1810))
        apply(rejected, codex, 1811)
        assert(readings.menuBarEntries.map(\.vendor) == [claude])
        assert(readings.nextExpiry == start + .seconds(1820))

        // Recovery replaces the old value, then a new outage gets its own deadline.
        apply(try success(claude, 62), claude, 1812)
        assert(!readings.needsClaudeAccess && readings.failures[claude] == nil)
        assert(readings.menuBarEntries == [MenuBarEntry(vendor: claude, pct: 62, disconnected: false)])
        apply(.credentialsError, claude, 1815)
        assert(readings.nextExpiry == start + .seconds(3615))
        apply(.unavailable("Session changed"), claude, 1816)
        assert(readings.menuBarEntries.isEmpty && readings.nextExpiry == nil)
    }
}
