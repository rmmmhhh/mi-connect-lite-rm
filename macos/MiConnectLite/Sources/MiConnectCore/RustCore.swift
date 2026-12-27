import CMiConnectFFI
import Foundation

public enum RustCoreError: LocalizedError, Sendable {
    case nullPointer
    case invalidUtf8
    case decodeFailed(String)
    case remote(String)

    public var errorDescription: String? {
        switch self {
        case .nullPointer:
            return "Rust FFI 返回了空指针"
        case .invalidUtf8:
            return "Rust FFI 返回了无效的 UTF-8 数据"
        case let .decodeFailed(reason):
            return "解析 Rust FFI 响应失败: \(reason)"
        case let .remote(message):
            return message
        }
    }
}

private struct Envelope<T: Decodable>: Decodable {
    let ok: T?
    let error: String?
}

public struct AccountStatus: Codable, Sendable, Equatable {
    public let loggedIn: Bool
    public let source: String
    public let userIdMasked: String?
    public let uidHashHex: String
    public let certEnrolled: Bool
    public let deviceType: UInt32?
    public let didShort: String?
    public let didLong: String?
    public let accountPath: String
    public let certPath: String

    enum CodingKeys: String, CodingKey {
        case loggedIn = "logged_in"
        case source
        case userIdMasked = "user_id_masked"
        case uidHashHex = "uid_hash_hex"
        case certEnrolled = "cert_enrolled"
        case deviceType = "device_type"
        case didShort = "did_short"
        case didLong = "did_long"
        case accountPath = "account_path"
        case certPath = "cert_path"
    }
}

public struct QrLoginSession: Codable, Sendable, Equatable {
    public let loginUrl: String
    public let qrImageUrl: String
    public let lpUrl: String
    public let qrTips: String
    public let timeoutSecs: UInt64

    enum CodingKeys: String, CodingKey {
        case loginUrl = "login_url"
        case qrImageUrl = "qr_image_url"
        case lpUrl = "lp_url"
        case qrTips = "qr_tips"
        case timeoutSecs = "timeout_secs"
    }
}

/// How a peer endpoint was obtained; see the Rust `PeerSource` policy.
public enum PeerSource: String, Codable, Sendable, Comparable {
    /// Ordinary mDNS/BLE discovery.
    case discovery
    /// A manually entered address confirmed by a `Hello` probe.
    case manual
    /// A peer that accepted a connection at this address.
    case connected

    public static func < (lhs: PeerSource, rhs: PeerSource) -> Bool {
        lhs.rank < rhs.rank
    }

    private var rank: Int {
        switch self {
        case .discovery: 0
        case .manual: 1
        case .connected: 2
        }
    }
}

public struct DiscoveredPeer: Codable, Sendable, Equatable, Identifiable {
    public let did: String
    public let name: String
    public let ip: String
    public let port: UInt16
    public let uidHashHex: String
    public let sameAccount: Bool
    /// Optional Lyra device type (`4`, `13..=17`, `21` for computers).
    public var deviceType: UInt8?
    /// Where this endpoint came from. Discovery peers decode to `.discovery`.
    public var source: PeerSource

    public var id: String { "\(did)-\(ip)-\(port)" }
    public var socketAddress: String { "\(ip):\(port)" }

    /// Whether this peer advertises a computer Lyra `device_type` (matches `mc_core::peers::is_computer_device_type`).
    public var isComputer: Bool {
        guard let dt = deviceType else { return false }
        return dt == 4 || (13...17).contains(dt) || dt == 21
    }

    public init(
        did: String,
        name: String,
        ip: String,
        port: UInt16,
        uidHashHex: String,
        sameAccount: Bool,
        deviceType: UInt8? = nil,
        source: PeerSource = .discovery
    ) {
        self.did = did
        self.name = name
        self.ip = ip
        self.port = port
        self.uidHashHex = uidHashHex
        self.sameAccount = sameAccount
        self.deviceType = deviceType
        self.source = source
    }

    enum CodingKeys: String, CodingKey {
        case did
        case name
        case ip
        case port
        case uidHashHex = "uid_hash_hex"
        case sameAccount = "same_account"
        case deviceType = "device_type"
        case source
    }

    public init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        did = try values.decode(String.self, forKey: .did)
        name = try values.decode(String.self, forKey: .name)
        ip = try values.decode(String.self, forKey: .ip)
        port = try values.decode(UInt16.self, forKey: .port)
        uidHashHex = try values.decode(String.self, forKey: .uidHashHex)
        sameAccount = try values.decode(Bool.self, forKey: .sameAccount)
        deviceType = try values.decodeIfPresent(UInt8.self, forKey: .deviceType)
        // Older caches predate the source field.
        source = try values.decodeIfPresent(PeerSource.self, forKey: .source) ?? .discovery
    }

    public func encode(to encoder: Encoder) throws {
        var values = encoder.container(keyedBy: CodingKeys.self)
        try values.encode(did, forKey: .did)
        try values.encode(name, forKey: .name)
        try values.encode(ip, forKey: .ip)
        try values.encode(port, forKey: .port)
        try values.encode(uidHashHex, forKey: .uidHashHex)
        try values.encode(sameAccount, forKey: .sameAccount)
        if let deviceType {
            try values.encode(deviceType, forKey: .deviceType)
        }
        // Omit discovery so the Swift-owned defaults cache stays readable by
        // older builds; keep verified sources visible to the Rust merger.
        if source != .discovery {
            try values.encode(source, forKey: .source)
        }
    }

    /// The same endpoint remembered as connected after the peer accepted it.
    public func markedConnected() -> DiscoveredPeer {
        var copy = self
        copy.source = .connected
        return copy
    }
}

public struct SendFilesRequest: Codable, Sendable {
    public let target: String?
    public let deviceName: String
    public let files: [String]
    public let timeoutSecs: UInt64
    public let useAccount: Bool

    public init(
        target: String?,
        deviceName: String,
        files: [String],
        timeoutSecs: UInt64 = 120,
        useAccount: Bool = true
    ) {
        self.target = target
        self.deviceName = deviceName
        self.files = files
        self.timeoutSecs = timeoutSecs
        self.useAccount = useAccount
    }

    enum CodingKeys: String, CodingKey {
        case target
        case deviceName = "device_name"
        case files
        case timeoutSecs = "timeout_secs"
        case useAccount = "use_account"
    }
}

public struct SendReport: Codable, Sendable, Equatable {
    public let taskId: String
    public let filesSent: Int
    public let totalBytes: UInt64
    public let peerAddr: String
    public let peerLabel: String

    enum CodingKeys: String, CodingKey {
        case taskId = "task_id"
        case filesSent = "files_sent"
        case totalBytes = "total_bytes"
        case peerAddr = "peer_addr"
        case peerLabel = "peer_label"
    }
}

public struct ClipboardRetryState: Codable, Sendable, Equatable {
    public var backoffSecs: TimeInterval
    public var nextRetryAt: Date

    public init(backoffSecs: TimeInterval = 8, nextRetryAt: Date = .distantPast) {
        self.backoffSecs = backoffSecs
        self.nextRetryAt = nextRetryAt
    }
}

public enum ClipboardRetryEvent: String, Codable, Sendable {
    case serviceStarted
    case connectSucceeded
    case connectFailed
    case peerDisconnected
    case resumeAfterMirror
    case manualConnect
}

public enum ClipboardConnectionDemand: String, Codable, Sendable {
    case none
    case clipboardOnly
    case notificationOnly
    case both
}

public struct ClipboardConnectionAttempt: Codable, Sendable {
    public let connecting: Bool
    public let userDisconnected: Bool
}

public struct ClipboardAccountPrerequisites: Codable, Sendable {
    public let useAccount: Bool
    public let certEnrolled: Bool
}

public struct ClipboardServiceLinkState: Codable, Sendable {
    public let clipboardActive: Bool
    public let meshSynced: Bool
}

public struct ClipboardAutoConnectConditions: Codable, Sendable {
    public let connectionDemand: ClipboardConnectionDemand
    public let serviceRunning: Bool
    public let mirrorOpen: Bool
    public let attempt: ClipboardConnectionAttempt
    public let account: ClipboardAccountPrerequisites
    public let serviceLink: ClipboardServiceLinkState

    public init(
        clipboardEnabled: Bool,
        notificationSync: Bool,
        serviceRunning: Bool,
        mirrorOpen: Bool,
        connectingClipboard: Bool,
        userDisconnected: Bool,
        useAccount: Bool,
        certEnrolled: Bool,
        clipboardActive: Bool,
        meshSynced: Bool
    ) {
        if clipboardEnabled && notificationSync {
            connectionDemand = .both
        } else if clipboardEnabled {
            connectionDemand = .clipboardOnly
        } else if notificationSync {
            connectionDemand = .notificationOnly
        } else {
            connectionDemand = .none
        }
        self.serviceRunning = serviceRunning
        self.mirrorOpen = mirrorOpen
        attempt = ClipboardConnectionAttempt(
            connecting: connectingClipboard,
            userDisconnected: userDisconnected
        )
        account = ClipboardAccountPrerequisites(
            useAccount: useAccount,
            certEnrolled: certEnrolled
        )
        serviceLink = ClipboardServiceLinkState(
            clipboardActive: clipboardActive,
            meshSynced: meshSynced
        )
    }
}

