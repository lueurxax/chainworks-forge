import SwiftUI
#if os(macOS)
import AppKit
import Darwin
import ServiceManagement
#endif

#if os(macOS)
private struct LaunchctlKickstartError: LocalizedError {
    let status: Int32
    var errorDescription: String? { "launchctl kickstart exited \(status)" }
}
#endif

@main
struct Chainworks_ForgeApp: App {
    static let processEnvironment = ProcessInfo.processInfo.environment
    static let isTestHost = isTestHost(for: processEnvironment)
    static let isUIAutomationHost = isUIAutomationHost(for: processEnvironment)

    @NSApplicationDelegateAdaptor(AutomationFallbackAppDelegate.self) private var automationFallbackAppDelegate
    @State private var notificationService = NotificationService.shared
    private let providerSettingsStartupIssue: String?

    init() {
        if Self.shouldDisableWindowRestoration {
            Self.applyWindowRestorationDefaults()
            Self.clearSavedWindowState()
        }
        if Self.isUIAutomationHost {
            ProcessInfo.processInfo.disableAutomaticTermination("Chainworks Forge UI automation session")
        }
        providerSettingsStartupIssue = Self.preparePackagedStartup(
            environment: Self.processEnvironment,
            registerDaemon: Self.registerPackagedDaemonAgentIfAvailable
        )
    }

    static func preparePackagedStartup(
        environment: [String: String],
        providerSettingsFileURL: URL? = nil,
        registerDaemon: () -> Void
    ) -> String? {
        guard !isTestHost(for: environment) else { return nil }
        #if DEBUG
        // This UI proof owns its loopback server and a disposable database.
        // Never start or register a second daemon against the operator store.
        if environment["CHAINWORKS_UI_TEST_DIRECT_SURFACE"] == "p117_files_proof",
           let session = environment["CHAINWORKS_UI_TEST_SESSION_ID"],
           UUID(uuidString: session) != nil {
            return nil
        }
        #endif
        let skipProviderSettings = isUIAutomationHost(for: environment) || environment["CHAINWORKS_IN_MEMORY_STORE"] == "1"
        #if DEBUG
        let fixture = uiTestProviderSettingsFileURL(for: environment)
        #else
        let fixture: URL? = nil
        #endif
        let issue = skipProviderSettings && fixture == nil ? nil
            : ProviderSettingsStore(fileURL: fixture ?? providerSettingsFileURL).diagnosticsMessage
        registerDaemon()
        return issue
    }

    #if DEBUG
    private static func uiTestProviderSettingsFileURL(for environment: [String: String]) -> URL? {
        guard environment["CHAINWORKS_UI_TEST_SESSION_ID"]?.isEmpty == false,
              let path = environment["CHAINWORKS_UI_TEST_PROVIDER_SETTINGS_PATH"],
              path.hasPrefix("/") else { return nil }
        let url = URL(fileURLWithPath: path).resolvingSymlinksInPath().standardizedFileURL
        let temporaryRoot = FileManager.default.temporaryDirectory.resolvingSymlinksInPath().path
        return url.path.hasPrefix(temporaryRoot + "/") ? url : nil
    }
    #endif

    private func navTabButton(_ tab: String, shortcut: KeyEquivalent) -> some View {
        Button(tab) {
            NotificationCenter.default.post(name: .chainworksSelectTab, object: tab, userInfo: ["tab": tab])
        }
        .keyboardShortcut(shortcut, modifiers: .command)
    }

    var body: some Scene {
        WindowGroup {
            if Self.isTestHost {
                UnitTestHostRootView()
            } else {
                ContentView(notificationService: notificationService)
                    .safeAreaInset(edge: .top, spacing: 0) {
                        if let providerSettingsStartupIssue {
                            Label(providerSettingsStartupIssue, systemImage: "exclamationmark.triangle")
                                .font(.callout)
                                .foregroundStyle(ForgeStatusColor.warning)
                                .fixedSize(horizontal: false, vertical: true)
                                .textSelection(.enabled)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(.horizontal)
                                .padding(.vertical, 8)
                                .background(.bar)
                                .accessibilityIdentifier("provider-settings-startup-issue")
                        }
                    }
            }
        }
        .commands {
            CommandGroup(replacing: .newItem) {}
            CommandMenu("Navigation") {
                navTabButton("Runs", shortcut: "1")
                navTabButton("Ideas", shortcut: "2")
                navTabButton("Definitions", shortcut: "3")
                navTabButton("Settings", shortcut: "4")
            }
            P083RunCommands()
            TempArtifactInventoryCommands()
        }
        MenuBarExtra {
            EscalationMenuBarList(snapshots: notificationService.p058EscalationSnapshots) { runID in
                NotificationCenter.default.post(name: .chainworksOpenRunInRunsHome, object: runID, userInfo: ["runID": runID])
            } onShowAllPausedRuns: {
                NotificationCenter.default.post(name: .chainworksFocusEscalationAttentionRuns, object: nil)
            }
        } label: {
            HStack(spacing: 4) {
                Label(
                    "Escalation attention",
                    systemImage: notificationService.p058EscalationAttentionCount > 0 ? "clock.badge.exclamationmark" : "circle"
                )
                if notificationService.p058EscalationAttentionCount > 0 {
                    Text("\(notificationService.p058EscalationAttentionCount)")
                        .font(.caption.monospacedDigit().weight(.semibold))
                }
            }
        }
        .menuBarExtraStyle(.menu)
    }

