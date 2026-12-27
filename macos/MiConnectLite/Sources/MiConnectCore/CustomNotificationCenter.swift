import AppKit
import Foundation
import SwiftUI

/// User-selected notification presentation mode (matches `mc_core::file_notification::NotificationStyle`).
public enum NotificationStyle: String, CaseIterable, Codable, Sendable, Identifiable {
    case custom
    case system
    case off

    public var id: String { rawValue }

    public var label: String {
        switch self {
        case .custom: return "自绘通知"
        case .system: return "系统通知"
        case .off: return "关闭"
        }
    }

    public var summary: String {
        switch self {
        case .custom: return "AirDrop 风格悬浮卡片，支持实时传输速度与进度条，点击可定位文件或打开手机应用"
        case .system: return "使用 macOS 系统通知中心（不支持传输实时速度与进度条）"
        case .off: return "不弹出传输、更新或手机通知提醒"
        }
    }
}

/// Shared notification category matching `mc_core::notification_center::NotificationCategory`.
public enum NotificationCategory: String, CaseIterable, Codable, Sendable, Identifiable {
    case fileReceive = "file_receive"
    case fileSend = "file_send"
    case fileApproval = "file_approval"
    case connection = "connection"
    case clipboard = "clipboard"
    case phoneMessage = "phone_message"
    case system = "system"

    public var id: String { rawValue }

    public var label: String {
        switch self {
        case .fileReceive: return "文件接收"
        case .fileSend: return "文件发送"
        case .fileApproval: return "传输审批"
        case .connection: return "连接状态"
        case .clipboard: return "剪贴板"
        case .phoneMessage: return "手机通知"
        case .system: return "系统提醒"
        }
    }

    public var symbol: String {
        switch self {
        case .fileReceive: return "arrow.down.circle.fill"
        case .fileSend: return "arrow.up.circle.fill"
        case .fileApproval: return "tray.and.arrow.down.fill"
        case .connection: return "iphone.radiowaves.left.and.right"
        case .clipboard: return "doc.on.clipboard.fill"
        case .phoneMessage: return "bell.badge.fill"
        case .system: return "exclamationmark.triangle.fill"
        }
    }
}

/// Filter buckets displayed at the top of the Notifications tab.
public enum NotificationFilter: String, CaseIterable, Codable, Sendable, Identifiable {
    case all
    case files
    case connection
    case clipboard
    case phone

    public var id: String { rawValue }

    public var label: String {
        switch self {
        case .all: return "全部"
        case .files: return "文件"
        case .connection: return "连接"
        case .clipboard: return "剪贴板"
        case .phone: return "手机"
        }
    }

    public func matches(_ category: NotificationCategory) -> Bool {
        switch self {
        case .all: return true
        case .files: return category == .fileReceive || category == .fileSend || category == .fileApproval
        case .connection: return category == .connection
        case .clipboard: return category == .clipboard
        case .phone: return category == .phoneMessage
        }
    }
}

/// Built-in system sound presets matching `mc_core::notification_center::SystemSoundPreset`.
public enum SystemSoundPreset: String, CaseIterable, Codable, Sendable, Identifiable {
    case `default` = "default"
    case mail = "mail"
    case reminder = "reminder"
    case im = "im"
    case chime = "chime"

    public var id: String { rawValue }

    public var macosSoundName: String {
        switch self {
        case .default: return "Pop"
        case .mail: return "Ping"
        case .reminder: return "Glass"
        case .im: return "Purr"
        case .chime: return "Submarine"
        }
    }
}

/// Notification sound source matching `mc_core::notification_center::NotificationSound`.
public enum NotificationSound: Equatable, Sendable, Codable {
    case system(SystemSoundPreset)
    case customFile(String)

