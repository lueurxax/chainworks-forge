import Foundation
import UserNotifications
import AppKit

struct P081OperatorAlertNativeDeliveryMetricEvent: Equatable, Sendable {
    static let metricName = "operator_alert_native_delivery_total"
    let severity, surface, result: String
}

@MainActor
@Observable
final class NotificationService {
    static let shared = NotificationService()
    private static let processEnvironment = ProcessInfo.processInfo.environment

    private(set) var pendingAttentionCount = 0
    private(set) var isMenuBarEnabled = false
    private(set) var p058EscalationSnapshots: [EscalationSnapshot] = []
    private(set) var p058EscalationAttentionCount = 0
    private(set) var p081NativeDeliveryMetricEvents: [P081OperatorAlertNativeDeliveryMetricEvent] = []

    private var preferences: NotificationPreferences
    private var authorizationStatus: UNAuthorizationStatus?
    private var runAttentionCount = 0
    private var operatorAlertAttentionCount = 0
    private var escalationAttentionCount = 0
    private var p058AttentionToken: Int?
    private var userMenuBarEnabled = false
    private var operatorAlertForcesMenuBar = false
    private var escalationForcesMenuBar = false
    private var deliveredOperatorAlertKeys: Set<String> = []
    private var activationObserver: NSObjectProtocol?
    private let requestUserAttention: (NSApplication.RequestUserAttentionType) -> Int?
    private let cancelUserAttention: (Int) -> Void

    init(
        preferences: NotificationPreferences = .defaultPreferences,
        requestUserAttention: ((NSApplication.RequestUserAttentionType) -> Int?)? = nil,
        cancelUserAttention: ((Int) -> Void)? = nil
    ) {
        self.preferences = preferences
        self.requestUserAttention = requestUserAttention ?? { NSApp?.requestUserAttention($0) }
        self.cancelUserAttention = cancelUserAttention ?? { NSApp?.cancelUserAttentionRequest($0) }
        activationObserver = NotificationCenter.default.addObserver(
            forName: NSApplication.didBecomeActiveNotification, object: nil, queue: .main
        ) { [weak self] _ in
            guard let service = self else { return }
            Task { @MainActor [service] in service.cancelP058EscalationAttention() }
        }
    }