    static var shouldDisableWindowRestoration: Bool { shouldDisableWindowRestoration(for: processEnvironment) }
    static func shouldDisableWindowRestoration(for environment: [String: String]) -> Bool { environment["CHAINWORKS_ENABLE_WINDOW_RESTORATION"] != "1" }
    static func isTestHost(for environment: [String: String]) -> Bool { environment.keys.contains("XCTestConfigurationFilePath") }
    static func isUIAutomationHost(for environment: [String: String]) -> Bool { environment.keys.contains { $0.hasPrefix("CHAINWORKS_UI_TEST") } }

    private static func clearSavedWindowState() {
        #if os(macOS)
        NSApplication.shared.disableRelaunchOnLogin()
        clearSavedWindowState(bundleIdentifier: Bundle.main.bundleIdentifier ?? "xax.Chainworks-Forge")
        #endif
    }

    static func applyWindowRestorationDefaults(userDefaults: UserDefaults = .standard) {
        userDefaults.set(false, forKey: "NSQuitAlwaysKeepsWindows")
        userDefaults.set(true, forKey: "ApplePersistenceIgnoreState")
    }

    private static let daemonAgentPlistName = "com.chainworks.forge.daemon.plist"
    private static let daemonAgentLabel = "com.chainworks.forge.daemon"

    static func savedApplicationStateURL(
        bundleIdentifier: String,
        homeDirectory: URL = FileManager.default.homeDirectoryForCurrentUser
    ) -> URL {
        homeDirectory.appendingPath(["Library", "Saved Application State", "\(bundleIdentifier).savedState"], isDirectory: true)
    }

    static func clearSavedWindowState(
        bundleIdentifier: String,
        fileManager: FileManager = .default,
        homeDirectory: URL = FileManager.default.homeDirectoryForCurrentUser
    ) {
        let url = savedApplicationStateURL(bundleIdentifier: bundleIdentifier, homeDirectory: homeDirectory)
        guard fileManager.fileExists(atPath: url.path) else { return }
        try? fileManager.removeItem(at: url)
    }

    #if os(macOS)
    @MainActor
    static func applyWindowRestorationPolicy(to window: NSWindow) {
        window.isRestorable = false; window.restorationClass = nil
    }

    @MainActor
    static func applyWindowRestorationPolicyToOpenWindows() {
        NSApp.windows.forEach(applyWindowRestorationPolicy(to:))
    }
    #endif

    static func packagedDaemonAgentPlistURL(in bundleURL: URL, fileManager: FileManager = .default) -> URL? {
        let url = bundleURL.appendingPath(["Contents", "Library", "LaunchAgents"], file: daemonAgentPlistName)
        return fileManager.fileExists(atPath: url.path) ? url : nil
    }

    nonisolated static func bundledDaemonBuildSHA(in bundleURL: URL, fileManager: FileManager = .default) -> String? {
        let url = bundleURL.appendingPath(["Contents", "Resources"], file: "bundled-daemon-build-sha.txt")
        guard fileManager.fileExists(atPath: url.path),
              let raw = try? String(contentsOf: url, encoding: .utf8) else { return nil }
        let value = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        return value.isEmpty ? nil : value
    }

