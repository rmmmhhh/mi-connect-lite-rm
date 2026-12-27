import AppKit
import Foundation
import Security
import SwiftUI
import Testing
@testable import MiConnectCore
@testable import MiConnectMirrorKit

@Test
func rustCoreAccountStatusAndServiceLifecycle() throws {
    let account = try RustCore.accountStatus()
    #expect(!account.accountPath.isEmpty)
    #expect(!account.certPath.isEmpty)

    let inbox = FileManager.default.temporaryDirectory
        .appendingPathComponent("mcl-swift-test-\(UUID().uuidString)")
    defer { try? FileManager.default.removeItem(at: inbox) }

    let config = ServiceConfig(
        deviceName: "Swift Test Mac",
        inboxDir: inbox.path,
        autoAccept: true,
        clipboardEnabled: true,
        externalClipboard: true,
        useAccount: false,
        port: 0
    )
    let service = try ManagedNativeService(config: config)
    let status = try service.status()
    #expect(status.running)
    #expect(status.listenPort > 0)
    #expect(service.eventSequence() >= 1)
    #expect(service.setNotificationSync(false))
    #expect(service.reloadNotificationConfig())
    try service.pushClipboardText("hello MiConnectLite")

    let events = try service.pollEvents()
    let hasServerStarted = events.contains { event in
        if case .serverStarted = event {
            return true
        }
        return false
    }
    #expect(hasServerStarted)
    service.stop()
}

@Test
func clipboardRetryPolicyStaysInRust() throws {
    let now = Date()
    let initial = ClipboardRetryState(backoffSecs: 8, nextRetryAt: .distantPast)
    let failed = try RustCore.applyClipboardRetry(initial, event: .connectFailed, now: now)
    #expect(failed.backoffSecs == 16)
    #expect(failed.nextRetryAt == now.addingTimeInterval(8))

    let conditions = ClipboardAutoConnectConditions(
        clipboardEnabled: true,
        notificationSync: false,
        serviceRunning: true,
        mirrorOpen: false,
        connectingClipboard: false,
        userDisconnected: false,
        useAccount: true,
        certEnrolled: true,
        clipboardActive: false,
        meshSynced: false
    )
    let early = try RustCore.shouldAutoConnectClipboard(
        state: failed, conditions: conditions, now: now.addingTimeInterval(7.9)
    )
    #expect(!early)
    let due = try RustCore.shouldAutoConnectClipboard(
        state: failed, conditions: conditions, now: now.addingTimeInterval(8)
    )
    #expect(due)

    let resumed = try RustCore.applyClipboardRetry(
        failed, event: .resumeAfterMirror, now: now
    )
    #expect(resumed.nextRetryAt == now.addingTimeInterval(1))
}

@Test
func expandsDroppedFilesAndSkipsHiddenEntries() throws {
    let root = FileManager.default.temporaryDirectory
        .appendingPathComponent("mcl-drop-expand-\(UUID().uuidString)")
    let nested = root.appendingPathComponent("photos")
    try FileManager.default.createDirectory(at: nested, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: root) }

    let f1 = root.appendingPathComponent("note.txt")
    let f2 = nested.appendingPathComponent("pic.jpg")
    let dsStore = root.appendingPathComponent(".DS_Store")
    try Data("hi".utf8).write(to: f1)
    try Data("jpg".utf8).write(to: f2)
    try Data("junk".utf8).write(to: dsStore)

    let expanded = expandDroppedFileURLs([root, f1])
    let names = Set(expanded.map(\.lastPathComponent))
    #expect(names == ["note.txt", "pic.jpg"])
    #expect(expanded.count == 2)
}

@Test
func rustProbePlanFiltersLocalAndDuplicateEndpoints() throws {
    let hint = BleLyraHint(did: "ABCD0123", uidHashHex: "AB12", ip: "192.0.2.1", port: 8080, deviceType: 1)
    let plan = try RustCore.probePlan(
        mdns: [], hints: [hint, hint], cached: [], localDid: nil, localHash: "ab12"
    )
    #expect(plan.targets == ["192.0.2.1:8080"])
    #expect(plan.hasFallback)
    let local = try RustCore.probePlan(
        mdns: [], hints: [hint], cached: [], localDid: "abcd0123", localHash: nil
    )
    #expect(local.targets.isEmpty)
    #expect(!local.hasFallback)
}

@Test
func mergeDiscoveredPeersKeepsRecentPeersAndPrunesExpired() {
    let now = Date()
    let stalePeer = DiscoveredPeer(
        did: "11112222",
        name: "Old Phone",
        ip: "192.168.1.50",
        port: 35000,
        uidHashHex: "0000",
        sameAccount: false
    )
    let activePeer = DiscoveredPeer(
        did: "9160C327",
        name: "Xiaomi 16",
        ip: "192.168.1.2",
        port: 38911,
        uidHashHex: "AF5F",
        sameAccount: true
    )
    var lastSeen: [String: Date] = [
        stalePeer.did: now.addingTimeInterval(-600),
        activePeer.did: now.addingTimeInterval(-10),
    ]

    // An empty discovery poll should keep the still-fresh Xiaomi 16 and prune only the expired peer.
    let merged = mergeDiscoveredPeers(
        existing: [stalePeer, activePeer],
        lastSeen: &lastSeen,
        discovered: [],
        now: now,
        ttl: 300
    )
    #expect(merged == [activePeer])
    #expect(lastSeen[stalePeer.did] == nil)
}

@Test
func menuBarTemplateIconHasExpectedSizeAndTemplateFlag() {
    let online = AppIconFactory.menuBarTemplateImage(running: true, transferring: false)
    #expect(online.isTemplate)
    #expect(online.size == NSSize(width: 18, height: 18))
    #expect(!online.representations.isEmpty)

    let sending = AppIconFactory.menuBarTemplateImage(running: true, transferring: true)
    #expect(sending.isTemplate)
    #expect(sending.size == NSSize(width: 18, height: 18))
}

@Test
func semanticVersionComparisonHandlesPrefixesAndMultiDigitNumbers() {
    #expect(compareSemanticVersions("0.1.0", "v0.1.0") == .orderedSame)
    #expect(compareSemanticVersions("v0.2.0", "0.1.0") == .orderedDescending)
    #expect(compareSemanticVersions("v0.10.0", "v0.2.0") == .orderedDescending)
    #expect(compareSemanticVersions("0.1.0", "0.1.1") == .orderedAscending)
    #expect(compareSemanticVersions("v0.1.1-beta.1", "0.1.0") == .orderedDescending)
}

