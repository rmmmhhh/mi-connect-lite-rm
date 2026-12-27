import AppKit
import Foundation
import UserNotifications

public enum NotificationRevealTarget: Equatable, Sendable {
    case selectFiles([URL])
    case openFolder(URL)
}

public struct MacSystemSound: Identifiable, Hashable, Sendable {
    public let name: String
    public let filePath: String
    public var id: String { filePath }
}

public enum NotificationHelper {
    /// macOS System Settings display names for `/System/Library/Sounds/*.aiff`.
    private static let macSoundDisplayNames: [String: String] = [
        "Tink": "Boop",
        "Blow": "Breeze",
        "Pop": "Bubble",
        "Glass": "Crystal",
        "Funk": "Funky",
        "Hero": "Heroine",
        "Frog": "Jump",
        "Basso": "Mezzo",
        "Bottle": "Pebble",
        "Purr": "Pluck",
        "Morse": "Pong",
        "Ping": "Sonar",
        "Sosumi": "Sonumi",
        "Submarine": "Submerge",
    ]

    /// Lists all macOS built-in alert sounds from `/System/Library/Sounds`
    /// (and `/Library/Sounds`) using their original macOS names (`Boop`,
    /// `Breeze`, `Bubble`, etc.), sorted alphabetically.
    public static func availableSystemSounds() -> [MacSystemSound] {
        let fm = FileManager.default
        let dirs = ["/System/Library/Sounds", "/Library/Sounds"]
        var found: [MacSystemSound] = []
        var seenNames: Set<String> = []
        for dir in dirs {
            guard let files = try? fm.contentsOfDirectory(atPath: dir) else { continue }
            for file in files {
                let url = URL(fileURLWithPath: dir).appendingPathComponent(file)
                let ext = url.pathExtension.lowercased()
                guard ["aiff", "aif", "caf", "wav", "m4a", "mp3"].contains(ext) else { continue }
                let stem = url.deletingPathExtension().lastPathComponent
                let displayName = macSoundDisplayNames[stem] ?? stem
                if seenNames.insert(displayName).inserted {
                    found.append(MacSystemSound(name: displayName, filePath: url.path))
                }
            }
        }
        return found.sorted { $0.name.localizedCaseInsensitiveCompare($1.name) == .orderedAscending }
    }

    public static func resolvedSystemSoundPath(for sound: NotificationSound) -> String? {
        switch sound {
        case let .customFile(path):
            let trimmed = path.trimmingCharacters(in: .whitespacesAndNewlines)
            return trimmed.isEmpty ? nil : trimmed
        case let .system(preset):
            return "/System/Library/Sounds/\(preset.macosSoundName).aiff"
        }
    }

    private static let fileReceiveThreadId = "mcl.file-receive"
    static let fileReceivePathsKey = "fileReceivePaths"
    static let fileReceiveFallbackDirKey = "fileReceiveFallbackDir"
    static let fileReceiveSilentKey = "fileReceiveSilent"
    static let copyClipboardTextKey = "copyClipboardText"
    static let openTabKey = "openTab"

    private static var isAppBundle: Bool {
        Bundle.main.bundleURL.pathExtension == "app"
    }

    public static func requestPermissionIfBundled() {
        guard isAppBundle else { return }
        UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound]) { @Sendable _, _ in }
    }

    @MainActor
    public static func playSound(for prefs: NotificationPreferences) {
        guard prefs.soundEnabled else { return }
        if let path = resolvedSystemSoundPath(for: prefs.sound),
           let sound = NSSound(contentsOfFile: path, byReference: true)
        {
            sound.play()
            return
        }
        if let fallback = NSSound(named: NSSound.Name(SystemSoundPreset.default.macosSoundName)) {
            fallback.stop()
            fallback.play()
        } else {
            NSSound.beep()
        }
    }

    private static func systemNotificationSound(
        prefs: NotificationPreferences,
        silent: Bool
    ) -> UNNotificationSound? {
        guard !silent, prefs.soundEnabled else { return nil }
        // Play the chosen macOS system sound (e.g. Bubble/Boop) or custom audio
        // file directly so both system and custom styles sound identical.
        Task { @MainActor in
            playSound(for: prefs)
        }
        return nil
    }

    public static func post(
        title: String,
        subtitle: String? = nil,
        body: String,
        prefs: NotificationPreferences = NotificationPreferences(),
        silent: Bool = false,
        userInfo: [AnyHashable: Any] = [:],
        threadIdentifier: String? = nil,
        identifier: String = UUID().uuidString
    ) {
        guard isAppBundle else { return }
        let content = UNMutableNotificationContent()
        content.title = title
        if let subtitle, !subtitle.isEmpty {
            content.subtitle = subtitle
        }
        content.body = body
        content.sound = systemNotificationSound(prefs: prefs, silent: silent)
        if !userInfo.isEmpty {
            content.userInfo = userInfo
        }
        if let threadIdentifier {
            content.threadIdentifier = threadIdentifier
        }
        let request = UNNotificationRequest(
            identifier: identifier,
            content: content,
            trigger: nil
        )
        UNUserNotificationCenter.current().add(request)
    }

    public static func postFileReceived(
        _ notification: RustCore.FileReceiveNotification,
        prefs: NotificationPreferences = NotificationPreferences()
    ) {
        guard isAppBundle else { return }
        let silent = notification.isUpdate
        post(
            title: notification.title,
            body: notification.body,
            prefs: prefs,
            silent: silent,
            userInfo: [
                fileReceivePathsKey: notification.paths,
                fileReceiveFallbackDirKey: notification.fallbackDir,
                fileReceiveSilentKey: silent,
            ],
            threadIdentifier: fileReceiveThreadId,
            identifier: notification.notificationId
        )
    }

    public static func resolveRevealTarget(
        paths: [String],
        fallbackDir: String,
        defaultInboxDir: String,
        fileExists: (String) -> Bool = { FileManager.default.fileExists(atPath: $0) }
    ) -> NotificationRevealTarget? {
        let existing = paths
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty && fileExists($0) }
            .map { URL(fileURLWithPath: $0) }
        if !existing.isEmpty {
            return .selectFiles(existing)
        }
        let trimmedFallback = fallbackDir.trimmingCharacters(in: .whitespacesAndNewlines)
        if !trimmedFallback.isEmpty, fileExists(trimmedFallback) {
            return .openFolder(URL(fileURLWithPath: trimmedFallback))
        }
        let trimmedInbox = defaultInboxDir.trimmingCharacters(in: .whitespacesAndNewlines)
        if !trimmedInbox.isEmpty {
            return .openFolder(URL(fileURLWithPath: trimmedInbox))
        }
        return nil
    }
}