    private enum CodingKeys: String, CodingKey {
        case kind
        case value
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let kind = try container.decode(String.self, forKey: .kind)
        switch kind {
        case "custom_file":
            let path = try container.decode(String.self, forKey: .value)
            self = .customFile(path)
        default:
            let preset = try container.decodeIfPresent(SystemSoundPreset.self, forKey: .value) ?? .default
            self = .system(preset)
        }
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case let .system(preset):
            try container.encode("system", forKey: .kind)
            try container.encode(preset, forKey: .value)
        case let .customFile(path):
            try container.encode("custom_file", forKey: .kind)
            try container.encode(path, forKey: .value)
        }
    }
}

/// Shared user-customizable notification preferences matching `mc_core::notification_center::NotificationPreferences`.
public struct NotificationPreferences: Codable, Equatable, Sendable {
    public static let defaultDurationSecs: UInt16 = 6
    public static let minDurationSecs: UInt16 = 2
    public static let maxDurationSecs: UInt16 = 30

    public var style: NotificationStyle = .custom
    public var soundEnabled: Bool = true
    public var sound: NotificationSound = .system(.default)
    public var durationSecs: UInt16 = NotificationPreferences.defaultDurationSecs
    public var notifyFileReceive: Bool = true
    public var notifyFileSend: Bool = true
    public var requireTransferApproval: Bool = false
    public var notifyConnection: Bool = true
    public var notifyClipboard: Bool = true
    public var notifyPhoneMessages: Bool = true
    public var soundFile: Bool = true
    public var soundConnection: Bool = true
    public var soundClipboard: Bool = true
    public var soundPhone: Bool = true

    public init() {}

    private enum CodingKeys: String, CodingKey {
        case style
        case soundEnabled = "sound_enabled"
        case sound
        case durationSecs = "duration_secs"
        case notifyFileReceive = "notify_file_receive"
        case notifyFileSend = "notify_file_send"
        case requireTransferApproval = "require_transfer_approval"
        case notifyConnection = "notify_connection"
        case notifyClipboard = "notify_clipboard"
        case notifyPhoneMessages = "notify_phone_messages"
        case soundFile = "sound_file"
        case soundConnection = "sound_connection"
        case soundClipboard = "sound_clipboard"
        case soundPhone = "sound_phone"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        style = try c.decodeIfPresent(NotificationStyle.self, forKey: .style) ?? .custom
        soundEnabled = try c.decodeIfPresent(Bool.self, forKey: .soundEnabled) ?? true
        sound = try c.decodeIfPresent(NotificationSound.self, forKey: .sound) ?? .system(.default)
        durationSecs = try c.decodeIfPresent(UInt16.self, forKey: .durationSecs) ?? Self.defaultDurationSecs
        notifyFileReceive = try c.decodeIfPresent(Bool.self, forKey: .notifyFileReceive) ?? true
        notifyFileSend = try c.decodeIfPresent(Bool.self, forKey: .notifyFileSend) ?? true
        requireTransferApproval = try c.decodeIfPresent(Bool.self, forKey: .requireTransferApproval) ?? false
        notifyConnection = try c.decodeIfPresent(Bool.self, forKey: .notifyConnection) ?? true
        notifyClipboard = try c.decodeIfPresent(Bool.self, forKey: .notifyClipboard) ?? true
        notifyPhoneMessages = try c.decodeIfPresent(Bool.self, forKey: .notifyPhoneMessages) ?? true
        soundFile = try c.decodeIfPresent(Bool.self, forKey: .soundFile) ?? true
        soundConnection = try c.decodeIfPresent(Bool.self, forKey: .soundConnection) ?? true
        soundClipboard = try c.decodeIfPresent(Bool.self, forKey: .soundClipboard) ?? true
        soundPhone = try c.decodeIfPresent(Bool.self, forKey: .soundPhone) ?? true
    }

    public var customSoundPath: String? {
        if case let .customFile(path) = sound {
            let trimmed = path.trimmingCharacters(in: .whitespacesAndNewlines)
            return trimmed.isEmpty ? nil : trimmed
        }
        return nil
    }
}

/// Click action matching `mc_core::notification_center::NotificationAction`.
public enum NotificationAction: Equatable, Sendable, Codable {
    case revealFiles(paths: [String], fallbackDir: String)
    case openPhoneApp(peerDid: String, peerAddr: String, packageName: String, appName: String)
    case copyClipboardText(text: String)
    case openTab(tab: String)
    case approveTransfer(offerId: UInt64)