public struct ServiceConfig: Codable, Sendable, Equatable {
    public let deviceName: String
    public let inboxDir: String
    public let autoAccept: Bool
    public let notificationSync: Bool
    public let clipboardEnabled: Bool
    public let externalClipboard: Bool
    public let useAccount: Bool
    public let discoverableByEveryone: Bool
    public let port: UInt16
    public let deviceType: UInt8?

    public init(
        deviceName: String,
        inboxDir: String,
        autoAccept: Bool = true,
        notificationSync: Bool = false,
        clipboardEnabled: Bool = true,
        externalClipboard: Bool = true,
        useAccount: Bool = true,
        discoverableByEveryone: Bool = false,
        port: UInt16 = 0,
        deviceType: UInt8? = nil
    ) {
        self.deviceName = deviceName
        self.inboxDir = inboxDir
        self.autoAccept = autoAccept
        self.notificationSync = notificationSync
        self.clipboardEnabled = clipboardEnabled
        self.externalClipboard = externalClipboard
        self.useAccount = useAccount
        self.discoverableByEveryone = discoverableByEveryone
        self.port = port
        self.deviceType = deviceType
    }

    enum CodingKeys: String, CodingKey {
        case deviceName = "device_name"
        case inboxDir = "inbox_dir"
        case autoAccept = "auto_accept"
        case notificationSync = "notification_sync"
        case clipboardEnabled = "clipboard_enabled"
        case externalClipboard = "external_clipboard"
        case useAccount = "use_account"
        case discoverableByEveryone = "discoverable_by_everyone"
        case port
        case deviceType = "device_type"
    }
}

public struct ServiceStatus: Codable, Sendable, Equatable {
    public let running: Bool
    public let listenPort: UInt16
    public let didShort: String
    public let uidHashHex: String
    public let peerDid: String?
    public let peerConnected: Bool
    public let meshSynced: Bool
    public let receivedCount: UInt64
    public let clipboardActive: Bool
    public let clipboardPeerAddr: String?
    public let lastError: String?

    enum CodingKeys: String, CodingKey {
        case running
        case listenPort = "listen_port"
        case didShort = "did_short"
        case uidHashHex = "uid_hash_hex"
        case peerDid = "peer_did"
        case peerConnected = "peer_connected"
        case meshSynced = "mesh_synced"
        case receivedCount = "received_count"
        case clipboardActive = "clipboard_active"
        case clipboardPeerAddr = "clipboard_peer_addr"
        case lastError = "last_error"
    }
}

public enum NativeEvent: Decodable, Sendable, Equatable {
    case serverStarted(port: UInt16, did: String, accountHash: String)
    case peerConnected(peerDid: String, peerAddr: String, sameAccount: Bool, deviceType: UInt8?)
    case peerDisconnected(peerDid: String)
    case meshSynced(peerDid: String)
    case fileTransferProgress(
        transferId: String,
        direction: String,
        filename: String,
        transferredBytes: UInt64,
        totalBytes: UInt64,
        bytesPerSec: UInt64
    )
    case fileReceived(streamId: Int32, path: String, filename: String, bytes: UInt64, sha256Hex: String)
    case fileReceiveFailed(streamId: Int32, error: String)
    case fileTransferApprovalRequested(
        offerId: UInt64,
        peerDid: String,
        senderName: String,
        fileCount: Int,
        totalBytes: UInt64,
        summary: String
    )
    case phoneNotification(peerDid: String, package: String, appName: String, title: String, content: String, verifyCode: String?)
    case notificationSyncState(state: String, count: Int, message: String)
    case clipboardReceived(sourceDid: String, preview: String, charCount: Int, text: String)
    case clipboardSent(sequence: UInt64, channel: String, preview: String)
    case trustAuthRequest(requestId: UInt64, operation: String, peerDid: String, payloadHex: String)
    case eventsDropped(count: UInt64)
    case unknown(kind: String)

    enum CodingKeys: String, CodingKey {
        case kind, title, content, state, message
        case package = "package_name"
        case appName = "app_name"
        case verifyCode = "verify_code"
        case subscribedCount = "subscribed_count"
        case port
        case did
        case accountHash = "account_hash"
        case peerDid = "peer_did"
        case peerAddr = "peer_addr"
        case sameAccount = "same_account"
        case deviceType = "device_type"
        case streamId = "stream_id"
        case transferId = "transfer_id"
        case direction
        case transferredBytes = "transferred_bytes"
        case totalBytes = "total_bytes"
        case bytesPerSec = "bytes_per_sec"
        case path
        case filename
        case bytes
        case sha256Hex = "sha256_hex"
        case offerId = "offer_id"
        case senderName = "sender_name"
        case fileCount = "file_count"
        case summary
        case error
        case sourceDid = "source_did"
        case preview
        case charCount = "char_count"
        case text
        case sequence
        case channel
        case requestId = "request_id"
        case operation
        case payloadHex = "payload_hex"
        case count
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let kind = try container.decode(String.self, forKey: .kind)
        switch kind {
        case "server_started":
            self = .serverStarted(
                port: try container.decode(UInt16.self, forKey: .port),
                did: try container.decode(String.self, forKey: .did),
                accountHash: try container.decode(String.self, forKey: .accountHash)
            )
        case "peer_connected":
            self = .peerConnected(
                peerDid: try container.decode(String.self, forKey: .peerDid),
                peerAddr: try container.decode(String.self, forKey: .peerAddr),
                sameAccount: try container.decode(Bool.self, forKey: .sameAccount),
                deviceType: try container.decodeIfPresent(UInt8.self, forKey: .deviceType)
            )
        case "peer_disconnected":
            self = .peerDisconnected(peerDid: try container.decode(String.self, forKey: .peerDid))
        case "mesh_synced":
            self = .meshSynced(peerDid: try container.decode(String.self, forKey: .peerDid))
        case "file_transfer_progress":
            self = .fileTransferProgress(
                transferId: try container.decode(String.self, forKey: .transferId),
                direction: try container.decode(String.self, forKey: .direction),
                filename: try container.decode(String.self, forKey: .filename),
                transferredBytes: try container.decode(UInt64.self, forKey: .transferredBytes),
                totalBytes: try container.decode(UInt64.self, forKey: .totalBytes),
                bytesPerSec: try container.decode(UInt64.self, forKey: .bytesPerSec)
            )
        case "file_received":
            self = .fileReceived(
                streamId: try container.decode(Int32.self, forKey: .streamId),
                path: try container.decode(String.self, forKey: .path),
                filename: try container.decode(String.self, forKey: .filename),
                bytes: try container.decode(UInt64.self, forKey: .bytes),
                sha256Hex: try container.decode(String.self, forKey: .sha256Hex)
            )
        case "file_receive_failed":
            self = .fileReceiveFailed(
                streamId: try container.decode(Int32.self, forKey: .streamId),
                error: try container.decode(String.self, forKey: .error)
            )
        case "file_transfer_approval_requested":
            self = .fileTransferApprovalRequested(
                offerId: try container.decode(UInt64.self, forKey: .offerId),
                peerDid: try container.decode(String.self, forKey: .peerDid),
                senderName: try container.decodeIfPresent(String.self, forKey: .senderName) ?? "",
                fileCount: try container.decode(Int.self, forKey: .fileCount),
                totalBytes: try container.decode(UInt64.self, forKey: .totalBytes),
                summary: try container.decode(String.self, forKey: .summary)
            )
        case "phone_notification_received":
            self = .phoneNotification(
                peerDid: try container.decode(String.self, forKey: .peerDid),
                package: try container.decode(String.self, forKey: .package),
                appName: try container.decode(String.self, forKey: .appName),
                title: try container.decode(String.self, forKey: .title),
                content: try container.decode(String.self, forKey: .content),
                verifyCode: try container.decodeIfPresent(String.self, forKey: .verifyCode)
            )
        case "notification_sync_state_changed":
            self = .notificationSyncState(
                state: try container.decode(String.self, forKey: .state),
                count: try container.decode(Int.self, forKey: .subscribedCount),
                message: try container.decode(String.self, forKey: .message)
            )
        case "clipboard_received":
            let preview = try container.decode(String.self, forKey: .preview)
            let text = try container.decodeIfPresent(String.self, forKey: .text) ?? preview
            self = .clipboardReceived(
                sourceDid: try container.decode(String.self, forKey: .sourceDid),
                preview: preview,
                charCount: try container.decode(Int.self, forKey: .charCount),
                text: text
            )
        case "clipboard_sent":
            self = .clipboardSent(
                sequence: try container.decode(UInt64.self, forKey: .sequence),
                channel: try container.decode(String.self, forKey: .channel),
                preview: try container.decodeIfPresent(String.self, forKey: .preview) ?? ""
            )
        case "trust_auth_request":
            self = .trustAuthRequest(
                requestId: try container.decode(UInt64.self, forKey: .requestId),
                operation: try container.decode(String.self, forKey: .operation),
                peerDid: try container.decode(String.self, forKey: .peerDid),
                payloadHex: try container.decode(String.self, forKey: .payloadHex)
            )
        case "events_dropped":
            self = .eventsDropped(count: try container.decode(UInt64.self, forKey: .count))
        default:
            self = .unknown(kind: kind)
        }
    }
}

