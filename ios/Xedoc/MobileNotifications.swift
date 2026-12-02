import Combine
import UIKit
import UserNotifications

struct MobileSessionRoute: Equatable {
    let host: URL
    let username: String
    let workspaceId: String
    let projectName: String
    let threadId: String

    init?(info: [AnyHashable: Any]) {
        guard let origin = info["xedocHost"] as? String,
              let host = DiscoveredHost.validatedURL(origin),
              let username = info["username"] as? String, !username.isEmpty, username.count <= 64,
              let workspaceId = info["workspaceId"] as? String, !workspaceId.isEmpty, workspaceId.count <= 1024,
              let projectName = info["projectName"] as? String, !projectName.isEmpty, projectName.count <= 1024,
              let threadId = info["threadId"] as? String, !threadId.isEmpty, threadId.count <= 128
        else { return nil }
        self.host = host
        self.username = username
        self.workspaceId = workspaceId
        self.projectName = projectName
        self.threadId = threadId
    }

    var info: [String: String] {
        [
            "host": host.absoluteString,
            "username": username,
            "workspaceId": workspaceId,
            "projectName": projectName,
            "threadId": threadId,
        ]
    }
}

@MainActor
final class MobileNotifications: NSObject, ObservableObject, UNUserNotificationCenterDelegate {
    static let shared = MobileNotifications()
    @Published private(set) var pendingRoute: MobileSessionRoute?
    private let center = UNUserNotificationCenter.current()

    private override init() {
        super.init()
        center.delegate = self
    }

    func requestPermission() async {
        if await center.notificationSettings().authorizationStatus == .notDetermined {
            do {
                _ = try await center.requestAuthorization(options: [.alert, .sound])
            } catch {
                PushSubscription.shared.notice = "Notification permission failed. Check iOS Settings."
            }
        }
        await PushSubscription.shared.permissionChanged()
    }

    func receive(_ body: Any, host: URL) {
        guard !PushSubscription.shared.usesRemotePush, PushSubscription.shared.isSelected(host),
              let event = body as? [String: Any],
              let kind = event["kind"] as? String,
              ["turnFinished", "inputNeeded"].contains(kind),
              let thread = event["threadId"] as? String, !thread.isEmpty, thread.count <= 128,
              let project = event["projectName"] as? String, !project.isEmpty, project.count <= 1024,
              let username = event["username"] as? String, !username.isEmpty, username.count <= 64,
              let workspaceId = event["workspaceId"] as? String, !workspaceId.isEmpty, workspaceId.count <= 1024
        else { return }
        let content = UNMutableNotificationContent()
        content.title = kind == "inputNeeded" ? "Xedoc needs your input" : "Xedoc turn finished"
        content.body = String(project.prefix(120))
        content.subtitle = DiscoveredHost.displayName(for: host.host ?? "Xedoc")
        content.sound = .default
        content.userInfo = PushSubscription.shared.notificationInfo.merging([
            "username": username,
            "workspaceId": workspaceId,
            "projectName": project,
            "threadId": thread,
        ]) { _, routeValue in routeValue }
        let identifier = "\(host.absoluteString):\(thread):\(kind)"
        Task {
            guard [.authorized, .provisional, .ephemeral].contains(
                await center.notificationSettings().authorizationStatus
            ), !PushSubscription.shared.usesRemotePush, PushSubscription.shared.isSelected(host) else { return }
            do {
                try await center.add(UNNotificationRequest(identifier: identifier, content: content, trigger: nil))
            } catch {
                NSLog("Xedoc notification delivery failed: %@", error.localizedDescription)
            }
        }
    }

    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter,
                                willPresent notification: UNNotification,
                                withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void) {
        Task { @MainActor in
            let info = notification.request.content.userInfo
            let local = !(notification.request.trigger is UNPushNotificationTrigger)
            let allowed = PushSubscription.shared.matches(info)
                && (!local || !PushSubscription.shared.usesRemotePush)
            completionHandler(allowed ? [.banner, .sound, .list] : [])
        }
    }

    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter,
                                           didReceive response: UNNotificationResponse,
                                           withCompletionHandler completionHandler: @escaping () -> Void) {
        let info = response.notification.request.content.userInfo
        Task { @MainActor in
            defer { completionHandler() }
            guard response.actionIdentifier == UNNotificationDefaultActionIdentifier,
                  PushSubscription.shared.matches(info),
                  let route = MobileSessionRoute(info: info)
            else { return }
            pendingRoute = route
        }
    }

    func clearPendingRoute(_ route: MobileSessionRoute) {
        if pendingRoute == route { pendingRoute = nil }
    }
}

@MainActor
final class AppDelegate: NSObject, UIApplicationDelegate {
    func application(_ application: UIApplication,
                     didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil) -> Bool {
        _ = MobileNotifications.shared
        application.registerForRemoteNotifications()
        Task { await PushSubscription.shared.permissionChanged() }
        return true
    }

    func application(_ application: UIApplication, didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data) {
        PushSubscription.shared.receivedToken(deviceToken)
    }

    func application(_ application: UIApplication, didFailToRegisterForRemoteNotificationsWithError error: Error) {
        NSLog("Xedoc APNs device registration failed")
        PushSubscription.shared.registrationFailed()
    }
}