@Test
func githubReleaseDecodesTagAndUrl() throws {
    let sample = """
    {
      "tag_name": "v0.2.0",
      "name": "MiConnectLite 0.2.0",
      "html_url": "https://github.com/CakeAL/mi-connect-lite/releases/tag/v0.2.0",
      "published_at": "2026-12-05T12:00:00Z"
    }
    """
    let release = try JSONDecoder().decode(GitHubRelease.self, from: Data(sample.utf8))
    #expect(release.tagName == "v0.2.0")
    #expect(release.name == "MiConnectLite 0.2.0")
    #expect(release.htmlUrl == "https://github.com/CakeAL/mi-connect-lite/releases/tag/v0.2.0")
}

@Test
func appMetadataDefaultsToVersion030() {
    #expect(AppMetadata.fallbackVersion == "0.3.0")
    #expect(AppMetadata.currentVersion == "0.3.0")
    #expect(AppMetadata.githubRepoURL.absoluteString == "https://github.com/CakeAL/mi-connect-lite")
}

@Test
func mirrorParserSplitsAnnexBH264AndSeparatesParamSets() {
    var annexB = Data()
    // 4-byte start code SPS (type 7)
    annexB.append(contentsOf: [0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1E])
    // 3-byte start code PPS (type 8)
    annexB.append(contentsOf: [0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, 0x80])
    // 4-byte start code IDR slice (type 5)
    annexB.append(contentsOf: [0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21])

    let nalus = MirrorVideoParser.splitAnnexBNALUs(annexB)
    #expect(nalus.count == 3)

    let parsed = MirrorVideoParser.parseAccessUnit(annexB, codec: .h264)
    #expect(parsed.spsList.count == 1)
    #expect(parsed.ppsList.count == 1)
    #expect(parsed.vpsList.isEmpty)
    #expect(parsed.containsMediaSlice)
    // Length prefix (4 bytes BE = 4) + 4-byte IDR NALU
    #expect(parsed.samplePayload == Data([0x00, 0x00, 0x00, 0x04, 0x65, 0x88, 0x84, 0x21]))
}

@Test
func mirrorParserSplitsAnnexBHevcAndSeparatesVpsSpsPps() {
    var annexB = Data()
    // VPS type 32 => byte0 = (32 << 1) = 0x40
    annexB.append(contentsOf: [0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0C])
    // SPS type 33 => byte0 = 0x42
    annexB.append(contentsOf: [0x00, 0x00, 0x00, 0x01, 0x42, 0x01, 0x01])
    // PPS type 34 => byte0 = 0x44
    annexB.append(contentsOf: [0x00, 0x00, 0x00, 0x01, 0x44, 0x01, 0xC1])
    // IDR_W_RADL type 19 => byte0 = 0x26
    annexB.append(contentsOf: [0x00, 0x00, 0x00, 0x01, 0x26, 0x01, 0xAF, 0x10])

    let parsed = MirrorVideoParser.parseAccessUnit(annexB, codec: .hevc)
    #expect(parsed.vpsList.count == 1)
    #expect(parsed.spsList.count == 1)
    #expect(parsed.ppsList.count == 1)
    #expect(parsed.containsMediaSlice)
    #expect(parsed.samplePayload == Data([0x00, 0x00, 0x00, 0x04, 0x26, 0x01, 0xAF, 0x10]))
}

@Test
func mirrorParserHandlesSlicedDataAndSkipsMetadataOnlyFrames() {
    let storage = Data([0xFF, 0x00, 0x00, 0x01, 0x06, 0x82, 0xFF])
    let sliced = storage[1..<6]
    #expect(MirrorVideoParser.splitAnnexBNALUs(sliced) == [Data([0x06, 0x82])])
    let parsed = MirrorVideoParser.parseAccessUnit(sliced, codec: .h264)
    #expect(!parsed.containsMediaSlice)
}

@Test
func mirrorTrackpadSwipeStartsWithEnoughRoomForSlowHorizontalDrags() throws {
    let video = CGRect(x: 20, y: 10, width: 300, height: 600)
    let cursor = CGPoint(x: video.midX, y: video.midY)
    var right = MirrorTrackpadScrollStart()
    let belowThreshold = right.accumulate(CGPoint(x: 3, y: 1), at: cursor, in: video)
    #expect(belowThreshold == nil)
    let rightSwipe = right.accumulate(CGPoint(x: 5, y: 0), at: cursor, in: video)
    let rightStart = try #require(rightSwipe)
    #expect(video.maxX - rightStart.position.x >= video.width * 0.77)
    #expect(rightStart.position.y == cursor.y)
    #expect(rightStart.delta.x == 8)

    var left = MirrorTrackpadScrollStart()
    let leftSwipe = left.accumulate(CGPoint(x: -8, y: 1), at: cursor, in: video)
    let leftStart = try #require(leftSwipe)
    #expect(leftStart.position.x - video.minX >= video.width * 0.77)
    var vertical = MirrorTrackpadScrollStart()
    let verticalSwipe = vertical.accumulate(CGPoint(x: 1, y: 8), at: cursor, in: video)
    let verticalStart = try #require(verticalSwipe)
    #expect(verticalStart.position == cursor)
}

@Test
func mirrorTrackpadTransformKeepsBothFingersOrderedAndWithinThePhone() {
    let gesture = MirrorTrackpadTransform(
        anchor: MirrorTouchPoint(id: 0, x: 16, y: 1199),
        phoneSize: CGSize(width: 1080, height: 2400)
    )
    let start = gesture.points()
    let spread = gesture.points(scale: 2)
    let pinch = gesture.points(scale: 0.4)
    let rotated = gesture.points(rotation: .pi / 2)
    #expect(spread.map(\.id) == [0, 1])
    #expect(spread[0].x < start[0].x && spread[1].x > start[1].x)
    #expect(pinch[0].x > start[0].x && pinch[1].x < start[1].x)
    #expect(spread[0].x >= 0 && spread[1].x < 1080)
    #expect(rotated[0].x == rotated[1].x && rotated[0].y > rotated[1].y)
    #expect(MirrorTrackpadTransform.scale(forMagnification: 0.25) > 1.4)
    #expect(MirrorTrackpadTransform.scale(forMagnification: -0.25) < 0.7)
}