public enum RustCore {
    public static func accountStatus() throws -> AccountStatus {
        try decodeResult(mc_account_status(), as: AccountStatus.self)
    }

    public static func startQrLogin() throws -> QrLoginSession {
        try decodeResult(mc_qr_login_start(), as: QrLoginSession.self)
    }

    public static func pollQrLogin(session: QrLoginSession, autoEnroll: Bool = true) throws -> AccountStatus {
        let data = try JSONEncoder().encode(session)
        guard let json = String(data: data, encoding: .utf8) else {
            throw RustCoreError.invalidUtf8
        }
        return try json.withCString { cStr in
            try decodeResult(mc_qr_login_poll(cStr, autoEnroll), as: AccountStatus.self)
        }
    }

    public static func enrollCert(force: Bool = false) throws -> AccountStatus {
        try decodeResult(mc_cert_enroll(force), as: AccountStatus.self)
    }

    public static func logout(removeCert: Bool = true) throws -> AccountStatus {
        try decodeResult(mc_account_logout(removeCert), as: AccountStatus.self)
    }

    public static func discoverPeers(timeoutMs: UInt32 = 2200) throws -> [DiscoveredPeer] {
        try decodeResult(mc_discover_peers(timeoutMs), as: [DiscoveredPeer].self)
    }

    public static func probePeer(
        address: String,
        deviceName: String,
        timeoutMs: UInt32 = 1500
    ) throws -> DiscoveredPeer {
        try address.withCString { addrPtr in
            try deviceName.withCString { namePtr in
                try decodeResult(mc_probe_peer(addrPtr, namePtr, timeoutMs), as: DiscoveredPeer.self)
            }
        }
    }

    public static func sendFiles(_ request: SendFilesRequest) throws -> SendReport {
        let data = try JSONEncoder().encode(request)
        guard let json = String(data: data, encoding: .utf8) else {
            throw RustCoreError.invalidUtf8
        }
        return try json.withCString { cStr in
            try decodeResult(mc_send_files(cStr), as: SendReport.self)
        }
    }

    struct PeerSnapshot: Codable {
        let peers: [DiscoveredPeer]
        let lastSeen: [String: Date]
    }

    struct ProbePlan: Decodable, Sendable {
        let targets: [String]
        let hasFallback: Bool
    }

    struct PeerProbeBatch: Decodable, Sendable {
        let peers: [DiscoveredPeer]
        let failures: [String]
        let evictedTargets: [String]

