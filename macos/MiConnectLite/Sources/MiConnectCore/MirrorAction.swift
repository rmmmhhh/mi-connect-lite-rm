import Foundation
public enum MirrorAction: UInt8, Codable, CaseIterable, Sendable {
    case desktop = 1
    case application
    case handoff

    public var title: String {
        switch self {
        case .desktop: "妙享桌面"
        case .application: "独立窗口"
        case .handoff: "应用接力"
        }
    }
}

/// Only routing metadata travels to the helper, never the notification text.
public struct PhoneApplication: Codable, Sendable, Equatable {
    public let peerDid: String
    public let package: String
    public let name: String
}

/// One JSON line per request, including when several clicks share a pipe read.
public struct MirrorCommand: Codable, Sendable, Equatable {
    public let action: MirrorAction
    public let application: PhoneApplication?

    public init(action: MirrorAction, application: PhoneApplication? = nil) {
        self.action = action
        self.application = application
    }

    public var line: String {
        String(decoding: (try? JSONEncoder().encode(self)) ?? Data(), as: UTF8.self)
    }

    public init?(line: String) {
        if let raw = UInt8(line), let action = MirrorAction(rawValue: raw) {
            self.init(action: action)
        } else if let decoded = try? JSONDecoder().decode(Self.self, from: Data(line.utf8)) {
            self = decoded
        } else {
            return nil
        }
    }
}