    private enum CodingKeys: String, CodingKey {
        case kind
        case paths
        case fallbackDir = "fallback_dir"
        case peerDid = "peer_did"
        case peerAddr = "peer_addr"
        case packageName = "package_name"
        case appName = "app_name"
        case text
        case tab
        case offerId = "offer_id"
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let kind = try container.decode(String.self, forKey: .kind)
        switch kind {
        case "reveal_files":
            self = .revealFiles(
                paths: try container.decode([String].self, forKey: .paths),
                fallbackDir: try container.decode(String.self, forKey: .fallbackDir)
            )
        case "open_phone_app":
            self = .openPhoneApp(
                peerDid: try container.decode(String.self, forKey: .peerDid),
                peerAddr: try container.decode(String.self, forKey: .peerAddr),
                packageName: try container.decode(String.self, forKey: .packageName),
                appName: try container.decode(String.self, forKey: .appName)
            )
        case "copy_clipboard_text":
            self = .copyClipboardText(text: try container.decode(String.self, forKey: .text))
        case "approve_transfer":
            self = .approveTransfer(offerId: try container.decode(UInt64.self, forKey: .offerId))
        default:
            self = .openTab(tab: try container.decodeIfPresent(String.self, forKey: .tab) ?? "share")
        }
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case let .revealFiles(paths, fallbackDir):
            try container.encode("reveal_files", forKey: .kind)
            try container.encode(paths, forKey: .paths)
            try container.encode(fallbackDir, forKey: .fallbackDir)
        case let .openPhoneApp(peerDid, peerAddr, packageName, appName):
            try container.encode("open_phone_app", forKey: .kind)
            try container.encode(peerDid, forKey: .peerDid)
            try container.encode(peerAddr, forKey: .peerAddr)
            try container.encode(packageName, forKey: .packageName)
            try container.encode(appName, forKey: .appName)
        case let .copyClipboardText(text):
            try container.encode("copy_clipboard_text", forKey: .kind)
            try container.encode(text, forKey: .text)
        case let .openTab(tab):
            try container.encode("open_tab", forKey: .kind)
            try container.encode(tab, forKey: .tab)
        case let .approveTransfer(offerId):
            try container.encode("approve_transfer", forKey: .kind)
            try container.encode(offerId, forKey: .offerId)
        }
    }
}

public enum ApprovalState: String, Codable, Equatable, Sendable {
    case pending
    case accepted
    case rejected
}

public struct NotificationRecord: Identifiable, Codable, Equatable, Sendable {
    public let id: String
    public let category: NotificationCategory
    public let title: String
    public let subtitle: String?
    public let body: String
    public let timeLabel: String
    public let success: Bool
    public var unread: Bool
    public let action: NotificationAction?
    public let approval: ApprovalState?

    public init(
        id: String,
        category: NotificationCategory,
        title: String,
        subtitle: String?,
        body: String,
        timeLabel: String,
        success: Bool,
        unread: Bool,
        action: NotificationAction?,
        approval: ApprovalState?
    ) {
        self.id = id
        self.category = category
        self.title = title
        self.subtitle = subtitle
        self.body = body
        self.timeLabel = timeLabel
        self.success = success
        self.unread = unread
        self.action = action
        self.approval = approval
    }

    private enum CodingKeys: String, CodingKey {
        case id, category, title, subtitle, body, success, unread, action, approval
        case timeLabel = "time_label"
    }
}

public struct NotificationHistory: Codable, Equatable, Sendable {
    public var items: [NotificationRecord] = []

    public init(items: [NotificationRecord] = []) {
        self.items = items
    }
}

public struct NotificationEvaluation: Decodable, Equatable, Sendable {
    public let categoryEnabled: Bool
    public let shouldShowPopup: Bool
    public let shouldPlaySound: Bool
    public let effectiveDurationSecs: UInt16
    public let macosSoundName: String?
    public let customSoundPath: String?