        private enum CodingKeys: String, CodingKey {
            case peers
            case failures
            case evictedTargets = "evicted_targets"
        }

        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            peers = try c.decode([DiscoveredPeer].self, forKey: .peers)
            failures = try c.decode([String].self, forKey: .failures)
            evictedTargets = try c.decodeIfPresent([String].self, forKey: .evictedTargets) ?? []
        }
    }

    /// The response of the one-target `probe_manual` daemon operation.
    struct ManualPeerProbe: Decodable, Sendable {
        let did: String
        let name: String
        let ip: String
        let port: UInt16
        let uidHashHex: String
        let sameAccount: Bool
        let source: PeerSource
    }

    private static func peerRequest<Input: Encodable, Output: Decodable>(_ request: Input) throws -> Output {
        let json = String(decoding: try JSONEncoder().encode(request), as: UTF8.self)
        return try json.withCString { try decodeResult(mc_peer_request($0), as: Output.self) }
    }

    private static func clipboardPolicyRequest<Input: Encodable, Output: Decodable>(
        _ request: Input
    ) throws -> Output {
        let json = String(decoding: try JSONEncoder().encode(request), as: UTF8.self)
        return try json.withCString {
            try decodeResult(mc_clipboard_policy_request($0), as: Output.self)
        }
    }

    static func hasSensitivePasteboardType(_ types: [String]) -> Bool {
        struct Request: Encodable {
            let operation = "has_sensitive_type"
            let types: [String]
        }
        return (try? clipboardPolicyRequest(Request(types: types))) ?? false
    }

    private static func updateRequest<Input: Encodable, Output: Decodable>(
        _ request: Input
    ) throws -> Output {
        let json = String(decoding: try JSONEncoder().encode(request), as: UTF8.self)
        return try json.withCString {
            try decodeResult(mc_update_request($0), as: Output.self)
        }
    }

    struct UpdateEvaluationResponse: Decodable, Sendable {
        let state: String
        let latestTag: String?
        let latestVersion: String?
        let releaseUrl: String?
        let title: String?
        let message: String?

        private enum CodingKeys: String, CodingKey {
            case state
            case latestTag = "latest_tag"
            case latestVersion = "latest_version"
            case releaseUrl = "release_url"
            case title
            case message
        }
    }

    static func compareVersions(_ lhs: String, _ rhs: String) -> ComparisonResult {
        struct Request: Encodable {
            let operation = "compare"
            let lhs: String
            let rhs: String
        }
        let cmp: Int32 = (try? updateRequest(Request(lhs: lhs, rhs: rhs))) ?? 0
        if cmp < 0 { return .orderedAscending }
        if cmp > 0 { return .orderedDescending }
        return .orderedSame
    }

    static func evaluateReleaseResponse(
        status: Int,
        body: String,
        currentVersion: String
    ) throws -> UpdateEvaluationResponse {
        struct Request: Encodable {
            let operation = "evaluate"
            let status: UInt16
            let body: String
            let current_version: String
        }
        let clamped = UInt16(clamping: status)
        return try updateRequest(Request(
            status: clamped,
            body: body,
            current_version: currentVersion
        ))
    }

    private static func fileNotificationRequest<Input: Encodable, Output: Decodable>(
        _ request: Input
    ) throws -> Output {
        let json = String(decoding: try JSONEncoder().encode(request), as: UTF8.self)
        return try json.withCString {
            try decodeResult(mc_file_notification_request($0), as: Output.self)
        }
    }

    public struct ReceivedFileItem: Codable, Equatable, Sendable {
        public let path: String
        public let filename: String
        public let bytes: UInt64

        public init(path: String, filename: String, bytes: UInt64) {
            self.path = path
            self.filename = filename
            self.bytes = bytes
        }
    }

    public struct FileReceiveNotification: Codable, Equatable, Sendable {
        public let notificationId: String
        public let title: String
        public let body: String
        public let paths: [String]
        public let primaryPath: String
        public let fallbackDir: String
        public let fileCount: Int
        public let totalBytes: UInt64
        public let isUpdate: Bool
    }

    public struct FileReceiveNotificationState: Codable, Equatable, Sendable {
        public var batchSeq: UInt64 = 0
        public var activeBatchId: UInt64?
        public var files: [ReceivedFileItem] = []
        public var hasUnflushed: Bool = false
        public var emittedForBatch: Bool = false
        public var firstUnflushedAt: Double?
        public var lastReceivedAt: Double?

        public init() {}
    }

    public struct FileNotificationStep: Decodable, Equatable, Sendable {
        public let state: FileReceiveNotificationState
        public let notification: FileReceiveNotification?
        public let nextFlushDelaySecs: Double?
    }

    public static func pushFileReceiveNotification(
        state: FileReceiveNotificationState,
        item: ReceivedFileItem,
        now: Double
    ) throws -> FileNotificationStep {
        struct Request: Encodable {
            let operation = "push"
            let state: FileReceiveNotificationState
            let item: ReceivedFileItem
            let now: Double
        }
        return try fileNotificationRequest(Request(state: state, item: item, now: now))
    }

    public static func pollFileReceiveNotification(
        state: FileReceiveNotificationState,
        now: Double
    ) throws -> FileNotificationStep {
        struct Request: Encodable {
            let operation = "poll"
            let state: FileReceiveNotificationState
            let now: Double
        }
        return try fileNotificationRequest(Request(state: state, now: now))
    }

    private static func notificationCenterRequest<Input: Encodable, Output: Decodable>(
        _ request: Input
    ) throws -> Output {
        let json = String(decoding: try JSONEncoder().encode(request), as: UTF8.self)
        return try json.withCString {
            try decodeResult(mc_notification_center_request($0), as: Output.self)
        }
    }

    public static func normalizeNotificationPreferences(
        _ prefs: NotificationPreferences
    ) throws -> NotificationPreferences {
        struct Request: Encodable {
            let operation = "normalize_prefs"
            let prefs: NotificationPreferences
        }
        return try notificationCenterRequest(Request(prefs: prefs))
    }

    public static func evaluateNotification(
        prefs: NotificationPreferences,
        category: NotificationCategory
    ) throws -> NotificationEvaluation {
        struct Request: Encodable {
            let operation = "evaluate"
            let prefs: NotificationPreferences
            let category: NotificationCategory
        }
        return try notificationCenterRequest(Request(prefs: prefs, category: category))
    }

    public static func recordNotificationHistory(
        history: NotificationHistory,
        item: NotificationRecord
    ) throws -> NotificationHistoryStep {
        struct Request: Encodable {
            let operation = "history_record"
            let history: NotificationHistory
            let item: NotificationRecord
        }
        return try notificationCenterRequest(Request(history: history, item: item))
    }

    public static func markAllNotificationsRead(
        history: NotificationHistory
    ) throws -> NotificationHistoryStep {
        struct Request: Encodable {
            let operation = "history_mark_all_read"
            let history: NotificationHistory
        }
        return try notificationCenterRequest(Request(history: history))
    }

    public static func resolveNotificationApproval(
        history: NotificationHistory,
        offerId: UInt64,
        accepted: Bool
    ) throws -> NotificationHistoryStep {
        struct Request: Encodable {
            let operation = "history_resolve_approval"
            let history: NotificationHistory
            let offer_id: UInt64
            let accepted: Bool
        }
        return try notificationCenterRequest(
            Request(history: history, offer_id: offerId, accepted: accepted)
        )
    }

    public static func clearResolvedNotifications(
        history: NotificationHistory
    ) throws -> NotificationHistoryStep {
        struct Request: Encodable {
            let operation = "history_clear_resolved"
            let history: NotificationHistory
        }
        return try notificationCenterRequest(Request(history: history))
    }

    public static func removeNotificationHistoryItem(
        history: NotificationHistory,
        id: String
    ) throws -> NotificationHistoryStep {
        struct Request: Encodable {
            let operation = "history_remove"
            let history: NotificationHistory
            let id: String
        }
        return try notificationCenterRequest(Request(history: history, id: id))
    }

    public struct DeviceIdentityOption: Codable, Equatable, Hashable, Identifiable, Sendable {
        public let deviceType: UInt8
        public let slug: String
        public let label: String
        public let phoneCardPreview: String

        public var id: UInt8 { deviceType }
    }

    public struct DeviceIdentityCatalog: Decodable, Equatable, Sendable {
        public let defaultDeviceType: UInt8
        public let activeDeviceType: UInt8
        public let options: [DeviceIdentityOption]
    }

    private static func deviceIdentityRequest<Input: Encodable, Output: Decodable>(
        _ request: Input
    ) throws -> Output {
        let json = String(decoding: try JSONEncoder().encode(request), as: UTF8.self)
        return try json.withCString {
            try decodeResult(mc_device_identity_request($0), as: Output.self)
        }
    }

    public static func deviceIdentityCatalog() throws -> DeviceIdentityCatalog {
        struct Request: Encodable {
            let operation = "options"
        }
        return try deviceIdentityRequest(Request())
    }

    @discardableResult
    public static func setDeviceIdentity(_ deviceType: UInt8) throws -> UInt8 {
        struct Request: Encodable {
            let operation = "set"
            let deviceType: UInt8
        }
        struct Response: Decodable {
            let activeDeviceType: UInt8
        }
        let response: Response = try deviceIdentityRequest(Request(deviceType: deviceType))
        return response.activeDeviceType
    }

    public static func enrollDeviceIdentity(
        _ deviceType: UInt8,
        force: Bool = false
    ) throws -> AccountStatus {
        struct Request: Encodable {
            let operation = "enroll"
            let deviceType: UInt8
            let force: Bool
        }
        return try deviceIdentityRequest(Request(deviceType: deviceType, force: force))
    }

    public static func applyClipboardRetry(
        _ state: ClipboardRetryState,
        event: ClipboardRetryEvent,
        now: Date = Date()
    ) throws -> ClipboardRetryState {
        struct Request: Encodable {
            let operation = "apply"
            let state: ClipboardRetryState
            let event: ClipboardRetryEvent
            let now: Date
        }
        return try clipboardPolicyRequest(Request(state: state, event: event, now: now))
    }

    public static func shouldAutoConnectClipboard(
        state: ClipboardRetryState,
        conditions: ClipboardAutoConnectConditions,
        now: Date = Date()
    ) throws -> Bool {
        struct Request: Encodable {
            let operation = "auto_connect"
            let state: ClipboardRetryState
            let conditions: ClipboardAutoConnectConditions
            let now: Date
        }
        return try clipboardPolicyRequest(
            Request(state: state, conditions: conditions, now: now)
        )
    }

    static func rememberedPeers(
        existing: [DiscoveredPeer], fresh: [DiscoveredPeer], limit: Int?
    ) throws -> [DiscoveredPeer] {
        struct Request: Encodable {
            let operation = "remembered"
            let existing: [DiscoveredPeer]
            let fresh: [DiscoveredPeer]
            let limit: Int?
        }
        return try peerRequest(Request(existing: existing, fresh: fresh, limit: limit))
    }

    static func refreshPeers(
        snapshot: PeerSnapshot, discovered: [DiscoveredPeer], now: Date, ttl: TimeInterval?
    ) throws -> PeerSnapshot {
        struct Request: Encodable {
            let operation = "refresh"
            let snapshot: PeerSnapshot
            let discovered: [DiscoveredPeer]
            let now: Date
            let ttl: TimeInterval?
        }
        return try peerRequest(Request(snapshot: snapshot, discovered: discovered, now: now, ttl: ttl))
    }

    static func probePlan(
        mdns: [DiscoveredPeer], hints: [BleLyraHint], cached: [DiscoveredPeer],
        localDid: String?, localHash: String?
    ) throws -> ProbePlan {
        struct Request: Encodable {
            let operation = "plan"
            let mdns: [DiscoveredPeer]
            let hints: [BleLyraHint]
            let cached: [DiscoveredPeer]
            let local_did: String?
            let local_hash: String?
        }
        return try peerRequest(Request(
            mdns: mdns, hints: hints, cached: cached, local_did: localDid, local_hash: localHash
        ))
    }

    static func probePeers(
        targets: [String],
        deviceName: String,
        timeoutMs: UInt32 = 1500,
        discovered: [DiscoveredPeer] = [],
        cached: [DiscoveredPeer] = []
    ) throws -> PeerProbeBatch {
        struct Request: Encodable {
            let operation = "probe"
            let targets: [String]
            let device_name: String
            let timeout_ms: UInt32
            let discovered: [DiscoveredPeer]
            let cached: [DiscoveredPeer]
        }
        return try peerRequest(Request(
            targets: targets,
            device_name: deviceName,
            timeout_ms: timeoutMs,
            discovered: discovered,
            cached: cached
        ))
    }

    /// Probes a single `IP:port`; the result is marked `manual` by Rust.
    static func probeManual(
        target: String, deviceName: String, timeoutMs: UInt32 = 3000
    ) throws -> DiscoveredPeer {
        struct Request: Encodable {
            let operation = "probe_manual"
            let target: String
            let device_name: String
            let timeout_ms: UInt32
        }
        let probed: ManualPeerProbe = try peerRequest(Request(
            target: target, device_name: deviceName, timeout_ms: timeoutMs
        ))
        return DiscoveredPeer(
            did: probed.did, name: probed.name, ip: probed.ip, port: probed.port,
            uidHashHex: probed.uidHashHex, sameAccount: probed.sameAccount,
            source: probed.source
        )
    }

    static func loadRememberedPeersFile(path: String) throws -> [DiscoveredPeer] {
        struct Request: Encodable {
            let operation = "load_file"
            let path: String
        }
        return try peerRequest(Request(path: path))
    }

    static func saveRememberedPeersFile(path: String, peers: [DiscoveredPeer]) throws {
        struct Request: Encodable {
            let operation = "save_file"
            let path: String
            let peers: [DiscoveredPeer]
        }
        let _: Bool = try peerRequest(Request(path: path, peers: peers))
    }

    static func parseFC66(_ data: Data) -> BleLyraHint? {
        data.withUnsafeBytes { bytes in
            guard let result = mc_ble_parse_fc66(bytes.bindMemory(to: UInt8.self).baseAddress, bytes.count)
            else { return nil }
            return try? decodeResult(result, as: BleLyraHint.self)
        }
    }

    static func cameraLenses(_ options: MirrorStartOptions) throws -> [PhoneLens] {
        let json = String(decoding: try JSONEncoder().encode(options), as: UTF8.self)
        return try json.withCString { try decodeResult(mc_camera_capabilities($0), as: [PhoneLens].self) }
    }

    static func testCameraLens(_ options: MirrorStartOptions, id: UInt32) throws -> CameraTestReport {
        let json = String(decoding: try JSONEncoder().encode(options), as: UTF8.self)
        return try json.withCString {
            try decodeResult(mc_camera_test_lens($0, id), as: CameraTestReport.self)
        }
    }

    public static func notificationConfigPath() throws -> String {
        try decodeResult(mc_notification_config_path(), as: String.self)
    }

    public static func recentPhoneApps(_ options: MirrorStartOptions) throws -> [RecentPhoneApp] {
        let json = String(decoding: try JSONEncoder().encode(options), as: UTF8.self)
        return try json.withCString { try decodeResult(mc_mirror_recent_apps($0), as: [RecentPhoneApp].self) }
    }

    public static func applicationViewport(
        logicalSize: CGSize,
        scale: MirrorAppDisplayScale = .defaultScale
    ) -> MirrorAppViewport {
        let decoded: MirrorAppViewport? = scale.rawValue.withCString { cMode in
            try? decodeResult(
                mc_mirror_app_viewport_json(Double(logicalSize.width), Double(logicalSize.height), cMode),
                as: MirrorAppViewport.self
            )
        }
        return decoded ?? MirrorAppViewport(width: 3840, height: 2560, density: 180, scale: scale)
    }

    fileprivate static func decodeResult<T: Decodable>(
        _ ptr: UnsafeMutablePointer<CChar>?,
        as type: T.Type
    ) throws -> T {
        guard let ptr else {
            throw RustCoreError.nullPointer
        }
        defer { mc_string_free(ptr) }
        let jsonString = String(cString: ptr)
        guard let data = jsonString.data(using: .utf8) else {
            throw RustCoreError.invalidUtf8
        }
        let envelope: Envelope<T>
        do {
            envelope = try JSONDecoder().decode(Envelope<T>.self, from: data)
        } catch {
            throw RustCoreError.decodeFailed("\(error.localizedDescription) [raw=\(jsonString)]")
        }
        if let err = envelope.error {
            throw RustCoreError.remote(err)
        }
        guard let value = envelope.ok else {
            throw RustCoreError.decodeFailed("missing `ok` payload")
        }
        return value
    }

    fileprivate static func decodeErrorEnvelope(_ ptr: UnsafeMutablePointer<CChar>?) -> String? {
        guard let ptr else { return nil }
        defer { mc_string_free(ptr) }
        let jsonString = String(cString: ptr)
        guard let data = jsonString.data(using: .utf8),
              let envelope = try? JSONDecoder().decode(Envelope<String>.self, from: data)
        else {
            return jsonString
        }
        return envelope.error ?? jsonString
    }
}