@Test
func mirrorPinchStartsWideAndCanShrinkOrSpreadNearScreenEdges() {
    for size in [CGSize(width: 1080, height: 2400), CGSize(width: 2400, height: 1080)] {
        let gesture = MirrorTrackpadTransform(
            anchor: MirrorTouchPoint(id: 0, x: 8, y: 16), phoneSize: size, kind: .pinch
        )
        let start = gesture.points()
        let spread = gesture.points(scale: 1.8)
        let pinch = gesture.points(scale: 0.7)
        func span(_ points: [MirrorTouchPoint]) -> Double {
            hypot(Double(points[1].x - points[0].x), Double(points[1].y - points[0].y))
        }
        #expect(span(start) > 0.4 * min(size.width, size.height))
        #expect(span(spread) > 1.75 * span(start))
        #expect(span(pinch) < 0.75 * span(start))
        #expect(spread.allSatisfy { $0.x >= 0 && $0.y >= 0 && $0.x < Int32(size.width) && $0.y < Int32(size.height) })
        #expect(abs((spread[0].x + spread[1].x) - (start[0].x + start[1].x)) <= 1)
        #expect(abs((pinch[0].y + pinch[1].y) - (start[0].y + start[1].y)) <= 1)
    }
}

@Test
func mirrorTrackpadNavigationSendsOneCommandPerThreeFingerDrag() {
    func touches(y: CGFloat) -> [CGPoint] {
        [CGPoint(x: 0.2, y: y), CGPoint(x: 0.5, y: y), CGPoint(x: 0.8, y: y)]
    }
    var navigation = MirrorTrackpadNavigation()
    let began = navigation.update(touches(y: 0.4))
    let smallMovement = navigation.update(touches(y: 0.44))
    let up = navigation.update(touches(y: 0.6))
    let held = navigation.update(touches(y: 0.8))
    _ = navigation.update([])
    let secondBegin = navigation.update(touches(y: 0.6))
    let down = navigation.update(touches(y: 0.4))
    #expect(began == nil && smallMovement == nil && secondBegin == nil)
    #expect(up == .menu && held == nil)
    #expect(down == .home)
}

@Test
func mirrorCapturedNavigationUsesPhysicalDirectionAndFiresOnce() {
    var up = MirrorCapturedNavigation()
    #expect(up.update(travel: 0.01, progress: -0.01, ended: false) == nil)
    #expect(up.update(travel: 0.07, progress: -0.1, ended: false) == .menu)
    #expect(up.update(travel: 0.4, progress: -0.4, ended: true) == nil)

    var down = MirrorCapturedNavigation()
    #expect(down.update(travel: -0.02, progress: 0.15, ended: true) == .home)

    var withoutContacts = MirrorCapturedNavigation()
    #expect(withoutContacts.update(travel: nil, progress: -0.2, ended: false) == nil)
    #expect(withoutContacts.update(travel: nil, progress: 0, ended: true) == .home)
}