    private static func registerPackagedDaemonAgentIfAvailable() {
        #if os(macOS)
        #if DEBUG
        guard DaemonClientEndpoint.uiTestFixturePath == nil else { return }
        #endif
        cleanupStaleDaemonLaunchAgents()
        guard packagedDaemonAgentPlistURL(in: Bundle.main.bundleURL) != nil else {
            ForgeLogger.app.error("Packaged daemon LaunchAgent plist is missing from Contents/Library/LaunchAgents")
            return
        }
        #if DEBUG
        if launchdServiceIsRegistered(label: daemonAgentLabel) {
            kickstartPackagedDaemonAgentIfStopped(label: daemonAgentLabel)
            return
        }
        Task.detached {
            do { try await DebugPackagedDaemonProcess.shared.ensureStarted(bundleURL: Bundle.main.bundleURL) }
            catch { ForgeLogger.app.error("Failed to start debug packaged daemon process: \(error.localizedDescription)") }
            try? await SMAppService.agent(plistName: daemonAgentPlistName).unregister()
        }
        #else
        do { try SMAppService.agent(plistName: daemonAgentPlistName).register() }
        catch { ForgeLogger.app.error("Failed to register packaged daemon LaunchAgent: \(error.localizedDescription)") }
        kickstartPackagedDaemonAgentIfStopped(label: daemonAgentLabel)
        #endif
        #endif
    }

    #if os(macOS)
    nonisolated static func launchctlKickstartArguments(label: String, uid: uid_t = getuid(), force: Bool = false) -> [String] {
        force ? ["kickstart", "-k", "gui/\(uid)/\(label)"] : ["kickstart", "gui/\(uid)/\(label)"]
    }

    nonisolated static func launchctlBootoutArguments(label: String, uid: uid_t = getuid()) -> [String] {
        ["bootout", "gui/\(uid)/\(label)"]
    }

    nonisolated static func staleDaemonLaunchAgentLabels() -> [String] { ["com.chainworks.forge.daemon.local-restart"] }

    static func restartPackagedDaemonAgent() async throws {
        cleanupStaleDaemonLaunchAgents()
        #if DEBUG
        if launchdServiceIsRegistered(label: daemonAgentLabel) {
            try await runLaunchctlKickstart(label: daemonAgentLabel, force: true)
            return
        }
        try await DebugPackagedDaemonProcess.shared.restart(bundleURL: Bundle.main.bundleURL)
        Task.detached { try? await SMAppService.agent(plistName: daemonAgentPlistName).unregister() }
        #else
        let service = SMAppService.agent(plistName: daemonAgentPlistName)
        try? await service.unregister()
        try service.register()
        try await runLaunchctlKickstart(label: daemonAgentLabel, force: true)
        #endif
    }

    private static func kickstartPackagedDaemonAgentIfStopped(label: String) {
        DispatchQueue.global(qos: .utility).async {
            do { try runLaunchctlSync(launchctlKickstartArguments(label: label, force: false)) }
            catch { ForgeLogger.app.error("Failed to kickstart packaged daemon LaunchAgent: \(error.localizedDescription)") }
        }
    }

    private static func runLaunchctlKickstart(label: String, force: Bool) async throws {
        try await withCheckedThrowingContinuation { continuation in
            DispatchQueue.global(qos: .utility).async {
                do { try runLaunchctlSync(launchctlKickstartArguments(label: label, force: force)); continuation.resume() }
                catch { continuation.resume(throwing: error) }
            }
        }
    }

    private nonisolated static func runLaunchctlSync(_ arguments: [String], silenceOutput: Bool = false) throws {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/launchctl")
        process.arguments = arguments
        if silenceOutput { process.standardOutput = Pipe(); process.standardError = Pipe() }
        try process.run()
        process.waitUntilExit()
        if process.terminationStatus != 0 { throw LaunchctlKickstartError(status: process.terminationStatus) }
    }

    private static func cleanupStaleDaemonLaunchAgents() {
        for label in staleDaemonLaunchAgentLabels() {
            do { try runLaunchctlSync(launchctlBootoutArguments(label: label)) }
            catch { ForgeLogger.app.debug("Stale daemon LaunchAgent bootout skipped for \(label): \(error.localizedDescription)") }
            let url = FileManager.default.homeDirectoryForCurrentUser.appendingPath(["Library", "LaunchAgents"], file: "\(label).plist")
            if FileManager.default.fileExists(atPath: url.path) {
                do { try FileManager.default.removeItem(at: url) }
                catch { ForgeLogger.app.debug("Stale daemon LaunchAgent plist removal skipped for \(label): \(error.localizedDescription)") }
            }
        }
    }

    private nonisolated static func launchdServiceIsRegistered(label: String) -> Bool {
        (try? runLaunchctlSync(["print", "gui/\(getuid())/\(label)"], silenceOutput: true)) != nil
    }
    #endif
}

private extension URL {
    nonisolated func appendingPath(_ directories: [String], isDirectory: Bool = true) -> URL {
        directories.reduce(self) { $0.appendingPathComponent($1, isDirectory: isDirectory) }
    }

