import AppKit
import Foundation
import ServiceManagement
import SwiftUI
import UniformTypeIdentifiers

public struct TransferItem: Identifiable, Sendable {
    public enum Direction: Sendable {
        case incoming
        case outgoing
    }

    public enum Status: Sendable {
        case success
        case failed(String)
    }

    public let id = UUID()
    public let direction: Direction
    public let title: String
    public let detail: String
    public let bytes: UInt64
    public let path: String?
    public let timestamp: Date
    public let status: Status
}

public struct ClipboardLogItem: Identifiable, Sendable {
    public enum Direction: Sendable {
        case incoming
        case outgoing
    }

    public let id = UUID()
    public let direction: Direction
    public let summary: String
    public let detail: String
    public let timestamp: Date
}

public enum QrLoginState: Sendable, Equatable {
    case idle
    case starting
    case waitingScan(session: QrLoginSession, remainingSeconds: Int)
    case enrolling
    case failed(String)
}

private func logSwiftFailure(_ operation: String, _ error: Error) {
    print("<- Swift \(operation) failed: \(error.localizedDescription)")
}

private func logSwiftFailure(_ operation: String, _ message: String) {
    print("<- Swift \(operation) failed: \(message)")
}

/// Merges newly discovered peers into a short-TTL cache so transient mDNS misses
/// do not wipe the active peer list and disable UI controls.
public func mergeDiscoveredPeers(
    existing: [DiscoveredPeer],
    lastSeen: inout [String: Date],
    discovered: [DiscoveredPeer],
    now: Date = Date(),
    ttl: TimeInterval? = nil
) -> [DiscoveredPeer] {
    do {
        let result = try RustCore.refreshPeers(
            snapshot: .init(peers: existing, lastSeen: lastSeen), discovered: discovered, now: now, ttl: ttl
        )
        lastSeen = result.lastSeen
        return result.peers
    } catch {
        logSwiftFailure("refreshPeers", error)
        return existing
    }
}

public enum RememberedPeerStore {
    public static let defaultKey = "mcl.rememberedPeers"

    public static var sharedCacheURL: URL {
        FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent(".config", isDirectory: true)
            .appendingPathComponent("mcl", isDirectory: true)
            .appendingPathComponent("peers.json", isDirectory: false)
    }

    public static func load(
        from defaults: UserDefaults = .standard,
        key: String = defaultKey
    ) -> [DiscoveredPeer] {
        guard let data = defaults.data(forKey: key) else { return [] }
        do {
            let decoded = try JSONDecoder().decode([DiscoveredPeer].self, from: data)
            return merge(existing: decoded, fresh: [])
        } catch {
            logSwiftFailure("decode remembered peers from defaults", error)
            return []
        }
    }

    public static func save(
        _ peers: [DiscoveredPeer],
        to defaults: UserDefaults = .standard,
        key: String = defaultKey
    ) {
        do {
            let normalized = try RustCore.rememberedPeers(existing: peers, fresh: [], limit: nil)
            defaults.set(try JSONEncoder().encode(normalized), forKey: key)
        } catch {
            logSwiftFailure("save remembered peers to defaults", error)
        }
    }

    public static func loadFile(at url: URL = sharedCacheURL) -> [DiscoveredPeer] {
        do {
            return try RustCore.loadRememberedPeersFile(path: url.path)
        } catch {
            logSwiftFailure("load remembered peers from \(url.path)", error)
            return []
        }
    }

    public static func saveFile(_ peers: [DiscoveredPeer], to url: URL = sharedCacheURL) {
        do {
            try RustCore.saveRememberedPeersFile(path: url.path, peers: peers)
        } catch {
            logSwiftFailure("save remembered peers to \(url.path)", error)
        }
    }

    public static func loadCombined(
        from defaults: UserDefaults = .standard,
        key: String = defaultKey,
        fileURL: URL = sharedCacheURL
    ) -> [DiscoveredPeer] {
        merge(existing: load(from: defaults, key: key), fresh: loadFile(at: fileURL))
    }

    public static func saveCombined(
        _ peers: [DiscoveredPeer],
        to defaults: UserDefaults = .standard,
        key: String = defaultKey,
        fileURL: URL = sharedCacheURL
    ) {
        let merged = merge(existing: loadCombined(from: defaults, key: key, fileURL: fileURL), fresh: peers)
        save(merged, to: defaults, key: key)
        saveFile(merged, to: fileURL)
    }

    /// Removes dead `ip:port` endpoints from both `UserDefaults` and `peers.json`
    /// without re-merging them back in (e.g. after a phone moves to a new DHCP IP).
    public static func forgetEndpoints(
        _ unreachableAddresses: [String],
        in defaults: UserDefaults = .standard,
        key: String = defaultKey,
        fileURL: URL = sharedCacheURL
    ) {
        let dropSet = Set(unreachableAddresses.map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty })
        guard !dropSet.isEmpty else { return }
        let current = loadCombined(from: defaults, key: key, fileURL: fileURL)
        let filtered = current.filter { !dropSet.contains($0.socketAddress) }
        if filtered.count != current.count {
            save(filtered, to: defaults, key: key)
            saveFile(filtered, to: fileURL)
        }
    }

    /// Removes any cached entry for `did` whose IP differs from `observedIP`.
    public static func forgetStaleIP(
        did: String,
        observedIP: String,
        in defaults: UserDefaults = .standard,
        key: String = defaultKey,
        fileURL: URL = sharedCacheURL
    ) {
        let trimmedDid = did.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedIP = observedIP.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedDid.isEmpty, !trimmedIP.isEmpty else { return }
        let current = loadCombined(from: defaults, key: key, fileURL: fileURL)
        let filtered = current.filter {
            $0.did.caseInsensitiveCompare(trimmedDid) != .orderedSame || $0.ip == trimmedIP
        }
        if filtered.count != current.count {
            save(filtered, to: defaults, key: key)
            saveFile(filtered, to: fileURL)
        }
    }

    public static func merge(
        existing: [DiscoveredPeer],
        fresh: [DiscoveredPeer],
        limit: Int? = nil
    ) -> [DiscoveredPeer] {
        do {
            return try RustCore.rememberedPeers(existing: existing, fresh: fresh, limit: limit)
        } catch {
            logSwiftFailure("rememberedPeers merge", error)
            return existing
        }
    }
}

@MainActor
public final class AppModel: ObservableObject {
    @Published public var deviceName: String {
        didSet { UserDefaults.standard.set(deviceName, forKey: Keys.deviceName) }
    }
    @Published public var deviceType: UInt8 {
        didSet { UserDefaults.standard.set(Int(deviceType), forKey: Keys.deviceType) }
    }
    @Published public private(set) var deviceIdentityOptions: [RustCore.DeviceIdentityOption]
    @Published public private(set) var isUpdatingDeviceType = false
    @Published public var inboxDir: String {
        didSet { UserDefaults.standard.set(inboxDir, forKey: Keys.inboxDir) }
    }
    @Published public var autoAccept: Bool {
        didSet { UserDefaults.standard.set(autoAccept, forKey: Keys.autoAccept) }
    }
    @Published public private(set) var notificationSync = UserDefaults.standard.bool(forKey: "mcl.notificationSync")
    @Published public private(set) var notificationStatus = "等待手机连接"
    private let phoneNotifications = PhoneNotificationDelegate()
    public let customNotifications = CustomNotificationCenter()
    private var fileNotificationState = RustCore.FileReceiveNotificationState()
    private var fileNotificationFlushTask: Task<Void, Never>?

    func setNotificationSync(_ enabled: Bool) {
        notificationSync = enabled
        UserDefaults.standard.set(enabled, forKey: "mcl.notificationSync")
        notificationStatus = "等待手机连接"
        if isMediaOpen {
            // The receiver Mesh is disconnected for media; defer the requested
            // notification mode until the last media window closes.
            mediaNotificationModeChanged = true
        } else if service?.setNotificationSync(enabled) == false {
            restartService()
        }
        if enabled {
            userDisconnectedClipboard = false
            maybeAutoConnectClipboard()
        }
    }

    public func openNotificationConfigFile() {
        do {
            let path = try RustCore.notificationConfigPath()
            let url = URL(fileURLWithPath: path)
            if !NSWorkspace.shared.open(url) {
                NSWorkspace.shared.activateFileViewerSelecting([url])
            }
        } catch {
            showBanner("无法打开通知订阅名单: \(error.localizedDescription)", isError: true)
        }
    }

    public func reloadNotificationConfig() {
        guard notificationSync else { return }
        if service?.reloadNotificationConfig() == true {
            notificationStatus = "正在重新加载订阅名单…"
        } else {
            restartService()
        }
    }

    @Published public var clipboardEnabled: Bool {
        didSet { UserDefaults.standard.set(clipboardEnabled, forKey: Keys.clipboardEnabled) }
    }
    @Published public var useAccount: Bool {
        didSet { UserDefaults.standard.set(useAccount, forKey: Keys.useAccount) }
    }
    @Published public var discoverableByEveryone: Bool {
        didSet { UserDefaults.standard.set(discoverableByEveryone, forKey: Keys.discoverableByEveryone) }
    }
    @Published public var dragAutoPopupEnabled: Bool {
        didSet {
            UserDefaults.standard.set(dragAutoPopupEnabled, forKey: Keys.dragAutoPopupEnabled)
            onDragAutoPopupChanged?(dragAutoPopupEnabled)
        }
    }
    @Published public var selectedTab: RootTab = .transfer {
        didSet {
            if selectedTab == .notifications {
                markNotificationsRead()
            }
        }
    }
    @Published public var notificationPrefs: NotificationPreferences {
        didSet {
            guard !isSyncingNotificationPrefs else { return }
            isSyncingNotificationPrefs = true
            defer { isSyncingNotificationPrefs = false }
            let normalized = (try? RustCore.normalizeNotificationPreferences(notificationPrefs))
                ?? notificationPrefs
            if normalized != notificationPrefs {
                notificationPrefs = normalized
            }
            if let data = try? JSONEncoder().encode(notificationPrefs) {
                UserDefaults.standard.set(data, forKey: Keys.notificationPrefs)
            }
            if notificationStyle != notificationPrefs.style {
                notificationStyle = notificationPrefs.style
            }
            let enabled = notificationPrefs.style != .off
            if notificationsEnabled != enabled {
                notificationsEnabled = enabled
            }
            if notificationPrefs.style != .custom {
                customNotifications.dismissAll()
            }
            if oldValue.requireTransferApproval != notificationPrefs.requireTransferApproval {
                service?.setTransferApproval(notificationPrefs.requireTransferApproval)
            }
        }
    }
    @Published public private(set) var notificationHistory = NotificationHistory()
    @Published public private(set) var unreadNotificationCount = 0
    @Published public var notificationFilter: NotificationFilter = .all
    private var isSyncingNotificationPrefs = false
    private var lastConnectionNotice: (did: String, connected: Bool, at: Date)?