@Test
func mirrorStateEventDecodesAllVariants() throws {
    let decoder = JSONDecoder()
    #expect(try decoder.decode(MirrorStateEvent.self, from: Data(#"{"kind":"connecting"}"#.utf8)) == .connecting)
    #expect(
        try decoder.decode(MirrorStateEvent.self, from: Data(#"{"kind":"awaiting_phone_confirmation"}"#.utf8))
            == .awaitingPhoneConfirmation
    )
    #expect(
        try decoder.decode(
            MirrorStateEvent.self,
            from: Data(#"{"kind":"configured","session_id":7,"screen_id":1,"width":1200,"height":2670,"mirror_port":37214,"is_landscape":false}"#.utf8)
        )
            == .configured(sessionId: 7, screenId: 1, width: 1200, height: 2670, mirrorPort: 37214, isLandscape: false)
    )
    #expect(
        try decoder.decode(
            MirrorStateEvent.self,
            from: Data(#"{"kind":"streaming","width":1200,"height":2670,"codec":"h264"}"#.utf8)
        )
            == .streaming(width: 1200, height: 2670, codec: "h264")
    )
    #expect(
        try decoder.decode(MirrorStateEvent.self, from: Data(#"{"kind":"stopped","reason":"stopped"}"#.utf8))
            == .stopped(reason: "stopped")
    )
}

@Test
func tccProtectedPathDetectionMatchesProtectedFoldersOnly() {
    let home = URL(fileURLWithPath: "/Users/example", isDirectory: true)
    #expect(AppModel.isMacOSTCCProtectedPath("/Users/example/Downloads", home: home))
    #expect(AppModel.isMacOSTCCProtectedPath("/Users/example/Downloads/sub", home: home))
    #expect(AppModel.isMacOSTCCProtectedPath("/Users/example/Desktop", home: home))
    #expect(AppModel.isMacOSTCCProtectedPath("/Users/example/Documents", home: home))
    #expect(!AppModel.isMacOSTCCProtectedPath("/Users/example/MiConnect", home: home))
}

@Test
func legacyPeerJSONDefaultsToDiscoveryAndDiscoveryOmitsSource() throws {
    let legacy = """
    {"did":"9160C327","name":"Xiaomi 16","ip":"192.168.1.2","port":38911,
     "uid_hash_hex":"AF5F","same_account":true}
    """
    let decoded = try JSONDecoder().decode(DiscoveredPeer.self, from: Data(legacy.utf8))
    #expect(decoded.source == .discovery)
    let encoded = try JSONEncoder().encode(decoded)
    let object = try JSONSerialization.jsonObject(with: encoded) as? [String: Any]
    #expect(object?["source"] == nil)

    let manual = DiscoveredPeer(
        did: decoded.did, name: decoded.name, ip: decoded.ip, port: decoded.port,
        uidHashHex: decoded.uidHashHex, sameAccount: decoded.sameAccount,
        source: .manual
    )
    let manualJSON = try JSONEncoder().encode(manual)
    let manualObject = try JSONSerialization.jsonObject(with: manualJSON) as? [String: Any]
    #expect(manualObject?["source"] as? String == "manual")
}

@Test
func aManualOrConnectedEndpointOutranksDiscoveryForTheSameDID() throws {
    let discovered = DiscoveredPeer(
        did: "9160C327", name: "Xiaomi 13", ip: "192.168.1.2", port: 384,
        uidHashHex: "AF5F", sameAccount: true
    )
    let manual = DiscoveredPeer(
        did: "9160C327", name: "Xiaomi 13", ip: "192.168.1.2", port: 37977,
        uidHashHex: "AF5F", sameAccount: true, source: .manual
    )
    // A manual endpoint is more trusted than discovery for the same DID.
    let merged = RememberedPeerStore.merge(existing: [manual], fresh: [discovered])
    #expect(merged.count == 1)
    #expect(merged[0].port == 37977)
    #expect(merged[0].source == .manual)
    let connected = manual.markedConnected()
    let mergedAgain = RememberedPeerStore.merge(existing: [connected], fresh: [manual])
    #expect(mergedAgain[0].source == .connected)
}

@Test
func rememberedPeerStorePersistsDeduplicatesAndCapsEntries() {
    let suiteName = "mcl-test-remembered-\(UUID().uuidString)"
    let defaults = UserDefaults(suiteName: suiteName)!
    defaults.removePersistentDomain(forName: suiteName)
    defer { defaults.removePersistentDomain(forName: suiteName) }

    let oldXiaomi = DiscoveredPeer(
        did: "9160C327",
        name: "Xiaomi 16",
        ip: "192.168.1.2",
        port: 38000,
        uidHashHex: "AF5F",
        sameAccount: true
    )
    let updatedXiaomi = DiscoveredPeer(
        did: "9160C327",
        name: "Xiaomi 16",
        ip: "192.168.1.2",
        port: 38911,
        uidHashHex: "AF5F",
        sameAccount: true
    )
    let extra = (0..<10).map { idx in
        DiscoveredPeer(
            did: "D000000\(idx)",
            name: "Peer \(idx)",
            ip: "192.168.1.\(20 + idx)",
            port: 39000 + UInt16(idx),
            uidHashHex: "0000",
            sameAccount: false
        )
    }

    let merged = RememberedPeerStore.merge(existing: [oldXiaomi] + extra, fresh: [updatedXiaomi])
    RememberedPeerStore.save(merged, to: defaults)
    let loaded = RememberedPeerStore.load(from: defaults)

    #expect(loaded.count == 8)
    #expect(loaded.first == updatedXiaomi)
    #expect(loaded.filter { $0.did == "9160C327" }.count == 1)
}

@Test
func probePeerReportsErrorCleanlyForUnreachableLocalPort() {
    #expect(throws: RustCoreError.self) {
        _ = try RustCore.probePeer(address: "127.0.0.1:9", deviceName: "TestMac", timeoutMs: 300)
    }
}

@Test
func bleFc66ParserDecodesCapturedPayloadsAndRejectsInvalidInputs() {
    let dec6 = Data([
        0x02, 0x09, 0x01, 0x91, 0x60, 0xC3, 0x27, 0xAF,
        0x5F, 0x04, 0x35, 0x3F, 0x64, 0x03, 0xA3, 0x81,
        0xC8, 0xBA, 0xC0, 0xA8, 0x01, 0x02, 0x97, 0xFF,
    ])
    let parsedDec6 = XiaomiBleAdvertParser.parseFC66(dec6)
    #expect(parsedDec6 == BleLyraHint(
        did: "9160C327",
        uidHashHex: "AF5F",
        ip: "192.168.1.2",
        port: 38911,
        deviceType: 1
    ))

    let nov20 = Data([
        0x02, 0x09, 0x01, 0x91, 0x60, 0xC3, 0x27, 0xAF,
        0x5F, 0x04, 0x35, 0x3F, 0x89, 0x03, 0xA3, 0x81,
        0x94, 0xB8, 0xC0, 0xA8, 0x01, 0x06, 0x8C, 0x17,
    ])
    let parsedNov20 = XiaomiBleAdvertParser.parseFC66(nov20)
    #expect(parsedNov20 == BleLyraHint(
        did: "9160C327",
        uidHashHex: "AF5F",
        ip: "192.168.1.6",
        port: 35863,
        deviceType: 1
    ))

    // Non-zero Data slice startIndex must still decode cleanly.
    let prefixed = Data([0xAA, 0xBB]) + dec6
    let slice = prefixed[2...]
    #expect(XiaomiBleAdvertParser.parseFC66(slice) == parsedDec6)

    // Short payload
    #expect(XiaomiBleAdvertParser.parseFC66(dec6.prefix(23)) == nil)
    // Wrong version
    var wrongVersion = dec6
    wrongVersion[0] = 0x01
    #expect(XiaomiBleAdvertParser.parseFC66(wrongVersion) == nil)
    // Zero port
    var zeroPort = dec6
    zeroPort[22] = 0x00
    zeroPort[23] = 0x00
    #expect(XiaomiBleAdvertParser.parseFC66(zeroPort) == nil)
    // Loopback IP
    var loopback = dec6
    loopback[18] = 127
    #expect(XiaomiBleAdvertParser.parseFC66(loopback) == nil)
}

@Test
func rememberedPeerStoreFileRoundTripsInTempDir() throws {
    let dir = FileManager.default.temporaryDirectory
        .appendingPathComponent("mcl-peer-cache-test-\(UUID().uuidString)", isDirectory: true)
    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: dir) }

    let fileURL = dir.appendingPathComponent("peers.json")
    #expect(RememberedPeerStore.loadFile(at: fileURL).isEmpty)

    let xiaomi = DiscoveredPeer(
        did: "9160C327",
        name: "Xiaomi 16",
        ip: "192.168.1.2",
        port: 38911,
        uidHashHex: "AF5F",
        sameAccount: true
    )
    RememberedPeerStore.saveFile([xiaomi], to: fileURL)
    let loaded = RememberedPeerStore.loadFile(at: fileURL)
    #expect(loaded == [xiaomi])

    try Data("{not json".utf8).write(to: fileURL)
    #expect(throws: RustCoreError.self) {
        _ = try RustCore.loadRememberedPeersFile(path: fileURL.path)
    }
}

