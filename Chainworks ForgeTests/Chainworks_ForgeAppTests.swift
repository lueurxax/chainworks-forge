import Foundation
import Testing
@testable import Chainworks_Forge

@Suite("Chainworks Forge App Bootstrap")
struct Chainworks_ForgeAppTests {
    @Test("Window restoration is disabled unless explicitly enabled")
    func windowRestorationDefaultsToDisabled() {
        #expect(Chainworks_ForgeApp.shouldDisableWindowRestoration(for: [:]))
        #expect(!Chainworks_ForgeApp.shouldDisableWindowRestoration(for: ["CHAINWORKS_ENABLE_WINDOW_RESTORATION": "1"]))
    }

    @Test("Window restoration defaults disable AppKit persistent UI snapshots")
    func windowRestorationDefaultsDisablePersistentUISnapshots() {
        try! withTemporaryUserDefaults(prefix: "ChainworksForgeAppTests") { defaults in
            Chainworks_ForgeApp.applyWindowRestorationDefaults(userDefaults: defaults)
            #expect(!defaults.bool(forKey: "NSQuitAlwaysKeepsWindows") && defaults.bool(forKey: "ApplePersistenceIgnoreState"))
        }
    }

    @Test("Saved application state cleanup removes only the app snapshot directory")
    func savedApplicationStateCleanupRemovesOnlyAppSnapshotDirectory() throws {
        try withTemporaryDirectory(prefix: "ChainworksForgeAppTests") { root in
            let appState = Chainworks_ForgeApp.savedApplicationStateURL(bundleIdentifier: "xax.Chainworks-Forge", homeDirectory: root)
            let otherState = Chainworks_ForgeApp.savedApplicationStateURL(bundleIdentifier: "xax.Other-App", homeDirectory: root)
            try writeFile("stale", at: appState.appendingPathComponent("windows.plist"))
            try FileManager.default.createDirectory(at: otherState, withIntermediateDirectories: true)
            Chainworks_ForgeApp.clearSavedWindowState(bundleIdentifier: "xax.Chainworks-Forge", homeDirectory: root)
            #expect(!FileManager.default.fileExists(atPath: appState.path) && FileManager.default.fileExists(atPath: otherState.path))
        }
    }

    @Test("UI automation host detection stays environment scoped")
    func uiAutomationHostDetectionIsEnvironmentScoped() {
        #expect(Chainworks_ForgeApp.isUIAutomationHost(for: ["CHAINWORKS_UI_TEST_MODE": "1"]))
        #expect(!Chainworks_ForgeApp.isUIAutomationHost(for: ["CHAINWORKS_ENABLE_WINDOW_RESTORATION": "1"]))
    }

    @Test("Unit test host detection treats an empty XCTest configuration path as active")
    func testHostDetectionUsesEnvironmentKeyPresence() {
        #expect(Chainworks_ForgeApp.isTestHost(for: ["XCTestConfigurationFilePath": ""]))
        #expect(!Chainworks_ForgeApp.isTestHost(for: ["CHAINWORKS_UI_TEST_MODE": "1"]))
    }

    @Test("Packaged daemon LaunchAgent lookup uses bundle root, not Resources")
    func packagedDaemonAgentLookupUsesBundleRoot() throws {
        try withTemporaryDirectory(prefix: "ChainworksForgeAppTests") { root in
            let bundle = root.appendingPathComponent("Chainworks Forge.app", isDirectory: true)
            let plist = bundle.appendingPathComponent("Contents/Library/LaunchAgents/com.chainworks.forge.daemon.plist", isDirectory: false)
            try writeFile("<plist/>", at: plist)
            #expect(Chainworks_ForgeApp.packagedDaemonAgentPlistURL(in: bundle) == plist)
        }
    }

    @Test("Bundled daemon build SHA is read from app resources")
    func bundledDaemonBuildSHAReadsResourceFile() throws {
        try withTemporaryDirectory(prefix: "ChainworksForgeAppTests") { root in
            let bundle = root.appendingPathComponent("Chainworks Forge.app", isDirectory: true)
            let resources = bundle.appendingPathComponent("Contents/Resources", isDirectory: true)
            try FileManager.default.createDirectory(at: resources, withIntermediateDirectories: true)
            #expect(Chainworks_ForgeApp.bundledDaemonBuildSHA(in: bundle) == nil)
            try writeFile("  123abcd\n", at: resources.appendingPathComponent("bundled-daemon-build-sha.txt"))
            #expect(Chainworks_ForgeApp.bundledDaemonBuildSHA(in: bundle) == "123abcd")
        }
    }

    @Test("Packaged app bootstrap prefers bundled write-path guide over source checkout")
    @MainActor
    func packagedBootstrapPrefersBundledWritePathGuide() throws {
        try withTemporaryDirectory(prefix: "ChainworksForgeAppTests") { root in
            let bundled = root.appendingPathComponent("Bundle/p031-operator-write-path-guide.json", isDirectory: false)
            try writeFile("bundled", at: bundled)
            try writeFile("source", at: root.appendingPathComponent("Repo/docs/reference/p031-operator-write-path-guide.json", isDirectory: false))
            let res = P031OperatorWritePathGuideBootstrap.load(currentDirectoryPath: root.path, bundledURL: bundled, sourceFilePath: root.appendingPathComponent("Repo/Chainworks Forge/Views/RunsHomeView.swift", isDirectory: false).path)
            #expect(res.url == bundled && res.data == Data("bundled".utf8))
        }
    }

    @Test("Packaged app bootstrap does not read source guide without explicit fallback")
    @MainActor
    func packagedBootstrapDoesNotFallbackToSourceGuideByDefault() throws {
        try withTemporaryDirectory(prefix: "ChainworksForgeAppTests") { root in
            try writeFile("source", at: root.appendingPathComponent("Repo/docs/reference/p031-operator-write-path-guide.json", isDirectory: false))
            let res = P031OperatorWritePathGuideBootstrap.load(currentDirectoryPath: root.path, bundledURL: nil, sourceFilePath: root.appendingPathComponent("Repo/Chainworks Forge/Views/RunsHomeView.swift", isDirectory: false).path, environment: [:])
            #expect(res.url == nil && res.data == nil)
        }
    }

    @Test("LaunchAgent kickstart targets the submitted GUI service without forcing restart")
    func launchAgentKickstartArgumentsDoNotForceRestart() {
        #if os(macOS)
        #expect(Chainworks_ForgeApp.launchctlKickstartArguments(label: "com.chainworks.forge.daemon", uid: 501) == ["kickstart", "gui/501/com.chainworks.forge.daemon"])
        #expect(Chainworks_ForgeApp.launchctlKickstartArguments(label: "com.chainworks.forge.daemon", uid: 501, force: true) == ["kickstart", "-k", "gui/501/com.chainworks.forge.daemon"])
        #endif
    }

    @Test("Daemon launch cleanup targets stale local-restart label only")
    func daemonLaunchCleanupTargetsStaleLocalRestartLabel() {
        #if os(macOS)
        #expect(Chainworks_ForgeApp.staleDaemonLaunchAgentLabels() == ["com.chainworks.forge.daemon.local-restart"])
        #expect(Chainworks_ForgeApp.launchctlBootoutArguments(label: "com.chainworks.forge.daemon.local-restart", uid: 501) == ["bootout", "gui/501/com.chainworks.forge.daemon.local-restart"])
        #endif
    }
}