    @Published public var notificationStyle: NotificationStyle {
        didSet {
            UserDefaults.standard.set(notificationStyle.rawValue, forKey: Keys.notificationStyle)
            let enabled = notificationStyle != .off
            if notificationsEnabled != enabled {
                notificationsEnabled = enabled
            }
            if !isSyncingNotificationPrefs, notificationPrefs.style != notificationStyle {
                notificationPrefs.style = notificationStyle
            }
            if notificationStyle != .custom {
                customNotifications.dismissAll()
            }
        }
    }
    @Published public var notificationsEnabled: Bool {
        didSet {
            UserDefaults.standard.set(notificationsEnabled, forKey: Keys.notificationsEnabled)
            if !notificationsEnabled {
                fileNotificationFlushTask?.cancel()
                fileNotificationFlushTask = nil
                fileNotificationState = RustCore.FileReceiveNotificationState()
                customNotifications.dismissAll()
                if notificationStyle != .off {
                    notificationStyle = .off
                }
            } else if notificationStyle == .off {
                notificationStyle = .custom
            }
        }
    }
    @Published public var mirrorGestureTakeoverEnabled = MirrorGesturePreference.isEnabled {
        didSet { MirrorGesturePreference.setEnabled(mirrorGestureTakeoverEnabled) }
    }
    @Published public var pinnedPeerAddress: String? {
        didSet { UserDefaults.standard.set(pinnedPeerAddress, forKey: Keys.pinnedPeerAddress) }
    }
    @Published public var manualPeerAddress: String {
        didSet { UserDefaults.standard.set(manualPeerAddress, forKey: Keys.manualPeerAddress) }
    }

    @Published public private(set) var accountStatus: AccountStatus?
    @Published public private(set) var serviceStatus: ServiceStatus?
    @Published public private(set) var peers: [DiscoveredPeer] = []
    @Published public private(set) var transfers: [TransferItem] = []
    @Published public private(set) var clipboardLogs: [ClipboardLogItem] = []
    @Published public private(set) var qrState: QrLoginState = .idle
    @Published public private(set) var isDiscovering = false
    @Published public private(set) var isSending = false
    @Published public private(set) var isServiceTransitioning = false
    @Published public private(set) var isConnectingClipboard = false
    @Published public private(set) var userDisconnectedClipboard = false
    @Published public private(set) var updateState: UpdateCheckState = .idle
    @Published public private(set) var startsAtLogin = false
    @Published public private(set) var loginItemNeedsApproval = false
    @Published public private(set) var loginItemError: String?
    @Published private var mirrors: [String: Process] = [:]
    @Published private var cameras: [String: Process] = [:]
    public var isMirrorOpen: Bool { !mirrors.isEmpty }
    public var isCameraOpen: Bool { !cameras.isEmpty }
    /// Mirror and phone-camera windows both own the phone's media slot and
    /// must pause the same-account Mesh until the last window closes.
    public var isMediaOpen: Bool { isMirrorOpen || isCameraOpen }
    /// Whether the user changed the notification mode while media was open,
    /// so the receiver applies that preference when media releases its Mesh.
    private var mediaNotificationModeChanged = false
    public func hasCamera(for peer: DiscoveredPeer) -> Bool {
        cameras[peer.did]?.isRunning == true
    }

    func hasMirror(for peer: DiscoveredPeer) -> Bool {
        mirrors[peer.did] != nil
    }
    @Published public private(set) var touchIdAvailable = false
    @Published public private(set) var hasLocalTrustKey = false
    @Published public var bannerMessage: String?
    @Published public var bannerIsError = false

    public var appVersion: String {
        AppMetadata.currentVersion
    }

    @Published public private(set) var notificationWarning: String?
    private func refreshNotificationPermission() {
        phoneNotifications.checkAlerts { [weak self] warning in self?.notificationWarning = warning }
    }

    public var isPopoverVisible = false {
        didSet {
            if isPopoverVisible && notificationSync { refreshNotificationPermission() }
        }
    }
    public var onDragAutoPopupChanged: ((Bool) -> Void)?

    private var service: ManagedNativeService?
    private let bleScanner = BlePeerScanner()
    private var pollTask: Task<Void, Never>?
    private lazy var nextUpdateCheck: Date = {
        let lastCheck = UserDefaults.standard.object(forKey: Keys.lastUpdateCheck) as? Date
        return lastCheck?.addingTimeInterval(Self.updateCheckInterval) ?? .distantPast
    }()
    private static let updateCheckInterval: TimeInterval = 7 * 24 * 60 * 60
    private var qrTask: Task<Void, Never>?
    private var qrCountdownTask: Task<Void, Never>?
    private var lastObservedEventSeq: UInt64 = .max
    private var lastBackgroundPeerRefreshAt = Date.distantPast
    private var wakeObserver: NSObjectProtocol?
    private var peerLastSeen: [String: Date] = [:]
    private var lastObservedServiceError: String?
    private var clipboardRetry = ClipboardRetryState()
    private var lastPasteboardChangeCount: Int = NSPasteboard.general.changeCount

    private func applyClipboardRetry(_ event: ClipboardRetryEvent, now: Date = Date()) {
        do {
            clipboardRetry = try RustCore.applyClipboardRetry(
                clipboardRetry, event: event, now: now
            )
        } catch {
            logSwiftFailure("update clipboard retry state", error)
        }
    }

    private enum Keys {
        static let deviceName = "mcl.deviceName"
        static let deviceType = "mcl.deviceType"
        static let inboxDir = "mcl.inboxDir"
        static let inboxDirCustomized = "mcl.inboxDirCustomized"
        static let autoAccept = "mcl.autoAccept"
        static let clipboardEnabled = "mcl.clipboardEnabled"
        static let useAccount = "mcl.useAccount"
        static let discoverableByEveryone = "mcl.discoverableByEveryone"
        static let dragAutoPopupEnabled = "mcl.dragAutoPopupEnabled"
        static let notificationsEnabled = "mcl.notificationsEnabled"
        static let notificationStyle = "mcl.notificationStyle"
        static let notificationPrefs = "mcl.notificationPrefs"
        static let lastUpdateCheck = "mcl.lastUpdateCheck"
        static let lastNotifiedRelease = "mcl.lastNotifiedRelease"
        static let pinnedPeerAddress = "mcl.pinnedPeerAddress"
        static let manualPeerAddress = "mcl.manualPeerAddress"
        static let rememberedPeers = RememberedPeerStore.defaultKey
    }

    public nonisolated static func isMacOSTCCProtectedPath(
        _ path: String,
        home: URL = FileManager.default.homeDirectoryForCurrentUser
    ) -> Bool {
        let normalizedTarget = URL(fileURLWithPath: (path as NSString).expandingTildeInPath)
            .standardizedFileURL.path
        let protectedRoots = ["Downloads", "Desktop", "Documents"].map {
            home.appendingPathComponent($0).standardizedFileURL.path
        }
        return protectedRoots.contains { root in
            normalizedTarget == root || normalizedTarget.hasPrefix(root + "/")
        }
    }

    public init() {
        let defaults = UserDefaults.standard
        let home = FileManager.default.homeDirectoryForCurrentUser
        let defaultName = Host.current().localizedName ?? "MacBook"
        let defaultInbox = home.appendingPathComponent("MiConnect").path
        let legacyDownloads = home.appendingPathComponent("Downloads").path
        let storedInbox = defaults.string(forKey: Keys.inboxDir)
        let customized = defaults.bool(forKey: Keys.inboxDirCustomized)

        let resolvedInbox: String
        if !customized, storedInbox == nil || storedInbox == legacyDownloads {
            resolvedInbox = defaultInbox
            defaults.set(resolvedInbox, forKey: Keys.inboxDir)
        } else {
            resolvedInbox = storedInbox ?? defaultInbox
        }

        let catalog = try? RustCore.deviceIdentityCatalog()
        let fallbackOptions: [RustCore.DeviceIdentityOption] = [
            RustCore.DeviceIdentityOption(
                deviceType: 14,
                slug: "macbook",
                label: "MacBook (14)",
                phoneCardPreview: "我的 MacBook"
            )
        ]
        self.deviceIdentityOptions = catalog?.options ?? fallbackOptions
        let defaultDeviceType = catalog?.defaultDeviceType ?? 14
        let storedDeviceType = defaults.object(forKey: Keys.deviceType) as? Int
        let initialDeviceType = storedDeviceType.flatMap { UInt8(exactly: $0) } ?? defaultDeviceType
        let effectiveDeviceType = (try? RustCore.setDeviceIdentity(initialDeviceType)) ?? defaultDeviceType

        self.deviceName = defaults.string(forKey: Keys.deviceName) ?? defaultName
        self.deviceType = effectiveDeviceType
        self.inboxDir = resolvedInbox
        self.autoAccept = defaults.object(forKey: Keys.autoAccept) as? Bool ?? true
        self.clipboardEnabled = defaults.object(forKey: Keys.clipboardEnabled) as? Bool ?? true
        self.useAccount = defaults.object(forKey: Keys.useAccount) as? Bool ?? true
        self.discoverableByEveryone = defaults.object(forKey: Keys.discoverableByEveryone) as? Bool ?? false
        self.dragAutoPopupEnabled = defaults.object(forKey: Keys.dragAutoPopupEnabled) as? Bool ?? true
        let legacyNotifEnabled = defaults.object(forKey: Keys.notificationsEnabled) as? Bool ?? true
        let initialStyle = defaults.string(forKey: Keys.notificationStyle)
            .flatMap(NotificationStyle.init(rawValue:))
            ?? (legacyNotifEnabled ? .custom : .off)
        var initialPrefs = defaults.data(forKey: Keys.notificationPrefs)
            .flatMap { try? JSONDecoder().decode(NotificationPreferences.self, from: $0) }
            ?? NotificationPreferences()
        if defaults.data(forKey: Keys.notificationPrefs) == nil {
            initialPrefs.style = initialStyle
        }
        initialPrefs = (try? RustCore.normalizeNotificationPreferences(initialPrefs)) ?? initialPrefs
        self.notificationPrefs = initialPrefs
        self.notificationStyle = initialPrefs.style
        self.notificationsEnabled = initialPrefs.style != .off
        self.pinnedPeerAddress = defaults.string(forKey: Keys.pinnedPeerAddress)
        self.manualPeerAddress = defaults.string(forKey: Keys.manualPeerAddress) ?? ""

        // Persisted peers are only probe candidates. Showing them before this
        // launch has discovered or reached them makes offline devices and old
        // test responders look like currently available phones.
        self.peers = []
        self.peerLastSeen = [:]
    }

    public func setCustomInboxDir(_ path: String) {
        UserDefaults.standard.set(true, forKey: Keys.inboxDirCustomized)
        inboxDir = path
    }

    public var isServiceRunning: Bool {
        serviceStatus?.running == true
    }

    public var selectedPeer: DiscoveredPeer? {
        if let pinned = pinnedPeerAddress,
           let match = peers.first(where: { $0.socketAddress == pinned || $0.did == pinned })
        {
            return match
        }
        return peers.first(where: { $0.sameAccount && !$0.isComputer })
            ?? peers.first(where: { !$0.isComputer })
            ?? peers.first(where: \.sameAccount)
            ?? peers.first
    }

    public var effectiveClipboardTargetAddress: String? {
        if let selected = selectedPeer {
            return selected.socketAddress
        }
        let trimmed = manualPeerAddress.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }

    public func bootstrap() {
        lastPasteboardChangeCount = NSPasteboard.general.changeCount
        if wakeObserver == nil {
            wakeObserver = NSWorkspace.shared.notificationCenter.addObserver(
                forName: NSWorkspace.didWakeNotification,
                object: nil,
                queue: .main
            ) { [weak self] _ in
                Task { @MainActor [weak self] in
                    self?.handleSystemWake()
                }
            }
        }
        let openPhoneAppFromNotification: (PhoneApplication) -> Void = { [weak self] target in
            guard let self, self.notificationSync, self.useAccount else { return }
            guard let peer = self.peers.first(where: { $0.sameAccount && $0.did == target.peerDid }) else {
                self.dispatchGeneralNotification(
                    title: "无法打开手机应用",
                    body: "请重新连接发送通知的手机",
                    symbol: "exclamationmark.triangle.fill",
                    accent: .orange
                )
                self.refreshPeers()
                return
            }
            self.openMirror(for: peer, action: .application, application: target)
        }
        let revealFilesFromNotification: ([String], String) -> Void = { [weak self] paths, fallbackDir in
            self?.revealReceivedFiles(paths: paths, fallbackDir: fallbackDir)
        }
        let copyClipboardFromNotification: (String) -> Void = { [weak self] text in
            self?.copyTextFromNotification(text)
        }
        let openTabFromNotification: (String) -> Void = { [weak self] tab in
            self?.openTabFromNotification(tab)
        }
        phoneNotifications.install(
            open: openPhoneAppFromNotification,
            revealFiles: revealFilesFromNotification,
            copyClipboardText: copyClipboardFromNotification,
            openTab: openTabFromNotification
        )
        customNotifications.onOpenPhoneApp = openPhoneAppFromNotification
        customNotifications.onRevealFiles = revealFilesFromNotification
        customNotifications.onCopyClipboardText = copyClipboardFromNotification
        customNotifications.onOpenTab = openTabFromNotification
        customNotifications.onRespondFileOffer = { [weak self] offerId, accept in
            self?.respondFileOffer(offerId: offerId, accept: accept)
        }
        NotificationHelper.requestPermissionIfBundled()
        checkForUpdatesIfDue()
        bleScanner.onBecameReady = { [weak self] in
            Task { @MainActor [weak self] in
                guard let self, self.peers.isEmpty else { return }
                self.refreshPeers(timeoutMs: 2000)
            }
        }
        refreshAccountStatus()
        startService()
        startPollingLoop()
        refreshPeers(timeoutMs: 2000)
    }

    public func shutdown() {
        bleScanner.stop()
        if let wakeObserver {
            NSWorkspace.shared.notificationCenter.removeObserver(wakeObserver)
            self.wakeObserver = nil
        }
        closeMirror()
        fileNotificationFlushTask?.cancel()
        fileNotificationFlushTask = nil
        pollTask?.cancel()
        pollTask = nil
        cancelQrLogin()
        let current = service
        service = nil
        current?.stop()
    }

    public func refreshAccountStatus() {
        Task.detached {
            let result = Result { try RustCore.accountStatus() }
            await MainActor.run {
                switch result {
                case let .success(status):
                    self.accountStatus = status
                case let .failure(error):
                    self.showBanner(error.localizedDescription, isError: true)
                }
            }
        }
    }

    private func ensureWritableInbox() {
        guard !Self.isMacOSTCCProtectedPath(inboxDir) else {
            // Do not probe or pre-touch TCC-protected folders on startup; files write on demand.
            return
        }
        do {
            try FileManager.default.createDirectory(atPath: inboxDir, withIntermediateDirectories: true)
        } catch {
            logSwiftFailure("create inbox folder", error)
        }
    }

    public func startService() {
        guard !isServiceTransitioning else { return }
        isServiceTransitioning = true
        ensureWritableInbox()
        applyClipboardRetry(.serviceStarted)

        let config = ServiceConfig(
            deviceName: deviceName,
            inboxDir: inboxDir,
            autoAccept: autoAccept,
            notificationSync: notificationSync,
            clipboardEnabled: clipboardEnabled,
            externalClipboard: true,
            useAccount: useAccount,
            discoverableByEveryone: discoverableByEveryone,
            port: 0,
            deviceType: deviceType
        )
        let oldService = service
        service = nil
        isConnectingClipboard = false

        Task.detached {
            oldService?.stop()
            let cap = TrustKeyStore.default.currentCapability()
            let started = Result { try ManagedNativeService(config: config) }
            if case let .success(handle) = started {
                _ = handle.updateTrustCapability(
                    rsaPubPKCS1Hex: cap.publicKeyPKCS1Hex,
                    touchIdAvailable: cap.touchIdAvailable
                )
            }
            await MainActor.run {
                self.isServiceTransitioning = false
                switch started {
                case let .success(handle):
                    self.service = handle
                    do {
                        self.serviceStatus = try handle.status()
                    } catch {
                        self.serviceStatus = nil
                        self.showBanner("读取原生服务状态失败: \(error.localizedDescription)", isError: true)
                    }
                    self.lastObservedServiceError = nil
                    self.touchIdAvailable = cap.touchIdAvailable
                    self.hasLocalTrustKey = cap.hasStoredKey
                    for peer in self.peers where peer.sameAccount {
                        handle.allowPeerIp(peer.ip)
                    }
                    if self.notificationPrefs.requireTransferApproval {
                        handle.setTransferApproval(true)
                    }
                    self.maybeAutoConnectClipboard()
                case let .failure(error):
                    self.serviceStatus = nil
                    self.showBanner("启动原生服务失败: \(error.localizedDescription)", isError: true)
                }
            }
        }
    }

    public func stopService() {
        guard !isServiceTransitioning else { return }
        isServiceTransitioning = true
        let current = service
        service = nil
        Task.detached {
            current?.stop()
            await MainActor.run {
                self.isServiceTransitioning = false
                self.serviceStatus = nil
                self.isConnectingClipboard = false
            }
        }
    }

    public func restartService() {
        startService()
    }

    public func refreshPeers(timeoutMs: UInt32 = 2000, strict: Bool = false) {
        guard !isDiscovering else { return }
        isDiscovering = true
        let mergeTtl: TimeInterval? = strict ? 0 : nil
        // Discovery-only cache entries are not safe to surface across launches:
        // tests, Docker/virtual adapters and machines that have since left the
        // LAN can leave responders behind. Only manually confirmed or connected
        // endpoints remain permanent probe candidates; current-session peers
        // are still retried through `fresh`.
        let rememberedVerified = RememberedPeerStore.loadCombined().filter {
            $0.source != .discovery
        }
        let fallbackCandidates = RememberedPeerStore.merge(
            existing: rememberedVerified,
            fresh: peers
        )
        let localName = deviceName
        let localDid = serviceStatus?.didShort ?? accountStatus?.didShort
        let localHash = accountStatus?.uidHashHex
        let scanner = bleScanner
        Task.detached {
            async let mdnsTask: Result<[DiscoveredPeer], Error> = Result {
                try RustCore.discoverPeers(timeoutMs: timeoutMs)
            }
            async let bleTask: [BleLyraHint] = scanner.scanBriefly(
                duration: min(1.8, max(0.8, Double(timeoutMs) / 1000.0))
            )

            let (mdnsResult, bleHints) = await (mdnsTask, bleTask)
            let mdnsPeers: [DiscoveredPeer]
            switch mdnsResult {
            case let .success(peers):
                mdnsPeers = peers
            case let .failure(error):
                logSwiftFailure("mDNS discovery", error)
                mdnsPeers = []
            }
            let plan: RustCore.ProbePlan
            do {
                plan = try RustCore.probePlan(
                    mdns: mdnsPeers, hints: bleHints, cached: fallbackCandidates,
                    localDid: localDid, localHash: localHash
                )
            } catch {
                await MainActor.run {
                    self.isDiscovering = false
                    self.showBanner("设备发现计划生成失败", isError: true)
                }
                return
            }

            var probedPeers: [DiscoveredPeer] = []
            var evictedTargets: [String] = []
            do {
                let batch = try RustCore.probePeers(
                    targets: plan.targets,
                    deviceName: localName,
                    timeoutMs: 1500,
                    discovered: mdnsPeers,
                    cached: fallbackCandidates
                )
                probedPeers = batch.peers
                evictedTargets = batch.evictedTargets
                for failure in batch.failures {
                    logSwiftFailure("probe", failure)
                }
            } catch {
                logSwiftFailure("probe peers", error)
            }

            let finalResult: Result<[DiscoveredPeer], Error>
            if case let .failure(error) = mdnsResult,
               probedPeers.isEmpty,
               !plan.hasFallback
            {
                finalResult = .failure(error)
            } else {
                finalResult = .success(mdnsPeers + probedPeers)
            }

            await MainActor.run {
                self.isDiscovering = false
                if !evictedTargets.isEmpty {
                    let dropSet = Set(evictedTargets)
                    let droppedDids = self.peers
                        .filter { dropSet.contains($0.socketAddress) }
                        .map(\.did)
                    self.peers.removeAll { dropSet.contains($0.socketAddress) }
                    for did in droppedDids {
                        self.peerLastSeen.removeValue(forKey: did)
                    }
                    RememberedPeerStore.forgetEndpoints(evictedTargets)
                }
                switch finalResult {
                case let .success(found):
                    self.peers = mergeDiscoveredPeers(
                        existing: self.peers,
                        lastSeen: &self.peerLastSeen,
                        discovered: found,
                        ttl: mergeTtl
                    )
                    RememberedPeerStore.saveCombined(self.peers)
                    for peer in self.peers where peer.sameAccount {
                        self.service?.allowPeerIp(peer.ip)
                    }
                    if let pinned = self.pinnedPeerAddress,
                       !self.peers.contains(where: { $0.socketAddress == pinned || $0.did == pinned })
                    {
                        self.pinnedPeerAddress = nil
                    }
                    self.maybeAutoConnectClipboard()
                case let .failure(error):
                    self.showBanner("发现设备失败: \(error.localizedDescription)", isError: true)
                }
            }
        }
    }

    /// Marks the peer using `address` as `connected` and persists the stronger
    /// endpoint. Called only after a real connection succeeds.
    private func rememberConnected(address: String) {
        guard let index = peers.firstIndex(where: { $0.socketAddress == address }) else { return }
        if peers[index].source >= .connected {
            return
        }
        peers[index] = peers[index].markedConnected()
        RememberedPeerStore.saveCombined(peers)
    }

    public func selectPeer(_ peer: DiscoveredPeer) {
        pinnedPeerAddress = peer.socketAddress
        if (clipboardEnabled || notificationSync) && isServiceRunning && !userDisconnectedClipboard {
            connectClipboard(to: peer, silent: true)
        }
    }