@Test
func trustKeyStoreGenerates0600KeySignsAndResets() throws {
    let dir = FileManager.default.temporaryDirectory
        .appendingPathComponent("mcl-trust-key-test-\(UUID().uuidString)", isDirectory: true)
    defer { try? FileManager.default.removeItem(at: dir) }

    let store = TrustKeyStore(directoryURL: dir)
    #expect(store.currentPublicKeyPKCS1Hex(checkDomainState: false) == nil)

    let pubHex = try store.ensureKeyPairAndExportPublicKeyHex()
    #expect(pubHex.count == 540)

    let attrs = try FileManager.default.attributesOfItem(atPath: store.privateKeyURL.path)
    let mode = (attrs[.posixPermissions] as? NSNumber)?.intValue
    #expect(mode == 0o600)

    let challenge = Data("mcl-touchid-challenge-bytes".utf8)
    let signature = try store.signPKCS1SHA256WithoutPrompt(payloadData: challenge)
    #expect(signature.count == 256)

    let pubData = try #require(TrustKeyStore.dataFromHex(pubHex))
    let pubAttrs: [String: Any] = [
        kSecAttrKeyType as String: kSecAttrKeyTypeRSA,
        kSecAttrKeyClass as String: kSecAttrKeyClassPublic,
        kSecAttrKeySizeInBits as String: 2048,
    ]
    var cfErr: Unmanaged<CFError>?
    let secPubKey = try #require(SecKeyCreateWithData(pubData as CFData, pubAttrs as CFDictionary, &cfErr))
    let verified = SecKeyVerifySignature(
        secPubKey,
        .rsaSignatureMessagePKCS1v15SHA256,
        challenge as CFData,
        signature as CFData,
        &cfErr
    )
    #expect(verified)

    store.resetKey()
    #expect(!FileManager.default.fileExists(atPath: store.privateKeyURL.path))
    #expect(store.currentPublicKeyPKCS1Hex(checkDomainState: false) == nil)
}

@Test
func nativeEventAndMirrorStateDecodeTrustPayloads() throws {
    let decoder = JSONDecoder()

    let authJson = """
    {"kind":"trust_auth_request","request_id":42,"operation":"auth","peer_did":"9160C327","payload_hex":"deadbeef"}
    """
    let event = try decoder.decode(NativeEvent.self, from: Data(authJson.utf8))
    if case let .trustAuthRequest(requestId, operation, peerDid, payloadHex) = event {
        #expect(requestId == 42)
        #expect(operation == "auth")
        #expect(peerDid == "9160C327")
        #expect(payloadHex == "deadbeef")
    } else {
        Issue.record("Expected .trustAuthRequest, got \(event)")
    }

    let droppedJson = #"{"kind":"events_dropped","count":7}"#
    #expect(
        try decoder.decode(NativeEvent.self, from: Data(droppedJson.utf8))
            == .eventsDropped(count: 7)
    )

    let statusJson = """
    {"kind":"trust_status","locked":true,"bound":false,"enable_status":1,"authenticating":true,"message":"等待绑定确认"}
    """
    let mirrorState = try decoder.decode(MirrorStateEvent.self, from: Data(statusJson.utf8))
    if case let .trustStatus(locked, bound, enableStatus, authenticating, message) = mirrorState {
        #expect(locked)
        #expect(!bound)
        #expect(enableStatus == 1)
        #expect(authenticating)
        #expect(message == "等待绑定确认")
    } else {
        Issue.record("Expected .trustStatus, got \(mirrorState)")
    }

    let mirrorAuthReq = try decoder.decode(MirrorStateEvent.self, from: Data(authJson.utf8))
    if case let .trustAuthRequest(requestId, operation, peerDid, payloadHex) = mirrorAuthReq {
        #expect(requestId == 42)
        #expect(operation == "auth")
        #expect(peerDid == "9160C327")
        #expect(payloadHex == "deadbeef")
    } else {
        Issue.record("Expected MirrorStateEvent.trustAuthRequest, got \(mirrorAuthReq)")
    }
}

@Test
func desktopVolumeStartsMutedAndReadsSavedPercent() throws {
    let suite = "test.mirrorVolume.\(UUID().uuidString)"
    let defaults = try #require(UserDefaults(suiteName: suite))
    defer { defaults.removePersistentDomain(forName: suite) }
    #expect(MirrorVolumePreference.percent(in: defaults) == 0)
    for (stored, expected) in [(37.0, 37), (-5.0, 0), (120.0, 100)] {
        defaults.set(stored, forKey: MirrorVolumePreference.key)
        #expect(MirrorVolumePreference.percent(in: defaults) == expected)
    }
}

@Test
func mirrorWindowLayoutPreservesPhoneAspectWithoutSidebars() {
    let screen = NSRect(x: 0, y: 0, width: 1512, height: 944)
    let portrait = CGSize(width: 1200, height: 2668)
    let fitted = MirrorWindowLayout.fittedContentSize(
        forPhoneSize: portrait,
        currentContentHeight: nil,
        visibleFrame: screen
    )
    #expect(fitted.height == screen.height)
    let canvasH = fitted.height - MirrorWindowLayout.chromeVerticalHeight
    let ratioDiff = abs((fitted.width / canvasH) - (portrait.width / portrait.height))
    #expect(ratioDiff < 0.004)

    let landscape = CGSize(width: 2668, height: 1200)
    let landscapeFitted = MirrorWindowLayout.fittedContentSize(
        forPhoneSize: landscape,
        currentContentHeight: fitted.height,
        visibleFrame: screen
    )
    #expect(landscapeFitted.width <= screen.width * 0.86 + 1)
    let lCanvasH = landscapeFitted.height - MirrorWindowLayout.chromeVerticalHeight
    let lRatioDiff = abs((landscapeFitted.width / lCanvasH) - (landscape.width / landscape.height))
    #expect(lRatioDiff < 0.004)
}

@Test
func applicationViewportTracksBothWindowAxesAndPresetsViaRust() {
    let native = MirrorWindowLayout.applicationViewport(CGSize(width: 1080, height: 720), scale: .native)
    #expect(native.width == 2160 && native.height == 1440 && native.density == 0 && native.scale == .native)
    let tablet = MirrorWindowLayout.applicationViewport(CGSize(width: 1080, height: 720), scale: .tablet)
    #expect(tablet.width == 3040 && tablet.height == 2032 && tablet.density == 240 && tablet.scale == .tablet)
    let compact = MirrorWindowLayout.applicationViewport(CGSize(width: 1080, height: 720), scale: .compact)
    #expect(compact.width == 3840 && compact.height == 2560 && compact.density == 180 && compact.scale == .compact)
    let highRes = MirrorWindowLayout.applicationViewport(CGSize(width: 1080, height: 720), scale: .highRes)
    #expect(highRes.width == 4096 && highRes.height == 2736 && highRes.density == 160 && highRes.scale == .highRes)
    let tall = MirrorWindowLayout.applicationViewport(CGSize(width: 420, height: 720), scale: .native)
    #expect(tall.width == 848 && tall.height == 1440 && tall.density == 0 && tall.scale == .native)
}