public final class ManagedNativeService: @unchecked Sendable {
    private let condition = NSCondition()
    private var handle: OpaquePointer?
    private var activeCalls: Int = 0
    private var isStopping = false

    public init(config: ServiceConfig) throws {
        let data = try JSONEncoder().encode(config)
        guard let json = String(data: data, encoding: .utf8) else {
            throw RustCoreError.invalidUtf8
        }
        var errPtr: UnsafeMutablePointer<CChar>?
        let created = json.withCString { cStr in
            mc_service_start(cStr, &errPtr)
        }
        if let errMsg = RustCore.decodeErrorEnvelope(errPtr) {
            throw RustCoreError.remote(errMsg)
        }
        guard let created else {
            throw RustCoreError.nullPointer
        }
        self.handle = created
    }

    deinit {
        stop()
    }

    private func withHandle<T>(
        stoppedMessage: String = "后台服务未运行",
        _ body: (OpaquePointer) throws -> T
    ) throws -> T {
        condition.lock()
        guard !isStopping, let ptr = handle else {
            condition.unlock()
            throw RustCoreError.remote(stoppedMessage)
        }
        activeCalls += 1
        condition.unlock()

        defer {
            condition.lock()
            activeCalls -= 1
            if activeCalls == 0 {
                condition.broadcast()
            }
            condition.unlock()
        }
        return try body(ptr)
    }

    private func withHandleOptional<T>(
        default defaultValue: T,
        _ body: (OpaquePointer) -> T
    ) -> T {
        condition.lock()
        guard !isStopping, let ptr = handle else {
            condition.unlock()
            return defaultValue
        }
        activeCalls += 1
        condition.unlock()

        defer {
            condition.lock()
            activeCalls -= 1
            if activeCalls == 0 {
                condition.broadcast()
            }
            condition.unlock()
        }
        return body(ptr)
    }

    public func eventSequence() -> UInt64 {
        withHandleOptional(default: 0) { ptr in
            mc_service_event_seq(ptr)
        }
    }

    public func status() throws -> ServiceStatus {
        try withHandle(stoppedMessage: "后台服务已停止") { ptr in
            try RustCore.decodeResult(mc_service_status(ptr), as: ServiceStatus.self)
        }
    }

    public func pollEvents() throws -> [NativeEvent] {
        condition.lock()
        guard !isStopping, let ptr = handle else {
            condition.unlock()
            return []
        }
        activeCalls += 1
        condition.unlock()

        defer {
            condition.lock()
            activeCalls -= 1
            if activeCalls == 0 {
                condition.broadcast()
            }
            condition.unlock()
        }
        return try RustCore.decodeResult(mc_service_poll_events(ptr), as: [NativeEvent].self)
    }

    public func connectClipboard(peerAddress: String) throws -> ServiceStatus {
        try withHandle { ptr in
            try peerAddress.withCString { cStr in
                try RustCore.decodeResult(mc_service_connect_clipboard(ptr, cStr), as: ServiceStatus.self)
            }
        }
    }

    public func disconnectClipboard() throws -> ServiceStatus {
        try withHandle { ptr in
            try RustCore.decodeResult(mc_service_disconnect_clipboard(ptr), as: ServiceStatus.self)
        }
    }

    public func setNotificationSync(_ enabled: Bool) -> Bool {
        withHandleOptional(default: false) { ptr in
            mc_service_set_notification_sync(ptr, enabled)
        }
    }

    @discardableResult
    public func reloadNotificationConfig() -> Bool {
        withHandleOptional(default: false) { ptr in
            mc_service_reload_notification_config(ptr)
        }
    }

    @discardableResult
    public func setTransferApproval(_ requireApproval: Bool) -> Bool {
        withHandleOptional(default: false) { ptr in
            mc_service_set_transfer_approval(ptr, requireApproval)
        }
    }

    @discardableResult
    public func respondFileOffer(offerId: UInt64, accept: Bool) -> Bool {
        withHandleOptional(default: false) { ptr in
            mc_service_respond_file_offer(ptr, offerId, accept)
        }
    }

    @discardableResult
    public func allowPeerIp(_ peerIP: String) -> Bool {
        withHandleOptional(default: false) { ptr in
            peerIP.withCString { cStr in
                mc_service_allow_peer_ip(ptr, cStr)
            }
        }
    }

    public func pushClipboardText(_ text: String) throws {
        try withHandle { ptr in
            _ = try text.withCString { cStr in
                try RustCore.decodeResult(mc_service_push_clipboard_text(ptr, cStr), as: Bool.self)
            }
        }
    }

    @discardableResult
    public func updateTrustCapability(rsaPubPKCS1Hex: String?, touchIdAvailable: Bool) -> Bool {
        withHandleOptional(default: false) { ptr in
            if let rsaPubPKCS1Hex {
                return rsaPubPKCS1Hex.withCString { cStr in
                    mc_service_update_trust_capability(ptr, cStr, touchIdAvailable)
                }
            }
            return mc_service_update_trust_capability(ptr, nil, touchIdAvailable)
        }
    }

    @discardableResult
    public func submitTrustResponse(
        requestId: UInt64,
        ok: Bool,
        dataHex: String,
        errorCode: Int32
    ) -> Bool {
        withHandleOptional(default: false) { ptr in
            dataHex.withCString { cStr in
                mc_service_submit_trust_response(ptr, requestId, ok, cStr, errorCode)
            }
        }
    }

    public func stop() {
        condition.lock()
        guard !isStopping, let ptr = handle else {
            condition.unlock()
            return
        }
        isStopping = true
        let hasActiveCalls = activeCalls > 0
        condition.unlock()

        if hasActiveCalls {
            // Wake any in-flight `mc_service_connect_clipboard` wait loop before
            // draining active callers; `ptr` remains live until `activeCalls == 0`.
            if let res = mc_service_disconnect_clipboard(ptr) {
                mc_string_free(res)
            }
        }

        condition.lock()
        while activeCalls > 0 {
            condition.wait()
        }
        let taken = handle
        handle = nil
        condition.unlock()

        if let taken {
            mc_service_stop(taken)
        }
    }
}

struct CameraTestReport: Decodable, Sendable {
    let testedCameraId: UInt32
    let associationConfirmed: Bool
    let releaseConfirmed: Bool
    let videoFrameReceived: Bool?
    let videoCodec: String?
    let streamWidth: UInt32?
    let streamHeight: UInt32?
}

public struct PhoneLens: Decodable, Sendable, Equatable {
    public let cameraId: UInt32
    public let facing: String
    public let sizes: [String]
    public let maxFps: Int?

    public var title: String {
        switch facing {
        case "front": "前置镜头"
        case "back": "后置镜头"
        default: "镜头 \(cameraId)"
        }
    }

    public var shortTitle: String {
        switch facing {
        case "front": "前置"
        case "back": "后置"
        default: "镜头 \(cameraId)"
        }
    }
}

public enum CameraOrientationMode: String, Decodable, Sendable, Equatable {
    case auto
    case portrait
    case landscape
}

public struct CameraCropRect: Decodable, Sendable, Equatable {
    public let x: UInt32
    public let y: UInt32
    public let width: UInt32
    public let height: UInt32

    public init(x: UInt32, y: UInt32, width: UInt32, height: UInt32) {
        self.x = x
        self.y = y
        self.width = width
        self.height = height
    }
}