    private enum CodingKeys: String, CodingKey {
        case categoryEnabled = "category_enabled"
        case shouldShowPopup = "should_show_popup"
        case shouldPlaySound = "should_play_sound"
        case effectiveDurationSecs = "effective_duration_secs"
        case macosSoundName = "macos_sound_name"
        case customSoundPath = "custom_sound_path"
    }
}

public struct NotificationHistoryStep: Decodable, Equatable, Sendable {
    public let history: NotificationHistory
    public let unreadCount: Int

    private enum CodingKeys: String, CodingKey {
        case history
        case unreadCount = "unread_count"
    }
}

public enum CustomNotificationAction: Equatable, Sendable {
    case revealFiles(paths: [String], fallbackDir: String)
    case openPhoneApp(PhoneApplication)
    case copyClipboardText(String)
    case openTab(String)
    case approveTransfer(offerId: UInt64)
    case none
}

public enum CustomNotificationKind: Equatable, Sendable {
    case transferProgress(
        direction: String,
        filename: String,
        transferredBytes: UInt64,
        totalBytes: UInt64,
        bytesPerSec: UInt64
    )
    case completed(
        categoryLabel: String?,
        title: String,
        subtitle: String?,
        body: String,
        symbol: String,
        accent: CustomNoticeAccent
    )
    case approval(
        offerId: UInt64,
        title: String,
        subtitle: String?,
        body: String
    )
}

public enum CustomNoticeAccent: Equatable, Sendable {
    case accent
    case green
    case orange
    case red
}

public struct CustomNotificationItem: Identifiable, Equatable, Sendable {
    public let id: String
    public var kind: CustomNotificationKind
    public var action: CustomNotificationAction
    public var updatedAt: Date

    public var isProgress: Bool {
        if case .transferProgress = kind { return true }
        return false
    }

    public var isApproval: Bool {
        if case .approval = kind { return true }
        return false
    }
}

/// Formats byte counts cleanly (`512 B`, `1.5 KB`, `12.4 MB`, `1.20 GB`).
public func formatCompactByteSize(_ bytes: UInt64) -> String {
    let kb: Double = 1024
    let mb: Double = kb * 1024
    let gb: Double = mb * 1024
    let v = Double(bytes)
    if v >= gb { return String(format: "%.2f GB", v / gb) }
    if v >= mb { return String(format: "%.1f MB", v / mb) }
    if v >= kb { return String(format: "%.1f KB", v / kb) }
    return "\(bytes) B"
}

private enum NoticeShadowInsets {
    static let top: CGFloat = 10
    static let horizontal: CGFloat = 18
    static let bottom: CGFloat = 20
    static let cardWidth: CGFloat = 336
}

@MainActor
public final class CustomNotificationCenter: ObservableObject {
    @Published public private(set) var items: [CustomNotificationItem] = []

    public var onRevealFiles: (([String], String) -> Void)?
    public var onOpenPhoneApp: ((PhoneApplication) -> Void)?
    public var onCopyClipboardText: ((String) -> Void)?
    public var onOpenTab: ((String) -> Void)?
    public var onRespondFileOffer: ((UInt64, Bool) -> Void)?

    private var panel: NSPanel?
    private var dismissTasks: [String: Task<Void, Never>] = [:]
    private var hoveredIds: Set<String> = []

    public init() {}

    public func upsertTransferProgress(
        transferId: String,
        direction: String,
        filename: String,
        transferredBytes: UInt64,
        totalBytes: UInt64,
        bytesPerSec: UInt64
    ) {
        dismissTasks[transferId]?.cancel()
        dismissTasks[transferId] = nil

        let item = CustomNotificationItem(
            id: transferId,
            kind: .transferProgress(
                direction: direction,
                filename: filename,
                transferredBytes: transferredBytes,
                totalBytes: totalBytes,
                bytesPerSec: bytesPerSec
            ),
            action: .none,
            updatedAt: Date()
        )
        upsert(item)

        // Safety auto-cleanup if a stream finishes or aborts without an explicit clear.
        let finished = totalBytes > 0 && transferredBytes >= totalBytes && bytesPerSec == 0
        scheduleDismiss(id: transferId, afterSeconds: finished ? 1.2 : 8.0)
    }