    func requestAuthorization() async {
        guard !Self.notificationsSuppressedForCurrentProcess else { return }
        do {
            let granted = try await UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .badge, .sound])
            authorizationStatus = granted ? .authorized : .denied
            if !granted { ForgeLogger.notification.info("User denied notification authorization") }
        } catch {
            ForgeLogger.notification.error("Authorization request failed: \(error.localizedDescription)")
        }
    }

    func updateDockBadge(waitingApprovalCount: Int, blockedCount: Int) {
        runAttentionCount = waitingApprovalCount + blockedCount
        refreshDockBadgeLabel()
    }

    func clearDockBadge() {
        runAttentionCount = 0; operatorAlertAttentionCount = 0; escalationAttentionCount = 0
        p058EscalationSnapshots = []; p058EscalationAttentionCount = 0; escalationForcesMenuBar = false
        deliveredOperatorAlertKeys.removeAll()
        cancelP058EscalationAttention()
        refreshMenuBarState()
        refreshDockBadgeLabel()
    }

    func applyP058EscalationSnapshots(_ snapshots: [EscalationSnapshot]) {
        p058EscalationSnapshots = snapshots
        p058EscalationAttentionCount = snapshots.filter {
            $0.pausedChainCount > 0 || $0.isPolicyDrift || $0.isKillSwitchEngaged || $0.hasActiveEscalation
        }.count
        escalationAttentionCount = p058EscalationAttentionCount
        escalationForcesMenuBar = escalationAttentionCount > 0
        refreshMenuBarState()
        refreshDockBadgeLabel()
        refreshP058EscalationAttention()
    }

    func applyP081OperatorAlerts(_ alerts: [P081OperatorAlert], now: Date = Date()) {
        let activeAlerts = alerts.filter(\.active)
        operatorAlertForcesMenuBar = activeAlerts.contains {
            guard let d = $0.nativeDelivery else { return false }
            return d.dockBadgeContribution > 0 || d.requestUserAttention.lowercased() == "critical"
        }
        refreshMenuBarState()
        operatorAlertAttentionCount = activeAlerts.reduce(0) { $0 + max(0, $1.nativeDelivery?.dockBadgeContribution ?? 0) }
        refreshDockBadgeLabel()

        deliveredOperatorAlertKeys.formIntersection(Set(activeAlerts.compactMap(\.nativeDelivery?.deliveryKey)))

        for alert in activeAlerts {
            guard let nativeDelivery = alert.nativeDelivery else { continue }
            if let silencedUntilMs = alert.silencedUntilMs, silencedUntilMs > Int(now.timeIntervalSince1970 * 1_000) {
                recordP081NativeDeliveryMetric(alert: alert, result: "silenced")
                continue
            }
            guard deliveredOperatorAlertKeys.insert(nativeDelivery.deliveryKey).inserted else {
                recordP081NativeDeliveryMetric(alert: alert, result: "deduped")
                continue
            }
            requestP081OperatorAttention(nativeDelivery.requestUserAttention)
            scheduleP081OperatorAlertNotification(alert, nativeDelivery: nativeDelivery)
            recordP081NativeDeliveryMetric(alert: alert, result: "delivered")
        }
    }

    func setMenuBarEnabled(_ enabled: Bool) {
        userMenuBarEnabled = enabled
        refreshMenuBarState()
    }

    func updatePreferences(_ newPreferences: NotificationPreferences) {
        preferences = newPreferences
        _ = newPreferences.save()
    }

    private func scheduleNotification(id: String, content: UNNotificationContent) {
        guard !Self.notificationsSuppressedForCurrentProcess, NSApp != nil else { return }
        if let authorizationStatus, !Self.isDeliveryAllowed(for: authorizationStatus) { return }
        let request = UNNotificationRequest(identifier: id, content: content, trigger: nil)
        Task { @MainActor [weak self] in
            let center = UNUserNotificationCenter.current()
            let settings = await center.notificationSettings()
            self?.authorizationStatus = settings.authorizationStatus
            guard Self.isDeliveryAllowed(for: settings.authorizationStatus) else { return }
            do { try await center.add(request) } catch { ForgeLogger.notification.error("Failed to schedule: \(error.localizedDescription)") }
        }
    }

    private func refreshDockBadgeLabel() {
        pendingAttentionCount = max(0, runAttentionCount + operatorAlertAttentionCount + escalationAttentionCount)
        NSApp?.dockTile.badgeLabel = pendingAttentionCount > 0 ? "\(pendingAttentionCount)" : nil
    }

    private func refreshMenuBarState() {
        isMenuBarEnabled = userMenuBarEnabled || operatorAlertForcesMenuBar || escalationForcesMenuBar
    }

    private func refreshP058EscalationAttention() {
        guard escalationAttentionCount > 0 else { cancelP058EscalationAttention(); return }
        guard p058AttentionToken == nil, NSApp?.isActive != true else { return }
        p058AttentionToken = requestUserAttention(.informationalRequest)
    }

    private func cancelP058EscalationAttention() {
        guard let token = p058AttentionToken else { return }
        cancelUserAttention(token)
        p058AttentionToken = nil
    }

    private func requestP081OperatorAttention(_ mode: String) {
        guard let app = NSApp else { return }
        switch mode.lowercased() {
        case "critical": app.requestUserAttention(.criticalRequest)
        case "informational", "info": app.requestUserAttention(.informationalRequest)
        default: break
        }
    }

    private func scheduleP081OperatorAlertNotification(_ alert: P081OperatorAlert, nativeDelivery: P081OperatorAlertNativeDelivery) {
        guard !Self.notificationsSuppressedForCurrentProcess else { return }
        let content = UNMutableNotificationContent()
        content.title = alert.title
        content.body = alert.message
        content.sound = .default
        content.categoryIdentifier = nativeDelivery.notificationCategory
        scheduleNotification(id: "p081_operator_alert_\(nativeDelivery.deliveryKey)", content: content)
    }

    private func recordP081NativeDeliveryMetric(alert: P081OperatorAlert, result: String) {
        p081NativeDeliveryMetricEvents.append(.init(severity: alert.severity, surface: "macos_notification_service", result: result))
    }

    private static var notificationsSuppressedForCurrentProcess: Bool {
        processEnvironment["CHAINWORKS_IN_MEMORY_STORE"] == "1"
            || processEnvironment.keys.contains(where: { $0.hasPrefix("CHAINWORKS_UI_TEST") })
    }

    private static func isDeliveryAllowed(for status: UNAuthorizationStatus) -> Bool {
        switch status {
        case .authorized, .provisional, .ephemeral: true
        default: false
        }
    }
}