public struct CameraPresentation: Decodable, Sendable, Equatable {
    public let portrait: Bool
    public let rotationDegrees: UInt16
    public let aspectWidth: UInt32
    public let aspectHeight: UInt32
    public let cropToFill: Bool
    public let cropRect: CameraCropRect?
    public let deviceOrientation: UInt16?
    public let mode: CameraOrientationMode

    public init(
        portrait: Bool,
        rotationDegrees: UInt16 = 0,
        aspectWidth: UInt32,
        aspectHeight: UInt32,
        cropToFill: Bool = false,
        cropRect: CameraCropRect? = nil,
        deviceOrientation: UInt16? = nil,
        mode: CameraOrientationMode = .auto
    ) {
        self.portrait = portrait
        self.rotationDegrees = rotationDegrees
        self.aspectWidth = aspectWidth
        self.aspectHeight = aspectHeight
        self.cropToFill = cropToFill
        self.cropRect = cropRect
        self.deviceOrientation = deviceOrientation
        self.mode = mode
    }

    public static let defaultLandscape = CameraPresentation(
        portrait: false,
        rotationDegrees: 0,
        aspectWidth: 16,
        aspectHeight: 9,
        cropToFill: false,
        cropRect: nil,
        deviceOrientation: nil,
        mode: .auto
    )
}

public enum CameraStreamEvent: Decodable, Sendable, Equatable {
    case connecting
    case streaming(cameraId: UInt32, facing: String, width: UInt32, height: UInt32, lenses: [PhoneLens])
    case localStreamChanged(url: String?)
    case orientationChanged(degrees: Int64, presentation: CameraPresentation)
    case stopped(reason: String)
    case error(message: String)

    private enum CodingKeys: String, CodingKey {
        case kind
        case cameraId = "camera_id"
        case facing
        case width
        case height
        case lenses
        case url
        case degrees
        case presentation
        case reason
        case message
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let kind = try container.decode(String.self, forKey: .kind)
        switch kind {
        case "connecting":
            self = .connecting
        case "streaming":
            self = .streaming(
                cameraId: try container.decode(UInt32.self, forKey: .cameraId),
                facing: try container.decode(String.self, forKey: .facing),
                width: try container.decode(UInt32.self, forKey: .width),
                height: try container.decode(UInt32.self, forKey: .height),
                lenses: try container.decodeIfPresent([PhoneLens].self, forKey: .lenses) ?? []
            )
        case "local_stream_changed":
            self = .localStreamChanged(url: try container.decodeIfPresent(String.self, forKey: .url))
        case "orientation_changed":
            let degrees = try container.decode(Int64.self, forKey: .degrees)
            let presentation = try container.decodeIfPresent(CameraPresentation.self, forKey: .presentation)
                ?? CameraPresentation(
                    portrait: false,
                    rotationDegrees: 0,
                    aspectWidth: 16,
                    aspectHeight: 9,
                    cropToFill: false,
                    cropRect: nil,
                    deviceOrientation: UInt16(exactly: ((degrees % 360) + 360) % 360),
                    mode: .auto
                )
            self = .orientationChanged(degrees: degrees, presentation: presentation)
        case "stopped":
            self = .stopped(reason: try container.decode(String.self, forKey: .reason))
        case "error":
            self = .error(message: try container.decode(String.self, forKey: .message))
        default:
            self = .error(message: "未知相机状态：\(kind)")
        }
    }
}

public struct RecentPhoneApp: Decodable, Sendable {
    public let icon: Data
    public let name: String
    public let package: String
}

public struct MirrorStartOptions: Encodable, Sendable {
    public let target: String?
    public let deviceName: String
    public let width: UInt32
    public let height: UInt32
    public let useAccount: Bool
    public let trustRsaPubPKCS1Hex: String?
    public let touchIdAvailable: Bool
    /// Whether this cast primary should also carry UniversalClipboard over its
    /// own same-account `00150323` Mesh.
    public let syncClipboard: Bool

    enum CodingKeys: String, CodingKey {
        case target
        case deviceName = "device_name"
        case width
        case height
        case useAccount = "use_account"
        case trustRsaPubPKCS1Hex = "trust_rsa_pub_pkcs1_hex"
        case touchIdAvailable = "touch_id_available"
        case syncClipboard = "sync_clipboard"
    }

    public init(
        target: String?,
        deviceName: String,
        width: UInt32 = 1080,
        height: UInt32 = 2400,
        useAccount: Bool = true,
        trustRsaPubPKCS1Hex: String? = nil,
        touchIdAvailable: Bool = false,
        syncClipboard: Bool = false
    ) {
        self.target = target
        self.deviceName = deviceName
        self.width = width
        self.height = height
        self.useAccount = useAccount
        self.trustRsaPubPKCS1Hex = trustRsaPubPKCS1Hex
        self.touchIdAvailable = touchIdAvailable
        self.syncClipboard = syncClipboard
    }
}

public enum MirrorCodec: UInt8, Sendable {
    case h264 = 0
    case hevc = 1
}

public enum MirrorMouseAction: Int32, Sendable {
    case leftDown = 0
    case leftUp = 1
    case rightDown = 2
    case rightUp = 3
    case leftDoubleClick = 4
    case move = 5
    case wheelForward = 6
    case wheelBackward = 7
    case wheelLeft = 8
    case wheelRight = 9
}

public enum MirrorTouchAction: Int32, Sendable {
    case down = 0
    case up = 1
    case move = 2
    case cancel = 3
}

public struct MirrorTouchPoint: Equatable {
    public let id: Int32
    public let x: Int32
    public let y: Int32

    public init(id: Int32, x: Int32, y: Int32) {
        self.id = id
        self.x = x
        self.y = y
    }
}

public enum MirrorCommandType: Int32, Sendable {
    case home = 0
    case back = 1
    case menu = 2
}

public enum MirrorDragAction: Int32, Sendable {
    case start = 0
    case enter = 1
    case leave = 2
    case move = 3
    case drop = 4
    case cancel = 5
    case finish = 6
    case shadow = 7
    case acceptable = 8
    case clean = 9
}

public struct MirrorDragFile: Codable, Sendable, Equatable {
    public let path: String
    public let name: String
    public let size: UInt64

    public init(path: String, name: String, size: UInt64) {
        self.path = path
        self.name = name
        self.size = size
    }
}

public enum MirrorStateEvent: Decodable, Sendable, Equatable {
    case connecting
    case awaitingPhoneConfirmation
    case configured(sessionId: UInt64, screenId: UInt32, width: UInt32, height: UInt32, mirrorPort: UInt32, isLandscape: Bool)
    case streaming(width: UInt32, height: UInt32, codec: String)
    case trustStatus(locked: Bool, bound: Bool, enableStatus: UInt32, authenticating: Bool, message: String)
    case trustAuthRequest(requestId: UInt64, operation: String, peerDid: String, payloadHex: String)
    case dragAcceptable(sessionId: UInt64, acceptable: Bool)
    case dragStatus(sessionId: UInt64, phase: String, message: String)
    case dragFromPhone(sessionId: UInt64, screenId: UInt32, action: String, files: [MirrorDragFile], text: String?, shadowBase64: String?)
    case dragFileReceived(sessionId: UInt64, filename: String, path: String, bytes: UInt64)
    case stopped(reason: String)