@Test
func appDisplayScalePreferenceDefaultsToCompactAndStepsMonotonically() throws {
    let suite = "test.mirrorDisplayScale.\(UUID().uuidString)"
    let defaults = try #require(UserDefaults(suiteName: suite))
    defer { defaults.removePersistentDomain(forName: suite) }
    #expect(MirrorAppDisplayPreference.scale(in: defaults) == .compact)

    MirrorAppDisplayPreference.setScale(.tablet, in: defaults)
    #expect(MirrorAppDisplayPreference.scale(in: defaults) == .tablet)

    #expect(MirrorAppDisplayScale.native.smallerUI == .tablet)
    #expect(MirrorAppDisplayScale.tablet.smallerUI == .compact)
    #expect(MirrorAppDisplayScale.compact.smallerUI == .highRes)
    #expect(MirrorAppDisplayScale.highRes.smallerUI == .highRes)

    #expect(MirrorAppDisplayScale.highRes.largerUI == .compact)
    #expect(MirrorAppDisplayScale.compact.largerUI == .tablet)
    #expect(MirrorAppDisplayScale.tablet.largerUI == .native)
    #expect(MirrorAppDisplayScale.native.largerUI == .native)
}

@Test
func cameraTestRequiresAnExplicitSameAccountTarget() {
    for options in [
        MirrorStartOptions(target: nil, deviceName: "Test"),
        MirrorStartOptions(target: "127.0.0.1:9", deviceName: "Test", useAccount: false),
    ] {
        do {
            _ = try RustCore.testCameraLens(options, id: 0)
            Issue.record("Unexpected camera access")
        } catch {
            #expect(error.localizedDescription.contains("同账号手机"))
        }
        do {
            _ = try ManagedCameraSession(
                options: options,
                cameraId: 0,
                onVideo: { _, _, _, _ in },
                onState: { _ in }
            )
            Issue.record("Unexpected camera stream start")
        } catch {
            #expect(error.localizedDescription.contains("同账号手机"))
        }
    }
}