    nonisolated func appendingPath(_ directories: [String], file: String) -> URL {
        appendingPath(directories, isDirectory: true).appendingPathComponent(file, isDirectory: false)
    }
}

private struct UnitTestHostRootView: View {
    var body: some View {
        Color.clear.frame(width: 1, height: 1).accessibilityIdentifier("unit-test-host-root")
    }
}

private extension Dictionary where Key == String, Value == String {
    nonisolated func mergingBundledDaemonBuildSHA(from bundleURL: URL) -> [String: String] {
        var result = self
        if result["GIT_SHA"]?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty != false,
           let buildSHA = Chainworks_ForgeApp.bundledDaemonBuildSHA(in: bundleURL) {
            result["GIT_SHA"] = buildSHA
        }
        return result
    }
}

#if os(macOS) && DEBUG
private actor DebugPackagedDaemonProcess {
    static let shared = DebugPackagedDaemonProcess()
    private var process: Process?

    func ensureStarted(bundleURL: URL) throws {
        if process?.isRunning == true || existingPackagedDaemonIsRunning() { return }
        process = nil
        process = try startProcess(bundleURL: bundleURL)
    }

    func restart(bundleURL: URL) async throws {
        if let process, process.isRunning {
            process.terminate()
            await waitAndForceKill(pid: process.processIdentifier) { process.isRunning }
        } else if let pid = existingPackagedDaemonPID(), DaemonEndpointFile.defaultIsLiveDaemonPID(pid) {
            kill(pid, SIGTERM)
            await waitAndForceKill(pid: pid) { DaemonEndpointFile.defaultIsLiveDaemonPID(pid) }
        }
        process = nil
        process = try startProcess(bundleURL: bundleURL)
    }

    private func waitAndForceKill(pid: Int32, isRunning: () -> Bool) async {
        let deadline = Date().addingTimeInterval(2)
        while isRunning() && Date() < deadline {
            try? await Task.sleep(nanoseconds: 50_000_000)
        }
        if isRunning() { kill(pid, SIGKILL) }
    }

    private func startProcess(bundleURL: URL) throws -> Process {
        let executableURL = bundleURL.appendingPath(["Contents", "MacOS"], file: "chainworks-forge-daemon")
        guard FileManager.default.isExecutableFile(atPath: executableURL.path) else {
            throw DebugPackagedDaemonError.missingExecutable(executableURL.path)
        }

        var environment = ProcessInfo.processInfo.environment
        for (key, value) in Self.bundledDaemonEnvironment(bundleURL: bundleURL) { environment[key] = value }
        environment["MODE"] = "packaged-app"
        environment["PATH"] = Self.providerPath(existing: environment["PATH"])

        let process = Process()
        process.executableURL = executableURL
        process.environment = environment
        process.currentDirectoryURL = bundleURL.deletingLastPathComponent()
        process.terminationHandler = { process in
            Task { @MainActor in
                DaemonProcessSupervisor.shared.record(status: process.terminationStatus, reason: process.terminationReason)
            }
        }
        try process.run()
        ForgeLogger.app.info("Started debug packaged daemon process pid=\(process.processIdentifier)")
        return process
    }

    private nonisolated static func bundledDaemonEnvironment(bundleURL: URL) -> [String: String] {
        let plistName = "com.chainworks.forge.daemon.plist"
        let plistCandidates = [
            bundleURL.appendingPath(["Contents", "Resources"], file: plistName),
            bundleURL.appendingPath(["Contents", "Library", "LaunchAgents"], file: plistName),
        ]
        for plistURL in plistCandidates {
            guard let data = try? Data(contentsOf: plistURL),
                  let plist = try? PropertyListSerialization.propertyList(from: data, options: [], format: nil) as? [String: Any],
                  let env = plist["EnvironmentVariables"] as? [String: Any] else { continue }
            return env.compactMapValues { $0 as? String }.mergingBundledDaemonBuildSHA(from: bundleURL)
        }
        return [:].mergingBundledDaemonBuildSHA(from: bundleURL)
    }

    private func existingPackagedDaemonIsRunning() -> Bool {
        existingPackagedDaemonPID().map(DaemonEndpointFile.defaultIsLiveDaemonPID) ?? false
    }

    private func existingPackagedDaemonPID() -> Int32? {
        let pidURL = DaemonPortFile.appSupportDirectory().appendingPathComponent("daemon.pid", isDirectory: false)
        guard let raw = try? String(contentsOf: pidURL, encoding: .utf8) else { return nil }
        return Int32(raw.trimmingCharacters(in: .whitespacesAndNewlines))
    }

    private static func providerPath(existing: String?) -> String {
        let defaults = [
            "\(NSHomeDirectory())/.local/bin", "\(NSHomeDirectory())/.cargo/bin",
            "/opt/homebrew/bin", "/opt/homebrew/sbin", "/usr/local/bin", "/usr/local/sbin",
            "/usr/bin", "/bin", "/usr/sbin", "/sbin",
        ]
        let existingParts = (existing ?? "").split(separator: ":").map(String.init)
        var seen = Set<String>()
        return (existingParts + defaults).filter { !$0.isEmpty && seen.insert($0).inserted }.joined(separator: ":")
    }
}