    enum CodingKeys: String, CodingKey {
        case kind
        case sessionId = "session_id"
        case screenId = "screen_id"
        case width
        case height
        case mirrorPort = "mirror_port"
        case isLandscape = "is_landscape"
        case codec
        case locked
        case bound
        case enableStatus = "enable_status"
        case authenticating
        case message
        case requestId = "request_id"
        case operation
        case peerDid = "peer_did"
        case payloadHex = "payload_hex"
        case acceptable
        case phase
        case action
        case files
        case text
        case shadowBase64 = "shadow_base64"
        case filename
        case path
        case bytes
        case reason
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let kind = try container.decode(String.self, forKey: .kind)
        switch kind {
        case "connecting":
            self = .connecting
        case "awaiting_phone_confirmation":
            self = .awaitingPhoneConfirmation
        case "configured":
            self = .configured(
                sessionId: try container.decode(UInt64.self, forKey: .sessionId),
                screenId: try container.decode(UInt32.self, forKey: .screenId),
                width: try container.decode(UInt32.self, forKey: .width),
                height: try container.decode(UInt32.self, forKey: .height),
                mirrorPort: try container.decode(UInt32.self, forKey: .mirrorPort),
                isLandscape: try container.decode(Bool.self, forKey: .isLandscape)
            )
        case "streaming":
            self = .streaming(
                width: try container.decode(UInt32.self, forKey: .width),
                height: try container.decode(UInt32.self, forKey: .height),
                codec: try container.decode(String.self, forKey: .codec)
            )
        case "trust_status":
            self = .trustStatus(
                locked: try container.decode(Bool.self, forKey: .locked),
                bound: try container.decode(Bool.self, forKey: .bound),
                enableStatus: try container.decode(UInt32.self, forKey: .enableStatus),
                authenticating: try container.decode(Bool.self, forKey: .authenticating),
                message: try container.decode(String.self, forKey: .message)
            )
        case "trust_auth_request":
            self = .trustAuthRequest(
                requestId: try container.decode(UInt64.self, forKey: .requestId),
                operation: try container.decode(String.self, forKey: .operation),
                peerDid: try container.decode(String.self, forKey: .peerDid),
                payloadHex: try container.decode(String.self, forKey: .payloadHex)
            )
        case "drag_acceptable":
            self = .dragAcceptable(
                sessionId: try container.decode(UInt64.self, forKey: .sessionId),
                acceptable: try container.decode(Bool.self, forKey: .acceptable)
            )
        case "drag_status":
            self = .dragStatus(
                sessionId: try container.decode(UInt64.self, forKey: .sessionId),
                phase: try container.decode(String.self, forKey: .phase),
                message: try container.decode(String.self, forKey: .message)
            )
        case "drag_from_phone":
            self = .dragFromPhone(
                sessionId: try container.decode(UInt64.self, forKey: .sessionId),
                screenId: try container.decode(UInt32.self, forKey: .screenId),
                action: try container.decode(String.self, forKey: .action),
                files: try container.decodeIfPresent([MirrorDragFile].self, forKey: .files) ?? [],
                text: try container.decodeIfPresent(String.self, forKey: .text),
                shadowBase64: try container.decodeIfPresent(String.self, forKey: .shadowBase64)
            )
        case "drag_file_received":
            self = .dragFileReceived(
                sessionId: try container.decode(UInt64.self, forKey: .sessionId),
                filename: try container.decode(String.self, forKey: .filename),
                path: try container.decode(String.self, forKey: .path),
                bytes: try container.decode(UInt64.self, forKey: .bytes)
            )
        case "stopped":
            self = .stopped(reason: try container.decode(String.self, forKey: .reason))
        default:
            self = .stopped(reason: kind)
        }
    }
}

public struct MirrorAudioPacket: Sendable {
    public enum Codec: UInt8, Sendable {
        case aacLC = 0
        case pcmS16LE = 1
    }

    public let data: Data
    public let codec: Codec
    public let sampleRate: UInt32
    public let channels: UInt8
    public let frameCount: UInt32
    public let pts90kHz: UInt64?
}

public enum MirrorAudioPolicy {
    public static var maxSubmissions: Int {
        Int(mc_mirror_audio_max_submissions())
    }

    public static func maxQueuedFrames(sampleRate: UInt32) -> UInt32 {
        mc_mirror_audio_max_queued_frames(sampleRate)
    }

    public static func softLimit(_ samples: UnsafeMutablePointer<Float>, count: Int) {
        guard count > 0 else { return }
        mc_mirror_audio_soft_limit_f32(samples, count)
    }
}

public final class ManagedMirrorSession: @unchecked Sendable {
    private final class CallbackBox: @unchecked Sendable {
        let onVideo: @Sendable (Data, MirrorCodec, UInt64?, Bool) -> Void
        let onAudio: @Sendable (MirrorAudioPacket) -> Void
        let onState: @Sendable (MirrorStateEvent) -> Void

        init(
            onVideo: @escaping @Sendable (Data, MirrorCodec, UInt64?, Bool) -> Void,
            onAudio: @escaping @Sendable (MirrorAudioPacket) -> Void,
            onState: @escaping @Sendable (MirrorStateEvent) -> Void
        ) {
            self.onVideo = onVideo
            self.onAudio = onAudio
            self.onState = onState
        }
    }

    private let condition = NSCondition()
    private var handle: OpaquePointer?
    private var retainedBox: UnsafeMutableRawPointer?
    private var activeCalls: Int = 0
    private var isStopping = false

    public enum Display {
        case main(MirrorStartOptions)
        case application(parent: ManagedMirrorSession, package: String, viewport: MirrorAppViewport? = nil)
    }

    public init(
        display: Display,
        onVideo: @escaping @Sendable (Data, MirrorCodec, UInt64?, Bool) -> Void,
        onAudio: @escaping @Sendable (MirrorAudioPacket) -> Void = { _ in },
        onState: @escaping @Sendable (MirrorStateEvent) -> Void
    ) throws {
        let argument: String
        switch display {
        case .main(let options):
            argument = String(decoding: try JSONEncoder().encode(options), as: UTF8.self)
        case .application(_, let package, _):
            argument = package
        }

        let box = CallbackBox(onVideo: onVideo, onAudio: onAudio, onState: onState)
        let boxPtr = Unmanaged.passRetained(box).toOpaque()
        var errPtr: UnsafeMutablePointer<CChar>?

        let videoCallback: McMirrorVideoCallback = { dataPtr, len, codecRaw, pts, hasPts, isKeyframe, userData in
            guard let dataPtr, len > 0, let userData else { return }
            let box = Unmanaged<CallbackBox>.fromOpaque(userData).takeUnretainedValue()
            let bytes = Data(bytes: dataPtr, count: Int(len))
            let codec = MirrorCodec(rawValue: codecRaw) ?? .h264
            box.onVideo(bytes, codec, hasPts ? pts : nil, isKeyframe)
        }

        let audioCallback: McMirrorAudioCallback = { data, length, codec, sampleRate, channels, frames, pts, hasPts, userData in
            guard let data, length > 0, let userData, let codec = MirrorAudioPacket.Codec(rawValue: codec) else {
                return
            }
            let box = Unmanaged<CallbackBox>.fromOpaque(userData).takeUnretainedValue()
            box.onAudio(MirrorAudioPacket(
                data: Data(bytes: data, count: Int(length)),
                codec: codec,
                sampleRate: sampleRate,
                channels: channels,
                frameCount: frames,
                pts90kHz: hasPts ? pts : nil
            ))
        }

        let stateCallback: McMirrorStateCallback = { stateJsonPtr, userData in
            guard let stateJsonPtr, let userData else { return }
            let box = Unmanaged<CallbackBox>.fromOpaque(userData).takeUnretainedValue()
            let jsonText = String(cString: stateJsonPtr)
            guard let raw = jsonText.data(using: .utf8),
                  let event = try? JSONDecoder().decode(MirrorStateEvent.self, from: raw)
            else { return }
            box.onState(event)
        }

        let created = argument.withCString { cStr -> OpaquePointer? in
            switch display {
            case .main:
                return mc_mirror_start_with_audio(cStr, videoCallback, audioCallback, stateCallback, boxPtr, &errPtr)
            case .application(let parent, _, let viewport):
                return parent.withHandle(default: nil) { parentHandle in
                    if let viewport {
                        return mc_mirror_open_window_with_config(
                            parentHandle,
                            cStr,
                            viewport.width,
                            viewport.height,
                            viewport.density,
                            videoCallback,
                            audioCallback,
                            stateCallback,
                            boxPtr,
                            &errPtr
                        )
                    }
                    return mc_mirror_open_window(parentHandle, cStr, videoCallback, audioCallback, stateCallback, boxPtr, &errPtr)
                }
            }
        }
        if let errMsg = RustCore.decodeErrorEnvelope(errPtr) {
            Unmanaged<CallbackBox>.fromOpaque(boxPtr).release()
            throw RustCoreError.remote(errMsg)
        }
        guard let created else {
            Unmanaged<CallbackBox>.fromOpaque(boxPtr).release()
            throw RustCoreError.nullPointer
        }
        self.handle = created
        self.retainedBox = boxPtr
    }

    deinit {
        stop()
    }

    private func withHandle<T>(default defaultValue: T, _ body: (OpaquePointer) -> T) -> T {
        condition.lock()
        guard !isStopping, let ptr = handle else {
            condition.unlock()
            return defaultValue
        }
        activeCalls += 1
        condition.unlock()

        defer {
            condition.lock()
            activeCalls -= 1
            if activeCalls == 0 {
                condition.broadcast()
            }
            condition.unlock()
        }
        return body(ptr)
    }

    public func sendMouse(action: MirrorMouseAction, x: Int32, y: Int32, scrollDelta: Int32 = 0) {
        withHandle(default: ()) { ptr in
            _ = mc_mirror_send_mouse(ptr, action.rawValue, x, y, scrollDelta)
        }
    }

    public func sendTouch(action: MirrorTouchAction, x: Int32, y: Int32) {
        withHandle(default: ()) { ptr in
            _ = mc_mirror_send_touch(ptr, action.rawValue, x, y)
        }
    }

    public func sendTouchFrame(action: UInt32, points: [MirrorTouchPoint]) {
        let coords = points.map { McMirrorTouchPoint(x: $0.x, y: $0.y, pointer_id: $0.id) }
        withHandle(default: ()) { ptr in
            _ = coords.withUnsafeBufferPointer {
                mc_mirror_send_touch_frame(ptr, action, $0.baseAddress, $0.count)
            }
        }
    }

    public func resizeApplication(width: UInt32, height: UInt32, density: UInt32 = 0) {
        withHandle(default: ()) { ptr in
            _ = mc_mirror_resize_window_with_density(ptr, width, height, density)
        }
    }