@Test
func cameraStreamEventsAndReportsDecodeCleanly() throws {
    let reportJson = Data(#"""
    {"testedCameraId":1,"associationConfirmed":true,"releaseConfirmed":true,"videoFrameReceived":true,"videoCodec":"hevc","streamWidth":1920,"streamHeight":1080}
    """#.utf8)
    let report = try JSONDecoder().decode(CameraTestReport.self, from: reportJson)
    #expect(report.testedCameraId == 1)
    #expect(report.videoFrameReceived == true)
    #expect(report.videoCodec == "hevc")
    #expect(report.streamWidth == 1920)
    #expect(report.streamHeight == 1080)

    let streamJson = Data(#"""
    {"kind":"streaming","camera_id":0,"facing":"back","width":1920,"height":1080,"lenses":[{"cameraId":0,"facing":"back","sizes":["1920×1080"],"maxFps":30}]}
    """#.utf8)
    let event = try JSONDecoder().decode(CameraStreamEvent.self, from: streamJson)
    #expect(event == .streaming(
        cameraId: 0,
        facing: "back",
        width: 1920,
        height: 1080,
        lenses: [PhoneLens(cameraId: 0, facing: "back", sizes: ["1920×1080"], maxFps: 30)]
    ))

    let localStreamJson = Data(#"""
    {"kind":"local_stream_changed","url":"http://127.0.0.1:51234/camera.ts"}
    """#.utf8)
    let localEvent = try JSONDecoder().decode(CameraStreamEvent.self, from: localStreamJson)
    #expect(localEvent == .localStreamChanged(url: "http://127.0.0.1:51234/camera.ts"))

    let orientationJson = Data(#"""
    {"kind":"orientation_changed","degrees":0,"presentation":{"portrait":true,"rotationDegrees":0,"aspectWidth":9,"aspectHeight":16,"cropToFill":true,"cropRect":{"x":656,"y":0,"width":608,"height":1080},"deviceOrientation":0,"mode":"auto"}}
    """#.utf8)
    let orientationEvent = try JSONDecoder().decode(CameraStreamEvent.self, from: orientationJson)
    #expect(orientationEvent == .orientationChanged(
        degrees: 0,
        presentation: CameraPresentation(
            portrait: true,
            rotationDegrees: 0,
            aspectWidth: 9,
            aspectHeight: 16,
            cropToFill: true,
            cropRect: CameraCropRect(x: 656, y: 0, width: 608, height: 1080),
            deviceOrientation: 0,
            mode: .auto
        )
    ))
}

@Test
func phoneNotificationAndMirrorRouting() throws {
    let decoder = JSONDecoder()
    let json = #"{"kind":"phone_notification_received","peer_did":"11223344","app_name":"微信","package_name":"com.tencent.mm","title":"Alice","content":"hello"}"#
    let event = try decoder.decode(NativeEvent.self, from: Data(json.utf8))
    guard case let .phoneNotification(peer, package, name, title, content, verifyCode) = event else {
        Issue.record("通知事件未识别")
        return
    }
    #expect(title == "Alice" && content == "hello" && verifyCode == nil)
    let otpJson = #"{"kind":"phone_notification_received","peer_did":"11223344","app_name":"短信","package_name":"com.android.mms","title":"【支付宝】","content":"验证码：123456","verify_code":"123456"}"#
    let otpEvent = try decoder.decode(NativeEvent.self, from: Data(otpJson.utf8))
    guard case let .phoneNotification(_, otpPkg, otpApp, _, _, otpCode) = otpEvent else {
        Issue.record("短信验证码事件未识别")
        return
    }
    #expect(otpPkg == "com.android.mms" && otpApp == "短信" && otpCode == "123456")
    let target = PhoneApplication(peerDid: peer, package: package, name: name)
    let command = MirrorCommand(action: .application, application: target)
    #expect(MirrorCommand(line: command.line) == command)
    #expect(!command.line.contains("Alice") && !command.line.contains("hello"))
    let status = #"{"kind":"notification_sync_state_changed","state":"active","subscribed_count":2,"message":""}"#
    #expect(try decoder.decode(NativeEvent.self, from: Data(status.utf8)) == .notificationSyncState(state: "active", count: 2, message: ""))
}

@Test
func mirrorDragStateEventsDecodeCleanly() throws {
    let decoder = JSONDecoder()

    let acceptableJSON = #"{"kind":"drag_acceptable","session_id":77,"acceptable":true}"#
    #expect(
        try decoder.decode(MirrorStateEvent.self, from: Data(acceptableJSON.utf8))
            == .dragAcceptable(sessionId: 77, acceptable: true)
    )

    let statusJSON = #"{"kind":"drag_status","session_id":77,"phase":"sent","message":"已投放 pic.png"}"#
    #expect(
        try decoder.decode(MirrorStateEvent.self, from: Data(statusJSON.utf8))
            == .dragStatus(sessionId: 77, phase: "sent", message: "已投放 pic.png")
    )

    let fromPhoneJSON = #"{"kind":"drag_from_phone","session_id":88,"screen_id":2,"action":"start","files":[{"path":"content://media/1","name":"photo.jpg","size":4096}],"text":null,"shadow_base64":"AQID"}"#
    #expect(
        try decoder.decode(MirrorStateEvent.self, from: Data(fromPhoneJSON.utf8))
            == .dragFromPhone(
                sessionId: 88,
                screenId: 2,
                action: "start",
                files: [MirrorDragFile(path: "content://media/1", name: "photo.jpg", size: 4096)],
                text: nil,
                shadowBase64: "AQID"
            )
    )

    let receivedJSON = #"{"kind":"drag_file_received","session_id":88,"filename":"photo.jpg","path":"/tmp/photo.jpg","bytes":4096}"#
    #expect(
        try decoder.decode(MirrorStateEvent.self, from: Data(receivedJSON.utf8))
            == .dragFileReceived(sessionId: 88, filename: "photo.jpg", path: "/tmp/photo.jpg", bytes: 4096)
    )
}

@MainActor
@Test
func mirrorStatusPillDoesNotWidenWindowAndHidesSentToast() {
    let controller = MirrorWindowController(peerLabel: "Xiaomi 15") {}
    guard let window = controller.window else {
        Issue.record("MirrorWindowController should create a window")
        return
    }
    window.layoutIfNeeded()
    let initialWidth = window.frame.width

    controller.showDragToast(
        phase: "failed",
        message: "投放 Camera_XHS_17972431087191040g008328olfh0ej8005ps67j423pm7sf7qlug_extra_long_filename.jpg 失败: 手机未建立协同传输通道（超时）"
    )
    window.layoutIfNeeded()
    #expect(!controller.statusPill.isHidden)
    #expect(abs(window.frame.width - initialWidth) < 0.5)
    #expect(controller.statusPill.frame.width <= window.contentLayoutRect.width - 35)

    controller.showDragToast(phase: "sent", message: "已投放 photo.jpg")
    window.layoutIfNeeded()
    #expect(controller.statusPill.isHidden)
}

@Test
func rustCoreFileNotificationBatcherCoalescesAndRevealsTargets() throws {
    let first = try RustCore.pushFileReceiveNotification(
        state: RustCore.FileReceiveNotificationState(),
        item: RustCore.ReceivedFileItem(
            path: "/Users/test/Downloads/IMG_001.jpg",
            filename: "IMG_001.jpg",
            bytes: 2048
        ),
        now: 10.0
    )
    #expect(first.notification == nil)
    #expect((first.nextFlushDelaySecs ?? 0) > 1.0)

    let second = try RustCore.pushFileReceiveNotification(
        state: first.state,
        item: RustCore.ReceivedFileItem(
            path: "/Users/test/Downloads/IMG_002.jpg",
            filename: "IMG_002.jpg",
            bytes: 4096
        ),
        now: 10.5
    )
    let flushed = try RustCore.pollFileReceiveNotification(state: second.state, now: 11.8)
    let notif = try #require(flushed.notification)
    #expect(notif.notificationId == "mcl-rx-1")
    #expect(notif.title == "已接收 2 个文件")
    #expect(notif.body == "IMG_001.jpg、IMG_002.jpg（共 6.0 KB）")
    #expect(notif.paths == ["/Users/test/Downloads/IMG_001.jpg", "/Users/test/Downloads/IMG_002.jpg"])
    #expect(notif.fallbackDir == "/Users/test/Downloads")
    #expect(!notif.isUpdate)

    let target = NotificationHelper.resolveRevealTarget(
        paths: notif.paths,
        fallbackDir: notif.fallbackDir,
        defaultInboxDir: "/Users/test/Downloads",
        fileExists: { $0 == "/Users/test/Downloads/IMG_002.jpg" }
    )
    #expect(target == .selectFiles([URL(fileURLWithPath: "/Users/test/Downloads/IMG_002.jpg")]))

    let fallbackTarget = NotificationHelper.resolveRevealTarget(
        paths: notif.paths,
        fallbackDir: notif.fallbackDir,
        defaultInboxDir: "/Users/test/MiConnect",
        fileExists: { $0 == "/Users/test/Downloads" }
    )
    #expect(fallbackTarget == .openFolder(URL(fileURLWithPath: "/Users/test/Downloads")))
}

@Test
func rustCoreDeviceIdentityCatalogIncludesAllComputerOptions() throws {
    let catalog = try RustCore.deviceIdentityCatalog()
    #expect(catalog.defaultDeviceType == 14)
    #expect(catalog.options.map(\.deviceType) == [21, 14, 13, 15, 16, 17])
}

@Test
func managedNativeServiceStopWaitsForInFlightClipboardConnect() async throws {
    let inbox = FileManager.default.temporaryDirectory
        .appendingPathComponent("mcl-stop-race-\(UUID().uuidString)", isDirectory: true)
    try FileManager.default.createDirectory(at: inbox, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: inbox) }

    let service = try ManagedNativeService(
        config: ServiceConfig(
            deviceName: "RaceTestMac",
            inboxDir: inbox.path,
            autoAccept: true,
            notificationSync: false,
            clipboardEnabled: true,
            externalClipboard: true,
            useAccount: false,
            port: 0,
            deviceType: 14
        )
    )

    let connectTask = Task.detached {
        try? service.connectClipboard(peerAddress: "127.0.0.1:9")
    }
    try await Task.sleep(for: .milliseconds(80))
    service.stop()
    _ = await connectTask.value
    #expect(service.eventSequence() == 0)
}

@MainActor
@Test
func dropShelfPlanCRendersCleanlyFor2To5Devices() throws {
    let samplePeers: [DiscoveredPeer] = [
        DiscoveredPeer(did: "9160C327", name: "Xiaomi 16", ip: "192.168.0.106", port: 47759, uidHashHex: "AF5F", sameAccount: true, deviceType: nil),
        DiscoveredPeer(did: "00192A40", name: "CAKEALSCOMPUTER", ip: "192.168.0.102", port: 60562, uidHashHex: "AF5F", sameAccount: true, deviceType: 21),
        DiscoveredPeer(did: "A1B2C3D4", name: "Xiaomi Pad 7", ip: "192.168.0.108", port: 51200, uidHashHex: "AF5F", sameAccount: true, deviceType: nil),
        DiscoveredPeer(did: "E5F60718", name: "Mac Studio", ip: "192.168.0.109", port: 58201, uidHashHex: "AF5F", sameAccount: true, deviceType: 15),
        DiscoveredPeer(did: "99887766", name: "Redmi K80", ip: "192.168.0.115", port: 49312, uidHashHex: "0000", sameAccount: false, deviceType: nil),
    ]
    #expect(samplePeers[0].isComputer == false)
    #expect(samplePeers[1].isComputer == true)
    #expect(samplePeers[3].isComputer == true)
    #expect(dropShelfCardSize(peerCount: 2).width == 404)
    #expect(dropShelfCardSize(peerCount: 3).width == 484)
    #expect(dropShelfCardSize(peerCount: 4).width == 460)

    guard let outDir = ProcessInfo.processInfo.environment["MCL_RENDER_SHELF_PREVIEWS_DIR"],
          !outDir.isEmpty
    else { return }

    let outURL = URL(fileURLWithPath: outDir, isDirectory: true)
    try FileManager.default.createDirectory(at: outURL, withIntermediateDirectories: true)

    let cases: [(count: Int, hoveredIndex: Int, filename: String)] = [
        (2, 0, "shelf-2-devices.png"),
        (3, 1, "shelf-3-devices.png"),
        (4, 2, "shelf-4-devices.png"),
        (5, 3, "shelf-5-devices.png"),
    ]
    for item in cases {
        let subset = Array(samplePeers.prefix(item.count))
        let hovered = subset[item.hoveredIndex].id
        let cardView = DropShelfCardView(
            peers: subset,
            selectedPeerId: hovered,
            hoveredPeerId: hovered,
            isDropTargeted: false,
            isDiscovering: false,
            phase: .awaitingDrop
        )
        let cardSize = dropShelfCardSize(peerCount: item.count)
        let canvasSize = NSSize(width: cardSize.width + 44, height: cardSize.height + 38)
        let container = ZStack {
            LinearGradient(
                colors: [Color(red: 0.90, green: 0.93, blue: 0.97), Color(red: 0.95, green: 0.96, blue: 0.98)],
                startPoint: .topLeading,
                endPoint: .bottomTrailing
            )
            cardView
        }
        .frame(width: canvasSize.width, height: canvasSize.height)

        let hosting = NSHostingView(rootView: container)
        hosting.frame = NSRect(origin: .zero, size: canvasSize)
        hosting.appearance = NSAppearance(named: .aqua)
        hosting.layoutSubtreeIfNeeded()

        let scale: CGFloat = 2.0
        guard let rep = NSBitmapImageRep(
            bitmapDataPlanes: nil,
            pixelsWide: Int(canvasSize.width * scale),
            pixelsHigh: Int(canvasSize.height * scale),
            bitsPerSample: 8,
            samplesPerPixel: 4,
            hasAlpha: true,
            isPlanar: false,
            colorSpaceName: .deviceRGB,
            bytesPerRow: 0,
            bitsPerPixel: 0
        ) else {
            Issue.record("Failed to allocate bitmap for \(item.filename)")
            continue
        }
        rep.size = canvasSize
        hosting.cacheDisplay(in: hosting.bounds, to: rep)
        guard let png = rep.representation(using: .png, properties: [:]) else {
            Issue.record("Failed to encode PNG for \(item.filename)")
            continue
        }
        try png.write(to: outURL.appendingPathComponent(item.filename))
    }
}

@Test
func macOSNotificationsTabOrderAndRustCoreNotificationCenterBridgeWork() throws {
    #expect(RootTab.allCases.map(\.rawValue) == ["互传", "剪贴板", "通知", "账号", "设置"])

    let offerJSON = #"{"kind":"file_transfer_approval_requested","offer_id":99,"peer_did":"9160C327","sender_name":"Xiaomi 16","file_count":2,"total_bytes":4096,"summary":"a.jpg 等 2 个文件"}"#
    let decoded = try JSONDecoder().decode(NativeEvent.self, from: Data(offerJSON.utf8))
    #expect(
        decoded == .fileTransferApprovalRequested(
            offerId: 99,
            peerDid: "9160C327",
            senderName: "Xiaomi 16",
            fileCount: 2,
            totalBytes: 4096,
            summary: "a.jpg 等 2 个文件"
        )
    )

    var prefs = NotificationPreferences()
    prefs.durationSecs = 120
    prefs.sound = .system(.mail)
    prefs.requireTransferApproval = true
    prefs.soundFile = false
    prefs.soundClipboard = false
    let normalized = try RustCore.normalizeNotificationPreferences(prefs)
    #expect(normalized.durationSecs == NotificationPreferences.maxDurationSecs)

    let eval = try RustCore.evaluateNotification(prefs: prefs, category: .fileApproval)
    #expect(eval.categoryEnabled)
    #expect(eval.shouldShowPopup)
    #expect(!eval.shouldPlaySound)
    #expect(eval.effectiveDurationSecs == NotificationPreferences.maxDurationSecs)
    #expect(eval.macosSoundName == "Ping")

    let connEval = try RustCore.evaluateNotification(prefs: prefs, category: .connection)
    #expect(connEval.shouldPlaySound)
    let clipEval = try RustCore.evaluateNotification(prefs: prefs, category: .clipboard)
    #expect(!clipEval.shouldPlaySound)
    let phoneEval = try RustCore.evaluateNotification(prefs: prefs, category: .phoneMessage)
    #expect(phoneEval.shouldPlaySound)

    let recorded = try RustCore.recordNotificationHistory(
        history: NotificationHistory(),
        item: NotificationRecord(
            id: "offer-99",
            category: .fileApproval,
            title: "Xiaomi 16 请求发送文件",
            subtitle: "需要电脑端批准",
            body: "a.jpg 等 2 个文件",
            timeLabel: "20:55",
            success: false,
            unread: true,
            action: .approveTransfer(offerId: 99),
            approval: .pending
        )
    )
    #expect(recorded.unreadCount == 1)
    #expect(recorded.history.items.count == 1)

    // Clearing keeps pending approvals intact.
    let kept = try RustCore.clearResolvedNotifications(history: recorded.history)
    #expect(kept.history.items.count == 1)

    let resolved = try RustCore.resolveNotificationApproval(
        history: kept.history,
        offerId: 99,
        accepted: true
    )
    #expect(resolved.history.items.first?.approval == .accepted)
    #expect(resolved.history.items.first?.action == .openTab(tab: "share"))
}
