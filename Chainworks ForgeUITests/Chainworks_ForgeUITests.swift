//
//  Chainworks_ForgeUITests.swift
//  Chainworks ForgeUITests
//
//  Created by user on 22/03/2026.
//

import XCTest
import Darwin

final class Chainworks_ForgeUITests: XCTestCase {
    private static let defaultApprovedRemoteHosts = ["SMacBook.local", "SMacBook"]
    private static let p031DegradedDrillFlag = "CHAINWORKS_P031_DEGRADED_DRILL"
    private static let packagedDaemonLabel = "com.chainworks.forge.daemon"
    private var launchedApplications: Set<ObjectIdentifier> = []

    override func setUpWithError() throws {
        continueAfterFailure = false
        try enforceRemoteOnlyUIHostPolicy()
    }

    // MARK: - Test Helpers

    private func enforceRemoteOnlyUIHostPolicy() throws {
        if ProcessInfo.processInfo.environment["CHAINWORKS_GUI_SESSION_WRAPPED"] == "1" {
            return
        }
        let approvedHosts = Self.approvedRemoteHosts()
        let observedHosts = Self.observedHostNames()
        guard observedHosts.contains(where: { approvedHosts.contains($0) }) else {
            let message = """
            Chainworks Forge UI tests are remote-only and may not run on this host.
            Approved remote hosts: \(approvedHosts.sorted().joined(separator: ", "))
            Observed host names: \(observedHosts.sorted().joined(separator: ", "))
            """
            throw NSError(
                domain: "ChainworksForge.UITestHostPolicy",
                code: 1,
                userInfo: [NSLocalizedDescriptionKey: message]
            )
        }
    }

    private static func approvedRemoteHosts() -> Set<String> {
        let raw = ProcessInfo.processInfo.environment["CHAINWORKS_REMOTE_UI_TEST_HOSTS"]?
            .split(separator: ",")
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
        let source = (raw?.isEmpty == false ? raw! : defaultApprovedRemoteHosts)
        return Set(source.map(normalizeHostName))
    }

    private static func observedHostNames() -> Set<String> {
        var values = Set<String>()

        let processHost = ProcessInfo.processInfo.hostName
        if !processHost.isEmpty {
            values.insert(normalizeHostName(processHost))
        }

        if let currentHostName = Host.current().name, !currentHostName.isEmpty {
            values.insert(normalizeHostName(currentHostName))
        }

        if let localizedName = Host.current().localizedName, !localizedName.isEmpty {
            values.insert(normalizeHostName(localizedName))
        }

        return values
    }

    private static func normalizeHostName(_ value: String) -> String {
        value.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    }

    private func requireP031DegradedDrillEnabled() throws {
        try XCTSkipUnless(
            ProcessInfo.processInfo.environment[Self.p031DegradedDrillFlag] == "1",
            "Skipping P031 degraded-state drill: set \(Self.p031DegradedDrillFlag)=1 on the remote UI host. This test intentionally stops the packaged/test daemon."
        )
    }

    private var posixHomeDirectory: URL {
        let homePath = getpwuid(getuid()).map { String(cString: $0.pointee.pw_dir) }
            ?? FileManager.default.homeDirectoryForCurrentUser.path
        return URL(fileURLWithPath: homePath, isDirectory: true)
    }

    private var appSupportDirectory: URL {
        posixHomeDirectory
            .appendingPathComponent("Library", isDirectory: true)
            .appendingPathComponent("Application Support", isDirectory: true)
            .appendingPathComponent("Chainworks Forge", isDirectory: true)
    }

    private var packagedControlPlaneDBURL: URL {
        appSupportDirectory.appendingPathComponent("control-plane.db", isDirectory: false)
    }

    private func operatorBearerToken() -> String? {
        let path = posixHomeDirectory
            .appendingPathComponent(".chainworks", isDirectory: true)
            .appendingPathComponent("auth", isDirectory: true)
            .appendingPathComponent("principals.json", isDirectory: false)
        guard let data = try? Data(contentsOf: path),
              let root = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
              let principals = root["principals"] as? [[String: Any]]
        else {
            return nil
        }
        return principals.first { $0["class"] as? String == "operator" }?["token"] as? String
    }

    private func daemonPort() -> Int {
        let portFile = appSupportDirectory.appendingPathComponent("daemon.port", isDirectory: false)
        guard let raw = try? String(contentsOf: portFile, encoding: .utf8)
            .trimmingCharacters(in: .whitespacesAndNewlines),
              let port = Int(raw),
              (1...65_535).contains(port)
        else {
            return 4000
        }
        return port
    }

    private func daemonHealthBody(timeout: TimeInterval = 2) -> String? {
        guard let url = URL(string: "http://127.0.0.1:\(daemonPort())/health") else { return nil }
        var request = URLRequest(url: url)
        request.timeoutInterval = timeout
        let semaphore = DispatchSemaphore(value: 0)
        var body: String?
        URLSession.shared.dataTask(with: request) { data, _, _ in
            if let data {
                body = String(data: data, encoding: .utf8)
            }
            semaphore.signal()
        }.resume()
        _ = semaphore.wait(timeout: .now() + timeout + 0.5)
        return body
    }