    public func sendCommand(_ command: MirrorCommandType, down: Bool) {
        withHandle(default: ()) { ptr in
            _ = mc_mirror_send_command(ptr, command.rawValue, down)
        }
    }

    public func sendKey(code: Int32, meta: Int32, down: Bool, text: String? = nil) {
        withHandle(default: ()) { ptr in
            if let text {
                text.withCString { cStr in
                    _ = mc_mirror_send_key(ptr, code, meta, down, cStr)
                }
            } else {
                _ = mc_mirror_send_key(ptr, code, meta, down, nil)
            }
        }
    }

    @discardableResult
    public func sendDrag(
        sessionId: UInt64,
        action: MirrorDragAction,
        x: Int32 = 0,
        y: Int32 = 0,
        files: [MirrorDragFile] = [],
        text: String? = nil
    ) -> Bool {
        withHandle(default: false) { ptr in
            if files.isEmpty && (text?.isEmpty ?? true) {
                return mc_mirror_send_drag(ptr, sessionId, action.rawValue, x, y, nil) == 0
            }
            struct DragPayload: Encodable {
                let files: [MirrorDragFile]
                let text: String?
            }
            guard let data = try? JSONEncoder().encode(DragPayload(files: files, text: text)),
                  let json = String(data: data, encoding: .utf8)
            else {
                return false
            }
            return json.withCString { cStr in
                mc_mirror_send_drag(ptr, sessionId, action.rawValue, x, y, cStr) == 0
            }
        }
    }

    public func sendTrustAction(bind: Bool, unlockUI: Bool = true) {
        withHandle(default: ()) { ptr in
            let action: UInt32 = bind ? 1 : 2
            _ = mc_mirror_send_trust_action(ptr, action, unlockUI)
        }
    }

    @discardableResult
    public func submitTrustResponse(
        requestId: UInt64,
        ok: Bool,
        dataHex: String,
        errorCode: Int32
    ) -> Bool {
        withHandle(default: false) { ptr in
            dataHex.withCString { cStr in
                mc_mirror_submit_trust_response(ptr, requestId, ok, cStr, errorCode)
            }
        }
    }

    @discardableResult
    public func updateTrustCapability(rsaPubPKCS1Hex: String?, touchIdAvailable: Bool) -> Bool {
        withHandle(default: false) { ptr in
            if let rsaPubPKCS1Hex {
                return rsaPubPKCS1Hex.withCString { cStr in
                    mc_mirror_update_trust_capability(ptr, cStr, touchIdAvailable)
                }
            }
            return mc_mirror_update_trust_capability(ptr, nil, touchIdAvailable)
        }
    }

    public func stop() {
        condition.lock()
        guard !isStopping, handle != nil || retainedBox != nil else {
            condition.unlock()
            return
        }
        isStopping = true
        while activeCalls > 0 {
            condition.wait()
        }
        let pair = (handle, retainedBox)
        handle = nil
        retainedBox = nil
        condition.unlock()

        if let handlePtr = pair.0 {
            mc_mirror_stop(handlePtr)
        }
        if let boxPtr = pair.1 {
            Unmanaged<CallbackBox>.fromOpaque(boxPtr).release()
        }
    }
}

public final class ManagedCameraSession: @unchecked Sendable {
    private final class CallbackBox: @unchecked Sendable {
        let onVideo: @Sendable (Data, MirrorCodec, UInt64?, Bool) -> Void
        let onState: @Sendable (CameraStreamEvent) -> Void

        init(
            onVideo: @escaping @Sendable (Data, MirrorCodec, UInt64?, Bool) -> Void,
            onState: @escaping @Sendable (CameraStreamEvent) -> Void
        ) {
            self.onVideo = onVideo
            self.onState = onState
        }
    }

    private let lock = NSLock()
    private var handle: OpaquePointer?
    private var retainedBox: UnsafeMutableRawPointer?

    public init(
        options: MirrorStartOptions,
        cameraId: UInt32? = nil,
        onVideo: @escaping @Sendable (Data, MirrorCodec, UInt64?, Bool) -> Void,
        onState: @escaping @Sendable (CameraStreamEvent) -> Void
    ) throws {
        let optionsJson = String(decoding: try JSONEncoder().encode(options), as: UTF8.self)
        let rawCameraId = cameraId ?? UInt32.max
        let box = CallbackBox(onVideo: onVideo, onState: onState)
        let boxPtr = Unmanaged.passRetained(box).toOpaque()
        var errPtr: UnsafeMutablePointer<CChar>?

        let videoCallback: McMirrorVideoCallback = { dataPtr, len, codecRaw, pts, hasPts, isKeyframe, userData in
            guard let dataPtr, len > 0, let userData else { return }
            let box = Unmanaged<CallbackBox>.fromOpaque(userData).takeUnretainedValue()
            let bytes = Data(bytes: dataPtr, count: Int(len))
            let codec = MirrorCodec(rawValue: codecRaw) ?? .hevc
            box.onVideo(bytes, codec, hasPts ? pts : nil, isKeyframe)
        }

        let stateCallback: McMirrorStateCallback = { stateJsonPtr, userData in
            guard let stateJsonPtr, let userData else { return }
            let box = Unmanaged<CallbackBox>.fromOpaque(userData).takeUnretainedValue()
            let jsonText = String(cString: stateJsonPtr)
            guard let raw = jsonText.data(using: .utf8),
                  let event = try? JSONDecoder().decode(CameraStreamEvent.self, from: raw)
            else { return }
            box.onState(event)
        }

        let created = optionsJson.withCString { cStr in
            mc_camera_start(cStr, rawCameraId, videoCallback, stateCallback, boxPtr, &errPtr)
        }
        if let errMsg = RustCore.decodeErrorEnvelope(errPtr) {
            Unmanaged<CallbackBox>.fromOpaque(boxPtr).release()
            throw RustCoreError.remote(errMsg)
        }
        guard let created else {
            Unmanaged<CallbackBox>.fromOpaque(boxPtr).release()
            throw RustCoreError.nullPointer
        }
        self.handle = created
        self.retainedBox = boxPtr
    }

    deinit {
        stop()
    }

    @discardableResult
    public func switchLens(_ cameraId: UInt32) -> Bool {
        lock.withLock {
            guard let handle else { return false }
            return mc_camera_switch_lens(handle, cameraId)
        }
    }

    @discardableResult
    public func setLocalStream(_ enabled: Bool) -> Bool {
        lock.withLock {
            guard let handle else { return false }
            return mc_camera_set_local_stream(handle, enabled)
        }
    }

    @discardableResult
    public func setOrientationMode(_ mode: CameraOrientationMode) -> Bool {
        lock.withLock {
            guard let handle else { return false }
            return mode.rawValue.withCString { cStr in
                mc_camera_set_orientation_mode(handle, cStr)
            }
        }
    }

    @discardableResult
    public func rotateClockwise() -> Bool {
        lock.withLock {
            guard let handle else { return false }
            return mc_camera_rotate_clockwise(handle)
        }
    }

    @discardableResult
    public func resetRotation() -> Bool {
        lock.withLock {
            guard let handle else { return false }
            return mc_camera_reset_rotation(handle)
        }
    }

    public func stop() {
        let taken: (OpaquePointer?, UnsafeMutableRawPointer?) = lock.withLock {
            let pair = (handle, retainedBox)
            handle = nil
            retainedBox = nil
            return pair
        }
        if let handlePtr = taken.0 {
            mc_camera_stop(handlePtr)
        }
        if let boxPtr = taken.1 {
            Unmanaged<CallbackBox>.fromOpaque(boxPtr).release()
        }
    }
}

/// Expands dropped file/directory URLs into concrete regular files suitable for sending.
public func expandDroppedFileURLs(_ urls: [URL], maxFiles: Int = 200) -> [URL] {
    let fm = FileManager.default
    var seen = Set<String>()
    var results: [URL] = []

    func appendFile(_ url: URL) {
        guard results.count < maxFiles else { return }
        let standardized = url.standardizedFileURL
        let path = standardized.path
        guard !path.isEmpty,
              standardized.lastPathComponent != ".DS_Store",
              !seen.contains(path)
        else { return }

        var isDir: ObjCBool = false
        guard fm.fileExists(atPath: path, isDirectory: &isDir) else { return }
        if !isDir.boolValue {
            seen.insert(path)
            results.append(standardized)
        } else if let enumerator = fm.enumerator(
            at: standardized,
            includingPropertiesForKeys: [.isRegularFileKey, .isHiddenKey],
            options: [.skipsHiddenFiles, .skipsPackageDescendants]
        ) {
            for case let child as URL in enumerator {
                if results.count >= maxFiles { break }
                let values = try? child.resourceValues(forKeys: [.isRegularFileKey, .isHiddenKey])
                if values?.isRegularFile == true && values?.isHidden != true {
                    let childPath = child.standardizedFileURL.path
                    if child.lastPathComponent != ".DS_Store" && !seen.contains(childPath) {
                        seen.insert(childPath)
                        results.append(child.standardizedFileURL)
                    }
                }
            }
        }
    }

    for url in urls where url.isFileURL {
        appendFile(url)
    }
    return results
}