    public func clearTransferProgress(id: String) {
        dismiss(id: id)
    }

    public func clearTransfers(direction: String) {
        let matching = items.compactMap { item -> String? in
            if case let .transferProgress(dir, _, _, _, _) = item.kind, dir == direction {
                return item.id
            }
            return nil
        }
        for id in matching {
            dismiss(id: id)
        }
    }

    public func postFileReceived(
        _ notification: RustCore.FileReceiveNotification,
        duration: Double = Double(NotificationPreferences.defaultDurationSecs)
    ) {
        clearTransfers(direction: "receive")
        let item = CustomNotificationItem(
            id: notification.notificationId,
            kind: .completed(
                categoryLabel: NotificationCategory.fileReceive.label,
                title: notification.title,
                subtitle: "点击在访达中定位选中文件",
                body: notification.body,
                symbol: "arrow.down.circle.fill",
                accent: .green
            ),
            action: .revealFiles(paths: notification.paths, fallbackDir: notification.fallbackDir),
            updatedAt: Date()
        )
        upsert(item)
        scheduleDismiss(id: item.id, afterSeconds: duration)
    }

    public func postPhoneNotification(
        id: String? = nil,
        target: PhoneApplication,
        title: String,
        subtitle: String?,
        body: String,
        duration: Double = Double(NotificationPreferences.defaultDurationSecs)
    ) {
        let displayTitle = title.isEmpty ? (target.name.isEmpty ? "手机通知" : target.name) : title
        let resolvedId = id ?? "phone-\(target.peerDid)-\(target.package)-\(UUID().uuidString.prefix(8))"
        let item = CustomNotificationItem(
            id: resolvedId,
            kind: .completed(
                categoryLabel: NotificationCategory.phoneMessage.label,
                title: displayTitle,
                subtitle: subtitle,
                body: body,
                symbol: "bell.badge.fill",
                accent: .accent
            ),
            action: .openPhoneApp(target),
            updatedAt: Date()
        )
        upsert(item)
        scheduleDismiss(id: resolvedId, afterSeconds: duration)
    }

    public func postInfo(
        id: String = UUID().uuidString,
        categoryLabel: String? = nil,
        title: String,
        subtitle: String? = nil,
        body: String,
        symbol: String = "checkmark.circle.fill",
        accent: CustomNoticeAccent = .accent,
        action: CustomNotificationAction = .none,
        duration: Double = Double(NotificationPreferences.defaultDurationSecs)
    ) {
        let item = CustomNotificationItem(
            id: id,
            kind: .completed(
                categoryLabel: categoryLabel,
                title: title,
                subtitle: subtitle,
                body: body,
                symbol: symbol,
                accent: accent
            ),
            action: action,
            updatedAt: Date()
        )
        upsert(item)
        scheduleDismiss(id: id, afterSeconds: duration)
    }

    public func postApproval(
        offerId: UInt64,
        title: String,
        subtitle: String?,
        body: String
    ) {
        let id = "offer-\(offerId)"
        dismissTasks[id]?.cancel()
        dismissTasks[id] = nil
        let item = CustomNotificationItem(
            id: id,
            kind: .approval(
                offerId: offerId,
                title: title,
                subtitle: subtitle,
                body: body
            ),
            action: .approveTransfer(offerId: offerId),
            updatedAt: Date()
        )
        upsert(item)
    }

    public func handleApprovalDecision(offerId: UInt64, accept: Bool) {
        onRespondFileOffer?(offerId, accept)
        dismiss(id: "offer-\(offerId)")
    }