    public func startQrLogin() {
        cancelQrLogin()
        qrState = .starting
        qrTask = Task.detached {
            do {
                let session = try RustCore.startQrLogin()
                if Task.isCancelled { return }
                await MainActor.run {
                    self.qrState = .waitingScan(
                        session: session,
                        remainingSeconds: Int(session.timeoutSecs)
                    )
                    self.startQrCountdown(session: session)
                }
                let updated = try RustCore.pollQrLogin(session: session, autoEnroll: true)
                if Task.isCancelled { return }
                await MainActor.run {
                    self.qrCountdownTask?.cancel()
                    self.qrCountdownTask = nil
                    self.accountStatus = updated
                    self.qrState = .idle
                    self.showBanner("小米账号登录成功，已自动签发设备证书", isError: false)
                    self.restartService()
                    self.refreshPeers(timeoutMs: 1800)
                }
            } catch {
                if Task.isCancelled { return }
                await MainActor.run {
                    self.qrCountdownTask?.cancel()
                    self.qrCountdownTask = nil
                    self.qrState = .failed(error.localizedDescription)
                }
            }
        }
    }

    public func cancelQrLogin() {
        qrTask?.cancel()
        qrTask = nil
        qrCountdownTask?.cancel()
        qrCountdownTask = nil
        if case .idle = qrState {
            return
        }
        qrState = .idle
    }

    public func deviceIdentityLabel(for type: UInt8) -> String {
        deviceIdentityOptions.first(where: { $0.deviceType == type })?.label ?? "类型 \(type)"
    }

    public func deviceIdentityPreview(for type: UInt8) -> String {
        deviceIdentityOptions.first(where: { $0.deviceType == type })?.phoneCardPreview ?? "类型 \(type)"
    }

    public func selectDeviceType(_ newType: UInt8) {
        let effective = (try? RustCore.setDeviceIdentity(newType)) ?? newType
        if deviceType != effective {
            deviceType = effective
        }
        let label = deviceIdentityLabel(for: effective)
        let needsEnroll = accountStatus?.loggedIn == true
            && accountStatus?.deviceType != UInt32(effective)
        guard needsEnroll else {
            showBanner("设备标识符已切换为「\(label)」，正在重启服务…", isError: false)
            restartService()
            return
        }
        isUpdatingDeviceType = true
        showBanner("正在为「\(label)」签发云端设备证书…", isError: false)
        Task.detached {
            let result = Result { try RustCore.enrollDeviceIdentity(effective, force: true) }
            await MainActor.run {
                self.isUpdatingDeviceType = false
                switch result {
                case let .success(status):
                    self.accountStatus = status
                    self.showBanner("设备标识符已切换为「\(label)」，正在重启服务…", isError: false)
                    self.restartService()
                case let .failure(error):
                    self.showBanner("切换设备标识符失败: \(error.localizedDescription)", isError: true)
                }
            }
        }
    }

    public func enrollCert(force: Bool = false) {
        let selectedType = deviceType
        Task.detached {
            let result = Result { try RustCore.enrollDeviceIdentity(selectedType, force: force) }
            await MainActor.run {
                switch result {
                case let .success(status):
                    self.accountStatus = status
                    self.showBanner("设备证书已签发/刷新", isError: false)
                    self.restartService()
                case let .failure(error):
                    self.showBanner("签发证书失败: \(error.localizedDescription)", isError: true)
                }
            }
        }
    }

    public func logout(removeCert: Bool = true) {
        Task.detached {
            let result = Result { try RustCore.logout(removeCert: removeCert) }
            await MainActor.run {
                switch result {
                case let .success(status):
                    self.accountStatus = status
                    self.showBanner("已退出小米账号并清除本地凭据", isError: false)
                    self.restartService()
                case let .failure(error):
                    self.showBanner("退出登录失败: \(error.localizedDescription)", isError: true)
                }
            }
        }
    }

    public func connectClipboard(to peer: DiscoveredPeer? = nil, silent: Bool = false) {
        guard !isMediaOpen else {
            if !silent {
                showBanner(
                    clipboardEnabled
                        ? "投屏期间剪贴板由投屏通道自动同步，退出投屏后可恢复独立连接"
                        : "当前剪贴板同步已关闭；请在退出投屏后开启",
                    isError: false
                )
            }
            return
        }
        guard let service else {
            if !silent {
                showBanner("请先启动后台服务再连接剪贴板", isError: true)
            }
            return
        }
        let targetAddr: String
        let targetLabel: String
        if let explicitPeer = peer {
            targetAddr = explicitPeer.socketAddress
            targetLabel = explicitPeer.name
        } else if let selected = selectedPeer {
            targetAddr = selected.socketAddress
            targetLabel = selected.name
        } else {
            let manual = manualPeerAddress.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !manual.isEmpty else {
                if !silent {
                    showBanner("未发现可连接的小米设备，请先刷新或填写手机 IP:端口", isError: true)
                }
                return
            }
            targetAddr = manual
            targetLabel = manual
        }

        if !silent {
            userDisconnectedClipboard = false
            applyClipboardRetry(.manualConnect)
        }
        guard !isConnectingClipboard else { return }
        isConnectingClipboard = true

        Task.detached {
            let result = Result { try service.connectClipboard(peerAddress: targetAddr) }
            await MainActor.run {
                guard self.service === service else { return }
                self.isConnectingClipboard = false
                switch result {
                case let .success(status):
                    self.serviceStatus = status
                    // A successful native connection proves this exact endpoint;
                    // remember it so a later background mDNS round for the same
                    // DID cannot replace it with a stale address.
                    if status.peerConnected {
                        self.rememberConnected(address: targetAddr)
                    }
                    self.applyClipboardRetry(.connectSucceeded)
                    if !silent {
                        self.showBanner("已连接剪贴板同步通道至 \(targetLabel)", isError: false)
                    }
                case let .failure(error):
                    self.applyClipboardRetry(.connectFailed)
                    do {
                        self.serviceStatus = try service.status()
                    } catch {
                        self.serviceStatus = nil
                        logSwiftFailure("refresh status after clipboard connect failure", error)
                    }
                    // A failed connect is often caused by a phone that rebooted
                    // or moved to a new UDP port. Refresh the cached address
                    // instead of retrying the same stale ip:port forever.
                    if !self.isMediaOpen {
                        self.refreshPeers(timeoutMs: 1500)
                    }
                    if !silent {
                        self.showBanner("连接剪贴板失败: \(error.localizedDescription)", isError: true)
                    }
                }
            }
        }
    }

    public func disconnectClipboard() {
        guard !isMediaOpen else {
            showBanner(
                clipboardEnabled
                    ? "投屏期间剪贴板由投屏通道自动同步，退出投屏后可恢复独立连接"
                    : "投屏期间剪贴板同步处于关闭状态",
                isError: false
            )
            return
        }
        userDisconnectedClipboard = true
        guard let service else { return }
        Task.detached {
            let result = Result { try service.disconnectClipboard() }
            await MainActor.run {
                guard self.service === service else { return }
                if case let .success(status) = result {
                    self.serviceStatus = status
                }
            }
        }
    }

    @discardableResult
    public func sendFiles(_ rawURLs: [URL], targetOverride: String? = nil) async -> Result<SendReport, Error> {
        let expanded = expandDroppedFileURLs(rawURLs)
        guard !expanded.isEmpty else {
            let err = RustCoreError.remote("没有可发送的常规文件")
            showBanner(err.localizedDescription, isError: true)
            return .failure(err)
        }

        isSending = true
        defer { isSending = false }

        let manual = manualPeerAddress.trimmingCharacters(in: .whitespacesAndNewlines)
        let target = targetOverride ?? selectedPeer?.socketAddress ?? (manual.isEmpty ? nil : manual)
        let paths = expanded.map(\.path)
        let req = SendFilesRequest(
            target: target,
            deviceName: deviceName,
            files: paths,
            timeoutSecs: 120,
            useAccount: useAccount
        )

        let result: Result<SendReport, Error> = await Task.detached {
            Result { try RustCore.sendFiles(req) }
        }.value

        let title: String
        if expanded.count == 1 {
            title = expanded[0].lastPathComponent
        } else {
            title = "\(expanded[0].lastPathComponent) 等 \(expanded.count) 个文件"
        }

        switch result {
        case let .success(report):
            transfers.insert(
                TransferItem(
                    direction: .outgoing,
                    title: title,
                    detail: "已发送至 \(report.peerLabel)",
                    bytes: report.totalBytes,
                    path: expanded.first?.path,
                    timestamp: Date(),
                    status: .success
                ),
                at: 0
            )
            trimHistory()
            showBanner("已发送 \(report.filesSent) 个文件至 \(report.peerLabel)", isError: false)
            customNotifications.clearTransfers(direction: "send")
            postAppNotification(
                id: "tx-done-\(UUID().uuidString.prefix(8))",
                category: .fileSend,
                title: "已发送至 \(report.peerLabel)",
                subtitle: "电脑 → 手机传输完成",
                body: "\(title)（\(ByteCountFormatter.string(fromByteCount: Int64(report.totalBytes), countStyle: .file))）",
                symbol: "arrow.up.circle.fill",
                accent: .green,
                success: true,
                action: .openTab(tab: "share")
            )
        case let .failure(error):
            transfers.insert(
                TransferItem(
                    direction: .outgoing,
                    title: title,
                    detail: "发送失败",
                    bytes: 0,
                    path: expanded.first?.path,
                    timestamp: Date(),
                    status: .failed(error.localizedDescription)
                ),
                at: 0
            )
            trimHistory()
            showBanner("发送失败: \(error.localizedDescription)", isError: true)
            customNotifications.clearTransfers(direction: "send")
            postAppNotification(
                id: "tx-fail-\(UUID().uuidString.prefix(8))",
                category: .fileSend,
                title: "文件发送失败",
                subtitle: "电脑 → 手机传输中断",
                body: "\(title)：\(error.localizedDescription)",
                symbol: "exclamationmark.triangle.fill",
                accent: .orange,
                success: false,
                action: .openTab(tab: "share")
            )
        }
        return result
    }

    private func enqueueFileReceiveNotification(path: String, filename: String, bytes: UInt64) {
        let now = ProcessInfo.processInfo.systemUptime
        do {
            let step = try RustCore.pushFileReceiveNotification(
                state: fileNotificationState,
                item: RustCore.ReceivedFileItem(path: path, filename: filename, bytes: bytes),
                now: now
            )
            fileNotificationState = step.state
            scheduleFileNotificationFlush(after: step.nextFlushDelaySecs)
        } catch {
            logSwiftFailure("coalesce file receive notification", error)
        }
    }