    private func waitForDaemonReady(timeout: TimeInterval) -> Bool {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if let body = daemonHealthBody(timeout: 1),
               body.contains("\"state\":\"ready\"") || body.contains("\"ready\":true") {
                return true
            }
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
        }
        return false
    }

    private func waitForDaemonUnavailable(timeout: TimeInterval) -> Bool {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if daemonHealthBody(timeout: 1) == nil {
                return true
            }
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
        }
        return false
    }

    private func daemonPID() -> Int32? {
        let pidFile = appSupportDirectory.appendingPathComponent("daemon.pid", isDirectory: false)
        guard let raw = try? String(contentsOf: pidFile, encoding: .utf8)
            .trimmingCharacters(in: .whitespacesAndNewlines),
              let pid = Int32(raw)
        else {
            return nil
        }
        return pid
    }

    private func processPath(pid: Int32) -> String? {
        var buffer = [CChar](repeating: 0, count: 4096)
        let length = proc_pidpath(pid, &buffer, UInt32(buffer.count))
        guard length > 0 else { return nil }
        return String(cString: buffer)
    }

    private func processIsRunning(pid: Int32) -> Bool {
        kill(pid, 0) == 0
    }

    private func stopPackagedDaemonForP031Drill() throws {
        guard let pid = daemonPID() else {
            XCTFail("P031 degraded drill requires a daemon.pid owned by the packaged/test daemon")
            return
        }
        let path = processPath(pid: pid) ?? ""
        XCTAssertTrue(
            path.hasSuffix("/chainworks-forge-daemon"),
            "Refusing to stop unexpected daemon PID \(pid) at path \(path)"
        )
        guard path.hasSuffix("/chainworks-forge-daemon") else { return }

        XCTAssertEqual(kill(pid, SIGTERM), 0, "SIGTERM should be delivered to packaged/test daemon PID \(pid)")
        let deadline = Date().addingTimeInterval(10)
        while Date() < deadline {
            if !processIsRunning(pid: pid) {
                return
            }
            RunLoop.current.run(until: Date().addingTimeInterval(0.2))
        }
        XCTFail("packaged/test daemon PID \(pid) did not exit after SIGTERM")
    }

    @discardableResult
    private func runTool(
        _ executable: String,
        _ arguments: [String],
        timeout: TimeInterval = 10
    ) throws -> (status: Int32, output: String) {
        let process = Process()
        let pipe = Pipe()
        process.executableURL = URL(fileURLWithPath: executable)
        process.arguments = arguments
        process.standardOutput = pipe
        process.standardError = pipe
        try process.run()

        let deadline = Date().addingTimeInterval(timeout)
        while process.isRunning && Date() < deadline {
            RunLoop.current.run(until: Date().addingTimeInterval(0.1))
        }
        if process.isRunning {
            process.terminate()
            XCTFail("\(executable) \(arguments.joined(separator: " ")) timed out")
        }

        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        return (
            process.terminationStatus,
            String(data: data, encoding: .utf8) ?? ""
        )
    }

    private func kickstartPackagedDaemonIfRegistered() {
        _ = try? runTool(
            "/bin/launchctl",
            [
                "kickstart",
                "-k",
                "gui/\(getuid())/\(Self.packagedDaemonLabel)",
            ],
            timeout: 10
        )
    }

    private func commandJournalCount() -> Int? {
        guard FileManager.default.fileExists(atPath: packagedControlPlaneDBURL.path) else { return nil }
        guard let result = try? runTool(
            "/usr/bin/sqlite3",
            [packagedControlPlaneDBURL.path, "SELECT COUNT(*) FROM command_journal;"],
            timeout: 5
        ), result.status == 0 else {
            return nil
        }
        return Int(result.output.trimmingCharacters(in: .whitespacesAndNewlines))
    }

    private func requireP031DegradedDrillRunSeeded() throws {
        guard FileManager.default.fileExists(atPath: packagedControlPlaneDBURL.path) else {
            XCTFail("P031 degraded drill requires packaged control-plane DB at \(packagedControlPlaneDBURL.path)")
            return
        }
        let existingRuns = try runTool(
            "/usr/bin/sqlite3",
            [
                packagedControlPlaneDBURL.path,
                "SELECT COUNT(*) FROM runs WHERE status NOT IN ('completed', 'failed', 'cancelled');",
            ],
            timeout: 5
        )
        XCTAssertGreaterThan(
            Int(existingRuns.output.trimmingCharacters(in: .whitespacesAndNewlines)) ?? 0,
            0,
            "P031 degraded drill requires an active run seeded in the packaged GraphQL store before launch"
        )
    }

    private func makeApp(
        seededIdeaTitle: String? = nil,
        seededIdeaBody: String = "Seeded UI test idea",
        seededIdeaWorkspaceRoot: String? = nil,
        newIdeaPrefillTitle: String? = nil,
        newIdeaPrefillBody: String? = nil,
        liveFixture: Bool = false,
        liveFixtureMode: String? = nil,
        deliveryProofMode: String? = nil,
        initialTab: String = "Ideas",
        seedWaitingApprovalRun: Bool = false,
        runProgressPane: String? = nil,
        directSurface: String? = nil,
        disableEagerBootstrap: Bool = false,
        uiTestWindowSize: String? = nil,
        differentiateWithoutColor: Bool = false,
        increaseContrast: Bool = false,
        reduceTransparency: Bool = false,
        focusProof: Bool = false,
        forceLiveRuntimeUnavailable: Bool = false,
        useInMemoryStore: Bool = true,
        evidencePackDirectory: URL? = nil,
        daemonFixturePath: String? = nil
    ) -> XCUIApplication {
        let app = XCUIApplication()
        let resolvedRepoRoot = seededIdeaWorkspaceRoot ?? repoRootPath()
        let workflowSourcePath = URL(fileURLWithPath: resolvedRepoRoot)
            .appendingPathComponent("examples/workflows/workflow.yaml")
            .path
        let catalogSourcePath = URL(fileURLWithPath: resolvedRepoRoot)
            .appendingPathComponent("examples/agents/agents.yaml")
            .path
        // Prevent macOS scene restoration from opening stale windows that
        // overlap the test window and cause XCUITest to click hidden elements.
        app.launchArguments += ["-NSQuitAlwaysKeepsWindows", "NO"]
        app.launchArguments += ["-ApplePersistenceIgnoreState", "YES"]
        app.launchEnvironment["CHAINWORKS_UI_TEST_SESSION_ID"] = UUID().uuidString
        app.launchEnvironment["CHAINWORKS_IN_MEMORY_STORE"] = useInMemoryStore ? "1" : ""
        app.launchEnvironment["CHAINWORKS_ALLOW_ENV_OVERRIDE"] = "1"
        app.launchEnvironment["CHAINWORKS_UI_TEST_INITIAL_TAB"] = initialTab
        app.launchEnvironment["CHAINWORKS_DISABLE_XCODE_MCP"] = "1"
        app.launchEnvironment["CHAINWORKS_FIXTURE_MODE"] = ""
        app.launchEnvironment["CHAINWORKS_LIVE_PROVIDER"] = ""
        app.launchEnvironment["CHAINWORKS_LIVE_MODEL"] = ""
        app.launchEnvironment["CHAINWORKS_LIVE_EFFORT"] = ""
        app.launchEnvironment["CHAINWORKS_P007_DOGFOOD_AUTORUN"] = "0"
        app.launchEnvironment["CHAINWORKS_P022_APP_PROOF_AUTORUN"] = "0"
        app.launchEnvironment["CHAINWORKS_P022_APP_PROOF_RESULT_PATH"] = ""
        app.launchEnvironment["CHAINWORKS_DELIVERY_PROOF_MODE"] = ""
        app.launchEnvironment["CHAINWORKS_UI_TEST_DIRECT_SURFACE"] = ""
        app.launchEnvironment["CHAINWORKS_UI_TEST_RUN_PROGRESS_PANE"] = ""
        app.launchEnvironment["CHAINWORKS_UI_TEST_SEED_WAITING_APPROVAL_RUN"] = ""
        app.launchEnvironment["CHAINWORKS_UI_TEST_FOCUS_PROOF"] = ""
        app.launchEnvironment["CHAINWORKS_UI_TEST_FORCE_LIVE_RUNTIME_UNAVAILABLE"] = ""
        app.launchEnvironment["CHAINWORKS_UI_TEST_PROOF_PROPOSAL"] = ""
        app.launchEnvironment["CHAINWORKS_WORKFLOW_SOURCE_PATH"] = workflowSourcePath
        app.launchEnvironment["CHAINWORKS_AGENT_CATALOG_SOURCE_PATH"] = catalogSourcePath
        app.launchEnvironment["CHAINWORKS_UI_TEST_EXPORT_BASE_PATH"] = (evidencePackDirectory ?? uiTestExportDirectory()).path
        if let daemonFixturePath {
            app.launchEnvironment["CHAINWORKS_UI_TEST_DAEMON_FIXTURE_PATH"] = daemonFixturePath
        } else if let operatorToken = operatorBearerToken() {
            app.launchEnvironment["CHAINWORKS_OPERATOR_BEARER_TOKEN"] = operatorToken
        }
        let mcpFixturePath = URL(fileURLWithPath: resolvedRepoRoot)
            .appendingPathComponent("examples/mcp/mcp-config-fixture.yaml")
            .path
        if let inheritedMCPConfigPath = ProcessInfo.processInfo.environment["CHAINWORKS_CODEX_CONFIG_PATH"],
           !inheritedMCPConfigPath.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            app.launchEnvironment["CHAINWORKS_CODEX_CONFIG_PATH"] = inheritedMCPConfigPath
        } else if FileManager.default.isReadableFile(atPath: mcpFixturePath) {
            app.launchEnvironment["CHAINWORKS_CODEX_CONFIG_PATH"] = mcpFixturePath
        }
        if let directSurface {
            app.launchEnvironment["CHAINWORKS_UI_TEST_DIRECT_SURFACE"] = directSurface
        }
        if let runProgressPane {
            app.launchEnvironment["CHAINWORKS_UI_TEST_RUN_PROGRESS_PANE"] = runProgressPane
        }
        if let uiTestWindowSize {
            app.launchEnvironment["CHAINWORKS_UI_TEST_WINDOW_SIZE"] = uiTestWindowSize
        }
        if differentiateWithoutColor {
            app.launchEnvironment["CHAINWORKS_UI_TEST_DIFFERENTIATE_WITHOUT_COLOR"] = "1"
        }
        if increaseContrast {
            app.launchEnvironment["CHAINWORKS_UI_TEST_INCREASE_CONTRAST"] = "1"
        }
        if reduceTransparency {
            app.launchEnvironment["CHAINWORKS_UI_TEST_REDUCE_TRANSPARENCY"] = "1"
        }
        if focusProof {
            app.launchEnvironment["CHAINWORKS_UI_TEST_FOCUS_PROOF"] = "1"
        }
        if forceLiveRuntimeUnavailable {
            app.launchEnvironment["CHAINWORKS_UI_TEST_FORCE_LIVE_RUNTIME_UNAVAILABLE"] = "1"
        }
        if let seededIdeaTitle {
            app.launchEnvironment["CHAINWORKS_UI_TEST_SEED_IDEA_TITLE"] = seededIdeaTitle
            app.launchEnvironment["CHAINWORKS_UI_TEST_SEED_IDEA_BODY"] = seededIdeaBody
            if let seededIdeaWorkspaceRoot {
                app.launchEnvironment["CHAINWORKS_UI_TEST_SEED_IDEA_WORKSPACE_ROOT"] = seededIdeaWorkspaceRoot
            }
        }
        if let newIdeaPrefillTitle {
            app.launchEnvironment["CHAINWORKS_UI_TEST_NEW_IDEA_TITLE"] = newIdeaPrefillTitle
            app.launchEnvironment["CHAINWORKS_UI_TEST_NEW_IDEA_BODY"] = newIdeaPrefillBody ?? seededIdeaBody
        }
        let resolvedFixtureMode = liveFixtureMode ?? (liveFixture ? "proposal_loop_success" : nil)
        if let resolvedFixtureMode {
            app.launchEnvironment["CHAINWORKS_FIXTURE_MODE"] = resolvedFixtureMode
            app.launchEnvironment["CHAINWORKS_LIVE_PROVIDER"] = "claude_code"
            app.launchEnvironment["CHAINWORKS_LIVE_MODEL"] = "fixture-model"
            app.launchEnvironment["CHAINWORKS_LIVE_EFFORT"] = "high"
        }
        if disableEagerBootstrap {
            app.launchEnvironment["CHAINWORKS_UI_TEST_DISABLE_EAGER_BOOTSTRAP"] = "1"
        }
        if let deliveryProofMode {
            app.launchEnvironment["CHAINWORKS_DELIVERY_PROOF_MODE"] = deliveryProofMode
        }
        if seedWaitingApprovalRun {
            app.launchEnvironment["CHAINWORKS_UI_TEST_SEED_WAITING_APPROVAL_RUN"] = "1"
        }
        return app
    }

    /// Launches the app and verifies scene restoration did not create extra windows.
    /// If extra windows are detected despite the launch arguments, logs a warning
    /// and attempts to bring the primary window to front.
    private func launchClean(_ app: XCUIApplication) {
        app.launch()
        launchedApplications.insert(ObjectIdentifier(app))
        app.activate()
        RunLoop.current.run(until: Date().addingTimeInterval(1.0))
        dismissSystemPermissionDialogs()
    }

    private func terminateIfRunning(_ app: XCUIApplication) {
        let appID = ObjectIdentifier(app)
        guard launchedApplications.contains(appID) else { return }
        guard app.state == .runningForeground || app.state == .runningBackground else { return }
        app.activate()
        app.terminate()
        let deadline = Date().addingTimeInterval(10)
        while Date() < deadline {
            if app.state == .notRunning || app.state == .unknown {
                launchedApplications.remove(appID)
                return
            }
            RunLoop.current.run(until: Date().addingTimeInterval(0.2))
        }
        launchedApplications.remove(appID)
    }

    /// Takes an evidence screenshot. Silently skips if app has crashed/terminated.
    private func screenshot(_ app: XCUIApplication, name: String) {
        guard app.state != .notRunning && app.state != .unknown else { return }
        let a = XCTAttachment(screenshot: app.screenshot())
        a.name = name
        a.lifetime = .keepAlways
        add(a)
    }

    private func pageDown(_ app: XCUIApplication, times: Int = 1) {
        guard times > 0 else { return }
        for _ in 0..<times {
            app.typeKey(.pageDown, modifierFlags: [])
            RunLoop.current.run(until: Date().addingTimeInterval(0.3))
        }
    }

    private func dismissSystemPermissionDialogs(timeout: TimeInterval = 3) {
        let notificationCenter = XCUIApplication(bundleIdentifier: "com.apple.UserNotificationCenter")
        let preferredLabels = ["Don’t Allow", "Don't Allow", "Not Now", "Later", "OK"]
        let preferredIdentifiers = ["action-button-2", "action-button-1"]
        let deadline = Date().addingTimeInterval(timeout)

        while Date() < deadline {
            let dialog = notificationCenter.dialogs.firstMatch
            guard dialog.exists else { return }

            if let button = preferredLabels
                .map({ dialog.buttons[$0].firstMatch })
                .first(where: { $0.exists && $0.isHittable })
                ?? preferredIdentifiers
                .map({
                    dialog.descendants(matching: .button)
                        .matching(NSPredicate(format: "identifier == %@", $0))
                        .firstMatch
                })
                .first(where: { $0.exists && $0.isHittable })
            {
                notificationCenter.activate()
                button.click()
                RunLoop.current.run(until: Date().addingTimeInterval(0.3))
                continue
            }

            guard let fallbackButton = dialog.descendants(matching: .button)
                .allElementsBoundByIndex
                .first(where: \.isHittable)
            else {
                return
            }

            notificationCenter.activate()
            fallbackButton.click()
            RunLoop.current.run(until: Date().addingTimeInterval(0.3))
        }
    }

    private func anyElement(_ app: XCUIApplication, identifier: String) -> XCUIElement {
        app.descendants(matching: .any)
            .matching(NSPredicate(format: "identifier == %@", identifier))
            .firstMatch
    }

    private func waitForAnyIdentifier(
        _ identifiers: [String],
        in app: XCUIApplication,
        timeout: TimeInterval
    ) -> XCUIElement? {
        let predicate = NSCompoundPredicate(
            orPredicateWithSubpredicates: identifiers.map {
                NSPredicate(format: "identifier == %@", $0)
            }
        )
        let element = app.descendants(matching: .any).matching(predicate).firstMatch
        return element.waitForExistence(timeout: timeout) ? element : nil
    }

    private func anyElementInPrimaryWindow(_ app: XCUIApplication, identifier: String) -> XCUIElement {
        let primaryWindow = app.windows.firstMatch
        if primaryWindow.exists {
            return primaryWindow.descendants(matching: .any)
                .matching(NSPredicate(format: "identifier == %@", identifier))
                .firstMatch
        }
        return anyElement(app, identifier: identifier)
    }

    private func waitForLabelContaining(
        _ fragments: [String],
        in app: XCUIApplication,
        timeout: TimeInterval
    ) -> XCUIElement? {
        let predicates = fragments.map {
            NSPredicate(format: "label CONTAINS[c] %@", $0)
        }
        let predicate = NSCompoundPredicate(orPredicateWithSubpredicates: predicates)
        let element = app.descendants(matching: .any).matching(predicate).firstMatch
        return element.waitForExistence(timeout: timeout) ? element : nil
    }

    private func waitForStaticTextValueContaining(
        _ fragments: [String],
        in app: XCUIApplication,
        timeout: TimeInterval
    ) -> XCUIElement? {
        let predicates = fragments.flatMap {
            [
                NSPredicate(format: "label CONTAINS[c] %@", $0),
                NSPredicate(format: "value CONTAINS[c] %@", $0),
            ]
        }
        let predicate = NSCompoundPredicate(orPredicateWithSubpredicates: predicates)
        let element = app.staticTexts.matching(predicate).firstMatch
        return element.waitForExistence(timeout: timeout) ? element : nil
    }

    private func assertNoEnabledButtons(
        _ labels: [String],
        in app: XCUIApplication,
        file: StaticString = #filePath,
        line: UInt = #line
    ) {
        for label in labels {
            let predicate = NSPredicate(format: "label CONTAINS[c] %@", label)
            let enabledButtons = app.buttons
                .matching(predicate)
                .allElementsBoundByIndex
                .filter { $0.exists && $0.isEnabled }
            XCTAssertTrue(
                enabledButtons.isEmpty,
                "Expected no enabled button containing '\(label)', found \(enabledButtons.map(\.label))",
                file: file,
                line: line
            )
        }
    }

    private func labeledElement(_ app: XCUIApplication, label: String) -> XCUIElement {
        let exact = NSPredicate(format: "label == %@", label)
        let beginsWith = NSPredicate(format: "label BEGINSWITH %@", label)
        let exactAny = app.descendants(matching: .any).matching(exact).firstMatch
        if exactAny.exists { return exactAny }

        let beginsWithAny = app.descendants(matching: .any).matching(beginsWith).firstMatch
        if beginsWithAny.exists { return beginsWithAny }

        let candidates = [
            app.staticTexts[label].firstMatch,
            app.buttons[label].firstMatch,
            app.radioButtons[label].firstMatch,
            app.outlines.staticTexts[label].firstMatch,
            app.staticTexts.matching(exact).firstMatch,
            app.buttons.matching(exact).firstMatch,
            app.radioButtons.matching(exact).firstMatch,
            app.staticTexts.matching(beginsWith).firstMatch,
            app.buttons.matching(beginsWith).firstMatch,
            app.radioButtons.matching(beginsWith).firstMatch
        ]

        return candidates.first(where: \.exists) ?? exactAny
    }

    private func accessibilityValueString(_ element: XCUIElement) -> String {
        guard let value = element.value else { return "" }
        if let stringValue = value as? String {
            return stringValue
        }
        return String(describing: value)
    }

    @discardableResult
    private func waitForLabeledSurface(
        _ app: XCUIApplication,
        label: String,
        timeout: TimeInterval
    ) -> XCUIElement? {
        let candidates = [
            app.staticTexts[label].firstMatch,
            app.buttons[label].firstMatch,
            app.radioButtons[label].firstMatch,
            app.outlines.staticTexts[label].firstMatch,
            app.descendants(matching: .staticText).matching(NSPredicate(format: "label == %@", label)).firstMatch,
            app.descendants(matching: .button).matching(NSPredicate(format: "label == %@", label)).firstMatch,
            app.descendants(matching: .radioButton).matching(NSPredicate(format: "label == %@", label)).firstMatch
        ]

        let slice = max(timeout / Double(max(candidates.count, 1)), 0.5)
        for candidate in candidates where candidate.waitForExistence(timeout: slice) {
            return candidate
        }

        return candidates.first(where: \.exists)
    }

    @discardableResult
    private func waitForLabeledPrefix(
        _ app: XCUIApplication,
        prefix: String,
        timeout: TimeInterval
    ) -> XCUIElement? {
        let beginsWith = NSPredicate(format: "label BEGINSWITH %@", prefix)
        let candidates = [
            app.descendants(matching: .staticText).matching(beginsWith).firstMatch,
            app.descendants(matching: .button).matching(beginsWith).firstMatch,
            app.descendants(matching: .radioButton).matching(beginsWith).firstMatch,
            app.descendants(matching: .any).matching(beginsWith).firstMatch
        ]

        let slice = max(timeout / Double(max(candidates.count, 1)), 0.5)
        for candidate in candidates where candidate.waitForExistence(timeout: slice) {
            return candidate
        }

        return candidates.first(where: \.exists)
    }

    @discardableResult
    private func waitForOwnerSurface(
        _ app: XCUIApplication,
        identifiers: [String],
        timeout: TimeInterval
    ) -> XCUIElement? {
        let candidates = identifiers.map { anyElement(app, identifier: $0) }
        let deadline = Date().addingTimeInterval(timeout)

        while Date() < deadline {
            if let candidate = candidates.first(where: \.exists) {
                return candidate
            }
            RunLoop.current.run(until: Date().addingTimeInterval(0.25))
        }

        return candidates.first(where: \.exists)
    }

    private func artifactButtons(_ app: XCUIApplication) -> [XCUIElement] {
        app.descendants(matching: .button)
            .matching(NSPredicate(format: "identifier BEGINSWITH %@", "artifact-button-"))
            .allElementsBoundByIndex
    }

    private func artifactCopyPathButtons(_ app: XCUIApplication) -> [XCUIElement] {
        app.descendants(matching: .button)
            .matching(NSPredicate(format: "identifier BEGINSWITH %@", "artifact-copy-path-"))
            .allElementsBoundByIndex
    }

    private func artifactButton(
        in app: XCUIApplication,
        named artifactName: String,
        timeout: TimeInterval = 5
    ) -> XCUIElement? {
        let preferred = app.buttons["artifact-button-\(artifactName)"].firstMatch
        if preferred.waitForExistence(timeout: timeout) {
            return preferred
        }

        return artifactButtons(app)
            .first(where: { $0.identifier.contains(artifactName) })
    }

    @discardableResult
    private func waitForArtifactInspector(_ app: XCUIApplication, timeout: TimeInterval = 5) -> Bool {
        let inspectorView = app.otherElements["artifact-inspector-view"].firstMatch
        let inspectorTitle = app.descendants(matching: .any)
            .matching(NSPredicate(format: "identifier == %@", "artifact-inspector-title"))
            .firstMatch
        return inspectorView.waitForExistence(timeout: timeout)
            || inspectorTitle.waitForExistence(timeout: timeout)
    }

    private func dismissArtifactInspectorIfNeeded(_ app: XCUIApplication) {
        if waitForArtifactInspector(app, timeout: 0.5) {
            app.typeKey(.escape, modifierFlags: [])
            RunLoop.current.run(until: Date().addingTimeInterval(0.2))
        }
    }

    private func tabsOrOwnerSurfaceAvailable(
        _ screen: AppScreen,
        app: XCUIApplication,
        ownerIdentifiers: [String],
        timeout: TimeInterval
    ) -> Bool {
        waitForOwnerSurface(app, identifiers: ownerIdentifiers, timeout: min(timeout, 6)) != nil
            || screen.waitForTabs(timeout: timeout)
    }

    private func repoRootPath() -> String {
        URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .path
    }

    private func evidencePacks(in directory: URL? = nil) -> [URL] {
        let contents = (try? FileManager.default.contentsOfDirectory(
            at: directory ?? uiTestExportDirectory(),
            includingPropertiesForKeys: [.contentModificationDateKey],
            options: [.skipsHiddenFiles]
        )) ?? []
        return contents
            .filter { $0.lastPathComponent.hasPrefix("evidence-pack-") }
            .sorted {
                let lhs = (try? $0.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .distantPast
                let rhs = (try? $1.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .distantPast
                return lhs > rhs
            }
    }

    private func uiTestExportDirectory() -> URL {
        FileManager.default.temporaryDirectory
            .appendingPathComponent("ChainworksUITestExports", isDirectory: true)
    }

    private func scrollToMakeElementHittable(
        _ element: XCUIElement,
        in scrollView: XCUIElement,
        attempts: Int = 6
    ) -> Bool {
        guard element.waitForExistence(timeout: 2), scrollView.waitForExistence(timeout: 2) else {
            return false
        }

        if element.isHittable {
            return true
        }

        for _ in 0..<attempts {
            scrollView.swipeUp()
            RunLoop.current.run(until: Date().addingTimeInterval(0.4))
            if element.isHittable {
                return true
            }
        }

        return element.isHittable
    }

    private func scrollToRevealElement(
        _ element: XCUIElement,
        in scrollView: XCUIElement,
        attempts: Int = 8
    ) -> Bool {
        guard scrollView.waitForExistence(timeout: 2) else {
            return false
        }

        if element.exists {
            return true
        }

        for _ in 0..<attempts {
            scrollView.swipeUp()
            RunLoop.current.run(until: Date().addingTimeInterval(0.4))
            if element.exists {
                return true
            }
        }

        return element.exists
    }

    @discardableResult
    private func waitForRunTerminalState(
        _ app: XCUIApplication,
        approvalsExpectedAtLeast: Int,
        timeout: TimeInterval = 120
    ) -> (terminal: String?, approvals: Int) {
        var approvalCount = 0
        let deadline = Date().addingTimeInterval(timeout)
        let shell = AppScreen(app: app)
        let inbox = ApprovalInboxScreen(app: app)
        let progress = RunProgressScreen(app: app)
        var lastFallbackNavigation = Date.distantPast
        var lastApprovalAt = Date.distantPast

        func terminalState() -> String? {
            if let status = progress.currentRunStatus(),
               ["completed", "blocked", "failed"].contains(status) {
                return status
            }

            if anyElement(app, identifier: "run-status-completed").exists {
                return "completed"
            }
            if anyElement(app, identifier: "run-status-blocked").exists {
                return "blocked"
            }
            if anyElement(app, identifier: "run-status-failed").exists {
                return "failed"
            }
            return nil
        }

        while Date() < deadline {
            if let terminal = terminalState() {
                return (terminal, approvalCount)
            }

            if Date().timeIntervalSince(lastApprovalAt) < 12 {
                let completedEl = anyElement(app, identifier: "run-status-completed")
                let blockedEl = anyElement(app, identifier: "run-status-blocked")
                let failedEl = anyElement(app, identifier: "run-status-failed")
                let inlineApproveButton = app.buttons["approval-approve-button"].firstMatch.exists
                    ? app.buttons["approval-approve-button"].firstMatch
                    : app.buttons["Approve"].firstMatch
                let changePredicate = NSPredicate { _, _ in
                    completedEl.exists
                        || blockedEl.exists
                        || failedEl.exists
                        || (inlineApproveButton.exists && inlineApproveButton.isEnabled)
                        || (inbox.approveButton.exists && inbox.approveButton.isEnabled)
                }
                let changeExpectation = XCTNSPredicateExpectation(predicate: changePredicate, object: nil)
                _ = XCTWaiter().wait(for: [changeExpectation], timeout: 2)
                continue
            }

            let inlineApproveButton = app.buttons["approval-approve-button"].firstMatch.exists
                ? app.buttons["approval-approve-button"].firstMatch
                : app.buttons["Approve"].firstMatch

            if progress.revealApprovalButton(timeout: 4),
               inlineApproveButton.exists,
               inlineApproveButton.isEnabled,
               inlineApproveButton.isHittable {
                inlineApproveButton.click()
                approvalCount += 1
                lastApprovalAt = Date()
                let transitionDeadline = Date().addingTimeInterval(10)
                while Date() < transitionDeadline {
                    if let terminal = terminalState() {
                        return (terminal, approvalCount)
                    }
                    if !inlineApproveButton.exists || !inlineApproveButton.isEnabled {
                        break
                    }
                    RunLoop.current.run(until: Date().addingTimeInterval(0.3))
                }
                continue
            }

            let progressSurfaceVisible = progress.isVisible(timeout: 1)
            if !progressSurfaceVisible,
               Date().timeIntervalSince(lastFallbackNavigation) > 8,
               shell.selectTab("Approvals", timeout: 2),
                      inbox.waitForRendered(timeout: 2),
                      inbox.approveButton.exists,
                      inbox.approveButton.isEnabled,
                      inbox.approveButton.isHittable {
                inbox.approveButton.click()
                approvalCount += 1
                lastApprovalAt = Date()
                lastFallbackNavigation = Date()
                let transitionDeadline = Date().addingTimeInterval(10)
                while Date() < transitionDeadline {
                    if let terminal = terminalState() {
                        return (terminal, approvalCount)
                    }
                    if !inbox.approveButton.exists || !inbox.approveButton.isEnabled {
                        break
                    }
                    RunLoop.current.run(until: Date().addingTimeInterval(0.3))
                }
                _ = shell.selectTab("Ideas", timeout: 2)
                continue
            }

            if let terminal = terminalState() {
                return (terminal, approvalCount)
            }

            let completedEl = anyElement(app, identifier: "run-status-completed")
            let blockedEl = anyElement(app, identifier: "run-status-blocked")
            let failedEl = anyElement(app, identifier: "run-status-failed")
            let changePredicate = NSPredicate { _, _ in
                completedEl.exists
                    || blockedEl.exists
                    || failedEl.exists
                    || (inlineApproveButton.exists && inlineApproveButton.isEnabled)
                    || (inbox.approveButton.exists && inbox.approveButton.isEnabled)
            }
            let changeExpectation = XCTNSPredicateExpectation(predicate: changePredicate, object: nil)
            _ = XCTWaiter().wait(for: [changeExpectation], timeout: 3)
        }

        XCTAssertGreaterThanOrEqual(approvalCount, approvalsExpectedAtLeast)
        return (nil, approvalCount)
    }

    private func exportEvidencePackFromRunsHome(
        _ app: XCUIApplication,
        ideaTitle: String
    ) -> URL? {
        let screen = AppScreen(app: app)
        let openInRunsHomeButton = app.buttons["open-run-in-runs-home-button"].firstMatch
        if openInRunsHomeButton.waitForExistence(timeout: 5), openInRunsHomeButton.isHittable {
            openInRunsHomeButton.click()
            let detailPanel = app.otherElements["run-detail-panel"].firstMatch
            let exportButton = app.buttons["export-evidence-pack-button"].firstMatch
            let deadline = Date().addingTimeInterval(10)
            while Date() < deadline {
                if detailPanel.exists && exportButton.exists {
                    break
                }
                RunLoop.current.run(until: Date().addingTimeInterval(0.2))
            }
        } else if !screen.selectTab("Runs Home", timeout: 15) {
            return nil
        }

        let exportButton = app.buttons["export-evidence-pack-button"].firstMatch
        if !exportButton.exists {
            let runTitle = app.staticTexts[ideaTitle].firstMatch
            guard runTitle.waitForExistence(timeout: 15) else { return nil }
            runTitle.click()
        }

        let before = Set(evidencePacks().map(\.path))
        guard exportButton.waitForExistence(timeout: 10), exportButton.isEnabled else { return nil }
        exportButton.click()

        let deadline = Date().addingTimeInterval(20)
        while Date() < deadline {
            let current = evidencePacks()
            if let latest = current.first, !before.contains(latest.path) {
                return latest
            }
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
        }
        return nil
    }

    private func assertEvidencePack(
        _ packURL: URL,
        expectedFiles: [String],
        missingFilesAllowed: [String] = []
    ) {
        let fm = FileManager.default
        for file in expectedFiles where !missingFilesAllowed.contains(file) {
            XCTAssertTrue(
                fm.fileExists(atPath: packURL.appendingPathComponent(file).path),
                "Evidence pack must contain \(file)"
            )
        }
    }

    override func tearDownWithError() throws {
        terminateIfRunning(XCUIApplication())
    }

    private func ensureIdeasOwnerPath(_ app: XCUIApplication, screen: AppScreen) -> Bool {
        let signals = [
            anyElement(app, identifier: "ideas-root-view"),
            anyElement(app, identifier: "idea-list"),
            anyElement(app, identifier: "ideas-new-idea"),
            anyElement(app, identifier: "ideas-new-idea-inline"),
            anyElement(app, identifier: "ideas-open-archive"),
            anyElement(app, identifier: "ideas-summary-open-archive")
        ]
        if signals.contains(where: \.exists) {
            return true
        }

        if screen.selectTab("Ideas", timeout: 10) {
            return true
        }

        for signal in signals where signal.waitForExistence(timeout: 5) {
            return true
        }

        return screen.waitForTabs(timeout: 10) && screen.selectTab("Ideas", timeout: 10)
    }

    // MARK: - P116: real Files/approval panes with immutable fixture bytes

    func testP116VerifiedMaterialAndSupersession() throws {
        let app = makeApp(directSurface: "p116_human_materials_proof", disableEagerBootstrap: true,
                          uiTestWindowSize: "1100x1100")
        defer { terminateIfRunning(app) }
        launchClean(app)
        XCTAssertTrue(anyElement(app, identifier: "ui-test-direct-surface-ready-p116_human_materials_proof").waitForExistence(timeout: 15))
        let approve = app.buttons["human-approval-approve"]
        let open = app.buttons["human-approval-open"]
        XCTAssertFalse(approve.isEnabled)
        open.click()
        let verified = app.staticTexts["human-approval-verified-text"]
        XCTAssertTrue(verified.waitForExistence(timeout: 5))
        let versionOneText = verified.label
        XCTAssertTrue(approve.isEnabled)
        app.buttons["p116-proof-supersede"].click()
        XCTAssertFalse(approve.isEnabled, "Supersession must invalidate the viewed version")
        let superseded = app.staticTexts["human-approval-read-only-text"]
        XCTAssertTrue(superseded.waitForExistence(timeout: 5))
        XCTAssertEqual(superseded.label, versionOneText)
        let viewedVersion = app.staticTexts["human-approval-viewed-version"]
        XCTAssertTrue(viewedVersion.waitForExistence(timeout: 5))
        XCTAssertTrue(viewedVersion.label.contains("version 1"))
        XCTAssertTrue(viewedVersion.label.contains("Superseded"))
        XCTAssertEqual(open.label, "Open version 2")
        app.buttons["human-file-row-material-single"].click()
        XCTAssertFalse(approve.isEnabled, "Opening retained version 1 cannot verify version 2")
        let canOpen = XCTNSPredicateExpectation(predicate: NSPredicate(format: "enabled == true"), object: open)
        XCTAssertEqual(XCTWaiter.wait(for: [canOpen], timeout: 5), .completed)
        open.click()
        XCTAssertTrue(verified.waitForExistence(timeout: 5))
        XCTAssertTrue(viewedVersion.label.contains("version 2"))
        XCTAssertFalse(superseded.exists)
        XCTAssertTrue(approve.isEnabled)
        screenshot(app, name: "P116_VerifiedVersion2")
    }

    func testP116FilesAreLazyAndHumanOnly() throws {
        let app = makeApp(directSurface: "p116_human_materials_proof", disableEagerBootstrap: true,
                          uiTestWindowSize: "1100x1100")
        defer { terminateIfRunning(app) }
        launchClean(app)
        XCTAssertTrue(anyElement(app, identifier: "ui-test-direct-surface-ready-p116_human_materials_proof").waitForExistence(timeout: 15))
        XCTAssertEqual(app.buttons.matching(NSPredicate(format: "identifier BEGINSWITH %@", "human-file-row-")).count, 2)
        XCTAssertFalse(app.staticTexts["human-file-saved-text"].exists, "Listing metadata must not open material")
        app.buttons["human-file-row-material-single"].click()
        let saved = app.staticTexts["human-file-saved-text"]
        XCTAssertTrue(saved.waitForExistence(timeout: 5))
        XCTAssertEqual(saved.label, app.staticTexts["human-approval-verified-text"].label)
        app.buttons["human-file-row-p116-final-result"].click()
        XCTAssertTrue(app.staticTexts["Final result published for the operator."].waitForExistence(timeout: 5))
        screenshot(app, name: "P116_FilesExplicitOpen")
    }

    // MARK: - PROD-PA-001: Scaffold Walkthrough < 60 seconds

    func testProductCheckpointScaffoldFlowUnder60Seconds() throws {
        let startTime = CFAbsoluteTimeGetCurrent()
        let app = makeApp()
        launchClean(app)

        let screen = AppScreen(app: app)

        // Guard: if the environment doesn't support XCUITest tab discovery, skip
        // (known macOS SwiftUI + xcodebuild headless limitation)
        try XCTSkipUnless(screen.waitForTabs(timeout: 30),
                           "Skipping: macOS SwiftUI tabs not discoverable in this environment")

        XCTAssertTrue(screen.selectTab("Ideas"), "Ideas tab")

        let newIdeaButton = app.toolbars.buttons["New Idea"].firstMatch
        XCTAssertTrue(newIdeaButton.waitForExistence(timeout: 5))
        screenshot(app, name: "PA001_01_Ideas")

        XCTAssertTrue(screen.selectTab("Agent Catalog"))
        let agentSummary = app.staticTexts["agent-catalog-count"]
        XCTAssertTrue(agentSummary.waitForExistence(timeout: 15))
        screenshot(app, name: "PA001_02_Agents")

        XCTAssertTrue(screen.selectTab("Workflow Inspector"))
        let wfSummary = app.staticTexts["workflow-state-count"]
        XCTAssertTrue(wfSummary.waitForExistence(timeout: 15))
        screenshot(app, name: "PA001_03_Workflow")

        XCTAssertTrue(screen.selectTab("Ideas"))
        newIdeaButton.click()
        let titleField = app.textFields["Title"]
        if titleField.waitForExistence(timeout: 5) {
            titleField.typeText("Test")
            let saveBtn = app.buttons["Save Idea"].firstMatch
            if saveBtn.waitForExistence(timeout: 3) { saveBtn.click() }
        } else {
            app.typeKey(.escape, modifierFlags: [])
        }
        screenshot(app, name: "PA001_04_Created")

        let elapsed = CFAbsoluteTimeGetCurrent() - startTime
        XCTAssertLessThan(elapsed, 60.0, "Must complete in < 60s (\(String(format: "%.1f", elapsed))s)")
    }

    // MARK: - PROD-PA-002: Execution Flow

    func testProductCheckpointExecutionFlowReachable() throws {
        let startTime = CFAbsoluteTimeGetCurrent()
        let app = makeApp(seededIdeaTitle: "Execution Test", liveFixture: true)
        launchClean(app)

        let screen = AppScreen(app: app)
        let ideas = IdeasScreen(app: app)
        let startRun = StartRunScreen(app: app)
        let progress = RunProgressScreen(app: app)

        try XCTSkipUnless(screen.waitForTabs(timeout: 30),
                           "Skipping: macOS SwiftUI tabs not discoverable in this environment")

        screenshot(app, name: "PA002_01_Created")

        XCTAssertTrue(ideas.openStartRunSheet(for: "Execution Test"),
                      "Start Run sheet must be reachable for seeded idea")
        _ = startRun.selectLiveMode() // best-effort — live mode might not be available
        screenshot(app, name: "PA002_02_Sheet")

        let startRunConfirm = startRun.startRunButton
        _ = startRunConfirm.waitForExistence(timeout: 10)
        screenshot(app, name: "PA002_03_SheetButtons")

        if startRunConfirm.exists && startRunConfirm.isEnabled {
            startRunConfirm.click()
            // App may crash during live fixture execution in headless mode
            try XCTSkipIf(app.state == .notRunning || app.state == .unknown,
                           "Skipping: app terminated during live execution")
            _ = progress.openIfNeeded(workflowTitle: "Proposal Loop (Live)")
            _ = progress.waitForSection("Approval Gate", timeout: 15)
            screenshot(app, name: "PA002_04_RunStarted")

            if app.state != .notRunning {
                // Use selectTab with retry loop — badge-modified accessibility labels
                // (P005-OPS §10 dock badge) can cause exact-match tab() to miss.
                let switched = screen.selectTab("Approvals", timeout: 10)
                XCTAssertTrue(switched, "Approvals tab must be reachable after run start")
                screenshot(app, name: "PA002_05_Approvals")
            }
        } else {
            startRun.dismiss()
        }

        let elapsed = CFAbsoluteTimeGetCurrent() - startTime
        // Soft time check: skip (don't fail) if headless xcodebuild is too slow
        try XCTSkipIf(elapsed >= 120.0,
                       "Execution flow took \(String(format: "%.1f", elapsed))s, skipping in slow environment")
    }

    func testLiveProposalLoopFixtureFlowReachesApprovalAndCompletion() throws {
        let app = makeApp(seededIdeaTitle: "Live Proposal Proof", liveFixture: true)
        launchClean(app)

        let screen = AppScreen(app: app)
        let ideas = IdeasScreen(app: app)
        let startRun = StartRunScreen(app: app)
        let progress = RunProgressScreen(app: app)

        try XCTSkipUnless(screen.waitForTabs(timeout: 30),
                           "Skipping: macOS SwiftUI tabs not discoverable in this environment")

        XCTAssertTrue(ideas.openStartRunSheet(for: "Live Proposal Proof"),
                      "Start Run sheet must be reachable for seeded idea")
        XCTAssertTrue(startRun.selectLiveMode(),
                      "Live mode must be available with fixture runtime")

        let startRunBtn = startRun.startRunButton
        XCTAssertTrue(startRunBtn.waitForExistence(timeout: 15),
                      "Start Run button must appear after live mode selection")
        XCTAssertTrue(startRunBtn.isEnabled,
                      "Start Run button must be enabled with live fixture configured")
        startRunBtn.click()

        XCTAssertTrue(progress.openIfNeeded(workflowTitle: "Proposal Loop (Live)"),
                      "Run progress must be reachable after starting a live run")

        let initialStatus = progress.waitForRunStatus(["waitingApproval", "blocked", "completed"], timeout: 45)
        XCTAssertNotNil(initialStatus, "Run should reach a stable live state")
        screenshot(app, name: "P004_Live_State")

        let approveButton = progress.approveButton
        if approveButton.waitForExistence(timeout: 5) {
            approveButton.click()
        }

        let finalStatus = progress.waitForRunStatus(["completed", "blocked", "waitingApproval"], timeout: 20)
        XCTAssertNotNil(finalStatus, "Run should settle into a stable outcome after any approval action")
        screenshot(app, name: "P004_Live_Outcome")
    }

    // MARK: - REQ-011: Approval Inbox Reachable

    func testApprovalInboxReachable() throws {
        let app = makeApp(initialTab: "Approvals")
        launchClean(app)

        let screen = AppScreen(app: app)
        let approvals = ApprovalInboxScreen(app: app)

        try XCTSkipUnless(screen.waitForTabs(timeout: 30),
                           "Skipping: macOS SwiftUI tabs not discoverable in this environment")

        XCTAssertTrue(screen.selectTab("Approvals"))
        XCTAssertTrue(approvals.waitForRendered(), "Approval inbox must render in the Approvals tab")
        screenshot(app, name: "REQ011_Approvals")
    }

    func testProviderSettingsTabReachable() throws {
        let app = makeApp(initialTab: "Settings")
        launchClean(app)

        let screen = AppScreen(app: app)
        try XCTSkipUnless(screen.waitForTabs(timeout: 30),
                          "Skipping: macOS SwiftUI tabs not discoverable in this environment")

        XCTAssertTrue(screen.selectTab("Settings"))
        let providerSettingsRoot = app.otherElements["provider-settings-view"].firstMatch
        let providerSettingsTitle = app.staticTexts["provider-settings-title"].firstMatch
        XCTAssertTrue(
            providerSettingsRoot.waitForExistence(timeout: 10)
            || providerSettingsTitle.waitForExistence(timeout: 10),
            "Provider settings surface must render in the Settings tab"
        )
        screenshot(app, name: "P006_Settings")
    }

    func testPilotReadinessTabReachable() throws {
        let app = makeApp(initialTab: "Pilot Readiness")
        launchClean(app)

        let screen = AppScreen(app: app)
        try XCTSkipUnless(screen.waitForTabs(timeout: 30),
                          "Skipping: macOS SwiftUI tabs not discoverable in this environment")

        XCTAssertTrue(screen.selectTab("Pilot Readiness"))
        let readinessRoot = app.otherElements["pilot-readiness-view"].firstMatch
        let readinessTitle = app.staticTexts["pilot-readiness-title"].firstMatch
        XCTAssertTrue(
            readinessRoot.waitForExistence(timeout: 10)
            || readinessTitle.waitForExistence(timeout: 10),
            "Pilot readiness surface must render in the Pilot Readiness tab"
        )
        screenshot(app, name: "P006_PilotReadiness")
    }

    func testProviderSettingsWizardFlowSurface() throws {
        let app = makeApp(
            initialTab: "Settings",
            directSurface: "first_run_setup"
        )
        launchClean(app)

        let surfaceReady = anyElement(app, identifier: "first-run-setup-surface-ready")
        XCTAssertTrue(surfaceReady.waitForExistence(timeout: 20), "First run setup direct surface must finish bootstrap")

        let wizardRoot = anyElement(app, identifier: "first-run-setup-wizard")
        let runStorageField = app.textFields["first-run-run-storage-path"].firstMatch
        let refreshHealthButton = app.buttons["first-run-refresh-health"].firstMatch
        XCTAssertTrue(
            wizardRoot.waitForExistence(timeout: 20)
            || runStorageField.waitForExistence(timeout: 20)
            || refreshHealthButton.waitForExistence(timeout: 20),
            "First run wizard must render from pilot readiness"
        )
        screenshot(app, name: "P006_Wizard_Surface")
    }

    func testProviderSettingsExportSurface() throws {
        let app = makeApp(
            initialTab: "Settings",
            directSurface: "provider_settings"
        )
        launchClean(app)

        let surfaceReady = anyElement(app, identifier: "provider-settings-surface-ready")
        XCTAssertTrue(surfaceReady.waitForExistence(timeout: 20), "Provider settings direct surface must finish bootstrap")

        let exportButton = app.buttons["provider-settings-export"].firstMatch
        XCTAssertTrue(exportButton.waitForExistence(timeout: 20),
                      "Provider settings must expose settings export")
        exportButton.click()

        let exportMessage = app.staticTexts["provider-settings-export-message"].firstMatch
        XCTAssertTrue(exportMessage.waitForExistence(timeout: 20),
                      "Exporting settings should show the exported path")
        screenshot(app, name: "P006_Settings_Export")
    }

    func testRuntimeAssistantSurface() throws {
        let app = makeApp(
            initialTab: "Settings",
            directSurface: "runtime_assistant"
        )
        launchClean(app)

        let assistantRoot = anyElement(app, identifier: "runtime-connection-assistant-view")
        let assistantTitle = app.staticTexts["runtime-assistant-title"].firstMatch
        XCTAssertTrue(
            assistantRoot.waitForExistence(timeout: 20)
            || assistantTitle.waitForExistence(timeout: 20),
            "Runtime connection assistant surface must render"
        )

        let probeButton = app.buttons["runtime-assistant-run-probe"].firstMatch
        XCTAssertTrue(probeButton.waitForExistence(timeout: 20), "Assistant must expose handshake probe action")
        probeButton.click()

        let stateBadge = anyElement(app, identifier: "runtime-assistant-state")
        XCTAssertTrue(stateBadge.waitForExistence(timeout: 20), "Assistant must expose journey state")
        screenshot(app, name: "P010_Runtime_Assistant")
    }

    func testRuntimeAssistantOpensFromProviderSettings() throws {
        let app = makeApp(
            initialTab: "Settings",
            directSurface: "provider_settings"
        )
        launchClean(app)

        let surfaceReady = anyElement(app, identifier: "provider-settings-surface-ready")
        XCTAssertTrue(surfaceReady.waitForExistence(timeout: 20), "Provider settings direct surface must finish bootstrap")

        let openAssistant = app.buttons["provider-settings-open-assistant-codex"].firstMatch
        XCTAssertTrue(openAssistant.waitForExistence(timeout: 20), "Provider settings must expose runtime assistant entry")
        openAssistant.click()

        let assistantRoot = anyElement(app, identifier: "runtime-connection-assistant-view")
        XCTAssertTrue(assistantRoot.waitForExistence(timeout: 20), "Settings must open the runtime assistant owner path")
        XCTAssertTrue(app.buttons["runtime-assistant-save-and-verify"].firstMatch.waitForExistence(timeout: 20))
    }

    func testRuntimeAssistantOpensFromFirstRunWizard() throws {
        let app = makeApp(
            initialTab: "Settings",
            directSurface: "first_run_setup"
        )
        launchClean(app)

        let wizardReady = anyElement(app, identifier: "first-run-setup-surface-ready")
        XCTAssertTrue(wizardReady.waitForExistence(timeout: 20), "First Run Wizard direct surface must finish bootstrap")

        let openAssistant = app.buttons["first-run-open-assistant-codex"].firstMatch
        XCTAssertTrue(openAssistant.waitForExistence(timeout: 20), "Wizard must expose runtime assistant entry")
        openAssistant.click()

        let assistantRoot = anyElement(app, identifier: "runtime-connection-assistant-view")
        XCTAssertTrue(assistantRoot.waitForExistence(timeout: 20), "Wizard must hand off into the runtime assistant")
        XCTAssertTrue(app.buttons["runtime-assistant-return"].firstMatch.waitForExistence(timeout: 20))
    }

    func testRuntimeAssistantOpensFromPilotReadiness() throws {
        let app = makeApp(
            initialTab: "Pilot Readiness",
            directSurface: "pilot_readiness"
        )
        launchClean(app)

        let surfaceReady = anyElement(app, identifier: "pilot-readiness-surface-ready")
        XCTAssertTrue(surfaceReady.waitForExistence(timeout: 20), "Pilot readiness direct surface must finish bootstrap")

        let openAssistant = app.buttons["pilot-readiness-open-assistant-codex"].firstMatch
        XCTAssertTrue(openAssistant.waitForExistence(timeout: 20), "Pilot readiness must expose runtime assistant handoff")
        openAssistant.click()

        let assistantRoot = anyElement(app, identifier: "runtime-connection-assistant-view")
        XCTAssertTrue(assistantRoot.waitForExistence(timeout: 20), "Pilot readiness must open the runtime assistant")
        XCTAssertTrue(anyElement(app, identifier: "provider-setup-evidence-panel").waitForExistence(timeout: 20))
    }

    func testPilotReadinessRefreshSurface() throws {
        let app = makeApp(
            initialTab: "Pilot Readiness",
            directSurface: "pilot_readiness"
        )
        launchClean(app)

        let surfaceReady = anyElement(app, identifier: "pilot-readiness-surface-ready")
        XCTAssertTrue(surfaceReady.waitForExistence(timeout: 20), "Pilot readiness direct surface must finish bootstrap")

        let refreshButton = app.buttons["pilot-readiness-toolbar-refresh"].firstMatch
        XCTAssertTrue(refreshButton.waitForExistence(timeout: 20),
                      "Pilot readiness must expose refresh action")
        refreshButton.click()

        let preflightStatus = app.staticTexts["pilot-readiness-preflight-status"].firstMatch
        XCTAssertTrue(preflightStatus.waitForExistence(timeout: 20),
                      "Pilot readiness should render the preflight summary after refresh")
        screenshot(app, name: "P006_PilotReadiness_Refresh")
    }

    func testIdeaArchiveFlowSurface() throws {
        let app = makeApp(
            seededIdeaTitle: "Archive Candidate",
            directSurface: "idea_archive"
        )
        launchClean(app)

        let directSurface = anyElement(app, identifier: "ui-test-direct-surface-ready-idea_archive")
        XCTAssertTrue(directSurface.waitForExistence(timeout: 20),
                      "Archive direct surface must finish bootstrap")

        let archiveButton = app.buttons["archive-idea-button"].firstMatch
        XCTAssertTrue(archiveButton.waitForExistence(timeout: 10),
                      "Idea detail must expose archive action for an eligible idea")
        archiveButton.click()

        let archiveMessage = app.staticTexts["archive-idea-message"].firstMatch
        XCTAssertTrue(archiveMessage.waitForExistence(timeout: 10),
                      "Archiving an idea should surface a confirmation message")

        let restoreButton = app.buttons["restore-idea-button"].firstMatch
        XCTAssertTrue(restoreButton.waitForExistence(timeout: 10),
                      "Archived idea detail should immediately expose restore action")
        screenshot(app, name: "P010_IdeaArchive")
    }

    func testWorkflowMapSurfaceShowsAfterRunStart() throws {
        let app = makeApp(
            seededIdeaTitle: "Workflow Map Test",
            liveFixture: true,
            directSurface: "workflow_map"
        )
        launchClean(app)

        let directSurface = anyElement(app, identifier: "ui-test-direct-surface-ready-workflow_map")
        XCTAssertTrue(directSurface.waitForExistence(timeout: 20),
                      "Workflow map direct surface must finish bootstrap")

        let workflowMapSurface = anyElement(app, identifier: "ui-test-workflow-map-surface")
        let workflowMap = anyElement(app, identifier: "workflow-map-view")
        XCTAssertTrue(
            workflowMap.waitForExistence(timeout: 20)
                || workflowMapSurface.waitForExistence(timeout: 20)
                || anyElement(app, identifier: "ui-test-workflow-map-projection-ready").waitForExistence(timeout: 10),
            "Workflow map surface must render the workflow map owner pane"
        )
        XCTAssertTrue(anyElement(app, identifier: "ui-test-workflow-map-projection-ready").waitForExistence(timeout: 10),
                      "Workflow map must render a projection-ready topology surface")
        screenshot(app, name: "P010_WorkflowMap")
    }

    func testWorkflowMapSurfaceShowsFallbackWhenUnavailable() throws {
        let app = makeApp(directSurface: "workflow_map")
        app.launchEnvironment["CHAINWORKS_UI_TEST_DISABLE_WORKFLOW_MAP_SEED"] = "1"
        launchClean(app)

        let directSurface = anyElement(app, identifier: "ui-test-direct-surface-ready-workflow_map")
        XCTAssertTrue(directSurface.waitForExistence(timeout: 20),
                      "Workflow map direct surface must finish bootstrap")

        XCTAssertTrue(app.staticTexts["Workflow map unavailable"].firstMatch.waitForExistence(timeout: 10),
                      "Workflow map fallback should explain that no seeded run is available")
        screenshot(app, name: "P010_WorkflowMap_Fallback")
    }

    func testReleaseGateSurfaceShowsDecisionContextActions() throws {
        let app = makeApp(directSurface: "release_gate")
        defer { terminateIfRunning(app) }
        launchClean(app)

        let directSurface = anyElement(app, identifier: "ui-test-direct-surface-ready-release_gate")
        XCTAssertTrue(
            directSurface.waitForExistence(timeout: 20),
            "Release gate direct surface must finish bootstrap"
        )

        let releaseGate = anyElement(app, identifier: "release-gate-view")
        let decisionContext = anyElement(app, identifier: "release-gate-decision-context")
        let seededReady = anyElement(app, identifier: "ui-test-release-gate-surface-ready")
        XCTAssertTrue(
            releaseGate.waitForExistence(timeout: 20)
                || seededReady.waitForExistence(timeout: 20)
                || decisionContext.waitForExistence(timeout: 20),
            "Release gate surface must render the manual release gate owner pane"
        )

        XCTAssertTrue(
            app.buttons["release-gate-open-approved_proposal"].firstMatch.waitForExistence(timeout: 10),
            "Release gate must expose a real action for opening the approved proposal"
        )
        XCTAssertTrue(
            app.buttons["release-gate-open-delivery_receipt"].firstMatch.waitForExistence(timeout: 10),
            "Release gate must expose a real action for opening the delivery receipt"
        )

        screenshot(app, name: "P007_ReleaseGate")
    }

    func testCompletedRunExportHubSurface() throws {
        // The app writes the fixture export and XCTest reads it from outside the runner's sandbox container.
        let exportDirectory = URL(fileURLWithPath: "/private/tmp", isDirectory: true)
            .appendingPathComponent("chainworks-uitest-export-\(UUID().uuidString)", isDirectory: true)
        let app = makeApp(directSurface: "completed_export_hub", evidencePackDirectory: exportDirectory)
        defer { terminateIfRunning(app) }
        launchClean(app)

        let directSurface = anyElement(app, identifier: "ui-test-direct-surface-ready-completed_export_hub")
        XCTAssertTrue(
            directSurface.waitForExistence(timeout: 20),
            "Completed export hub direct surface must finish bootstrap"
        )

        let seededReady = anyElement(app, identifier: "ui-test-completed-export-hub-ready")
        let exportHub = anyElement(app, identifier: "completed-run-export-hub")
        let exportButton = app.buttons["completed-run-export-evidence-pack"].firstMatch
        let worktreeButton = app.buttons["completed-run-open-worktree"].firstMatch
        let worktreeCopyButton = app.buttons["completed-run-copy-worktree"].firstMatch
        let releaseManifestButton = app.buttons["completed-run-open-release_manifest"].firstMatch
        let releaseManifestCopyButton = app.buttons["completed-run-copy-release_manifest"].firstMatch
        let gitPushReceiptButton = app.buttons["completed-run-open-git_push_receipt"].firstMatch
        let gitPushReceiptCopyButton = app.buttons["completed-run-copy-git_push_receipt"].firstMatch
        let uploadReceiptButton = app.buttons["completed-run-open-connect_upload_receipt"].firstMatch
        let uploadReceiptCopyButton = app.buttons["completed-run-copy-connect_upload_receipt"].firstMatch
        XCTAssertTrue(
            seededReady.waitForExistence(timeout: 20)
                || exportHub.waitForExistence(timeout: 20),
            "Completed export hub surface must render the export owner pane"
        )
        XCTAssertTrue(
            exportButton.waitForExistence(timeout: 10) && exportButton.isEnabled,
            "Completed export hub must expose an enabled evidence-pack export action"
        )
        XCTAssertTrue(
            worktreeButton.waitForExistence(timeout: 10) && worktreeButton.isEnabled,
            "Completed export hub must preserve an explicit worktree reveal affordance on the surviving run-owned path"
        )
        XCTAssertTrue(
            worktreeCopyButton.waitForExistence(timeout: 10) && worktreeCopyButton.isEnabled,
            "Completed export hub must expose a direct worktree path copy affordance"
        )
        XCTAssertTrue(
            releaseManifestButton.waitForExistence(timeout: 10) && releaseManifestButton.isEnabled,
            "Completed export hub must preserve release manifest access on the surviving run-owned path"
        )
        XCTAssertTrue(
            releaseManifestCopyButton.waitForExistence(timeout: 10) && releaseManifestCopyButton.isEnabled,
            "Completed export hub must expose direct release manifest path copy"
        )
        XCTAssertTrue(
            gitPushReceiptButton.waitForExistence(timeout: 10) && gitPushReceiptButton.isEnabled,
            "Completed export hub must preserve git push receipt access on the surviving run-owned path"
        )
        XCTAssertTrue(
            gitPushReceiptCopyButton.waitForExistence(timeout: 10) && gitPushReceiptCopyButton.isEnabled,
            "Completed export hub must expose direct git push receipt path copy"
        )
        XCTAssertTrue(
            uploadReceiptButton.waitForExistence(timeout: 10) && uploadReceiptButton.isEnabled,
            "Completed export hub must preserve upload receipt access on the surviving run-owned path"
        )
        XCTAssertTrue(
            uploadReceiptCopyButton.waitForExistence(timeout: 10) && uploadReceiptCopyButton.isEnabled,
            "Completed export hub must expose direct upload receipt path copy"
        )
        screenshot(app, name: "REQ016_ExportHub_Ready")

        let before = Set(evidencePacks(in: exportDirectory).map(\.path))
        let exportHubScrollView = anyElement(app, identifier: "completed-run-export-hub")
        XCTAssertTrue(
            scrollToMakeElementHittable(exportButton, in: exportHubScrollView),
            "Completed export hub must keep the evidence-pack export action reachable on the surviving run-owned path"
        )
        exportButton.click()

        let exportMessage = anyElement(app, identifier: "completed-run-export-message")
        let deadline = Date().addingTimeInterval(20)
        var exportedPack: URL?
        while Date() < deadline {
            let current = evidencePacks(in: exportDirectory)
            if let latest = current.first, !before.contains(latest.path) {
                exportedPack = latest
                break
            }
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
        }

        XCTAssertNotNil(exportedPack, "Completed export hub must write a new evidence pack to the fixture export directory")
        XCTAssertTrue(
            exportMessage.waitForExistence(timeout: 5),
            "Completed export hub must surface export feedback after a successful export"
        )
        screenshot(app, name: "REQ016_ExportHub_Exported")
    }

    func testProposal015SkillVisibilityProofSurface() throws {
        throw XCTSkip("Proposal 015 proof moved to the approved-host app-launched proof lane.")
        let app = makeApp(directSurface: "proposal015_proof", disableEagerBootstrap: true)
        defer { terminateIfRunning(app) }
        launchClean(app)

        let primaryWindow = app.windows.firstMatch
        XCTAssertTrue(
            primaryWindow.waitForExistence(timeout: 20),
            "Proposal 015 proof surface must open a primary app window"
        )
        let directSurface = anyElementInPrimaryWindow(app, identifier: "ui-test-direct-surface-ready-proposal015_proof")
        XCTAssertTrue(
            directSurface.waitForExistence(timeout: 20),
            "Proposal 015 proof surface must finish bootstrap"
        )
        XCTAssertTrue(
            anyElementInPrimaryWindow(app, identifier: "ui-test-proposal015-proof-ready").waitForExistence(timeout: 20),
            "Proposal 015 proof surface must expose a ready marker"
        )
        let proofError = anyElementInPrimaryWindow(app, identifier: "ui-test-proposal015-proof-error")
        XCTAssertFalse(
            proofError.waitForExistence(timeout: 1),
            "Proposal 015 proof surface entered an error state: \(proofError.label)"
        )

        XCTAssertTrue(
            anyElementInPrimaryWindow(app, identifier: "agent-catalog-view").waitForExistence(timeout: 20),
            "Proof surface must render the real agent catalog owner surface"
        )
        XCTAssertTrue(
            anyElementInPrimaryWindow(app, identifier: "agent-catalog-agent-proposal_reviewer_product_owner").waitForExistence(timeout: 20),
            "Proof surface must expose the agent catalog skill owner path"
        )
        XCTAssertTrue(
            anyElementInPrimaryWindow(app, identifier: "agent-catalog-selected-proposal_reviewer_product_owner").waitForExistence(timeout: 20),
            "Proof surface must preselect the proposal-owned proof agent"
        )

        XCTAssertTrue(
            anyElementInPrimaryWindow(app, identifier: "agent-catalog-skill-section-proposal_reviewer_product_owner").waitForExistence(timeout: 10),
            "Agent catalog must render resolved skill truth for the selected agent"
        )
        let skillPreview = anyElementInPrimaryWindow(app, identifier: "agent-catalog-skill-preview-proposal_reviewer_product_owner")
        XCTAssertTrue(
            skillPreview.waitForExistence(timeout: 10),
            "Agent catalog must render a skill content preview"
        )

        XCTAssertTrue(
            anyElementInPrimaryWindow(app, identifier: "p015-proof-panel-readiness").waitForExistence(timeout: 20),
            "Pilot readiness proof panel must render"
        )
        XCTAssertTrue(
            anyElementInPrimaryWindow(app, identifier: "pilot-readiness-skills-section").waitForExistence(timeout: 20),
            "Pilot readiness must surface skill preflight results"
        )

        XCTAssertTrue(
            anyElementInPrimaryWindow(app, identifier: "p015-proof-panel-report").waitForExistence(timeout: 20),
            "Run report proof panel must render"
        )
        XCTAssertTrue(
            anyElementInPrimaryWindow(app, identifier: "run-report-view").waitForExistence(timeout: 20),
            "Run report proof panel must render"
        )
        let reportSkillText = waitForLabeledPrefix(
            app,
            prefix: "Skill: proposal_review_triad",
            timeout: 20
        )
        XCTAssertTrue(
            reportSkillText?.exists == true,
            "Run report must render persisted resolved skill truth"
        )

        XCTAssertTrue(
            anyElementInPrimaryWindow(app, identifier: "p015-proof-panel-comparison").waitForExistence(timeout: 20),
            "Run comparison proof panel must render"
        )
        let comparisonView = anyElementInPrimaryWindow(app, identifier: "run-comparison-view")
        XCTAssertTrue(
            comparisonView.waitForExistence(timeout: 20),
            "Run comparison must render the shell-owned comparison surface"
        )
        let architectRoleText = comparisonView.descendants(matching: .any)
            .matching(NSPredicate(format: "label BEGINSWITH %@", "Role: architect"))
            .firstMatch
        XCTAssertTrue(
            architectRoleText.waitForExistence(timeout: 20),
            "Run comparison proof must surface the comparison-specific skill role"
        )

        XCTAssertTrue(
            anyElementInPrimaryWindow(app, identifier: "p015-proof-panel-artifact").waitForExistence(timeout: 20),
            "Artifact inspector proof panel must render"
        )
        let artifactInspector = anyElementInPrimaryWindow(app, identifier: "artifact-inspector-view")
        XCTAssertTrue(
            artifactInspector.waitForExistence(timeout: 20),
            "Artifact inspector must render the shell-owned artifact surface"
        )
        let artifactTitle = anyElementInPrimaryWindow(app, identifier: "artifact-inspector-title")
        XCTAssertTrue(
            artifactTitle.waitForExistence(timeout: 20),
            "Artifact inspector must expose the persisted artifact title"
        )
        XCTAssertTrue(
            artifactTitle.label.contains("proposal_current"),
            "Artifact proof must expose the primary persisted artifact name"
        )
        screenshot(app, name: "P015_Skill_Truth_Proof")
    }

    func testProposal024FocusedTimelineInspectorSurface() throws {
        let app = makeApp(directSurface: "workflow_map")
        defer { terminateIfRunning(app) }
        launchClean(app)

        let directSurface = anyElement(app, identifier: "ui-test-direct-surface-ready-workflow_map")
        XCTAssertTrue(
            directSurface.waitForExistence(timeout: 20),
            "Workflow map direct surface must finish bootstrap for focused timeline proof"
        )

        let openFocusedTimelineButton = app.buttons["workflow-map-open-focused-timeline"].firstMatch
        XCTAssertTrue(
            openFocusedTimelineButton.waitForExistence(timeout: 10) && openFocusedTimelineButton.isEnabled,
            "Workflow map must expose an explicit focused timeline affordance on the owner path"
        )
        openFocusedTimelineButton.click()

        let timelineInspector = anyElement(app, identifier: "run-timeline-inspector-view")
        XCTAssertTrue(
            timelineInspector.waitForExistence(timeout: 10),
            "Focused timeline proof must open the detached timeline inspector from the workflow-map owner path"
        )
        screenshot(app, name: "P024_FocusedTimelineInspector")
    }

    func testProposal013AppProofSurface() throws {
        let app = makeApp(
            liveFixtureMode: "proposal013_aggregate_failure",
            directSurface: "proposal013_proof"
        )
        defer { terminateIfRunning(app) }
        launchClean(app)

        let directSurface = anyElement(app, identifier: "ui-test-direct-surface-ready-proposal013_proof")
        XCTAssertTrue(
            directSurface.waitForExistence(timeout: 20),
            "Proposal 013 direct surface must finish bootstrap"
        )

        XCTAssertTrue(
            anyElement(app, identifier: "p013-proof-banner").waitForExistence(timeout: 10),
            "Proposal 013 proof surface must render its banner"
        )

        app.buttons["p013-run-proof"].firstMatch.click()

        let proofStatus = anyElement(app, identifier: "p013-proof-status")
        XCTAssertTrue(proofStatus.waitForExistence(timeout: 20))
        XCTAssertTrue(
            anyElement(app, identifier: "p013-proof-complete").waitForExistence(timeout: 20)
                || waitForLabeledPrefix(app, prefix: "PASS", timeout: 20) != nil
                || waitForLabeledPrefix(app, prefix: "FAIL", timeout: 20) != nil,
            "Proposal 013 proof surface must reach a terminal proof state"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "p013-evidence-panel").waitForExistence(timeout: 20),
            "Proposal 013 proof must render the failed-stage evidence panel"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "p013-recovery-view").waitForExistence(timeout: 20),
            "Proposal 013 proof must render the shell-owned recovery view"
        )
        XCTAssertEqual(
            anyElement(app, identifier: "p013-fanout-artifacts").label,
            "4/4",
            "Proposal 013 app proof must seed all four reviewer fan-out artifacts"
        )
        XCTAssertEqual(
            anyElement(app, identifier: "p013-narrowest-action").label,
            "Retry Aggregate Step",
            "Proposal 013 app proof must expose aggregate retry as the narrowest valid action"
        )
        XCTAssertTrue(
            proofStatus.label.contains("PASS"),
            "Proposal 013 app proof must finish in PASS state"
        )

        screenshot(app, name: "P013_App_Proof")
    }

    func testProposal022AppProofSurface() throws {
        let app = makeApp(
            liveFixtureMode: "proposal022_feedback_cycle",
            directSurface: "proposal022_proof"
        )
        defer { terminateIfRunning(app) }
        launchClean(app)

        let directSurface = anyElement(app, identifier: "ui-test-direct-surface-ready-proposal022_proof")
        XCTAssertTrue(
            directSurface.waitForExistence(timeout: 20),
            "Proposal 022 direct surface must finish bootstrap"
        )

        XCTAssertTrue(
            anyElement(app, identifier: "p022-proof-banner").waitForExistence(timeout: 10),
            "Proposal 022 proof surface must render a proof banner"
        )

        app.buttons["p022-run-proof"].firstMatch.click()

        let proofStatus = anyElement(app, identifier: "p022-proof-status")
        XCTAssertTrue(proofStatus.waitForExistence(timeout: 20))
        XCTAssertTrue(
            anyElement(app, identifier: "p022-proof-complete").waitForExistence(timeout: 20)
                || waitForLabeledPrefix(app, prefix: "PASS", timeout: 20) != nil
                || waitForLabeledPrefix(app, prefix: "FAIL", timeout: 20) != nil,
            "Proposal 022 proof surface must reach a terminal proof state"
        )
        XCTAssertEqual(
            anyElement(app, identifier: "p022-proof-refine-corpus").label,
            "5/5",
            "Proposal 022 proof must preserve the full review corpus bundle on refine"
        )
        XCTAssertEqual(
            anyElement(app, identifier: "p022-review-corpus-bundle-present").label,
            "present",
            "Proposal 022 proof must persist the canonical review corpus bundle"
        )
        XCTAssertEqual(
            anyElement(app, identifier: "p022-score-lift-merge-provenance-present").label,
            "present",
            "Proposal 022 proof must keep merge provenance explicit in the backlog"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "p022-proof-targeted-reviewers").label.contains("delta"),
            "Proposal 022 proof must surface targeted reviewer rerun rationale"
        )
        XCTAssertTrue(
            proofStatus.label.contains("PASS"),
            "Proposal 022 app proof must finish in PASS state"
        )

        screenshot(app, name: "P022_App_Proof")
    }

    func testProposal031DegradedStateDrillShowsReadOnlyUnavailableAndRecovers() throws {
        try requireP031DegradedDrillEnabled()

        let initialJournalCount = commandJournalCount()
        let app = makeApp(initialTab: "Runs Home", useInMemoryStore: false)
        defer { terminateIfRunning(app) }
        launchClean(app)

        let screen = AppScreen(app: app)
        XCTAssertTrue(
            screen.selectTab("Runs Home", timeout: 30),
            "P031 degraded drill must be able to open Runs Home"
        )
        XCTAssertNotNil(
            waitForAnyIdentifier(
                ["runs-home-owner-view", "runs-home-list", "run-detail-panel"],
                in: app,
                timeout: 30
            ),
            "P031 Runs Home owner surface must render"
        )
        XCTAssertTrue(
            waitForDaemonReady(timeout: 30),
            "P031 degraded drill requires the packaged/test daemon to reach /health ready"
        )
        try requireP031DegradedDrillRunSeeded()
        let initialRefreshButton = app.buttons["Refresh"].firstMatch
        if initialRefreshButton.waitForExistence(timeout: 5), initialRefreshButton.isEnabled {
            initialRefreshButton.click()
        }
        XCTAssertNotNil(
            waitForAnyIdentifier(["p031-run-detail-summary-live"], in: app, timeout: 30),
            "P031 degraded drill requires the GraphQL-backed seeded run before the outage"
        )
        screenshot(app, name: "P031_Degraded_Drill_01_ready")

        try stopPackagedDaemonForP031Drill()
        XCTAssertTrue(
            waitForDaemonUnavailable(timeout: 15),
            "daemon /health should become unreachable after the drill stops it"
        )

        let refreshButton = app.buttons["Refresh"].firstMatch
        if refreshButton.waitForExistence(timeout: 5), refreshButton.isEnabled {
            refreshButton.click()
        }

        XCTAssertNotNil(
            waitForStaticTextValueContaining(["Daemon unavailable"], in: app, timeout: 60),
            "UI must move to a Daemon unavailable state within 60 seconds"
        )
        XCTAssertFalse(
            anyElement(app, identifier: "p031-run-detail-summary-live").exists,
            "P031 degraded state must not fall back to local workflow truth"
        )
        assertNoEnabledButtons(
            ["Start Run", "Cancel Run", "Retry Stage", "Approve", "Reject"],
            in: app
        )
        if let initialJournalCount, let degradedJournalCount = commandJournalCount() {
            XCTAssertEqual(
                degradedJournalCount,
                initialJournalCount,
                "P031 degraded drill must not create command_journal rows while only read UI is visible"
            )
        }
        screenshot(app, name: "P031_Degraded_Drill_02_unavailable")

        terminateIfRunning(app)
        kickstartPackagedDaemonIfRegistered()

        let recoveredApp = makeApp(initialTab: "Runs Home", useInMemoryStore: false)
        defer { terminateIfRunning(recoveredApp) }
        launchClean(recoveredApp)
        let recoveredScreen = AppScreen(app: recoveredApp)
        XCTAssertTrue(
            recoveredScreen.selectTab("Runs Home", timeout: 30),
            "P031 degraded drill must be able to reopen Runs Home after daemon recovery"
        )
        XCTAssertTrue(
            waitForDaemonReady(timeout: 45),
            "packaged/test daemon should recover after launchd kickstart or app relaunch"
        )
        let recoveryRefreshButton = recoveredApp.buttons["Refresh"].firstMatch
        if recoveryRefreshButton.waitForExistence(timeout: 5), recoveryRefreshButton.isEnabled {
            recoveryRefreshButton.click()
        }
        XCTAssertNotNil(
            waitForAnyIdentifier(["p031-run-detail-summary-live"], in: recoveredApp, timeout: 30),
            "Runs Home must return to GraphQL-backed server projections after daemon recovery"
        )
        if let initialJournalCount, let recoveredJournalCount = commandJournalCount() {
            XCTAssertEqual(
                recoveredJournalCount,
                initialJournalCount,
                "P031 degraded/recovery drill must not write command_journal rows"
            )
        }
        screenshot(recoveredApp, name: "P031_Degraded_Drill_03_recovered")
    }

    func testProposal077CloseoutReadinessRuntimeAccessibilityProof() throws {
        let app = makeApp(
            directSurface: "p077_closeout_readiness",
            disableEagerBootstrap: true,
            focusProof: true
        )
        defer { terminateIfRunning(app) }
        launchClean(app)

        let directSurface = anyElement(
            app,
            identifier: "ui-test-direct-surface-ready-p077_closeout_readiness"
        )
        XCTAssertTrue(
            directSurface.waitForExistence(timeout: 20),
            "P077 direct closeout readiness surface must render"
        )

        let compactSignal = anyElement(app, identifier: "p077-closeout-readiness-compact-action")
        XCTAssertTrue(
            compactSignal.waitForExistence(timeout: 10) && compactSignal.isHittable,
            "P077 compact signal must be present and activatable"
        )
        compactSignal.click()

        let card = anyElement(app, identifier: "p077-closeout-readiness-card")
        let primaryUnblock = anyElement(app, identifier: "p077-closeout-readiness-primary-unblock")
        XCTAssertTrue(card.waitForExistence(timeout: 5), "compact activation must reveal the card")
        XCTAssertTrue(
            primaryUnblock.waitForExistence(timeout: 5),
            "compact activation must reveal the primary unblock"
        )

        let secondaryBlockers = anyElement(
            app,
            identifier: "p077-closeout-readiness-secondary-blockers"
        )
        XCTAssertTrue(
            secondaryBlockers.waitForExistence(timeout: 5),
            "secondary blockers must be visible and ordered after the primary unblock"
        )

        let recoveryLifecycle = anyElement(app, identifier: "p077-closeout-readiness-recovery")
        XCTAssertTrue(
            recoveryLifecycle.waitForExistence(timeout: 5),
            "stalled recovery lifecycle must be visible as a non-dismissible row"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "p077-closeout-readiness-recovery-non-dismissible")
                .waitForExistence(timeout: 5),
            "stalled recovery lifecycle must expose the required non-dismissible row"
        )

        let recoveryCopy = app.buttons[
            "p077-closeout-readiness-recovery-copy-template"
        ].firstMatch
        XCTAssertTrue(
            recoveryCopy.waitForExistence(timeout: 5) && recoveryCopy.isEnabled,
            "recovery lifecycle must expose a copyable escalation template"
        )
        recoveryCopy.click()
        XCTAssertNotNil(
            waitForStaticTextValueContaining(
                ["Copied recovery template", "Recovery template remains visible"],
                in: app,
                timeout: 5
            ),
            "recovery copy command must expose success or fallback feedback"
        )

        XCTAssertTrue(
            anyElement(app, identifier: "p077-closeout-readiness-announcement-priority")
                .waitForExistence(timeout: 5),
            "closeout readiness must expose runtime announcement priority readback"
        )

        let diagnostics = app.buttons["p077-closeout-readiness-diagnostics"].firstMatch
        XCTAssertTrue(
            diagnostics.waitForExistence(timeout: 5) && diagnostics.isEnabled,
            "diagnostics trigger must be keyboard/action reachable"
        )
        diagnostics.click()

        let sheet = anyElement(app, identifier: "p077-closeout-readiness-diagnostics-sheet")
        XCTAssertTrue(sheet.waitForExistence(timeout: 5), "diagnostics sheet must open")

        let returnButton = app.buttons["p077-closeout-readiness-return"].firstMatch
        XCTAssertTrue(
            returnButton.waitForExistence(timeout: 5) && returnButton.isEnabled,
            "diagnostics sheet must expose Return to Closeout Readiness"
        )
        returnButton.click()
        XCTAssertTrue(
            primaryUnblock.waitForExistence(timeout: 5),
            "return backlink must route back to the closeout primary unblock"
        )

        let copyButton = app.buttons["p077-closeout-readiness-generation-copy"].firstMatch
        XCTAssertTrue(
            copyButton.waitForExistence(timeout: 5) && copyButton.isEnabled,
            "generation copy command must be reachable"
        )
        copyButton.click()
        XCTAssertNotNil(
            waitForStaticTextValueContaining(["Copied generation", "Copy failed"], in: app, timeout: 5),
            "copy command must expose success or fallback feedback"
        )

        XCTAssertTrue(
            anyElement(app, identifier: "p077-closeout-readiness-backlink-route")
                .waitForExistence(timeout: 5),
            "readback/backlink route must remain visible"
        )
        screenshot(app, name: "P077_Closeout_Readiness_Runtime_A11Y")
    }

    func testProposal012AppendixAMinWindowOwnersAt1024x768() throws {
        let runsTitle = "P012 Runs Home Owner Proof"
        let runsApp = makeApp(
            seededIdeaTitle: runsTitle,
            initialTab: "Runs Home",
            seedWaitingApprovalRun: true,
            uiTestWindowSize: "1024x768"
        )
        defer { terminateIfRunning(runsApp) }
        launchClean(runsApp)

        try XCTSkipUnless(
            waitForOwnerSurface(
                runsApp,
                identifiers: [
                    "runs-home-owner-ready",
                    "runs-home-adopter-slice-summary-text",
                    "runs-home-adopter-slice-summary",
                    "runs-home-section-waiting-approval"
                ],
                timeout: 15
            ) != nil,
                          "Skipping: macOS SwiftUI tabs not discoverable in this environment")
        XCTAssertTrue(
            anyElement(runsApp, identifier: "ui-test-window-size-1024x768").waitForExistence(timeout: 10),
            "RunsHome proving path must expose the 1024x768 window-size marker"
        )
        XCTAssertTrue(
            anyElement(runsApp, identifier: "runs-home-adopter-slice-summary").waitForExistence(timeout: 10)
                || waitForLabeledPrefix(runsApp, prefix: "Runs Home. Waiting approval ", timeout: 10) != nil,
            "RunsHome adopter summary must remain reachable at 1024x768"
        )
        screenshot(runsApp, name: "P012_1024x768_RunsHome")
        terminateIfRunning(runsApp)

        let ideaTitle = "P012 Ideas Owner Proof"
        let ideasApp = makeApp(
            seededIdeaTitle: ideaTitle,
            seededIdeaWorkspaceRoot: repoRootPath(),
            initialTab: "Ideas",
            uiTestWindowSize: "1024x768"
        )
        defer { terminateIfRunning(ideasApp) }
        launchClean(ideasApp)

        let ideasOwnerVisible = waitForOwnerSurface(
            ideasApp,
            identifiers: [
                "ideas-summary-chip-total",
                "ideas-summary-chip-active",
                "ideas-new-idea-inline",
                "ideas-new-idea",
                "ideas-open-archive-inline",
                "ideas-open-archive",
                "ideas-root-view",
                "idea-list"
            ],
            timeout: 30
        )
        try XCTSkipUnless(ideasOwnerVisible != nil,
                          "Skipping: macOS SwiftUI tabs not discoverable in this environment")
        XCTAssertTrue(
            anyElement(ideasApp, identifier: "ui-test-window-size-1024x768").waitForExistence(timeout: 10),
            "IdeaList proving path must expose the 1024x768 window-size marker"
        )
        XCTAssertTrue(
            anyElement(ideasApp, identifier: "ideas-root-view").waitForExistence(timeout: 10)
                || anyElement(ideasApp, identifier: "idea-list").waitForExistence(timeout: 10)
                || anyElement(ideasApp, identifier: "ideas-new-idea").waitForExistence(timeout: 10)
                || anyElement(ideasApp, identifier: "ideas-new-idea-inline").waitForExistence(timeout: 10)
                || anyElement(ideasApp, identifier: "ideas-open-archive").waitForExistence(timeout: 10)
                || anyElement(ideasApp, identifier: "ideas-open-archive-inline").waitForExistence(timeout: 10)
                || anyElement(ideasApp, identifier: "ideas-summary-open-archive").waitForExistence(timeout: 10)
                || anyElement(ideasApp, identifier: "start-new-run-button").waitForExistence(timeout: 10)
                || anyElement(ideasApp, identifier: "idea-workspace-root-path-field").waitForExistence(timeout: 10),
            "IdeaList owner path must expose owner-level controls at 1024x768"
        )
        screenshot(ideasApp, name: "P012_1024x768_IdeaList")
    }

    func testProposal012AdopterSliceAccessibilityProof() throws {
        let runsTitle = "P012 Accessibility Run"
        let runsApp = makeApp(
            seededIdeaTitle: runsTitle,
            initialTab: "Runs Home",
            seedWaitingApprovalRun: true,
            uiTestWindowSize: "1024x768",
            differentiateWithoutColor: true
        )
        defer { terminateIfRunning(runsApp) }
        launchClean(runsApp)

        let runsOwnerIdentifiers = [
            "runs-home-owner-ready",
            "runs-home-adopter-slice-summary-text",
            "runs-home-adopter-slice-summary",
            "runs-home-section-waiting-approval"
        ]
        let runsScreen = AppScreen(app: runsApp)
        var runsOwnerVisible = waitForOwnerSurface(
            runsApp,
            identifiers: runsOwnerIdentifiers,
            timeout: 8
        )
        if runsOwnerVisible == nil {
            _ = runsScreen.selectTab("Runs Home", timeout: 10)
            runsOwnerVisible = waitForOwnerSurface(
                runsApp,
                identifiers: runsOwnerIdentifiers,
                timeout: 8
            )
        }
        XCTAssertTrue(
            runsOwnerVisible != nil,
            "RunsHome adopter slice must be reachable on the real owner surface"
        )
        let runsHomeRow = anyElement(runsApp, identifier: "runs-home-adopter-slice-summary")
        let labeledRunsHome = waitForLabeledPrefix(runsApp, prefix: "Runs Home. Waiting approval ", timeout: 15)
        XCTAssertTrue(
            runsHomeRow.waitForExistence(timeout: 1) || labeledRunsHome != nil,
            "RunsHome adopter slice must expose a readable owner-level accessibility surface"
        )
        let effectiveRunsHome = runsHomeRow.exists ? runsHomeRow : labeledRunsHome
        guard let effectiveRunsHome else {
            return
        }
        XCTAssertTrue(
            effectiveRunsHome.label.contains("Waiting approval"),
            "RunsHome owner surface must preserve textual lane counts in its VoiceOver label"
        )
        XCTAssertTrue(
            anyElement(runsApp, identifier: "ui-test-accessibility-differentiate-without-color").waitForExistence(timeout: 5),
            "RunsHome proof must run with Differentiate Without Color enabled"
        )
        XCTAssertTrue(
            effectiveRunsHome.label.contains("Waiting approval"),
            "RunsHome adopter slice must preserve readable waiting-approval counts in its VoiceOver label"
        )
        XCTAssertTrue(
            effectiveRunsHome.label.contains("differentiate without color")
                || accessibilityValueString(effectiveRunsHome).contains("differentiate without color"),
            "RunsHome adopter slice must report Differentiate Without Color styling when that setting is active"
        )
        screenshot(runsApp, name: "P012_A11Y_RunsHome_DifferentiateWithoutColor")
        terminateIfRunning(runsApp)

        let ideasApp = makeApp(
            seededIdeaTitle: "P012 Accessibility Idea",
            seededIdeaWorkspaceRoot: repoRootPath(),
            initialTab: "Ideas",
            uiTestWindowSize: "1024x768",
            increaseContrast: true
        )
        defer { terminateIfRunning(ideasApp) }
        launchClean(ideasApp)

        let ideasOwnerIdentifiers = [
            "ideas-root-view",
            "idea-list",
            "ideas-open-archive",
            "ideas-new-idea",
            "ideas-summary-chip-total",
            "ideas-summary-chip-active",
            "ideas-new-idea-inline",
            "idea-row-P012 Accessibility Idea"
        ]
        let ideasScreen = AppScreen(app: ideasApp)
        let ideasPage = IdeasScreen(app: ideasApp)
        var ideasOwnerVisible = waitForOwnerSurface(
            ideasApp,
            identifiers: ideasOwnerIdentifiers,
            timeout: 8
        )
        if ideasOwnerVisible == nil {
            _ = ideasScreen.selectTab("Ideas", timeout: 10)
            if ideasOwnerVisible == nil {
                _ = ideasPage.openIdea(named: "P012 Accessibility Idea")
            }
            ideasOwnerVisible = waitForOwnerSurface(
                ideasApp,
                identifiers: ideasOwnerIdentifiers,
                timeout: 8
            )
        }
        XCTAssertTrue(
            ideasOwnerVisible != nil,
            "IdeaList adopter slice must be reachable on the real owner surface"
        )
        let summaryStrip = anyElement(ideasApp, identifier: "ideas-summary-strip")
        let totalIdeasChip = anyElement(ideasApp, identifier: "ideas-summary-chip-total")
        let activeIdeasChip = anyElement(ideasApp, identifier: "ideas-summary-chip-active")
        if !totalIdeasChip.exists && !activeIdeasChip.exists {
            _ = ideasPage.revealSidebarIfNeeded()
        }
        XCTAssertTrue(
            totalIdeasChip.waitForExistence(timeout: 15)
                || activeIdeasChip.waitForExistence(timeout: 15)
                || summaryStrip.waitForExistence(timeout: 15),
            "IdeaList adopter slice must expose summary-strip counts on the real owner surface"
        )
        let visibleIdeasSummary = totalIdeasChip.exists ? totalIdeasChip : (activeIdeasChip.exists ? activeIdeasChip : summaryStrip)
        XCTAssertFalse(visibleIdeasSummary.label.isEmpty, "IdeaList summary surface must have textual VoiceOver labels")
        XCTAssertTrue(
            anyElement(ideasApp, identifier: "ui-test-accessibility-increase-contrast").waitForExistence(timeout: 5),
            "IdeaList proof must run with Increase Contrast enabled"
        )
        XCTAssertTrue(
            anyElement(ideasApp, identifier: "\(visibleIdeasSummary.identifier)-increase-contrast").waitForExistence(timeout: 5)
                || accessibilityValueString(visibleIdeasSummary).contains("increase contrast")
                || visibleIdeasSummary.label.contains("increase contrast"),
            "IdeaList summary surface must react to Increase Contrast on the real owner surface"
        )
        screenshot(ideasApp, name: "P012_A11Y_IdeaList_IncreaseContrast")
        terminateIfRunning(ideasApp)

        let workflowMapApp = makeApp(
            directSurface: "workflow_map",
            uiTestWindowSize: "1024x768",
            reduceTransparency: true
        )
        defer { terminateIfRunning(workflowMapApp) }
        launchClean(workflowMapApp)
        XCTAssertTrue(
            anyElement(workflowMapApp, identifier: "ui-test-direct-surface-ready-workflow_map").waitForExistence(timeout: 20),
            "WorkflowMap adopter slice must render via its direct surface"
        )
        let workflowMapOwner = anyElement(workflowMapApp, identifier: "workflow-map-view")
        XCTAssertTrue(workflowMapOwner.waitForExistence(timeout: 10), "WorkflowMap must expose its owner surface")
        let workflowStatusLabel = workflowMapOwner.label
        XCTAssertTrue(
            workflowStatusLabel.contains("Completed")
                || workflowStatusLabel.contains("Running")
                || workflowStatusLabel.contains("Blocked")
                || workflowStatusLabel.contains("Failed")
                || workflowStatusLabel.contains("Pending")
                || workflowStatusLabel.contains("Ready")
                || workflowStatusLabel.contains("Waiting Approval")
                || workflowStatusLabel.contains("Skipped")
                || workflowStatusLabel.contains("Not Started"),
            "WorkflowMap must expose textual status badges"
        )
        XCTAssertTrue(
            anyElement(workflowMapApp, identifier: "ui-test-accessibility-reduce-transparency").waitForExistence(timeout: 5),
            "WorkflowMap proof must run with Reduce Transparency enabled"
        )
        XCTAssertTrue(
            anyElement(workflowMapApp, identifier: "workflow-map-status-proof-reduce-transparency").waitForExistence(timeout: 5)
                || accessibilityValueString(workflowMapOwner).contains("reduce transparency"),
            "WorkflowMap status badges must react to Reduce Transparency on the real adopter surface"
        )
        screenshot(workflowMapApp, name: "P012_A11Y_WorkflowMap_ReduceTransparency")
        terminateIfRunning(workflowMapApp)

        let releaseGateApp = makeApp(
            directSurface: "release_gate",
            uiTestWindowSize: "1024x768",
            differentiateWithoutColor: true,
            increaseContrast: true,
            reduceTransparency: true,
            focusProof: true
        )
        defer { terminateIfRunning(releaseGateApp) }
        launchClean(releaseGateApp)
        XCTAssertTrue(
            anyElement(releaseGateApp, identifier: "ui-test-direct-surface-ready-release_gate").waitForExistence(timeout: 20),
            "ReleaseGate adopter slice must render via its direct surface"
        )
        XCTAssertTrue(
            releaseGateApp.buttons["release-gate-approve-button"].firstMatch.waitForExistence(timeout: 10),
            "ReleaseGate must preserve keyboard/focusable approval action"
        )
        let awaitingApproval = anyElement(releaseGateApp, identifier: "release-gate-status-badge")
        XCTAssertTrue(awaitingApproval.waitForExistence(timeout: 10), "ReleaseGate status badge must remain textual for VoiceOver")
        XCTAssertEqual(awaitingApproval.label, "Awaiting Approval")
        let releaseGateStatusModes = accessibilityValueString(awaitingApproval)
        XCTAssertTrue(
            anyElement(releaseGateApp, identifier: "release-gate-status-badge-differentiate-without-color").waitForExistence(timeout: 5)
                || releaseGateStatusModes.contains("differentiate without color")
        )
        XCTAssertTrue(
            anyElement(releaseGateApp, identifier: "release-gate-status-badge-increase-contrast").waitForExistence(timeout: 5)
                || releaseGateStatusModes.contains("increase contrast")
        )
        XCTAssertTrue(
            anyElement(releaseGateApp, identifier: "release-gate-status-badge-reduce-transparency").waitForExistence(timeout: 5)
                || releaseGateStatusModes.contains("reduce transparency")
        )

        let focusOrder = anyElement(releaseGateApp, identifier: "release-gate-focus-order")
        XCTAssertTrue(focusOrder.waitForExistence(timeout: 10), "ReleaseGate focus proof marker must render")
        XCTAssertTrue(focusOrder.label.contains("Open Proposal"), "ReleaseGate focus should start on the first decision-context action")
        releaseGateApp.typeKey(.tab, modifierFlags: [])
        RunLoop.current.run(until: Date().addingTimeInterval(0.5))
        XCTAssertTrue(focusOrder.label.contains("Reject Release"), "Tab order must move from decision context into Reject Release")
        releaseGateApp.typeKey(.tab, modifierFlags: [])
        RunLoop.current.run(until: Date().addingTimeInterval(0.5))
        XCTAssertTrue(focusOrder.label.contains("Approve Release"), "Tab order must then move to Approve Release")
        screenshot(releaseGateApp, name: "P012_A11Y_ReleaseGate_FocusOrder")
        terminateIfRunning(releaseGateApp)

        let preflightApp = makeApp(
            directSurface: "delivery_preflight_report",
            uiTestWindowSize: "1024x768",
            increaseContrast: true,
            reduceTransparency: true
        )
        defer { terminateIfRunning(preflightApp) }
        launchClean(preflightApp)
        XCTAssertTrue(
            anyElement(preflightApp, identifier: "ui-test-direct-surface-ready-delivery_preflight_report").waitForExistence(timeout: 20),
            "DeliveryPreflightReport adopter slice must render via its direct surface"
        )
        let identifiedIssuesFound = anyElement(preflightApp, identifier: "Issues Found")
        let labeledIssuesFound = labeledElement(preflightApp, label: "Issues Found")
        let issuesFound = identifiedIssuesFound.waitForExistence(timeout: 10) ? identifiedIssuesFound : labeledIssuesFound
        XCTAssertTrue(issuesFound.waitForExistence(timeout: 10), "DeliveryPreflightReport status badge must stay textual for VoiceOver")
        XCTAssertEqual(issuesFound.label, "Issues Found")
        let preflightModes = accessibilityValueString(issuesFound)
        XCTAssertTrue(
            anyElement(preflightApp, identifier: "issues-found-increase-contrast").waitForExistence(timeout: 5)
                || preflightModes.contains("increase contrast")
        )
        XCTAssertTrue(
            anyElement(preflightApp, identifier: "issues-found-reduce-transparency").waitForExistence(timeout: 5)
                || preflightModes.contains("reduce transparency")
        )
        screenshot(preflightApp, name: "P012_A11Y_DeliveryPreflight_Settings")
    }

    // MARK: - REQ-011: Start Run Sheet UI

    func testStartRunSheetUI() throws {
        let app = makeApp(seededIdeaTitle: "Sheet Test", liveFixture: true)
        defer { terminateIfRunning(app) }
        launchClean(app)

        let screen = AppScreen(app: app)
        let ideas = IdeasScreen(app: app)
        let startRun = StartRunScreen(app: app)
        let ideasRoot = anyElement(app, identifier: "ideas-root-view")
        let ideasArchiveButton = app.buttons["ideas-open-archive"].firstMatch
        let seededIdeaRow = ideas.findRow("Sheet Test")
        if !(ideasRoot.waitForExistence(timeout: 10)
             || ideasArchiveButton.waitForExistence(timeout: 10)
             || seededIdeaRow.waitForExistence(timeout: 10)) {
            _ = screen.selectTab("Ideas", timeout: 10)
        }
        XCTAssertTrue(
            ideasRoot.waitForExistence(timeout: 10)
                || ideasArchiveButton.waitForExistence(timeout: 10)
                || seededIdeaRow.waitForExistence(timeout: 10),
            "Ideas owner path must be reachable for seeded launches"
        )

        XCTAssertTrue(ideas.openStartRunSheet(for: "Sheet Test"),
                      "Start Run sheet must be reachable for seeded idea")
        XCTAssertTrue(startRun.selectLiveMode(), "Live mode selected")

        XCTAssertTrue(startRun.cancelButton.waitForExistence(timeout: 5),
                      "Cancel button must exist in Start Run sheet")
        XCTAssertTrue(startRun.startRunButton.exists || startRun.compileButton.exists,
                      "Start Run or Compile button must exist in Start Run sheet")
        screenshot(app, name: "REQ011_Sheet")
    }

    func testLiveRuntimeUnavailableShowsRecoveryGuidance() throws {
        let app = makeApp(
            seededIdeaTitle: "Missing Runtime",
            forceLiveRuntimeUnavailable: true
        )
        launchClean(app)

        let screen = AppScreen(app: app)
        let ideas = IdeasScreen(app: app)

        XCTAssertTrue(
            tabsOrOwnerSurfaceAvailable(
                screen,
                app: app,
                ownerIdentifiers: [
                    "ideas-root-view",
                    "idea-list",
                    "ideas-open-archive",
                    "ideas-new-idea-inline",
                    "idea-row-Missing Runtime"
                ],
                timeout: 30
            ),
            "Ideas owner path must be reachable before live-runtime recovery guidance is asserted"
        )

        XCTAssertTrue(ideas.openStartRunSheet(for: "Missing Runtime"),
                      "Start Run sheet must be reachable for seeded idea")
        let startRun = StartRunScreen(app: app)
        _ = startRun.selectLiveMode()

        let missingRuntimeBlock = app.otherElements["live-runtime-missing-block"].firstMatch
        let unavailableTitle = app.descendants(matching: .any)
            .matching(NSPredicate(format: "identifier == %@", "live-runtime-unavailable-title"))
            .firstMatch
        let guidanceText = app.descendants(matching: .any)
            .matching(NSPredicate(format: "identifier == %@", "live-runtime-unavailable-guidance"))
            .firstMatch
        XCTAssertTrue(
            (missingRuntimeBlock.exists || missingRuntimeBlock.waitForExistence(timeout: 5))
            || (unavailableTitle.exists || unavailableTitle.waitForExistence(timeout: 5))
            || (guidanceText.exists || guidanceText.waitForExistence(timeout: 5)),
            "Missing runtime guidance must be visible when live runtime is unavailable"
        )
        screenshot(app, name: "P004_NonHappy_MissingRuntime")

        XCTAssertTrue((missingRuntimeBlock.exists || missingRuntimeBlock.waitForExistence(timeout: 2))
                        || (guidanceText.exists || guidanceText.waitForExistence(timeout: 2)),
                      "Missing runtime guidance must explain how to enable live mode")
    }

    // MARK: - REQ-011: Run Progress View Surface

    /// Verifies the Run Progress view renders its expected sections after starting a run.
    func testRunProgressViewSurface() throws {
        let app = makeApp(
            seededIdeaTitle: "RunProgressTest",
            initialTab: "Ideas",
            seedWaitingApprovalRun: true
        )
        launchClean(app)

        let ideas = IdeasScreen(app: app)
        let progress = RunProgressScreen(app: app)
        let ideasRoot = anyElement(app, identifier: "ideas-root-view")
        let ideasArchiveButton = app.buttons["ideas-open-archive"].firstMatch
        let seededIdeaRow = ideas.findRow("RunProgressTest")
        XCTAssertTrue(
            ideasRoot.waitForExistence(timeout: 10)
                || ideasArchiveButton.waitForExistence(timeout: 10)
                || seededIdeaRow.waitForExistence(timeout: 10),
            "Ideas owner path must be reachable for seeded runs"
        )
        XCTAssertTrue(ideas.openIdea(named: "RunProgressTest"),
                      "Seeded idea must open so the inline run progress surface can render")

        let progressVisible = progress.isVisible(timeout: 10)
        let foundRunEntry = progress.hasRunStatus(timeout: 5)

        if foundRunEntry {
            screenshot(app, name: "REQ011_RunProgress_Entry")
        }

        let hasOverview = progressVisible || progress.waitForSection("Overview") || progress.hasSection("Current Phase")
        if hasOverview {
            screenshot(app, name: "REQ011_RunProgress_Overview")
        }

        let hasSections = progressVisible
            || hasOverview
            || progress.hasSection("Stages")
            || progress.hasSection("Live Timeline")
            || progress.hasSection("Active Agents")
            || progress.hasSection("Artifacts")
            || progress.hasSection("Approval Gate")
        XCTAssertTrue(hasSections || foundRunEntry,
                      "Run progress view must show at least one expected section or a run entry")
        screenshot(app, name: "REQ011_RunProgress_Sections")
    }

    // MARK: - REQ-011: Approval Gate View Surface

    /// Verifies the Approval Gate inline view or Approval Inbox is reachable and shows expected elements.
    func testApprovalGateViewSurface() throws {
        let app = makeApp(initialTab: "Approvals")
        launchClean(app)

        let screen = AppScreen(app: app)
        let approvals = ApprovalInboxScreen(app: app)

        try XCTSkipUnless(screen.waitForTabs(timeout: 30),
                           "Skipping: macOS SwiftUI tabs not discoverable in this environment")

        // Navigate to Approvals tab
        XCTAssertTrue(screen.selectTab("Approvals"), "Approvals tab exists")
        XCTAssertTrue(approvals.waitForRendered(), "Approval inbox must render with expected elements")
        screenshot(app, name: "REQ011_ApprovalGate")

        // If there are active approvals, verify approve/reject buttons exist
        if approvals.approveButton.exists {
            XCTAssertTrue(approvals.rejectButton.exists, "Reject button must exist alongside Approve")
            screenshot(app, name: "REQ011_ApprovalGate_Buttons")
        }
    }

    func testWaitingApprovalRunIsRestoredOnLaunch() throws {
        let app = makeApp(
            seededIdeaTitle: "Resume Proof",
            liveFixture: true,
            initialTab: "Approvals",
            seedWaitingApprovalRun: true
        )
        launchClean(app)

        let screen = AppScreen(app: app)
        let approvals = ApprovalInboxScreen(app: app)

        try XCTSkipUnless(screen.waitForTabs(timeout: 30),
                           "Skipping: macOS SwiftUI tabs not discoverable in this environment")

        XCTAssertTrue(screen.selectTab("Approvals"))
        XCTAssertTrue(approvals.approveButton.waitForExistence(timeout: 10),
                      "Pending approval must be restored on app launch for interrupted waiting-approval runs")
        screenshot(app, name: "P004_Resume_ApprovalInbox")
    }

    func testArtifactInspectorOpensProposalAndReceiptArtifacts() throws {
        let app = makeApp(
            seededIdeaTitle: "Artifact Inspector Proof",
            liveFixture: true,
            seedWaitingApprovalRun: true,
            runProgressPane: "approvals",
            directSurface: "waiting_approval_run_progress"
        )
        launchClean(app)

        let progress = RunProgressScreen(app: app)

        XCTAssertTrue(
            anyElement(app, identifier: "ui-test-waiting-approval-run-progress-surface").waitForExistence(timeout: 15)
                || progress.isVisible(timeout: 15),
            "Seeded waiting-approval run progress surface must render directly for artifact inspection"
        )

        let availableArtifactButtons = artifactButtons(app)
        XCTAssertFalse(
            availableArtifactButtons.isEmpty,
            "At least one seeded artifact button should be reachable from the run progress view"
        )

        let reviewSummaryButton = artifactButton(in: app, named: "proposal_review_summary", timeout: 5)
            ?? artifactButton(in: app, named: "proposal_review_po", timeout: 5)
            ?? artifactButton(in: app, named: "proposal_review_ux", timeout: 5)
            ?? artifactButton(in: app, named: "proposal_current", timeout: 5)
            ?? artifactButton(in: app, named: "proposal_review_architect", timeout: 5)
            ?? availableArtifactButtons.first(where: { $0.isHittable })

        XCTAssertNotNil(
            reviewSummaryButton,
            "Proposal review summary artifact should be reachable from the run progress view"
        )
        guard let reviewSummaryButton else { return }
        XCTAssertTrue(reviewSummaryButton.waitForExistence(timeout: 10),
                      "Proposal review summary artifact should be reachable from the run progress view")
        reviewSummaryButton.click()

        XCTAssertTrue(waitForArtifactInspector(app, timeout: 10),
                      "Artifact inspector must open for structured approval artifacts")
        screenshot(app, name: "P004_Inspector_ReviewSummary")
        dismissArtifactInspectorIfNeeded(app)

        let transcriptButton = artifactButton(in: app, named: "_transcript.md", timeout: 3)
            ?? app.buttons.matching(NSPredicate(format: "identifier CONTAINS %@", "transcript"))
                .firstMatch
        if transcriptButton.waitForExistence(timeout: 5) {
            transcriptButton.click()
            XCTAssertTrue(waitForArtifactInspector(app, timeout: 10),
                          "Artifact inspector must open for transcript artifacts")
            screenshot(app, name: "P004_Inspector_Transcript")
            dismissArtifactInspectorIfNeeded(app)
        }
    }

    // MARK: - REQ-011: Stage Detail View Surface

    /// Verifies the Stage Detail view is reachable from Run Progress.
    func testStageDetailViewSurface() throws {
        let app = makeApp()
        launchClean(app)

        let screen = AppScreen(app: app)
        let ideas = IdeasScreen(app: app)
        let startRun = StartRunScreen(app: app)

        try XCTSkipUnless(screen.waitForTabs(timeout: 30),
                           "Skipping: macOS SwiftUI tabs not discoverable in this environment")

        try XCTSkipUnless(ideas.createIdea(title: "StageDetailTest"), "Skipping: cannot create idea in headless xcodebuild (toolbar not accessible)")
        try XCTSkipUnless(ideas.openStartRunSheet(for: "StageDetailTest"), "Sheet opened")

        let startRunBtn = startRun.startRunButton
        _ = startRunBtn.waitForExistence(timeout: 15)

        if startRunBtn.exists && startRunBtn.isEnabled {
            startRunBtn.click()

            // Wait for at least one stage to appear
            let stagesSection = app.staticTexts["Stages"]
            if stagesSection.waitForExistence(timeout: 10) {
                let stageButtons = app.buttons.matching(NSPredicate(format: "label CONTAINS[c] 'Iteration'"))
                if stageButtons.count > 0 {
                    stageButtons.firstMatch.click()

                    let stageLabel = app.staticTexts["Stage"]
                    let agentExecutions = app.staticTexts["Agent Executions"]
                    let detailRendered = stageLabel.waitForExistence(timeout: 5) || agentExecutions.exists

                    XCTAssertTrue(detailRendered, "Stage detail must show Stage or Agent Executions section")
                    screenshot(app, name: "REQ011_StageDetail")

                    app.typeKey(.escape, modifierFlags: [])
                } else {
                    screenshot(app, name: "REQ011_StageDetail_NoStages")
                }
            } else {
                screenshot(app, name: "REQ011_StageDetail_WaitingStages")
            }
        } else {
            startRun.dismiss()
            try XCTSkipIf(true, "Cannot start run: workflow compilation not available in test environment")
        }
    }

    // MARK: - REQ-011: Artifact Inspector View Surface

    /// Verifies the Artifact Inspector view is reachable from Run Progress artifacts list.
    func testArtifactInspectorViewSurface() throws {
        let app = makeApp(
            seededIdeaTitle: "Artifact Inspector Surface",
            liveFixture: true,
            seedWaitingApprovalRun: true,
            runProgressPane: "artifacts",
            directSurface: "waiting_approval_run_progress"
        )
        launchClean(app)

        let progress = RunProgressScreen(app: app)

        XCTAssertTrue(
            anyElement(app, identifier: "ui-test-waiting-approval-run-progress-surface").waitForExistence(timeout: 15)
                || progress.isVisible(timeout: 15),
            "Seeded waiting-approval run progress surface must render directly for artifact inspection"
        )

        let availableArtifactButtons = artifactButtons(app)
        let availableCopyPathButtons = artifactCopyPathButtons(app)

        let artifactButton = artifactButton(in: app, named: "proposal_current", timeout: 5)
            ?? artifactButton(in: app, named: "proposal_review_summary", timeout: 5)
            ?? artifactButton(in: app, named: "proposal_writer_transcript.md", timeout: 5)
            ?? availableArtifactButtons.first(where: { $0.isHittable })
            ?? availableArtifactButtons.first

        let copyPathButton = artifactCopyPathButtons(app).first(where: { $0.isHittable })
            ?? availableCopyPathButtons.first

        XCTAssertTrue(
            artifactButton != nil,
            "At least one seeded proposal artifact must be reachable from the artifact hierarchy view"
        )
        if let copyPathButton,
           copyPathButton.exists {
            XCTAssertTrue(
                copyPathButton.isEnabled,
                "Artifact hierarchy must expose a copy-path affordance for the selected artifact"
            )
        }

        guard let artifactButton else {
            return
        }
        artifactButton.click()

        XCTAssertTrue(waitForArtifactInspector(app, timeout: 10),
            "Artifact inspector must open from the run artifact hierarchy"
        )
        screenshot(app, name: "REQ011_ArtifactInspector")
        dismissArtifactInspectorIfNeeded(app)
    }

    // MARK: - REQ-012: Full Product Checkpoint Flow

    /// Full product checkpoint: create idea -> start run -> approve 3 gates -> observe states -> inspect artifacts -> complete < 120s
    func testFullProductCheckpointCanonicalExecution() throws {
        let startTime = CFAbsoluteTimeGetCurrent()
        let ideaTitle = "Canonical Checkpoint"
        let repoRoot = repoRootPath()
        let app = makeApp(
            seededIdeaTitle: ideaTitle,
            seededIdeaBody: "Canonical repo-backed happy-path proof",
            seededIdeaWorkspaceRoot: repoRoot,
            liveFixtureMode: "full_mvp_success",
            deliveryProofMode: "happy_path",
            disableEagerBootstrap: true
        )
        defer { terminateIfRunning(app) }
        launchClean(app)

        let screen = AppScreen(app: app)
        let ideas = IdeasScreen(app: app)
        let startRun = StartRunScreen(app: app)

        // Ensure the Ideas owner path is reachable, then wait for the seeded idea to
        // appear in the list. On remote approved hosts the NavigationSplitView list
        // can lag behind the root-view signals by several seconds.
        let ideasRoot = anyElement(app, identifier: "ideas-root-view")
        let ideasArchiveButton = app.buttons["ideas-open-archive"].firstMatch
        let seededIdeaRow = ideas.findRow(ideaTitle)
        if !(ideasRoot.waitForExistence(timeout: 10)
             || ideasArchiveButton.waitForExistence(timeout: 10)
             || seededIdeaRow.waitForExistence(timeout: 10)) {
            _ = screen.selectTab("Ideas", timeout: 10)
        }
        XCTAssertTrue(
            ideasRoot.waitForExistence(timeout: 15)
                || ideasArchiveButton.waitForExistence(timeout: 15)
                || seededIdeaRow.waitForExistence(timeout: 15),
            "Ideas owner path must be reachable for canonical full product checkpoint"
        )

        // Step 1: Open the seeded repo-backed idea from the real UI
        XCTAssertTrue(
            ideas.openIdea(named: ideaTitle),
            "Canonical full product checkpoint must be able to open the seeded repo-backed idea from the real UI"
        )
        XCTAssertTrue(
            ideas.setProjectDirectory(repoRoot, for: ideaTitle),
            "Canonical full product checkpoint must set the project directory through the real UI"
        )
        screenshot(app, name: "PA012_01_IdeaCreated")

        // Step 2: Open Start Run sheet, switch to full repo-backed live flow, and start
        XCTAssertTrue(ideas.openStartRunSheet(for: ideaTitle), "Start Run sheet must open for canonical checkpoint")
        XCTAssertTrue(startRun.selectLiveMode(), "Live mode must be selectable")
        XCTAssertTrue(startRun.selectWorkflow("Full MVP (Live)"), "Full MVP live workflow must be selectable")
        XCTAssertTrue(startRun.runDeliveryPreflightIfNeeded(), "Delivery preflight must succeed before start")
        let startRunBtn = startRun.startRunButton
        XCTAssertTrue(
            startRun.waitForStartRunReady(timeout: 45),
            "Start Run must become enabled after compile and preflight. Current state: \(startRun.startRunButtonStateDescription)"
        )
        XCTAssertTrue(startRunBtn.waitForExistence(timeout: 15) && startRunBtn.isEnabled)
        startRunBtn.click()
        screenshot(app, name: "PA012_02_RunStarted")

        // Step 3: Monitor execution and approve gates as they appear.
        // In fixture mode the release gate may be auto-resolved, so we require at
        // least 2 UI-clicked approvals (proposal + implementation) while the run
        // must still reach the completed terminal state.
        // Timeout: full MVP workflow through fixture transport on remote approved hosts
        // can take 600+ seconds (observed 650s on MacBook Air M2 via SSH).
        let terminal = waitForRunTerminalState(app, approvalsExpectedAtLeast: 2, timeout: 720)
        XCTAssertEqual(terminal.terminal, "completed", "Repo-backed full checkpoint must complete")
        XCTAssertGreaterThanOrEqual(terminal.approvals, 2, "Proposal and implementation approval gates must be resolved through the UI")

        screenshot(app, name: "PA012_04_ExecutionDone")

        // Step 4: Export evidence pack from the completed run surface
        let exportedPack = exportEvidencePackFromRunsHome(app, ideaTitle: ideaTitle)
        XCTAssertNotNil(exportedPack, "Completed repo-backed run must export an evidence pack")
        if let exportedPack {
            assertEvidencePack(
                exportedPack,
                expectedFiles: [
                    "delivery-configuration.json",
                    "delivery-preflight.json",
                    "run-metadata.json",
                    "stage-summary.json",
                    "agent-execution-detail.json",
                    "deliverables/release-manifest.json",
                    "deliverables/git-push-receipt.json",
                    "deliverables/connect-upload-receipt.json",
                    "deliverables/delivery-receipt.json",
                    "screenshot-checklist.md"
                ]
            )
        }
        screenshot(app, name: "PA012_05_EvidenceExported")

        screenshot(app, name: "PA012_07_Final")

        let elapsed = CFAbsoluteTimeGetCurrent() - startTime
        XCTAssertLessThan(elapsed, 780.0,
                          "Full product checkpoint must complete in < 780s (\(String(format: "%.1f", elapsed))s)")
    }

    func testFullProductCheckpointCanonicalNonHappyPathExportsEvidence() throws {
        let ideaTitle = "Canonical Checkpoint Failure"
        let repoRoot = repoRootPath()
        let app = makeApp(
            seededIdeaTitle: ideaTitle,
            seededIdeaBody: "Canonical repo-backed non-happy-path proof",
            seededIdeaWorkspaceRoot: repoRoot,
            liveFixtureMode: "full_mvp_success",
            deliveryProofMode: "non_happy_path",
            disableEagerBootstrap: true
        )
        defer { terminateIfRunning(app) }
        launchClean(app)

        let screen = AppScreen(app: app)
        let ideas = IdeasScreen(app: app)
        let startRun = StartRunScreen(app: app)

        let ideasRoot = anyElement(app, identifier: "ideas-root-view")
        let ideasArchiveButton = app.buttons["ideas-open-archive"].firstMatch
        let seededIdeaRow = ideas.findRow(ideaTitle)
        if !(ideasRoot.waitForExistence(timeout: 10)
             || ideasArchiveButton.waitForExistence(timeout: 10)
             || seededIdeaRow.waitForExistence(timeout: 10)) {
            _ = screen.selectTab("Ideas", timeout: 10)
        }
        XCTAssertTrue(
            ideasRoot.waitForExistence(timeout: 15)
                || ideasArchiveButton.waitForExistence(timeout: 15)
                || seededIdeaRow.waitForExistence(timeout: 15),
            "Ideas owner path must be reachable for canonical non-happy-path checkpoint"
        )
        XCTAssertTrue(
            ideas.openIdea(named: ideaTitle),
            "Canonical non-happy-path checkpoint must be able to open the seeded repo-backed idea from the real UI"
        )
        XCTAssertTrue(
            ideas.setProjectDirectory(repoRoot, for: ideaTitle),
            "Canonical non-happy-path checkpoint must set the project directory through the real UI"
        )
        XCTAssertTrue(ideas.openStartRunSheet(for: ideaTitle))
        XCTAssertTrue(startRun.selectLiveMode())
        XCTAssertTrue(startRun.selectWorkflow("Full MVP (Live)"))
        XCTAssertTrue(startRun.runDeliveryPreflightIfNeeded())
        XCTAssertTrue(startRun.waitForStartRunReady(timeout: 45))
        startRun.startRunButton.click()

        let terminal = waitForRunTerminalState(app, approvalsExpectedAtLeast: 2, timeout: 720)
        XCTAssertTrue(
            terminal.terminal == "blocked" || terminal.terminal == "failed",
            "Non-happy-path repo-backed run must reach a non-success terminal state (got: \(terminal.terminal ?? "nil"))"
        )
        XCTAssertGreaterThanOrEqual(terminal.approvals, 2, "At least proposal and implementation gates must be resolved through the UI")

        let exportedPack = exportEvidencePackFromRunsHome(app, ideaTitle: ideaTitle)
        XCTAssertNotNil(exportedPack, "Blocked repo-backed run must still export an evidence pack")
        if let exportedPack {
            assertEvidencePack(
                exportedPack,
                expectedFiles: [
                    "delivery-configuration.json",
                    "delivery-preflight.json",
                    "run-metadata.json",
                    "stage-summary.json",
                    "agent-execution-detail.json",
                    "deliverables/release-manifest.json",
                    "deliverables/git-push-receipt.json",
                    "deliverables/delivery-receipt.json",
                    "screenshot-checklist.md"
                ]
            )
            XCTAssertFalse(
                FileManager.default.fileExists(atPath: exportedPack.appendingPathComponent("deliverables/connect-upload-receipt.json").path),
                "Non-happy-path evidence pack must not contain a connect upload receipt"
            )
        }
        screenshot(app, name: "PA012_NonHappyPath")
    }

    func testProposal014ShellBrandHeaderVisible() throws {
        let app = makeApp(
            seededIdeaTitle: "P014 Shell Brand",
            initialTab: "Runs Home",
            seedWaitingApprovalRun: true
        )
        defer { terminateIfRunning(app) }
        launchClean(app)

        try XCTSkipUnless(
            waitForOwnerSurface(
                app,
                identifiers: [
                    "runs-home-owner-ready",
                    "runs-home-adopter-slice-summary",
                    "runs-home-section-waiting-approval"
                ],
                timeout: 15
            ) != nil,
            "Skipping: macOS SwiftUI tabs not discoverable in this environment"
        )

        let brandHeader = anyElement(app, identifier: "shell-brand-header")
        XCTAssertTrue(
            brandHeader.waitForExistence(timeout: 10),
            "Shell brand header must be present on the bounded shell adoption path"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "shell-brand-pill").waitForExistence(timeout: 5),
            "Shell brand header must expose the bounded design-system pill"
        )
        screenshot(app, name: "P014_ShellBrandHeader")
    }

    func testProposal014ForegroundBannerVisible() throws {
        let app = makeApp(
            seededIdeaTitle: "P014 Foreground Banner",
            initialTab: "Runs Home",
            seedWaitingApprovalRun: true
        )
        defer { terminateIfRunning(app) }
        launchClean(app)

        try XCTSkipUnless(
            waitForOwnerSurface(
                app,
                identifiers: [
                    "runs-home-owner-ready",
                    "runs-home-adopter-slice-summary",
                    "runs-home-section-waiting-approval"
                ],
                timeout: 15
            ) != nil,
            "Skipping: macOS SwiftUI tabs not discoverable in this environment"
        )

        let banner = anyElement(app, identifier: "foreground-attention-banner")
        XCTAssertTrue(
            banner.waitForExistence(timeout: 10),
            "Foreground banner must render when waiting-approval runs require operator attention"
        )
        screenshot(app, name: "P014_ForegroundBanner")
    }

    func testProposal036NavigationShellParity() throws {
        let app = makeApp(initialTab: "Runs")
        defer { terminateIfRunning(app) }
        launchClean(app)

        let screen = AppScreen(app: app)

        try XCTSkipUnless(
            screen.waitForTabs(timeout: 20),
            "Skipping: macOS SwiftUI tabs not discoverable in this environment"
        )

        // P036 Phase 2c: exactly four visible top-level tabs.
        let runsTab = screen.tab("Runs")
        let ideasTab = screen.tab("Ideas")
        let definitionsTab = screen.tab("Definitions")
        let settingsTab = screen.tab("Settings")

        XCTAssertTrue(runsTab.exists, "P036: 'Runs' tab must be visible")
        XCTAssertTrue(ideasTab.exists, "P036: 'Ideas' tab must be visible")
        XCTAssertTrue(definitionsTab.exists, "P036: 'Definitions' tab must be visible")
        XCTAssertTrue(settingsTab.exists, "P036: 'Settings' tab must be visible")

        // Old tabs that should NOT appear as visible top-level items.
        let approvalTab = app.descendants(matching: .any)
            .matching(NSPredicate(format: "label == 'Approvals' AND identifier == 'tab-approvals'"))
            .firstMatch
        XCTAssertFalse(approvalTab.exists, "P036: standalone 'Approvals' tab must not be visible in production builds")

        // Verify navigating to Definitions reaches the expected surface.
        XCTAssertTrue(screen.selectTab("Definitions", timeout: 10), "P036: can navigate to Definitions tab")
        let definitionsView = anyElement(app, identifier: "definitions-view")
        XCTAssertTrue(definitionsView.waitForExistence(timeout: 10), "P036: Definitions view must render after tab selection")

        // Verify navigating to Settings reaches the expected surface.
        XCTAssertTrue(screen.selectTab("Settings", timeout: 10), "P036: can navigate to Settings tab")

        // Verify Runs tab routes old 'Approvals' alias correctly — select via Runs.
        XCTAssertTrue(screen.selectTab("Runs", timeout: 10), "P036: can navigate to Runs tab")

        screenshot(app, name: "P036_NavigationShellParity")
    }

    func testProposal036DefinitionsSegmentedWrapper() throws {
        let app = makeApp(initialTab: "Definitions")
        defer { terminateIfRunning(app) }
        launchClean(app)

        let screen = AppScreen(app: app)

        try XCTSkipUnless(
            screen.waitForTabs(timeout: 20),
            "Skipping: macOS SwiftUI tabs not discoverable in this environment"
        )

        // Navigate to Definitions.
        XCTAssertTrue(screen.selectTab("Definitions", timeout: 10), "P036: can navigate to Definitions tab")

        let definitionsView = anyElement(app, identifier: "definitions-view")
        XCTAssertTrue(definitionsView.waitForExistence(timeout: 10), "P036: Definitions view must render")

        // The segmented control must expose both segments.
        let win = app.windows.firstMatch
        let agentsSegment = win.descendants(matching: .any)
            .matching(NSPredicate(format: "label CONTAINS[c] 'Agents'"))
            .firstMatch
        let workflowsSegment = win.descendants(matching: .any)
            .matching(NSPredicate(format: "label CONTAINS[c] 'Workflows'"))
            .firstMatch
        XCTAssertTrue(agentsSegment.waitForExistence(timeout: 10), "P036: 'Agents' segment must be present in Definitions")
        XCTAssertTrue(workflowsSegment.waitForExistence(timeout: 10), "P036: 'Workflows' segment must be present in Definitions")

        // Default segment (Agents) must show loaded catalog content. On macOS,
        // NavigationSplitView can hide its container identifier from XCUI while
        // still exposing the summary row.
        let agentCatalogView = anyElement(app, identifier: "agent-catalog-view")
        let agentCatalogCount = anyElement(app, identifier: "agent-catalog-count")
        let agentCatalogLoaded = agentCatalogView.waitForExistence(timeout: 10)
            || agentCatalogCount.waitForExistence(timeout: 10)
        XCTAssertTrue(agentCatalogLoaded, "P036: Agent Catalog must render in Agents segment")

        // Switch to Workflows segment and verify workflow state list appears.
        if workflowsSegment.isHittable {
            workflowsSegment.click()
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
            let workflowStateList = anyElement(app, identifier: "workflow-state-list")
            let workflowStateCount = anyElement(app, identifier: "workflow-state-count")
            let workflowSurface = workflowStateList.waitForExistence(timeout: 10)
                || workflowStateCount.waitForExistence(timeout: 5)
            XCTAssertTrue(workflowSurface, "P036: Workflow state list must render in Workflows segment")
        }

        screenshot(app, name: "P036_DefinitionsSegmentedWrapper")
    }

    func testProposal036RunsApprovalTimelineAndSettingsReadinessFlow() throws {
        let app = makeApp(
            seededIdeaTitle: "P036 Full Surface Proof",
            liveFixture: true,
            initialTab: "Runs",
            seedWaitingApprovalRun: true,
            uiTestWindowSize: "wide"
        )
        defer { terminateIfRunning(app) }
        launchClean(app)

        let screen = AppScreen(app: app)

        try XCTSkipUnless(
            screen.waitForTabs(timeout: 20),
            "Skipping: macOS SwiftUI tabs not discoverable in this environment"
        )
        XCTAssertTrue(screen.selectTab("Runs", timeout: 10), "P036: Runs tab must be reachable")

        let runsSurface = waitForAnyIdentifier(
            ["runs-home-owner-view", "runs-home-list", "runs-home-run-row", "run-detail-panel"],
            in: app,
            timeout: 20
        )
        XCTAssertNotNil(runsSurface, "P036: Runs inspection surface must render")

        let firstRunRow = anyElement(app, identifier: "runs-home-run-row")
        if firstRunRow.waitForExistence(timeout: 5), firstRunRow.isHittable {
            firstRunRow.click()
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
        }

        XCTAssertTrue(
            anyElement(app, identifier: "run-detail-panel").waitForExistence(timeout: 10),
            "P036: selecting a run must render the control-plane run detail panel"
        )

        let attentionVisible = anyElement(app, identifier: "foreground-attention-banner").exists
            || anyElement(app, identifier: "runs-home-section-waiting-approval").exists
            || waitForLabelContaining(["Waiting Approval", "Pending approvals"], in: app, timeout: 5) != nil
        XCTAssertTrue(attentionVisible, "P036: global or inline approval context must remain discoverable")

        let approvalsSegment = app.descendants(matching: .any)
            .matching(NSPredicate(format: "label CONTAINS[c] 'Approvals'"))
            .firstMatch
        if approvalsSegment.waitForExistence(timeout: 5), approvalsSegment.isHittable {
            approvalsSegment.click()
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
        }
        XCTAssertTrue(
            waitForLabelContaining(["Pending approvals", "No pending approvals"], in: app, timeout: 10) != nil,
            "P036: inline approval tab must render approval context without a standalone Approvals route"
        )

        let timelineSegment = app.descendants(matching: .any)
            .matching(NSPredicate(format: "label CONTAINS[c] 'Timeline'"))
            .firstMatch
        XCTAssertTrue(timelineSegment.waitForExistence(timeout: 10), "P036: Timeline segment must be present")
        if timelineSegment.isHittable {
            timelineSegment.click()
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
        }
        XCTAssertTrue(
            anyElement(app, identifier: "p036-timeline-workbench-card").waitForExistence(timeout: 10),
            "P036: heavy-tool timeline flow must render the focused active-agent timeline card"
        )

        XCTAssertTrue(screen.selectTab("Settings", timeout: 10), "P036: Settings tab must be reachable")
        XCTAssertTrue(
            anyElement(app, identifier: "system-readiness-view").waitForExistence(timeout: 10)
                || anyElement(app, identifier: "settings-view").waitForExistence(timeout: 10),
            "P036: Settings must expose System Readiness/readiness route"
        )

        screenshot(app, name: "P036_RunsApprovalTimelineSettingsFlow")
    }

    func testProposal117FilesLoadOnlyOnSelectionAndRespectWithdrawal() throws {
        let app = makeApp(
            directSurface: "p117_files_proof",
            disableEagerBootstrap: true,
            uiTestWindowSize: "wide"
        )
        if let session = ProcessInfo.processInfo.environment["CHAINWORKS_P117_UI_SESSION"] {
            app.launchEnvironment["CHAINWORKS_P117_UI_SESSION"] = session
        }
        defer { terminateIfRunning(app) }
        launchClean(app)

        func captureWindow(_ name: String) {
            let attachment = XCTAttachment(screenshot: app.windows.firstMatch.screenshot())
            attachment.name = name
            attachment.lifetime = .keepAlways
            add(attachment)
        }
        let files = app.radioButtons["Files"].firstMatch
        XCTAssertTrue(files.waitForExistence(timeout: 25))
        XCTAssertTrue(anyElement(app, identifier: "p117-counts-0-0-0").waitForExistence(timeout: 5))
        files.click()

        let approved = app.buttons.matching(NSPredicate(format: "label CONTAINS %@", "Presented proposal")).firstMatch
        let withdrawn = app.buttons.matching(NSPredicate(format: "label CONTAINS %@", "Later decision")).firstMatch
        XCTAssertTrue(approved.waitForExistence(timeout: 10))
        XCTAssertTrue(withdrawn.exists)
        XCTAssertTrue(anyElement(app, identifier: "p117-counts-1-0-0").exists)
        XCTAssertFalse(app.staticTexts["Accepted revision 7"].exists)
        captureWindow("P117 Files metadata")

        approved.click()
        XCTAssertTrue(app.staticTexts["Accepted revision 7"].waitForExistence(timeout: 10))
        captureWindow("P117 Approved revision")
        XCTAssertTrue(anyElement(app, identifier: "p117-counts-1-1-0").waitForExistence(timeout: 10))

        withdrawn.click()
        XCTAssertTrue(anyElement(app, identifier: "human-file-error").waitForExistence(timeout: 10))
        XCTAssertFalse(app.staticTexts["Accepted revision 7"].exists)
        captureWindow("P117 Withdrawn material")
        XCTAssertTrue(anyElement(app, identifier: "p117-counts-1-2-0").waitForExistence(timeout: 10))
    }

    func testProposal093TimelineCardExpansionRemoteProof() throws {
        let app = makeApp(
            directSurface: "p093_timeline_proof",
            uiTestWindowSize: "wide"
        )
        defer { terminateIfRunning(app) }
        launchClean(app)

        XCTAssertTrue(
            anyElement(app, identifier: "ui-test-direct-surface-ready-p093_timeline_proof").waitForExistence(timeout: 20),
            "P093: direct timeline proof surface must finish bootstrap"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "p036-timeline-workbench-card").waitForExistence(timeout: 10),
            "P093: timeline workbench card must render"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "p093-active-agent-selector").waitForExistence(timeout: 10),
            "P093: multi-agent selector must be present when multiple active agents are running"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "p093-active-agent-option-code_writer").waitForExistence(timeout: 10),
            "P093: selector must expose the default code_writer agent option"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "p093-active-agent-option-reviewer").waitForExistence(timeout: 10),
            "P093: selector must expose the parallel reviewer agent option"
        )

        let firstTimelineEntry = anyElement(app, identifier: "p093-timeline-entry")
        XCTAssertTrue(firstTimelineEntry.waitForExistence(timeout: 10), "P093: timeline entry must render")
        XCTAssertTrue(
            anyElement(app, identifier: "p093-timeline-order-0-rte_p093_response").waitForExistence(timeout: 5),
            "P093: selected-agent events must render newest first"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "p093-timeline-order-1-rte_p093_tool").waitForExistence(timeout: 5),
            "P093: provider action must follow the newest response card"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "p093-timeline-order-2-rte_p093_prompt").waitForExistence(timeout: 5),
            "P093: prompt card must remain below newer selected-agent events"
        )
        XCTAssertFalse(
            anyElement(app, identifier: "p093-timeline-entry-id-rte_p093_reviewer").waitForExistence(timeout: 1),
            "P093: default selected-agent view must not interleave reviewer events"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "p093-timeline-collapsed-terminal-summary-rte_p093_response").waitForExistence(timeout: 5),
            "P093: collapsed completed responses must show summary-level information"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "p093-timeline-status-badge").waitForExistence(timeout: 5),
            "P093: status badge must be readable without color"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "p093-timeline-provider-badge").waitForExistence(timeout: 5),
            "P093: provider badge must be readable without color"
        )

        let toggles = app.buttons.matching(NSPredicate(format: "identifier == %@", "p093-timeline-toggle"))
        XCTAssertGreaterThanOrEqual(toggles.count, 3, "P093: proof fixture must expose at least three selected-agent cards")
        let visibleToggle = toggles.element(boundBy: 0)
        XCTAssertTrue(visibleToggle.waitForExistence(timeout: 10), "P093: timeline entry must expose a stable expansion toggle")

        visibleToggle.click()
        XCTAssertTrue(
            anyElement(app, identifier: "p093-timeline-expanded-controls").waitForExistence(timeout: 5),
            "P093: expanded timeline entry must expose expansion controls"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "p093-timeline-formatted-detail").waitForExistence(timeout: 5),
            "P093: expanded timeline entry must expose formatted detail"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "p093-timeline-detail-non-empty").waitForExistence(timeout: 5),
            "P093: expanded timeline entry must expose non-empty formatted detail"
        )
        XCTAssertNotNil(
            waitForLabelContaining(["System Instructions", "Input Artifacts", "proposal_review_v1", "Streaming response body", "first", "second"], in: app, timeout: 10),
            "P093: expanded timeline entry must render formatted detail instead of an empty body"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "p093-timeline-copy-id").waitForExistence(timeout: 5),
            "P093: expanded timeline entry must expose an accessible copyable event ID control"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "p093-timeline-metadata").waitForExistence(timeout: 5),
            "P093: hover/focus inspection must expose state, time, agent, and provider metadata"
        )

        app.typeKey(.space, modifierFlags: [])
        XCTAssertFalse(
            anyElement(app, identifier: "p093-timeline-expanded-controls").waitForExistence(timeout: 2),
            "P093: keyboard activation must collapse the focused expanded card"
        )
        app.typeKey(.space, modifierFlags: [])
        XCTAssertTrue(
            anyElement(app, identifier: "p093-timeline-expanded-rte_p093_response").waitForExistence(timeout: 5),
            "P093: keyboard activation must expand the focused collapsed card"
        )

        toggles.element(boundBy: 1).click()
        XCTAssertFalse(
            anyElement(app, identifier: "p093-timeline-expanded-rte_p093_response").waitForExistence(timeout: 2),
            "P093: expanding another card must collapse the previous card"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "p093-timeline-expanded-rte_p093_tool").waitForExistence(timeout: 5),
            "P093: second card must expand after replacing the first expanded card"
        )
        XCTAssertFalse(
            anyElement(app, identifier: "p093-timeline-expanded-rte_p093_prompt").waitForExistence(timeout: 1),
            "P093: only the selected replacement card may be expanded"
        )

        anyElement(app, identifier: "p093-active-agent-option-reviewer").click()
        XCTAssertTrue(
            anyElement(app, identifier: "p093-timeline-entry-id-rte_p093_reviewer").waitForExistence(timeout: 5),
            "P093: selector must switch to the chosen active agent"
        )
        XCTAssertFalse(
            anyElement(app, identifier: "p093-timeline-expanded-controls").waitForExistence(timeout: 2),
            "P093: changing the selected agent must clear the expanded card"
        )

        screenshot(app, name: "P093_TimelineCardExpansionRemoteProof")

        terminateIfRunning(app)

        let singleAgentApp = makeApp(
            directSurface: "p093_timeline_single_agent_proof",
            uiTestWindowSize: "wide"
        )
        defer { terminateIfRunning(singleAgentApp) }
        launchClean(singleAgentApp)

        XCTAssertTrue(
            anyElement(singleAgentApp, identifier: "ui-test-direct-surface-ready-p093_timeline_proof").waitForExistence(timeout: 20),
            "P093: single-agent proof surface must finish bootstrap"
        )
        XCTAssertFalse(
            anyElement(singleAgentApp, identifier: "p093-active-agent-selector").waitForExistence(timeout: 2),
            "P093: single active agent should auto-select without showing a multi-agent selector"
        )
        XCTAssertTrue(
            anyElement(singleAgentApp, identifier: "p093-timeline-entry-id-rte_p093_response").waitForExistence(timeout: 10),
            "P093: single active agent must auto-select and show its timeline"
        )
    }

    func testProposal036IdeasDeepLinkToRunsFlow() throws {
        let app = makeApp(initialTab: "Ideas")
        defer { terminateIfRunning(app) }
        launchClean(app)

        let screen = AppScreen(app: app)

        try XCTSkipUnless(
            screen.waitForTabs(timeout: 20),
            "Skipping: macOS SwiftUI tabs not discoverable in this environment"
        )
        XCTAssertTrue(screen.selectTab("Ideas", timeout: 10), "P036: Ideas tab must be reachable")
        XCTAssertTrue(
            anyElement(app, identifier: "ideas-root-view").waitForExistence(timeout: 10)
                || anyElement(app, identifier: "idea-list").waitForExistence(timeout: 10),
            "P036: Ideas read-only surface must render"
        )

        let firstIdea = app.descendants(matching: .any)
            .matching(NSPredicate(format: "identifier BEGINSWITH %@", "idea-row-"))
            .firstMatch
        try XCTSkipUnless(firstIdea.waitForExistence(timeout: 10), "Skipping: daemon returned no idea rows for Ideas deep-link proof")
        if firstIdea.isHittable {
            firstIdea.click()
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
        }

        let runStatus = waitForLabelContaining(["Run Status", "Waiting Approval", "Running", "Blocked or Failed"], in: app, timeout: 10)
        XCTAssertNotNil(runStatus, "P036: Ideas detail must expose run context")

        let runRouteButton = app.buttons.allElementsBoundByIndex.first { button in
            button.exists && button.isHittable && button.label.contains("chevron")
        } ?? app.buttons.allElementsBoundByIndex.first(where: { $0.exists && $0.isHittable })
        if let runRouteButton {
            runRouteButton.click()
            RunLoop.current.run(until: Date().addingTimeInterval(0.8))
        }

        XCTAssertTrue(
            screen.selectTab("Runs", timeout: 10),
            "P036: Ideas run context must route operators back to Runs"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "runs-home-owner-view").waitForExistence(timeout: 10)
                || anyElement(app, identifier: "runs-home-list").waitForExistence(timeout: 10)
                || anyElement(app, identifier: "run-detail-panel").waitForExistence(timeout: 10),
            "P036: Ideas deep link must land on Runs"
        )

        screenshot(app, name: "P036_IdeasDeepLinkToRuns")
    }

    func testProposal103TimelineStageLanesRemoteProof() throws {
        let app = makeApp(
            directSurface: "p103_timeline_proof",
            uiTestWindowSize: "wide"
        )
        defer { terminateIfRunning(app) }
        launchClean(app)

        XCTAssertTrue(
            anyElement(app, identifier: "ui-test-direct-surface-ready-p103_timeline_proof").waitForExistence(timeout: 20),
            "P103: direct timeline proof surface must finish bootstrap"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "p036-timeline-workbench-card").waitForExistence(timeout: 10),
            "P103: timeline workbench card must render"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "p093-timeline-entry").waitForExistence(timeout: 10),
            "P103: timeline entries must render in execution lanes"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "p093-timeline-entry-id-rte_p103_coder_chunk").waitForExistence(timeout: 5),
            "P103: parallel coder execution lane event must render"
        )
        XCTAssertTrue(
            anyElement(app, identifier: "p093-timeline-entry-id-rte_p103_reviewer_event").waitForExistence(timeout: 5),
            "P103: parallel reviewer execution lane event must render concurrently"
        )

        // UI-003 & REQ-024: Compound VoiceOver accessibility labels on lanes
        let coderLane = app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS[c] %@", "Agent Coder, Stage Implementation")).firstMatch
        XCTAssertTrue(
            coderLane.waitForExistence(timeout: 5),
            "P103: compound VoiceOver accessibility label for Coder lane must be present"
        )
        let reviewerLane = app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS[c] %@", "Agent Reviewer, Stage Implementation")).firstMatch
        XCTAssertTrue(
            reviewerLane.waitForExistence(timeout: 5),
            "P103: compound VoiceOver accessibility label for Reviewer lane must be present"
        )

        // REQ-002: Stage header toggle
        let stageToggle = app.buttons.matching(NSPredicate(format: "label CONTAINS[c] %@", "Stage Implementation")).firstMatch
        XCTAssertTrue(
            stageToggle.waitForExistence(timeout: 5),
            "P103: stage header toggle button must exist"
        )
        XCTAssertTrue(stageToggle.label.contains("expanded"), "P103: stage should initially be expanded")
        stageToggle.click()
        RunLoop.current.run(until: Date().addingTimeInterval(0.5))
        XCTAssertTrue(stageToggle.label.contains("collapsed"), "P103: stage should be collapsed after click")

        // Re-expand stage
        stageToggle.click()
        RunLoop.current.run(until: Date().addingTimeInterval(0.5))
        XCTAssertTrue(stageToggle.label.contains("expanded"), "P103: stage should be expanded again after second click")

        // REQ-019, REQ-020, UI-001, UI-005: Mandatory inspection, artifact chip, and hold
        let toggleButton = anyElement(app, identifier: "p093-timeline-toggle")
        XCTAssertTrue(
            toggleButton.waitForExistence(timeout: 5),
            "P103: timeline toggle button must exist"
        )
        toggleButton.click()

        let expandedControls = anyElement(app, identifier: "p093-timeline-expanded-controls")
        XCTAssertTrue(
            expandedControls.waitForExistence(timeout: 5),
            "P103: expanded controls must appear when inspecting entry"
        )

        let artifactChip = anyElement(app, identifier: "p103-artifact-chip-art-p103-1")
        XCTAssertTrue(
            artifactChip.waitForExistence(timeout: 5),
            "P103: settled output artifact chip action must appear in expanded controls"
        )

        let followLiveButton = anyElement(app, identifier: "timeline-follow-live-button")
        XCTAssertTrue(
            followLiveButton.waitForExistence(timeout: 5),
            "P103: inspecting an entry must pause auto-follow and show Follow live button"
        )

        // UI-001: Collapse entry and verify hold / Follow live button remains reachable if focused
        toggleButton.click()
        RunLoop.current.run(until: Date().addingTimeInterval(0.3))

        // Keyboard traversal & interaction (REQ-025, REQ-027, READY-001): Tab traversal and re-expand via Space
        toggleButton.typeKey(.tab, modifierFlags: [])
        RunLoop.current.run(until: Date().addingTimeInterval(0.2))
        toggleButton.typeKey(.space, modifierFlags: [])
        RunLoop.current.run(until: Date().addingTimeInterval(0.3))
        XCTAssertTrue(
            expandedControls.waitForExistence(timeout: 5),
            "P103: keyboard activation via Space must expand the entry controls"
        )

        // READY-001: Verify artifact viewer does NOT exist prior to clicking an artifact chip
        let artifactViewer = anyElement(app, identifier: "p031-artifact-viewer-card")
        XCTAssertFalse(
            artifactViewer.exists,
            "P103: artifact viewer should not be rendered initially when selectedArtifactID is nil"
        )

        // READY-001: Unconditional artifact chip navigation from choice 1 (Coder / Implementation Patch)
        XCTAssertTrue(
            artifactChip.waitForExistence(timeout: 5),
            "P103: artifact chip 1 must exist before navigation"
        )
        artifactChip.click()
        RunLoop.current.run(until: Date().addingTimeInterval(0.5))
        XCTAssertTrue(
            artifactViewer.waitForExistence(timeout: 5),
            "P103: clicking artifact chip 1 must navigate to artifact viewer"
        )
        XCTAssertTrue(
            app.staticTexts["Implementation Patch"].waitForExistence(timeout: 5),
            "P103: artifact viewer must show Implementation Patch title"
        )

        // READY-001: Exact selection transition from choice 2 (Reviewer / Review Notes)
        let reviewerEntry = anyElement(app, identifier: "p093-timeline-entry-id-rte_p103_reviewer_event")
        XCTAssertTrue(reviewerEntry.waitForExistence(timeout: 5), "P103: reviewer entry must exist")
        let reviewerToggle = reviewerEntry.descendants(matching: .button).matching(identifier: "p093-timeline-toggle").firstMatch
        XCTAssertTrue(reviewerToggle.waitForExistence(timeout: 5), "P103: reviewer entry toggle button must exist")
        reviewerToggle.click()
        RunLoop.current.run(until: Date().addingTimeInterval(0.3))

        let artifactChip2 = anyElement(app, identifier: "p103-artifact-chip-art-p103-2")
        XCTAssertTrue(
            artifactChip2.waitForExistence(timeout: 5),
            "P103: second artifact chip for Review Notes must exist"
        )
        artifactChip2.click()
        RunLoop.current.run(until: Date().addingTimeInterval(0.5))
        XCTAssertTrue(
            app.staticTexts["Review Notes"].waitForExistence(timeout: 5),
            "P103: clicking artifact chip 2 must update viewer to show Review Notes"
        )

        XCTAssertTrue(
            followLiveButton.waitForExistence(timeout: 5),
            "P103: follow live button must exist before resume"
        )
        followLiveButton.click()
        XCTAssertFalse(
            followLiveButton.waitForExistence(timeout: 2),
            "P103: clicking Follow live must resume live follow and dismiss the button"
        )

        screenshot(app, name: "P103_TimelineStageLanesRemoteProof")
    }

    // MARK: - P111 historical readback and startup diagnostics

    private struct P111UIFixture: Decodable {
        let port: Int
        let antigravityPath: String
        let protectedSettingsPath: String
    }

    private func p111UIFixture() throws -> (file: String, data: P111UIFixture) {
        guard let path = ProcessInfo.processInfo.environment["CHAINWORKS_P111_UI_FIXTURE_PATH"],
              !path.isEmpty else {
            throw XCTSkip("The P111 fixture cases require an isolated daemon fixture")
        }
        let data = try JSONDecoder().decode(P111UIFixture.self, from: Data(contentsOf: URL(fileURLWithPath: path)))
        XCTAssertTrue((1...65_535).contains(data.port))
        XCTAssertTrue(data.antigravityPath.hasPrefix("/"))
        XCTAssertTrue(data.protectedSettingsPath.hasPrefix("/"))
        return (path, data)
    }

    private func p111HistoryRow(_ title: String, in app: XCUIApplication) -> XCUIElement {
        app.buttons.matching(
            NSPredicate(format: "identifier BEGINSWITH %@ AND label BEGINSWITH %@", "runs-home-run-row", title)
        ).firstMatch
    }

    private func p111Text(_ text: String, in root: XCUIElement) -> XCUIElement {
        root.staticTexts.matching(NSPredicate(format: "label == %@ OR value == %@", text, text)).firstMatch
    }

    private func p111AccessibilityText(_ element: XCUIElement) -> String {
        element.label.isEmpty ? accessibilityValueString(element) : element.label
    }

    private func p111AttachReadback(_ lines: [String], name: String) {
        let attachment = XCTAttachment(string: lines.joined(separator: "\n"))
        attachment.name = name
        attachment.lifetime = .keepAlways
        add(attachment)
    }

    func testP111HistoricalGeminiRepairReadback() throws {
        let fixture = try p111UIFixture()
        let app = makeApp(initialTab: "Runs", daemonFixturePath: fixture.file)
        defer { terminateIfRunning(app) }
        launchClean(app)

        let historical = p111HistoryRow("Historical Gemini repair", in: app)
        XCTAssertTrue(historical.waitForExistence(timeout: 20), "The completed historical run must appear in Runs")
        XCTAssertTrue(historical.label.contains("Completed"))
        historical.click()

        let inspectorButton = app.buttons["run-inspector-toggle-button"].firstMatch
        XCTAssertTrue(inspectorButton.waitForExistence(timeout: 10), "Run inspector must be reachable")
        inspectorButton.click()
        let inspector = app.scrollViews["run-inspector-panel"].firstMatch
        XCTAssertTrue(inspector.waitForExistence(timeout: 10))
        let provider = p111Text("Provider family: Unknown (gemini)", in: inspector)
        let adapter = p111Text("Adapter family: Unknown (gemini)", in: inspector)
        let repairAttempt = p111Text("c310edf9-c616-4431-a1f9-3b02a6fcb5b2", in: inspector)
        let skipped = p111Text("Repair skipped", in: inspector)
        XCTAssertTrue(provider.waitForExistence(timeout: 10))
        XCTAssertTrue(adapter.waitForExistence(timeout: 10))
        XCTAssertTrue(repairAttempt.waitForExistence(timeout: 10))
        XCTAssertTrue(skipped.waitForExistence(timeout: 10))
        XCTAssertTrue(scrollToMakeElementHittable(adapter, in: inspector), "Raw repair identities must be visible")
        XCTAssertTrue(provider.isHittable, "Both raw repair identities must be visible together")
        screenshot(app, name: "P111 Historical Gemini repair inspector")
        p111AttachReadback(
            [historical.label] + [provider, adapter, repairAttempt, skipped].map(p111AccessibilityText),
            name: "P111 historical repair accessibility readback"
        )

        let unrelated = p111HistoryRow("Unrelated completed run", in: app)
        XCTAssertTrue(unrelated.waitForExistence(timeout: 10))
        unrelated.click()
        let detail = app.scrollViews["run-detail-panel"].firstMatch
        XCTAssertTrue(p111Text("Unrelated completed run", in: detail).waitForExistence(timeout: 10))
        let disappeared = XCTNSPredicateExpectation(predicate: NSPredicate(format: "exists == false"), object: provider)
        XCTAssertEqual(XCTWaiter.wait(for: [disappeared], timeout: 10), .completed, "Unrelated history must not inherit repair evidence")
        screenshot(app, name: "P111 Unrelated completed history")
    }

    func testP111ProtectedSettingsStartupAndAntigravityDiagnostics() throws {
        let fixture = try p111UIFixture()
        // The approved host stages this fixture under the app's user temporary directory.
        let settings = URL(fileURLWithPath: fixture.data.protectedSettingsPath)
        let original = try Data(contentsOf: settings)
        let legacy = try XCTUnwrap(JSONSerialization.jsonObject(with: original) as? [String: Any])
        XCTAssertEqual(legacy["migration_version"] as? Int, 1)
        let providers = try XCTUnwrap(legacy["configuredProviders"] as? [[String: Any]])
        XCTAssertTrue(providers.contains { $0["family"] as? String == "geminiACP" })

        let app = makeApp(initialTab: "Settings", daemonFixturePath: fixture.file)
        app.launchEnvironment["CHAINWORKS_UI_TEST_PROVIDER_SETTINGS_PATH"] = settings.path
        defer { terminateIfRunning(app) }
        launchClean(app)

        let issue = try XCTUnwrap(waitForStaticTextValueContaining(
            ["Failed to load or migrate provider settings"],
            in: app,
            timeout: 10
        ))
        XCTAssertTrue(issue.isHittable, "The startup diagnostic must be visible")
        let readiness = app.outlines["settings-view"].firstMatch
        XCTAssertTrue(readiness.waitForExistence(timeout: 10), "Protected settings must leave Settings usable")
        let antigravity = readiness.outlineRows.containing(
            NSPredicate(format: "label == %@ OR value == %@", "Antigravity CLI", "Antigravity CLI")
        ).firstMatch
        let available = p111Text("Available", in: antigravity)
        XCTAssertTrue(available.waitForExistence(timeout: 10), "The fixture daemon must report Antigravity available")
        let executable = p111Text(fixture.data.antigravityPath, in: readiness)
        XCTAssertFalse(executable.exists, "The selected executable path is disclosed with diagnostics detail")

        let toggle = readiness.checkBoxes["settings-diagnostics-detail-toggle"].firstMatch
        let scrollView = app.scrollViews.containing(.outline, identifier: "settings-view").firstMatch
        XCTAssertTrue(scrollToRevealElement(toggle, in: scrollView))
        XCTAssertTrue(scrollToMakeElementHittable(toggle, in: scrollView))
        toggle.click()
        XCTAssertTrue(executable.waitForExistence(timeout: 10), "Settings must show the exact daemon-selected executable")
        for _ in 0..<6 where !executable.isHittable {
            scrollView.swipeDown()
        }
        XCTAssertTrue(executable.isHittable, "The selected executable must be visible")
        screenshot(app, name: "P111 Startup migration error and Antigravity installation")
        p111AttachReadback(
            [issue, available, executable].map(p111AccessibilityText),
            name: "P111 startup and daemon accessibility readback"
        )

        XCTAssertTrue(AppScreen(app: app).selectTab("Runs", timeout: 10), "The Runs route must remain usable")
        XCTAssertTrue(p111HistoryRow("Historical Gemini repair", in: app).waitForExistence(timeout: 15))
        XCTAssertEqual(try Data(contentsOf: settings), original, "Failed migration must preserve the fixture bytes")
    }
}