    public func handleTap(item: CustomNotificationItem) {
        switch item.action {
        case let .revealFiles(paths, fallbackDir):
            onRevealFiles?(paths, fallbackDir)
            dismiss(id: item.id)
        case let .openPhoneApp(target):
            onOpenPhoneApp?(target)
            dismiss(id: item.id)
        case let .copyClipboardText(text):
            onCopyClipboardText?(text)
            dismiss(id: item.id)
        case let .openTab(tab):
            onOpenTab?(tab)
            dismiss(id: item.id)
        case .approveTransfer:
            // Approval cards use dedicated Accept / Reject buttons.
            break
        case .none:
            if !item.isProgress {
                dismiss(id: item.id)
            }
        }
    }

    public func setHovered(id: String, hovered: Bool) {
        if hovered {
            hoveredIds.insert(id)
            dismissTasks[id]?.cancel()
            dismissTasks[id] = nil
        } else {
            hoveredIds.remove(id)
            if let item = items.first(where: { $0.id == id }), !item.isProgress, !item.isApproval {
                scheduleDismiss(id: id, afterSeconds: 3.0)
            }
        }
    }

    public func dismiss(id: String) {
        dismissTasks[id]?.cancel()
        dismissTasks[id] = nil
        hoveredIds.remove(id)
        items.removeAll { $0.id == id }
        syncPanel()
    }

    public func dismissAll() {
        for task in dismissTasks.values {
            task.cancel()
        }
        dismissTasks.removeAll()
        hoveredIds.removeAll()
        items.removeAll()
        syncPanel()
    }

    private func upsert(_ item: CustomNotificationItem) {
        if let idx = items.firstIndex(where: { $0.id == item.id }) {
            items[idx] = item
        } else {
            items.insert(item, at: 0)
            if items.count > 4 {
                let removed = items.removeLast()
                dismissTasks[removed.id]?.cancel()
                dismissTasks[removed.id] = nil
            }
        }
        syncPanel()
    }

    private func scheduleDismiss(id: String, afterSeconds: Double) {
        dismissTasks[id]?.cancel()
        dismissTasks[id] = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .seconds(afterSeconds))
            guard !Task.isCancelled, let self else { return }
            if self.hoveredIds.contains(id) { return }
            self.dismiss(id: id)
        }
    }

    private func syncPanel() {
        if items.isEmpty {
            panel?.orderOut(nil)
            panel?.contentView = nil
            panel = nil
            return
        }
        let targetPanel = ensurePanel()
        let contentHeight = items.reduce(CGFloat(0)) { partial, item in
            partial + (item.isApproval ? 124 : 104)
        } + CGFloat(max(0, items.count - 1)) * 10 + NoticeShadowInsets.top + NoticeShadowInsets.bottom
        let size = NSSize(
            width: NoticeShadowInsets.cardWidth + NoticeShadowInsets.horizontal * 2,
            height: max(124, contentHeight)
        )
        let screen = NSScreen.main ?? NSScreen.screens.first
        if let visible = screen?.visibleFrame {
            let origin = NSPoint(
                x: visible.maxX - size.width - 4,
                y: visible.maxY - size.height - 4
            )
            targetPanel.setFrame(NSRect(origin: origin, size: size), display: true)
            targetPanel.contentView?.frame = NSRect(origin: .zero, size: size)
        }
        targetPanel.orderFrontRegardless()
    }

    private func ensurePanel() -> NSPanel {
        if let existing = panel {
            return existing
        }
        let view = CustomNotificationStackView(center: self)
        let hosting = NSHostingView(rootView: view)
        hosting.wantsLayer = true
        hosting.layer?.backgroundColor = NSColor.clear.cgColor
        hosting.layer?.isOpaque = false

        let created = NSPanel(
            contentRect: NSRect(
                x: 0,
                y: 0,
                width: NoticeShadowInsets.cardWidth + NoticeShadowInsets.horizontal * 2,
                height: 140
            ),
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        created.isFloatingPanel = true
        created.level = .statusBar
        created.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .transient]
        created.isOpaque = false
        created.backgroundColor = .clear
        created.hasShadow = false
        created.hidesOnDeactivate = false
        created.contentView = hosting
        panel = created
        return created
    }
}

private struct CustomNotificationStackView: View {
    @ObservedObject var center: CustomNotificationCenter