@MainActor
final class PhoneNotificationDelegate: NSObject, UNUserNotificationCenterDelegate {
    private var open: ((PhoneApplication) -> Void)?
    private var revealFiles: (([String], String) -> Void)?
    private var copyClipboardText: ((String) -> Void)?
    private var openTab: ((String) -> Void)?

    func install(
        open: @escaping (PhoneApplication) -> Void,
        revealFiles: @escaping ([String], String) -> Void,
        copyClipboardText: @escaping (String) -> Void = { _ in },
        openTab: @escaping (String) -> Void = { _ in }
    ) {
        self.open = open
        self.revealFiles = revealFiles
        self.copyClipboardText = copyClipboardText
        self.openTab = openTab
        guard Bundle.main.bundleURL.pathExtension == "app" else { return }
        UNUserNotificationCenter.current().delegate = self
    }

    func checkAlerts(_ update: @escaping @MainActor @Sendable (String?) -> Void) {
        guard Bundle.main.bundleURL.pathExtension == "app" else { return }
        UNUserNotificationCenter.current().getNotificationSettings { settings in
            let denied = settings.authorizationStatus == .denied
            let disabled = settings.alertSetting == .disabled || settings.alertStyle == .none
            NSLog("Phone notifications: denied=%d alertsDisabled=%d", denied, disabled)
            let warning = denied ? "请在 Mac 系统设置中允许此应用发送通知" :
                (disabled ? "请在 Mac 通知设置中开启横幅或提醒" : nil)
            Task { @MainActor in update(warning) }
        }
    }

    func post(
        target: PhoneApplication,
        title: String,
        subtitle: String? = nil,
        body: String,
        prefs: NotificationPreferences = NotificationPreferences()
    ) {
        guard Bundle.main.bundleURL.pathExtension == "app",
              let route = try? JSONEncoder().encode(target) else { return }
        NotificationHelper.post(
            title: title.isEmpty ? (target.name.isEmpty ? "手机通知" : target.name) : title,
            subtitle: subtitle,
            body: body,
            prefs: prefs,
            userInfo: ["phoneApplication": route],
            threadIdentifier: target.peerDid + "." + target.package
        )
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter, willPresent notification: UNNotification,
        withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
    ) {
        let userInfo = notification.request.content.userInfo
        let silent = userInfo[NotificationHelper.fileReceiveSilentKey] as? Bool ?? false
        let hasSound = notification.request.content.sound != nil && !silent
        completionHandler(hasSound ? [.banner, .list, .sound] : [.banner, .list])
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        defer { completionHandler() }
        guard response.actionIdentifier == UNNotificationDefaultActionIdentifier else { return }
        let userInfo = response.notification.request.content.userInfo
        if let data = userInfo["phoneApplication"] as? Data,
           let target = try? JSONDecoder().decode(PhoneApplication.self, from: data),
           !target.package.isEmpty {
            Task { @MainActor [weak self] in self?.open?(target) }
            return
        }
        if let paths = userInfo[NotificationHelper.fileReceivePathsKey] as? [String] {
            let fallbackDir = userInfo[NotificationHelper.fileReceiveFallbackDirKey] as? String ?? ""
            Task { @MainActor [weak self] in self?.revealFiles?(paths, fallbackDir) }
            return
        }
        if let text = userInfo[NotificationHelper.copyClipboardTextKey] as? String {
            Task { @MainActor [weak self] in self?.copyClipboardText?(text) }
            return
        }
        if let tab = userInfo[NotificationHelper.openTabKey] as? String {
            Task { @MainActor [weak self] in self?.openTab?(tab) }
        }
    }
}