    private func scheduleFileNotificationFlush(after delaySecs: Double?) {
        fileNotificationFlushTask?.cancel()
        guard let delaySecs else {
            fileNotificationFlushTask = nil
            return
        }
        let delayMs = max(50, Int((delaySecs * 1000.0).rounded(.up)))
        fileNotificationFlushTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .milliseconds(delayMs))
            guard !Task.isCancelled, let self else { return }
            self.flushFileReceiveNotificationIfDue()
        }
    }

    private func flushFileReceiveNotificationIfDue() {
        let now = ProcessInfo.processInfo.systemUptime
        do {
            let step = try RustCore.pollFileReceiveNotification(
                state: fileNotificationState,
                now: now
            )
            fileNotificationState = step.state
            if let notif = step.notification {
                let eval = evaluateNotificationPrefs(category: .fileReceive)
                if eval.categoryEnabled {
                    recordNotification(
                        NotificationRecord(
                            id: notif.notificationId,
                            category: .fileReceive,
                            title: notif.title,
                            subtitle: "点击在访达中定位选中文件",
                            body: notif.body,
                            timeLabel: Self.localTimeHHMM(),
                            success: true,
                            unread: selectedTab != .notifications,
                            action: .revealFiles(paths: notif.paths, fallbackDir: notif.fallbackDir),
                            approval: nil
                        )
                    )
                    if eval.shouldShowPopup {
                        let playSound = !notif.isUpdate && eval.shouldPlaySound
                        switch notificationPrefs.style {
                        case .custom:
                            customNotifications.postFileReceived(
                                notif,
                                duration: Double(eval.effectiveDurationSecs)
                            )
                            if playSound {
                                NotificationHelper.playSound(for: notificationPrefs)
                            }
                        case .system:
                            var sysPrefs = notificationPrefs
                            if !playSound { sysPrefs.soundEnabled = false }
                            NotificationHelper.postFileReceived(notif, prefs: sysPrefs)
                        case .off:
                            break
                        }
                    }
                }
            }
            scheduleFileNotificationFlush(after: step.nextFlushDelaySecs)
        } catch {
            logSwiftFailure("flush file receive notification", error)
        }
    }

    private func revealReceivedFiles(paths: [String], fallbackDir: String) {
        guard let target = NotificationHelper.resolveRevealTarget(
            paths: paths,
            fallbackDir: fallbackDir,
            defaultInboxDir: inboxDir
        ) else {
            openInboxFolder()
            return
        }
        switch target {
        case let .selectFiles(urls):
            NSWorkspace.shared.activateFileViewerSelecting(urls)
        case let .openFolder(dirURL):
            NSWorkspace.shared.open(dirURL)
        }
    }

    public func openInboxFolder() {
        let url = URL(fileURLWithPath: inboxDir)
        if !FileManager.default.fileExists(atPath: url.path) {
            do {
                try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
            } catch {
                logSwiftFailure("create inbox folder from menu", error)
            }
        }
        NSWorkspace.shared.open(url)
    }

    public func openLogFile() {
        let logURL = FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/Logs/mcl/miconnectlite.log")
        if FileManager.default.fileExists(atPath: logURL.path) {
            NSWorkspace.shared.activateFileViewerSelecting([logURL])
        } else {
            let dir = logURL.deletingLastPathComponent()
            do {
                try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
            } catch {
                logSwiftFailure("create log folder", error)
            }
            NSWorkspace.shared.open(dir)
        }
    }

    public func showBanner(_ text: String, isError: Bool) {
        bannerMessage = text
        bannerIsError = isError
    }

    public func openGitHubRepository() {
        NSWorkspace.shared.open(AppMetadata.githubRepoURL)
    }

    public func openURL(_ url: URL) {
        NSWorkspace.shared.open(url)
    }

    func openMirrorGesturePermissionSettings() {
        var pane = "Privacy_Accessibility"
        if !AXIsProcessTrusted() {
            let prompt = ["AXTrustedCheckOptionPrompt": true] as CFDictionary
            _ = AXIsProcessTrustedWithOptions(prompt)
        } else if !CGPreflightListenEventAccess() {
            _ = CGRequestListenEventAccess()
            pane = "Privacy_ListenEvent"
        }
        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?\(pane)") {
            NSWorkspace.shared.open(url)
        }
    }

    public func openMirror(for peer: DiscoveredPeer? = nil, action: MirrorAction = .desktop, application: PhoneApplication? = nil) {
        let command = MirrorCommand(action: action, application: application)
        let device = peer ?? selectedPeer
        let target = device?.socketAddress ?? manualPeerAddress.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !target.isEmpty else {
            showBanner("请先发现或填写小米手机地址后再开启妙享桌面", isError: true)
            return
        }
        let key = device?.did ?? target
        if let existing = mirrors[key] {
            if existing.isRunning {
                send(command, to: existing, key: key)
                return
            }
            mirrors[key] = nil
        }
        guard let helperURL = resolveMirrorHelperURL() else {
            showBanner("未找到 MiConnectMirror 投屏组件", isError: true)
            return
        }
        let proc = Process()
        proc.executableURL = helperURL
        var args = ["--name", deviceName, "--label", device?.name ?? target, "--target", target, "--actions", command.line]
        if !useAccount { args.append("--no-account") }
        // The mirror helper owns the only `00150323` registration while cast
        // is open and carries clipboard traffic inside that same session.
        let syncClipboard = clipboardEnabled
            && useAccount
            && accountStatus?.certEnrolled == true
            && !userDisconnectedClipboard
        if syncClipboard { args.append("--clipboard") }
        proc.arguments = args
        let pipe = Pipe()
        _ = fcntl(pipe.fileHandleForWriting.fileDescriptor, F_SETNOSIGPIPE, 1)
        proc.standardInput = pipe
        proc.terminationHandler = { [weak self] finished in
            Task { @MainActor [weak self] in
                self?.removeMirror(finished, key: key)
            }
        }
        mirrors[key] = proc
        Task { [weak self] in
            // Notification sync uses a TYPE_PAD Mesh; a mirror registers the
            // same DID as TYPE_COMPUTER. Disconnect the receiver for the whole
            // media session and let this primary be the only Mesh.
            if let service = self?.service {
                await Task.detached {
                    do {
                        _ = try service.disconnectClipboard()
                    } catch {
                        logSwiftFailure("disconnect clipboard before mirror", error)
                    }
                    try? await Task.sleep(for: .milliseconds(80))
                }.value
                self?.isConnectingClipboard = false
            }
            guard let self, self.mirrors[key] === proc else { return }
            do {
                try proc.run()
                if self.service != nil {
                    self.startPollingLoop()
                    self.refreshStatusNow()
                }
            } catch {
                self.removeMirror(proc, key: key)
                self.showBanner("启动妙享桌面失败: \(error.localizedDescription)", isError: true)
            }
        }
    }

    private func send(_ command: MirrorCommand, to process: Process, key: String) {
        guard let pipe = process.standardInput as? Pipe else { return }
        do {
            try pipe.fileHandleForWriting.write(contentsOf: Data((command.line + "\n").utf8))
        } catch {
            removeMirror(process, key: key)
            showBanner("投屏已断开，请重新打开", isError: true)
        }
    }

    private func removeMirror(_ process: Process, key: String) {
        guard mirrors[key] === process else { return }
        mirrors[key] = nil
        if !isMediaOpen { resumeClipboardAfterMirror() }
    }

    public func syncTrustCapability() {
        let store = TrustKeyStore.default
        let activeService = service
        Task.detached {
            let cap = store.currentCapability()
            _ = activeService?.updateTrustCapability(
                rsaPubPKCS1Hex: cap.publicKeyPKCS1Hex,
                touchIdAvailable: cap.touchIdAvailable
            )
            await MainActor.run {
                self.touchIdAvailable = cap.touchIdAvailable
                self.hasLocalTrustKey = cap.hasStoredKey
            }
        }
    }

    public func resetTrustBinding() {
        TrustKeyStore.default.resetKey()
        hasLocalTrustKey = false
        syncTrustCapability()
        showBanner("已清除本地触控 ID 解锁绑定密钥", isError: false)
    }

    public func openCamera(device: DiscoveredPeer, cameraId: UInt32? = nil) {
        guard useAccount, device.sameAccount else {
            showBanner("手机相机需要同账号登录", isError: true)
            return
        }
        guard !isMirrorOpen else {
            showBanner("请先关闭秒享桌面，再打开手机相机", isError: true)
            return
        }
        let key = device.did
        if let existing = cameras[key], existing.isRunning {
            if let app = NSRunningApplication(processIdentifier: existing.processIdentifier) {
                app.activate(options: [.activateAllWindows])
                return
            }
            existing.terminate()
            cameras[key] = nil
        }
        guard let helperURL = resolveMirrorHelperURL() else {
            showBanner("未找到 MiConnectMirror 组件", isError: true)
            return
        }
        let proc = Process()
        proc.executableURL = helperURL
        let cameraArg = cameraId.map(String.init) ?? "auto"
        proc.arguments = [
            "--name", deviceName,
            "--label", device.name,
            "--target", device.socketAddress,
            "--camera", cameraArg,
        ]
        proc.terminationHandler = { [weak self] finished in
            Task { @MainActor [weak self] in
                guard let self, self.cameras[key] === finished else { return }
                self.cameras[key] = nil
                if !self.isMediaOpen {
                    self.resumeClipboardAfterMirror()
                }
            }
        }
        cameras[key] = proc
        Task { [weak self] in
            // Opening the camera registers this DID as TYPE_COMPUTER. Like
            // the mirror, first take the notification Mesh (TYPE_PAD) offline
            // and give the phone a moment to commit the offline transition;
            // otherwise the camera's association waits for the stale type to
            // expire while both primaries compete for the same route.
            if let service = self?.service {
                await Task.detached {
                    do {
                        _ = try service.disconnectClipboard()
                    } catch {
                        logSwiftFailure("disconnect clipboard before camera", error)
                    }
                    try? await Task.sleep(for: .milliseconds(80))
                }.value
            }
            guard let self, self.cameras[key] === proc else { return }
            do {
                try proc.run()
                if self.service != nil {
                    self.startPollingLoop()
                    self.refreshStatusNow()
                }
            } catch {
                self.cameras[key] = nil
                self.showBanner("打开手机相机失败: \(error.localizedDescription)", isError: true)
                if !self.isMediaOpen {
                    self.resumeClipboardAfterMirror()
                }
            }
        }
    }

    public func closeMirror() {
        for process in mirrors.values where process.isRunning { process.terminate() }
        for process in cameras.values where process.isRunning { process.terminate() }
        // Let each process's termination handler clear its own entry. Resuming
        // before the media primary has exited can create a competing Mesh and
        // make the next cast fail with status 3.
        if mirrors.values.allSatisfy({ !$0.isRunning })
            && cameras.values.allSatisfy({ !$0.isRunning })
        {
            mirrors.removeAll()
            cameras.removeAll()
            resumeClipboardAfterMirror()
        }
    }

    private func resumeClipboardAfterMirror() {
        let applyDeferredNotificationMode = mediaNotificationModeChanged
        mediaNotificationModeChanged = false
        let desiredNotificationSync = notificationSync
        applyClipboardRetry(.resumeAfterMirror)
        guard let service else { return }
        startPollingLoop()
        Task { [weak self] in
            await Task.detached {
                if applyDeferredNotificationMode {
                    _ = service.setNotificationSync(desiredNotificationSync)
                }
                // The media primary has just disappeared. Give the phone a
                // moment to persist its offline transition and for the
                // receiver's old connection status to settle before creating
                // one fresh Mesh.
                try? await Task.sleep(for: .milliseconds(1100))
            }.value
            guard let self, !self.isMediaOpen else { return }
            let status = await Task.detached {
                try? service.status()
            }.value
            if let status {
                self.serviceStatus = status
            }
            self.isConnectingClipboard = false
            self.maybeAutoConnectClipboard()
        }
    }

    private func resolveMirrorHelperURL() -> URL? {
        var candidates: [URL] = []
        if let exeURL = Bundle.main.executableURL {
            candidates.append(exeURL.deletingLastPathComponent().appendingPathComponent("MiConnectMirror"))
        }
        if let arg0 = CommandLine.arguments.first, !arg0.isEmpty {
            let argURL = URL(fileURLWithPath: arg0).standardizedFileURL
            candidates.append(argURL.deletingLastPathComponent().appendingPathComponent("MiConnectMirror"))
        }
        return candidates.first { FileManager.default.isExecutableFile(atPath: $0.path) }
    }

    public func checkForUpdates() {
        checkForUpdates(automatically: false)
    }

    private func checkForUpdatesIfDue() {
        guard Bundle.main.bundleURL.pathExtension == "app", Date() >= nextUpdateCheck else { return }
        checkForUpdates(automatically: true)
    }

    private func checkForUpdates(automatically: Bool) {
        guard updateState != .checking else { return }
        let now = Date()
        UserDefaults.standard.set(now, forKey: Keys.lastUpdateCheck)
        nextUpdateCheck = now.addingTimeInterval(Self.updateCheckInterval)
        let version = appVersion
        updateState = .checking
        Task { [weak self] in
            let result = await UpdateChecker.checkLatestRelease(currentVersion: version)
            guard let self else { return }
            self.updateState = result
            if automatically, self.notificationStyle != .off,
               case let .updateAvailable(latest, _, _) = result,
               UserDefaults.standard.string(forKey: Keys.lastNotifiedRelease) != latest
            {
                UserDefaults.standard.set(latest, forKey: Keys.lastNotifiedRelease)
                self.dispatchGeneralNotification(
                    title: "MiConnectLite 有新版本",
                    body: "版本 \(latest) 已发布，可前往设置下载。",
                    symbol: "arrow.down.app.fill",
                    accent: .accent
                )
            }
        }
    }

    public var canStartAtLogin: Bool {
        Bundle.main.bundleURL.pathExtension == "app"
    }

    public func refreshLoginItemStatus() {
        guard canStartAtLogin else { return }
        let status = SMAppService.mainApp.status
        loginItemNeedsApproval = status == .requiresApproval
        startsAtLogin = status == .enabled || loginItemNeedsApproval
    }

    public func setStartsAtLogin(_ enabled: Bool) {
        guard canStartAtLogin else { return }
        loginItemError = nil
        let item = SMAppService.mainApp
        do {
            if enabled {
                try item.register()
            } else {
                try item.unregister()
            }
        } catch {
            loginItemError = "无法更改登录项：\(error.localizedDescription)"
        }
        refreshLoginItemStatus()
    }

    public func openLoginItemSettings() {
        SMAppService.openSystemSettingsLoginItems()
    }

    private func maybeAutoConnectClipboard() {
        let conditions = ClipboardAutoConnectConditions(
            clipboardEnabled: clipboardEnabled,
            notificationSync: notificationSync,
            serviceRunning: isServiceRunning,
            // Media owns its primary while open. Never let the receiver create
            // a second 00150323 registration for the same DID.
            mirrorOpen: isMediaOpen,
            connectingClipboard: isConnectingClipboard,
            userDisconnected: userDisconnectedClipboard,
            useAccount: useAccount,
            certEnrolled: accountStatus?.certEnrolled == true,
            clipboardActive: serviceStatus?.clipboardActive == true,
            meshSynced: serviceStatus?.meshSynced == true
        )
        do {
            guard try RustCore.shouldAutoConnectClipboard(
                state: clipboardRetry, conditions: conditions
            ) else {
                return
            }
        } catch {
            logSwiftFailure("evaluate clipboard auto-connect policy", error)
            return
        }
        if let peer = selectedPeer, peer.sameAccount {
            connectClipboard(to: peer, silent: true)
        }
    }

    private func startQrCountdown(session: QrLoginSession) {
        qrCountdownTask?.cancel()
        qrCountdownTask = Task { [weak self] in
            var remaining = Int(session.timeoutSecs)
            while !Task.isCancelled && remaining > 0 {
                try? await Task.sleep(for: .seconds(1))
                if Task.isCancelled { return }
                remaining -= 1
                guard let self else { return }
                if case .waitingScan(let active, _) = self.qrState, active.lpUrl == session.lpUrl {
                    self.qrState = .waitingScan(session: active, remainingSeconds: max(0, remaining))
                } else {
                    return
                }
            }
        }
    }

    private func pollLocalPasteboardIfNeeded(service: ManagedNativeService, status: ServiceStatus) {
        guard clipboardEnabled, status.running, status.meshSynced || status.peerConnected else {
            return
        }
        let pb = NSPasteboard.general
        let currentCount = pb.changeCount
        guard currentCount != lastPasteboardChangeCount else {
            return
        }
        lastPasteboardChangeCount = currentCount
        if let types = pb.types,
           RustCore.hasSensitivePasteboardType(types.map(\.rawValue))
        {
            return
        }
        guard let text = pb.string(forType: .string), !text.isEmpty else {
            return
        }
        Task.detached {
            do {
                try service.pushClipboardText(text)
            } catch {
                logSwiftFailure("push clipboard text", error)
            }
        }
    }

    private func applyRemoteClipboardToPasteboard(_ text: String) {
        guard !text.isEmpty else { return }
        let pb = NSPasteboard.general
        pb.clearContents()
        pb.setString(text, forType: .string)
        lastPasteboardChangeCount = pb.changeCount
    }

    public func refreshStatusNow() {
        Task { [weak self] in
            await self?.pollServiceTick(forceSnapshot: true)
        }
    }

    private func startPollingLoop() {
        pollTask?.cancel()
        pollTask = Task { [weak self] in
            while !Task.isCancelled {
                guard let self else { return }
                let delayMs: Int
                if self.isMediaOpen {
                    delayMs = 100
                } else if self.isPopoverVisible || self.isSending || self.isConnectingClipboard {
                    delayMs = 400
                } else if (self.clipboardEnabled || self.notificationSync)
                    && (self.serviceStatus?.meshSynced == true || self.serviceStatus?.peerConnected == true)
                {
                    delayMs = 1500
                } else {
                    delayMs = 4000
                }
                try? await Task.sleep(for: .milliseconds(delayMs))
                if Task.isCancelled { return }
                self.checkForUpdatesIfDue()
                await self.pollServiceTick(forceSnapshot: false)
            }
        }
    }

    private func pollServiceTick(forceSnapshot: Bool) async {
        guard let activeService = self.service else { return }
        let seq = activeService.eventSequence()
        let needsSnapshot = forceSnapshot
            || self.isPopoverVisible
            || self.serviceStatus == nil
            || seq != self.lastObservedEventSeq

        if needsSnapshot {
            let snapshot: (ServiceStatus?, [NativeEvent]) = await Task.detached {
                let st: ServiceStatus?
                do {
                    st = try activeService.status()
                } catch {
                    logSwiftFailure("service status snapshot", error)
                    st = nil
                }
                let evs: [NativeEvent]
                do {
                    evs = try activeService.pollEvents()
                } catch {
                    print("<- Swift pollEvents decode error: \(error)")
                    evs = []
                }
                return (st, evs)
            }.value
            self.lastObservedEventSeq = seq

            if let status = snapshot.0 {
                if self.serviceStatus != status {
                    self.serviceStatus = status
                }
                if let err = status.lastError, !err.isEmpty, err != self.lastObservedServiceError {
                    self.lastObservedServiceError = err
                    self.showBanner("传输/剪贴板异常: \(err)", isError: true)
                }
                self.pollLocalPasteboardIfNeeded(service: activeService, status: status)
            }
            for event in snapshot.1 {
                self.handleNativeEvent(event)
            }
        } else if let status = self.serviceStatus {
            self.pollLocalPasteboardIfNeeded(service: activeService, status: status)
        }

        self.maybeAutoConnectClipboard()

        // A cached peer is not a fresh peer: the phone can reboot or switch
        // Wi-Fi and keep its old IP:port in the remembered list. Refresh
        // periodically while no Mesh is synced (but never probe alongside an
        // active media primary that owns the same DID route).
        if self.serviceStatus?.meshSynced != true
            && !self.isMediaOpen
            && !self.isDiscovering
            && Date().timeIntervalSince(self.lastBackgroundPeerRefreshAt) >= 60
        {
            self.lastBackgroundPeerRefreshAt = Date()
            self.refreshPeers(timeoutMs: 1600)
        }
    }

    private static func localTimeHHMM() -> String {
        let formatter = DateFormatter()
        formatter.dateFormat = "HH:mm"
        return formatter.string(from: Date())
    }

    private func peerDisplayName(for did: String) -> String {
        if let match = peers.first(where: { $0.did.caseInsensitiveCompare(did) == .orderedSame }),
           !match.name.isEmpty
        {
            return match.name
        }
        return did.isEmpty ? "小米设备" : did
    }

    private func evaluateNotificationPrefs(category: NotificationCategory) -> NotificationEvaluation {
        do {
            return try RustCore.evaluateNotification(prefs: notificationPrefs, category: category)
        } catch {
            logSwiftFailure("evaluate notification preferences", error)
            return NotificationEvaluation(
                categoryEnabled: true,
                shouldShowPopup: notificationPrefs.style != .off,
                shouldPlaySound: notificationPrefs.soundEnabled,
                effectiveDurationSecs: NotificationPreferences.defaultDurationSecs,
                macosSoundName: nil,
                customSoundPath: notificationPrefs.customSoundPath
            )
        }
    }

    private func applyNotificationHistoryStep(_ operation: String, _ call: () throws -> NotificationHistoryStep) {
        do {
            let step = try call()
            notificationHistory = step.history
            unreadNotificationCount = step.unreadCount
        } catch {
            logSwiftFailure(operation, error)
        }
    }

    private func recordNotification(_ record: NotificationRecord) {
        applyNotificationHistoryStep("record notification history") {
            try RustCore.recordNotificationHistory(history: notificationHistory, item: record)
        }
    }

    public func markNotificationsRead() {
        guard unreadNotificationCount > 0 else { return }
        applyNotificationHistoryStep("mark notifications read") {
            try RustCore.markAllNotificationsRead(history: notificationHistory)
        }
    }

    public func clearResolvedNotifications() {
        applyNotificationHistoryStep("clear resolved notifications") {
            try RustCore.clearResolvedNotifications(history: notificationHistory)
        }
    }

    public func removeNotificationHistoryItem(id: String) {
        applyNotificationHistoryStep("remove notification history item") {
            try RustCore.removeNotificationHistoryItem(history: notificationHistory, id: id)
        }
    }

    public func previewNotificationSound() {
        var previewPrefs = notificationPrefs
        previewPrefs.soundEnabled = true
        NotificationHelper.playSound(for: previewPrefs)
    }

    public func chooseCustomSoundFile() {
        let panel = NSOpenPanel()
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        panel.allowedContentTypes = [.audio]
        panel.prompt = "选择提示音"
        NSApp.activate(ignoringOtherApps: true)
        if panel.runModal() == .OK, let url = panel.url {
            notificationPrefs.sound = .customFile(url.path)
            notificationPrefs.soundEnabled = true
            NotificationHelper.playSound(for: notificationPrefs)
        }
    }

    public func adjustNotificationDuration(by delta: Int) {
        let current = Int(notificationPrefs.durationSecs)
        let clamped = min(
            max(current + delta, Int(NotificationPreferences.minDurationSecs)),
            Int(NotificationPreferences.maxDurationSecs)
        )
        notificationPrefs.durationSecs = UInt16(clamped)
    }

    public func setNotificationDuration(_ secs: UInt16) {
        notificationPrefs.durationSecs = secs
    }

    public func resetNotificationDuration() {
        notificationPrefs.durationSecs = NotificationPreferences.defaultDurationSecs
    }

    public func respondFileOffer(offerId: UInt64, accept: Bool) {
        service?.respondFileOffer(offerId: offerId, accept: accept)
        customNotifications.dismiss(id: "offer-\(offerId)")
        if let step = try? RustCore.resolveNotificationApproval(
            history: notificationHistory,
            offerId: offerId,
            accepted: accept
        ) {
            notificationHistory = step.history
            unreadNotificationCount = step.unreadCount
        }
        showBanner(accept ? "已接受传入文件传输" : "已拒绝传入文件传输", isError: !accept)
    }

    private func copyTextFromNotification(_ text: String) {
        applyRemoteClipboardToPasteboard(text)
        selectedTab = .clipboard
        showBanner("已复制剪贴板内容", isError: false)
    }

    private func openTabFromNotification(_ tab: String) {
        switch tab {
        case "clipboard": selectedTab = .clipboard
        case "notifications": selectedTab = .notifications
        case "account": selectedTab = .account
        case "settings": selectedTab = .settings
        default: selectedTab = .transfer
        }
        NSApp.activate(ignoringOtherApps: true)
    }

    public func executeNotificationAction(_ action: NotificationAction) {
        switch action {
        case let .revealFiles(paths, fallbackDir):
            revealReceivedFiles(paths: paths, fallbackDir: fallbackDir)
        case let .openPhoneApp(peerDid, _, packageName, appName):
            let target = PhoneApplication(peerDid: peerDid, package: packageName, name: appName)
            guard notificationSync, useAccount else {
                showBanner("请先启用并登录小米账号通知同步", isError: true)
                return
            }
            guard let peer = peers.first(where: { $0.sameAccount && $0.did == target.peerDid }) else {
                showBanner("未找到对应手机，正在重新扫描…", isError: true)
                refreshPeers()
                return
            }
            openMirror(for: peer, action: .application, application: target)
        case let .copyClipboardText(text):
            copyTextFromNotification(text)
        case let .openTab(tab):
            openTabFromNotification(tab)
        case .approveTransfer:
            selectedTab = .notifications
        }
    }

    private func customAction(from action: NotificationAction?) -> CustomNotificationAction {
        guard let action else { return .none }
        switch action {
        case let .revealFiles(paths, fallbackDir):
            return .revealFiles(paths: paths, fallbackDir: fallbackDir)
        case let .openPhoneApp(peerDid, _, packageName, appName):
            return .openPhoneApp(PhoneApplication(peerDid: peerDid, package: packageName, name: appName))
        case let .copyClipboardText(text):
            return .copyClipboardText(text)
        case let .openTab(tab):
            return .openTab(tab)
        case let .approveTransfer(offerId):
            return .approveTransfer(offerId: offerId)
        }
    }

    private func postAppNotification(
        id: String,
        category: NotificationCategory,
        title: String,
        subtitle: String? = nil,
        body: String,
        symbol: String? = nil,
        accent: CustomNoticeAccent = .accent,
        success: Bool = false,
        silent: Bool = false,
        action: NotificationAction? = nil
    ) {
        let eval = evaluateNotificationPrefs(category: category)
        guard eval.categoryEnabled else { return }

        recordNotification(
            NotificationRecord(
                id: id,
                category: category,
                title: title,
                subtitle: subtitle,
                body: body,
                timeLabel: Self.localTimeHHMM(),
                success: success,
                unread: selectedTab != .notifications,
                action: action,
                approval: nil
            )
        )
        guard eval.shouldShowPopup else { return }

        let playSound = !silent && eval.shouldPlaySound
        switch notificationPrefs.style {
        case .custom:
            customNotifications.postInfo(
                id: id,
                categoryLabel: category.label,
                title: title,
                subtitle: subtitle,
                body: body,
                symbol: symbol ?? category.symbol,
                accent: accent,
                action: customAction(from: action),
                duration: Double(eval.effectiveDurationSecs)
            )
            if playSound {
                NotificationHelper.playSound(for: notificationPrefs)
            }
        case .system:
            var userInfo: [AnyHashable: Any] = [:]
            switch action {
            case let .revealFiles(paths, fallbackDir):
                userInfo[NotificationHelper.fileReceivePathsKey] = paths
                userInfo[NotificationHelper.fileReceiveFallbackDirKey] = fallbackDir
            case let .copyClipboardText(text):
                userInfo[NotificationHelper.copyClipboardTextKey] = text
            case let .openTab(tab):
                userInfo[NotificationHelper.openTabKey] = tab
            case .openPhoneApp, .approveTransfer, .none:
                break
            }
            NotificationHelper.post(
                title: title,
                subtitle: subtitle,
                body: body,
                prefs: notificationPrefs,
                silent: !playSound,
                userInfo: userInfo,
                identifier: id
            )
        case .off:
            break
        }
    }

    private func dispatchGeneralNotification(
        title: String,
        body: String,
        symbol: String = "checkmark.circle.fill",
        accent: CustomNoticeAccent = .accent
    ) {
        postAppNotification(
            id: "sys-\(UUID().uuidString.prefix(8))",
            category: .system,
            title: title,
            body: body,
            symbol: symbol,
            accent: accent
        )
    }

    private func handleNativeEvent(_ event: NativeEvent) {
        switch event {
        case let .fileTransferProgress(transferId, direction, filename, transferredBytes, totalBytes, bytesPerSec):
            let category: NotificationCategory = direction == "send" ? .fileSend : .fileReceive
            let eval = evaluateNotificationPrefs(category: category)
            if notificationPrefs.style == .custom, eval.shouldShowPopup {
                customNotifications.upsertTransferProgress(
                    transferId: transferId,
                    direction: direction,
                    filename: filename,
                    transferredBytes: transferredBytes,
                    totalBytes: totalBytes,
                    bytesPerSec: bytesPerSec
                )
            }
        case let .fileTransferApprovalRequested(offerId, peerDid, senderName, fileCount, totalBytes, summary):
            let sender = senderName.isEmpty ? peerDisplayName(for: peerDid) : senderName
            let sizeText = ByteCountFormatter.string(fromByteCount: Int64(totalBytes), countStyle: .file)
            let title = "\(sender) 请求发送文件"
            let subtitle = "需要电脑端批准（共 \(fileCount) 项）"
            let body = "\(summary)（\(sizeText)）"
            recordNotification(
                NotificationRecord(
                    id: "offer-\(offerId)",
                    category: .fileApproval,
                    title: title,
                    subtitle: subtitle,
                    body: body,
                    timeLabel: Self.localTimeHHMM(),
                    success: false,
                    unread: selectedTab != .notifications,
                    action: .approveTransfer(offerId: offerId),
                    approval: .pending
                )
            )
            customNotifications.postApproval(
                offerId: offerId,
                title: title,
                subtitle: subtitle,
                body: body
            )
            let approvalEval = evaluateNotificationPrefs(category: .fileApproval)
            if approvalEval.shouldPlaySound {
                NotificationHelper.playSound(for: notificationPrefs)
            }
            if notificationPrefs.style == .system {
                NotificationHelper.post(
                    title: title,
                    subtitle: "点击打开通知列表批准或拒绝",
                    body: body,
                    prefs: notificationPrefs,
                    silent: true,
                    userInfo: [NotificationHelper.openTabKey: "notifications"],
                    identifier: "offer-\(offerId)"
                )
            }
        case let .fileReceived(streamId, path, filename, bytes, _):
            customNotifications.clearTransferProgress(id: "rx-\(streamId)")
            transfers.insert(
                TransferItem(
                    direction: .incoming,
                    title: filename,
                    detail: "已保存至接收目录",
                    bytes: bytes,
                    path: path,
                    timestamp: Date(),
                    status: .success
                ),
                at: 0
            )
            trimHistory()
            if evaluateNotificationPrefs(category: .fileReceive).categoryEnabled {
                enqueueFileReceiveNotification(path: path, filename: filename, bytes: bytes)
            }
        case let .fileReceiveFailed(streamId, error):
            customNotifications.clearTransferProgress(id: "rx-\(streamId)")
            transfers.insert(
                TransferItem(
                    direction: .incoming,
                    title: streamId == 0 ? "接收通道" : "流 #\(streamId)",
                    detail: "接收失败",
                    bytes: 0,
                    path: nil,
                    timestamp: Date(),
                    status: .failed(error)
                ),
                at: 0
            )
            trimHistory()
            showBanner("接收文件失败: \(error)", isError: true)
            postAppNotification(
                id: "rx-fail-\(streamId)-\(UUID().uuidString.prefix(6))",
                category: .fileReceive,
                title: "文件接收失败",
                subtitle: "手机 → 电脑传输中断",
                body: error,
                symbol: "exclamationmark.triangle.fill",
                accent: .orange,
                success: false,
                action: .openTab(tab: "share")
            )
        case let .notificationSyncState(state, count, message):
            if state == "active" { refreshNotificationPermission() }
            notificationStatus = switch state {
            case "active": count > 0 ? "手机已确认订阅 \(count) 个应用" : "手机未确认任何应用，请检查订阅名单 JSON 或在手机上确认授权"
            case "subscribing": "正在订阅手机通知…"
            case "disabled", "waiting_mesh": "等待同账号手机连接"
            default: message
            }
        case let .phoneNotification(peerDid, package, name, title, content, verifyCode):
            guard notificationSync, useAccount else { return }
            let trimmedCode = verifyCode?.trimmingCharacters(in: .whitespacesAndNewlines)
            let copiedCode = (trimmedCode?.isEmpty == false) ? trimmedCode : nil
            if let copiedCode {
                applyRemoteClipboardToPasteboard(copiedCode)
                clipboardLogs.insert(
                    ClipboardLogItem(
                        direction: .incoming,
                        summary: "短信验证码已自动复制",
                        detail: copiedCode,
                        timestamp: Date()
                    ),
                    at: 0
                )
                trimHistory()
            }
            let appLabel = name.isEmpty || name == package ? nil : name
            let subtitle: String? = if let copiedCode {
                appLabel.map { "\($0) · 验证码 \(copiedCode) 已复制" } ?? "验证码 \(copiedCode) 已复制"
            } else if let appLabel, appLabel != title {
                appLabel
            } else {
                nil
            }
            let target = PhoneApplication(peerDid: peerDid, package: package, name: name)
            let displayTitle = title.isEmpty ? (target.name.isEmpty ? "手机通知" : target.name) : title
            let recordId = "phone-\(peerDid)-\(package)-\(UUID().uuidString.prefix(8))"
            let eval = evaluateNotificationPrefs(category: .phoneMessage)
            if eval.categoryEnabled {
                recordNotification(
                    NotificationRecord(
                        id: recordId,
                        category: .phoneMessage,
                        title: displayTitle,
                        subtitle: subtitle,
                        body: content,
                        timeLabel: Self.localTimeHHMM(),
                        success: false,
                        unread: selectedTab != .notifications,
                        action: .openPhoneApp(
                            peerDid: peerDid,
                            peerAddr: "",
                            packageName: package,
                            appName: name
                        ),
                        approval: nil
                    )
                )
                if eval.shouldShowPopup {
                    switch notificationPrefs.style {
                    case .custom:
                        customNotifications.postPhoneNotification(
                            id: recordId,
                            target: target,
                            title: title,
                            subtitle: subtitle,
                            body: content,
                            duration: Double(eval.effectiveDurationSecs)
                        )
                        if eval.shouldPlaySound {
                            NotificationHelper.playSound(for: notificationPrefs)
                        }
                    case .system:
                        var sysPrefs = notificationPrefs
                        if !eval.shouldPlaySound { sysPrefs.soundEnabled = false }
                        phoneNotifications.post(
                            target: target,
                            title: title,
                            subtitle: subtitle,
                            body: content,
                            prefs: sysPrefs
                        )
                    case .off:
                        break
                    }
                }
            }
        case let .clipboardReceived(sourceDid, preview, charCount, text):
            applyRemoteClipboardToPasteboard(text)
            clipboardLogs.insert(
                ClipboardLogItem(
                    direction: .incoming,
                    summary: "来自 \(sourceDid)（\(charCount) 字）",
                    detail: preview,
                    timestamp: Date()
                ),
                at: 0
            )
            trimHistory()
            let peerLabel = peerDisplayName(for: sourceDid)
            postAppNotification(
                id: "clip-rx-\(UUID().uuidString.prefix(8))",
                category: .clipboard,
                title: "收到剪贴板 · \(peerLabel)",
                subtitle: "共 \(charCount) 字 · 点击复制并查看",
                body: preview,
                symbol: "doc.on.clipboard.fill",
                accent: .green,
                success: true,
                action: .copyClipboardText(text: text)
            )
        case let .clipboardSent(sequence, channel, preview):
            let detail = preview.isEmpty ? "已推送本地剪贴板更新" : preview
            clipboardLogs.insert(
                ClipboardLogItem(
                    direction: .outgoing,
                    summary: "同步至手机（\(channel) #\(sequence)）",
                    detail: detail,
                    timestamp: Date()
                ),
                at: 0
            )
            trimHistory()
            postAppNotification(
                id: "clip-tx-\(sequence)-\(UUID().uuidString.prefix(6))",
                category: .clipboard,
                title: "剪贴板已同步至手机",
                subtitle: "点击复制该条内容",
                body: detail,
                symbol: "doc.on.clipboard.fill",
                accent: .accent,
                success: false,
                action: .copyClipboardText(text: detail)
            )
        case .meshSynced, .serverStarted, .unknown:
            break
        case let .trustAuthRequest(requestId, operation, peerDid, payloadHex):
            handleTrustAuthRequest(
                requestId: requestId,
                operation: operation,
                peerDid: peerDid,
                payloadHex: payloadHex
            )
        case let .peerConnected(peerDid, peerAddr, sameAccount, deviceType):
            upsertObservedPeer(
                did: peerDid,
                socketAddress: peerAddr,
                sameAccount: sameAccount,
                deviceType: deviceType
            )
            let now = Date()
            let dup = lastConnectionNotice.map {
                $0.did.caseInsensitiveCompare(peerDid) == .orderedSame
                    && $0.connected
                    && now.timeIntervalSince($0.at) < 2.0
            } ?? false
            if !dup {
                lastConnectionNotice = (peerDid, true, now)
                let peerLabel = peerDisplayName(for: peerDid)
                postAppNotification(
                    id: "conn-up-\(peerDid)-\(UUID().uuidString.prefix(6))",
                    category: .connection,
                    title: "设备已连接 · \(peerLabel)",
                    subtitle: sameAccount ? "同账号设备已连上" : "局域网设备已连上",
                    body: "设备 ID：\(peerDid)，点击查看设备列表",
                    symbol: "iphone.radiowaves.left.and.right",
                    accent: .green,
                    success: true,
                    action: .openTab(tab: "share")
                )
            }
        case let .eventsDropped(count):
            print("<- Swift event queue dropped \(count) older event(s)")
            showBanner("事件队列积压：已丢弃 \(count) 条旧事件，请查看日志或重试", isError: true)
        case let .peerDisconnected(peerDid):
            applyClipboardRetry(.peerDisconnected)
            maybeAutoConnectClipboard()
            let now = Date()
            let dup = lastConnectionNotice.map {
                $0.did.caseInsensitiveCompare(peerDid) == .orderedSame
                    && !$0.connected
                    && now.timeIntervalSince($0.at) < 2.0
            } ?? false
            if !dup {
                lastConnectionNotice = (peerDid, false, now)
                let peerLabel = peerDisplayName(for: peerDid)
                postAppNotification(
                    id: "conn-down-\(peerDid)-\(UUID().uuidString.prefix(6))",
                    category: .connection,
                    title: "设备已断开 · \(peerLabel)",
                    subtitle: "远端连接已断开",
                    body: "设备 ID：\(peerDid)，点击前往互传页检查状态",
                    symbol: "iphone.slash",
                    accent: .orange,
                    success: false,
                    action: .openTab(tab: "share")
                )
            }
            if !isMediaOpen {
                refreshPeers(timeoutMs: 1500)
            }
        }
    }

    /// After sleep the phone may have changed networks and its cached UDP
    /// endpoint is stale. Refresh discovery and force a status snapshot instead
    /// of waiting for the next ordinary polling tick.
    private func handleSystemWake() {
        guard isServiceRunning else { return }
        lastBackgroundPeerRefreshAt = Date()
        refreshStatusNow()
        if !isMediaOpen {
            refreshPeers(timeoutMs: 1800)
        }
    }

    private func handleTrustAuthRequest(
        requestId: UInt64,
        operation: String,
        peerDid: String,
        payloadHex: String
    ) {
        guard let activeService = service else { return }
        let store = TrustKeyStore.default
        let targetName = peers.first(where: { $0.did == peerDid })?.name ?? "小米手机"
        print("-> Swift TrustAuthRequest id=\(requestId) op=\(operation)")

        if operation == "bind" {
            Task.detached {
                do {
                    let pubHex = try store.ensureKeyPairAndExportPublicKeyHex()
                    let cap = store.currentCapability()
                    _ = activeService.updateTrustCapability(
                        rsaPubPKCS1Hex: pubHex,
                        touchIdAvailable: cap.touchIdAvailable
                    )
                    _ = activeService.submitTrustResponse(
                        requestId: requestId,
                        ok: true,
                        dataHex: pubHex,
                        errorCode: 0
                    )
                    print("-> Swift TrustAuthRequest bind key ready id=\(requestId)")
                    await MainActor.run {
                        self.touchIdAvailable = cap.touchIdAvailable
                        self.hasLocalTrustKey = true
                        self.showBanner("正在与 \(targetName) 建立触控 ID 解锁绑定，请在手机上确认", isError: false)
                    }
                } catch {
                    print("<- Swift TrustAuthRequest bind failed id=\(requestId) err=\(error)")
                    _ = activeService.submitTrustResponse(
                        requestId: requestId,
                        ok: false,
                        dataHex: "",
                        errorCode: 1
                    )
                    await MainActor.run {
                        self.showBanner("生成触控 ID 信任密钥失败: \(error.localizedDescription)", isError: true)
                    }
                }
            }
        } else if operation == "auth" {
            Task.detached {
                let reason = "解锁 \(targetName) 以便开启妙享桌面"
                let result = await store.authenticateAndSign(payloadHex: payloadHex, reason: reason)
                switch result {
                case let .success(sigHex):
                    print("-> Swift TrustAuthRequest TouchID sign ok id=\(requestId)")
                    _ = activeService.submitTrustResponse(
                        requestId: requestId,
                        ok: true,
                        dataHex: sigHex,
                        errorCode: 0
                    )
                case let .failure(failure):
                    print("<- Swift TrustAuthRequest TouchID sign failed id=\(requestId) failure=\(failure)")
                    _ = activeService.submitTrustResponse(
                        requestId: requestId,
                        ok: false,
                        dataHex: "",
                        errorCode: failure.wireErrorCode
                    )
                    await MainActor.run {
                        if failure == .biometryChanged {
                            self.hasLocalTrustKey = false
                            self.syncTrustCapability()
                            self.showBanner("检测到系统指纹变更，已重置绑定，请重新绑定手机", isError: true)
                        }
                    }
                }
            }
        }
    }

    private func upsertObservedPeer(
        did: String,
        socketAddress: String,
        sameAccount: Bool,
        deviceType: UInt8? = nil
    ) {
        guard !did.isEmpty else { return }
        let parts = socketAddress.split(separator: ":", maxSplits: 1)
        let observedIP = parts.count == 2 ? String(parts[0]) : nil
        if sameAccount, let observedIP, !observedIP.isEmpty {
            service?.allowPeerIp(observedIP)
        }
        // `PeerConnected` from an inbound phone-initiated Hello carries the
        // phone's ephemeral UDP source port, NOT its Lyra mDNS listening port.
        // Never overwrite a discovered listening port with `socketAddress`.
        // Conversely, if the phone is now connecting from a DIFFERENT IP than
        // our cached entry, the cached IP is stale (DHCP changed) — evict it
        // immediately instead of re-inserting a dead address into `self.peers`.
        if let observedIP, !observedIP.isEmpty {
            let hasStaleLive = peers.contains {
                $0.did.caseInsensitiveCompare(did) == .orderedSame && $0.ip != observedIP
            }
            if hasStaleLive {
                peers.removeAll {
                    $0.did.caseInsensitiveCompare(did) == .orderedSame && $0.ip != observedIP
                }
                peerLastSeen.removeValue(forKey: did)
            }
            RememberedPeerStore.forgetStaleIP(did: did, observedIP: observedIP)
        }
        if var existing = peers.first(where: { $0.did.caseInsensitiveCompare(did) == .orderedSame })
            ?? RememberedPeerStore.loadCombined().first(where: {
                $0.did.caseInsensitiveCompare(did) == .orderedSame
            })
        {
            if let observedIP, !observedIP.isEmpty, observedIP != existing.ip {
                if !isMediaOpen {
                    refreshPeers(timeoutMs: 1500)
                }
                return
            }
            if let deviceType, existing.deviceType == nil {
                existing.deviceType = deviceType
            }
            peerLastSeen[did] = Date()
            peers = mergeDiscoveredPeers(
                existing: peers,
                lastSeen: &peerLastSeen,
                discovered: [existing]
            )
            maybeAutoConnectClipboard()
            return
        }
        if !isMediaOpen {
            refreshPeers(timeoutMs: 1500)
        }
    }

    private func trimHistory() {
        if transfers.count > 50 {
            transfers.removeLast(transfers.count - 50)
        }
        if clipboardLogs.count > 50 {
            clipboardLogs.removeLast(clipboardLogs.count - 50)
        }
    }
}