private enum DebugPackagedDaemonError: LocalizedError {
    case missingExecutable(String)
    var errorDescription: String? {
        if case .missingExecutable(let path) = self { return "Debug packaged daemon executable is missing or not executable at \(path)" }
        return nil
    }
}
#endif

#if os(macOS)
struct P083RunCommandState: Equatable {
    let hasSelectedRun: Bool
    let hasPendingApproval: Bool
    let hasIdentityHold: Bool

    var canUseSelectedRunCommand: Bool { hasSelectedRun }
    var canResolveApproval: Bool { hasPendingApproval }
    var canRetryIdentityCheck: Bool { hasIdentityHold }
    var canCopyDiagnostic: Bool { hasIdentityHold }
    var canExportText: Bool { hasSelectedRun }
}

struct P083RunCommandActions {
    var cancelRun: () -> Void = {}
    var retryRun: () -> Void = {}
    var retryStage: () -> Void = {}
    var resolveApproval: () -> Void = {}
    var shutdownProviderSession: () -> Void = {}
    var retryIdentityCheck: () -> Void = {}
    var copyDiagnostic: () -> Void = {}
    var exportText: () -> Void = {}
}

private struct P083RunCommandStateKey: FocusedValueKey { typealias Value = P083RunCommandState }
private struct P083RunCommandActionsKey: FocusedValueKey { typealias Value = P083RunCommandActions }

extension FocusedValues {
    var p083RunCommandState: P083RunCommandState? {
        get { self[P083RunCommandStateKey.self] }
        set { self[P083RunCommandStateKey.self] = newValue }
    }
    var p083RunCommandActions: P083RunCommandActions? {
        get { self[P083RunCommandActionsKey.self] }
        set { self[P083RunCommandActionsKey.self] = newValue }
    }
}

struct P083RunCommands: Commands {
    @FocusedValue(\.p083RunCommandState) private var state
    @FocusedValue(\.p083RunCommandActions) private var actions

    var body: some Commands {
        CommandMenu("Run") {
            Menu("Lifecycle") {
                Button("Cancel Run") { actions?.cancelRun() }.p083Command(".", enabled: state?.canUseSelectedRunCommand, help: "Cancel the selected run through the backend lifecycle authority")
                Button("Retry Run") { actions?.retryRun() }.p083Command("r", enabled: state?.canUseSelectedRunCommand, help: "Retry the selected run through the backend lifecycle authority")
                Button("Retry Stage") { actions?.retryStage() }.p083Command("r", modifiers: [.command, .shift], enabled: state?.canUseSelectedRunCommand, help: "Retry the focused stage through the backend lifecycle authority")
                Button("Resolve Approval") { actions?.resolveApproval() }.p083Command(.return, enabled: state?.canResolveApproval, help: "Open the approval lane for the focused run")
                Button("Shutdown Provider Session") { actions?.shutdownProviderSession() }.p083Command("k", modifiers: [.command, .shift], enabled: state?.canUseSelectedRunCommand, help: "Request provider session shutdown through the backend lifecycle authority")
            }
            Menu("Recovery") {
                Button("Retry Identity Check") { actions?.retryIdentityCheck() }.p083Command("i", enabled: state?.canRetryIdentityCheck, help: "Refresh process identity evidence for held provider sessions")
                Button("Copy Diagnostic") { actions?.copyDiagnostic() }.p083Command("c", modifiers: [.command, .shift], enabled: state?.canCopyDiagnostic, help: "Copy the focused provider-session diagnostic")
                Button("Export Text") { actions?.exportText() }.p083Command("e", modifiers: [.command, .shift], enabled: state?.canExportText, help: "Copy a text export command for the selected run")
            }
        }
    }
}

private extension View {
    func p083Command(_ key: KeyEquivalent, modifiers: EventModifiers = .command, enabled: Bool?, help: String) -> some View {
        keyboardShortcut(key, modifiers: modifiers).disabled(!(enabled ?? false)).help(help)
    }
}
#endif