    var body: some View {
        VStack(alignment: .trailing, spacing: 10) {
            ForEach(center.items) { item in
                CustomNotificationCard(
                    item: item,
                    onTap: { center.handleTap(item: item) },
                    onDismiss: { center.dismiss(id: item.id) },
                    onHover: { hovered in center.setHovered(id: item.id, hovered: hovered) },
                    onRespondOffer: { offerId, accept in
                        center.handleApprovalDecision(offerId: offerId, accept: accept)
                    }
                )
            }
            Spacer(minLength: 0)
        }
        .padding(.top, NoticeShadowInsets.top)
        .padding(.horizontal, NoticeShadowInsets.horizontal)
        .padding(.bottom, NoticeShadowInsets.bottom)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topTrailing)
    }
}

private struct CustomNotificationCard: View {
    let item: CustomNotificationItem
    let onTap: () -> Void
    let onDismiss: () -> Void
    let onHover: (Bool) -> Void
    let onRespondOffer: (UInt64, Bool) -> Void

    var body: some View {
        Group {
            switch item.kind {
            case let .transferProgress(direction, filename, transferred, total, bytesPerSec):
                transferBody(
                    direction: direction,
                    filename: filename,
                    transferred: transferred,
                    total: total,
                    bytesPerSec: bytesPerSec
                )
            case let .completed(categoryLabel, title, subtitle, body, symbol, accent):
                completedBody(
                    categoryLabel: categoryLabel,
                    title: title,
                    subtitle: subtitle,
                    body: body,
                    symbol: symbol,
                    accent: accent
                )
            case let .approval(offerId, title, subtitle, body):
                approvalBody(
                    offerId: offerId,
                    title: title,
                    subtitle: subtitle,
                    body: body
                )
            }
        }
        .padding(12)
        .frame(width: NoticeShadowInsets.cardWidth, alignment: .leading)
        .miGlassPanel(cornerRadius: 16)
        .clipShape(RoundedRectangle(cornerRadius: 16, style: .continuous))
        .shadow(color: .black.opacity(0.20), radius: 12, x: 0, y: 5)
        .contentShape(RoundedRectangle(cornerRadius: 16, style: .continuous))
        .onTapGesture {
            if !item.isApproval {
                onTap()
            }
        }
        .onHover(perform: onHover)
    }

    private func transferBody(
        direction: String,
        filename: String,
        transferred: UInt64,
        total: UInt64,
        bytesPerSec: UInt64
    ) -> some View {
        let isReceive = direction == "receive"
        let fraction = total > 0 ? min(1.0, Double(transferred) / Double(total)) : 0
        let percent = Int((fraction * 100).rounded())
        let speedText = bytesPerSec > 0 ? "\(formatCompactByteSize(bytesPerSec))/s" : "计算中…"
        let sizeText = total > 0
            ? "\(formatCompactByteSize(min(transferred, total))) / \(formatCompactByteSize(total))"
            : formatCompactByteSize(transferred)

        return VStack(alignment: .leading, spacing: 7) {
            HStack(spacing: 8) {
                Image(systemName: isReceive ? "arrow.down.circle.fill" : "arrow.up.circle.fill")
                    .font(.system(size: 18))
                    .foregroundStyle(Color.accentColor)
                VStack(alignment: .leading, spacing: 1) {
                    Text(isReceive ? "正在接收文件" : "正在发送文件")
                        .font(.system(size: 12, weight: .semibold))
                    Text(filename)
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
                Spacer(minLength: 4)
                Text(speedText)
                    .font(.system(size: 11, weight: .semibold, design: .monospaced))
                    .padding(.horizontal, 7)
                    .padding(.vertical, 2)
                    .background(Color.accentColor.opacity(0.14), in: Capsule())
                    .foregroundStyle(Color.accentColor)
                Button(action: onDismiss) {
                    Image(systemName: "xmark")
                        .font(.system(size: 10, weight: .semibold))
                        .foregroundStyle(.secondary)
                }
                .buttonStyle(.plain)
            }

            ProgressView(value: fraction)
                .progressViewStyle(.linear)
                .tint(Color.accentColor)

            HStack {
                Text(sizeText)
                    .font(.system(size: 10.5))
                    .foregroundStyle(.secondary)
                Spacer()
                if total > 0 {
                    Text("\(percent)%")
                        .font(.system(size: 10.5, weight: .medium, design: .monospaced))
                        .foregroundStyle(.secondary)
                }
            }
        }
    }

    private func completedBody(
        categoryLabel: String?,
        title: String,
        subtitle: String?,
        body: String,
        symbol: String,
        accent: CustomNoticeAccent
    ) -> some View {
        let color: Color = switch accent {
        case .accent: .accentColor
        case .green: .green
        case .orange: .orange
        case .red: .red
        }

        return HStack(alignment: .top, spacing: 10) {
            Image(systemName: symbol)
                .font(.system(size: 19))
                .foregroundStyle(color)
                .padding(.top, 1)

            VStack(alignment: .leading, spacing: 2) {
                HStack(alignment: .center, spacing: 6) {
                    Text(title)
                        .font(.system(size: 12.5, weight: .semibold))
                        .lineLimit(1)
                    if let categoryLabel, !categoryLabel.isEmpty {
                        Text(categoryLabel)
                            .font(.system(size: 9.5, weight: .medium))
                            .padding(.horizontal, 5)
                            .padding(.vertical, 1)
                            .background(color.opacity(0.14), in: Capsule())
                            .foregroundStyle(color)
                    }
                    Spacer(minLength: 4)
                    Button(action: onDismiss) {
                        Image(systemName: "xmark")
                            .font(.system(size: 10, weight: .semibold))
                            .foregroundStyle(.secondary)
                    }
                    .buttonStyle(.plain)
                }
                if let subtitle, !subtitle.isEmpty {
                    Text(subtitle)
                        .font(.system(size: 10.5, weight: .medium))
                        .foregroundStyle(color)
                        .lineLimit(1)
                }
                if !body.isEmpty {
                    Text(body)
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                        .lineLimit(2)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
        }
    }

    private func approvalBody(
        offerId: UInt64,
        title: String,
        subtitle: String?,
        body: String
    ) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .top, spacing: 10) {
                Image(systemName: "tray.and.arrow.down.fill")
                    .font(.system(size: 19))
                    .foregroundStyle(Color.accentColor)
                    .padding(.top, 1)

                VStack(alignment: .leading, spacing: 2) {
                    HStack(alignment: .center, spacing: 6) {
                        Text(title)
                            .font(.system(size: 12.5, weight: .semibold))
                            .lineLimit(1)
                        Text(NotificationCategory.fileApproval.label)
                            .font(.system(size: 9.5, weight: .medium))
                            .padding(.horizontal, 5)
                            .padding(.vertical, 1)
                            .background(Color.orange.opacity(0.16), in: Capsule())
                            .foregroundStyle(.orange)
                        Spacer(minLength: 4)
                        Button(action: onDismiss) {
                            Image(systemName: "xmark")
                                .font(.system(size: 10, weight: .semibold))
                                .foregroundStyle(.secondary)
                        }
                        .buttonStyle(.plain)
                    }
                    if let subtitle, !subtitle.isEmpty {
                        Text(subtitle)
                            .font(.system(size: 10.5, weight: .medium))
                            .foregroundStyle(.orange)
                            .lineLimit(1)
                    }
                    if !body.isEmpty {
                        Text(body)
                            .font(.system(size: 11.5))
                            .foregroundStyle(.secondary)
                            .lineLimit(2)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
            }

            HStack(spacing: 8) {
                Button {
                    onRespondOffer(offerId, true)
                } label: {
                    Text("接受")
                        .font(.system(size: 11.5, weight: .semibold))
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.small)

                Button {
                    onRespondOffer(offerId, false)
                } label: {
                    Text("拒绝")
                        .font(.system(size: 11.5, weight: .medium))
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
            }
        }
    }
}
