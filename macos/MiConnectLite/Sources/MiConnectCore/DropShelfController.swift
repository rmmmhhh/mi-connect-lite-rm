import AppKit
import Darwin
import SwiftUI

/// Maximum nearby peer count that renders side-by-side direct-drop cards
/// before switching to hover-to-switch pills + a unified dropzone (matches
/// `mc_core::peers::DROP_SHELF_DIRECT_CARD_MAX`).
public let dropShelfDirectCardMax = 3

/// AppKit NSViewRepresentable drop receiver so `.nonactivatingPanel` handles
/// Finder / Desktop file drops reliably without stealing focus.
public struct FileDropTargetView: NSViewRepresentable {
    @Binding public var isTargeted: Bool
    public let onHoverChange: ((Bool) -> Void)?
    public let onDropFiles: ([URL]) -> Void

    public init(
        isTargeted: Binding<Bool>,
        onHoverChange: ((Bool) -> Void)? = nil,
        onDropFiles: @escaping ([URL]) -> Void
    ) {
        self._isTargeted = isTargeted
        self.onHoverChange = onHoverChange
        self.onDropFiles = onDropFiles
    }

    public func makeNSView(context: Context) -> DropReceiverNSView {
        let view = DropReceiverNSView()
        view.onHoverChange = { hovered in
            DispatchQueue.main.async {
                self.isTargeted = hovered
                self.onHoverChange?(hovered)
            }
        }
        view.onDropFiles = onDropFiles
        return view
    }

    public func updateNSView(_ nsView: DropReceiverNSView, context: Context) {
        nsView.onHoverChange = { hovered in
            DispatchQueue.main.async {
                self.isTargeted = hovered
                self.onHoverChange?(hovered)
            }
        }
        nsView.onDropFiles = onDropFiles
    }

    public final class DropReceiverNSView: NSView {
        var onHoverChange: ((Bool) -> Void)?
        var onDropFiles: (([URL]) -> Void)?

        override init(frame frameRect: NSRect) {
            super.init(frame: frameRect)
            registerForDraggedTypes([.fileURL])
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) {
            fatalError("init(coder:) has not been implemented")
        }

        public override func draggingEntered(_ sender: any NSDraggingInfo) -> NSDragOperation {
            let urls = StatusBarDropOverlayView.extractFileURLs(from: sender.draggingPasteboard)
            guard !urls.isEmpty else { return [] }
            onHoverChange?(true)
            return .copy
        }

        public override func draggingUpdated(_ sender: any NSDraggingInfo) -> NSDragOperation {
            let urls = StatusBarDropOverlayView.extractFileURLs(from: sender.draggingPasteboard)
            return urls.isEmpty ? [] : .copy
        }

        public override func draggingExited(_ sender: (any NSDraggingInfo)?) {
            onHoverChange?(false)
        }

        public override func draggingEnded(_ sender: any NSDraggingInfo) {
            onHoverChange?(false)
        }

        public override func performDragOperation(_ sender: any NSDraggingInfo) -> Bool {
            onHoverChange?(false)
            let urls = StatusBarDropOverlayView.extractFileURLs(from: sender.draggingPasteboard)
            guard !urls.isEmpty else { return false }
            onDropFiles?(urls)
            return true
        }
    }
}

/// Drop target wrapper for per-device cards or hover-to-switch pills without
/// needing a dedicated external `@Binding<Bool>`.
private struct PeerDropTargetView: View {
    let onHover: (Bool) -> Void
    let onDrop: ([URL]) -> Void
    @State private var targeted = false

    var body: some View {
        FileDropTargetView(
            isTargeted: $targeted,
            onHoverChange: onHover,
            onDropFiles: onDrop
        )
    }
}

public enum DropShelfPhase: Equatable {
    case awaitingDrop
    case sending(summary: String)
    case succeeded(summary: String)
    case failed(message: String)
}

/// Computes visual card size for Plan C adaptive layouts.
public func dropShelfCardSize(peerCount: Int) -> CGSize {
    switch peerCount {
    case 0...1:
        return CGSize(width: 348, height: 214)
    case 2:
        return CGSize(width: 404, height: 214)
    case 3:
        return CGSize(width: 484, height: 218)
    default:
        return CGSize(width: 460, height: 256)
    }
}

private enum DropShelfShadowInsets {
    static let top: CGFloat = 10
    static let horizontal: CGFloat = 22
    static let bottom: CGFloat = 28
}

@MainActor
public final class DropShelfController: ObservableObject {
    @Published public private(set) var phase: DropShelfPhase = .awaitingDrop
    @Published public var isDropTargeted = false
    @Published public var hoveredPeerId: String?

    private let appModel: AppModel
    private var panel: NSPanel?
    private var watchdogTask: Task<Void, Never>?
    private var autoHideTask: Task<Void, Never>?
    private var hideGraceTask: Task<Void, Never>?

    public init(appModel: AppModel) {
        self.appModel = appModel
    }

    public var isAnyDropTargeted: Bool {
        isDropTargeted || hoveredPeerId != nil
    }

    public func showForIncomingDrag(anchorScreenRect: NSRect?) {
        hideGraceTask?.cancel()
        hideGraceTask = nil
        autoHideTask?.cancel()
        autoHideTask = nil

        if case .sending = phase {
            return
        }
        phase = .awaitingDrop
        hoveredPeerId = nil

        let panel = ensurePanel()
        syncPanelSize(panel)
        position(panel: panel, anchorScreenRect: anchorScreenRect)
        panel.orderFrontRegardless()

        if appModel.peers.isEmpty && !appModel.isDiscovering {
            appModel.refreshPeers(timeoutMs: 1400)
        }
        startMouseWatchdog()
    }

    public func notifyMouseUp() {
        guard case .awaitingDrop = phase else { return }
        scheduleHideAfterGrace()
    }

    public func setHoveredPeer(_ peer: DiscoveredPeer, hovered: Bool) {
        if hovered {
            hoveredPeerId = peer.id
            if appModel.selectedPeer?.id != peer.id {
                appModel.selectPeer(peer)
            }
        } else if hoveredPeerId == peer.id {
            hoveredPeerId = nil
        }
    }

    public func handleDroppedFiles(_ rawURLs: [URL], targetPeer: DiscoveredPeer? = nil) {
        hideGraceTask?.cancel()
        hideGraceTask = nil
        watchdogTask?.cancel()
        watchdogTask = nil
        isDropTargeted = false
        hoveredPeerId = nil

        if let targetPeer {
            appModel.selectPeer(targetPeer)
        }

        let expanded = expandDroppedFileURLs(rawURLs)
        guard !expanded.isEmpty else {
            phase = .failed(message: "未检测到可发送的常规文件")
            scheduleAutoHide(afterSeconds: 2.2)
            return
        }

        let summary = expanded.count == 1
            ? expanded[0].lastPathComponent
            : "\(expanded[0].lastPathComponent) 等 \(expanded.count) 个文件"
        phase = .sending(summary: summary)

        let target = targetPeer?.socketAddress ?? appModel.selectedPeer?.socketAddress
        Task { [weak self] in
            guard let self else { return }
            let result = await self.appModel.sendFiles(expanded, targetOverride: target)
            switch result {
            case let .success(report):
                self.phase = .succeeded(
                    summary: "已发送 \(report.filesSent) 个文件至 \(report.peerLabel)"
                )
                self.scheduleAutoHide(afterSeconds: 2.4)
            case let .failure(error):
                self.phase = .failed(message: error.localizedDescription)
                self.scheduleAutoHide(afterSeconds: 3.5)
            }
        }
    }

    public func hideImmediately() {
        watchdogTask?.cancel()
        watchdogTask = nil
        autoHideTask?.cancel()
        autoHideTask = nil
        hideGraceTask?.cancel()
        hideGraceTask = nil
        isDropTargeted = false
        hoveredPeerId = nil
        panel?.orderOut(nil)
        panel?.contentView = nil
        panel = nil
        phase = .awaitingDrop
        DispatchQueue.main.async {
            malloc_zone_pressure_relief(nil, 0)
        }
    }

    private func desiredPanelSize() -> NSSize {
        let card = dropShelfCardSize(peerCount: appModel.peers.count)
        return NSSize(
            width: card.width + DropShelfShadowInsets.horizontal * 2,
            height: card.height + DropShelfShadowInsets.top + DropShelfShadowInsets.bottom
        )
    }

    private func syncPanelSize(_ panel: NSPanel) {
        let desired = desiredPanelSize()
        if panel.frame.size != desired {
            var frame = panel.frame
            let deltaW = desired.width - frame.size.width
            let deltaH = desired.height - frame.size.height
            frame.origin.x -= deltaW / 2
            frame.origin.y -= deltaH
            frame.size = desired
            panel.setFrame(frame, display: true)
            panel.contentView?.frame = NSRect(origin: .zero, size: desired)
        }
    }

    private func ensurePanel() -> NSPanel {
        if let existing = panel {
            return existing
        }
        let content = DropShelfView(appModel: appModel, controller: self)
        let hosting = NSHostingView(rootView: content)
        let size = desiredPanelSize()
        hosting.frame = NSRect(origin: .zero, size: size)
        hosting.wantsLayer = true
        hosting.layer?.backgroundColor = NSColor.clear.cgColor
        hosting.layer?.isOpaque = false

        let created = NSPanel(
            contentRect: NSRect(origin: .zero, size: size),
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        created.isFloatingPanel = true
        created.level = .statusBar
        created.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .transient]
        created.isOpaque = false
        created.backgroundColor = .clear
        // Disable AppKit's rectangular window shadow; the SwiftUI card renders
        // its own continuous rounded shadow inside transparent padding so the
        // corners never show grey rectangular artifacts.
        created.hasShadow = false
        created.hidesOnDeactivate = false
        created.contentView = hosting
        self.panel = created
        return created
    }

    private func position(panel: NSPanel, anchorScreenRect: NSRect?) {
        let size = panel.frame.size
        let targetScreen = NSScreen.screens.first { screen in
            if let anchor = anchorScreenRect {
                return screen.frame.intersects(anchor)
            }
            return screen.frame.contains(NSEvent.mouseLocation)
        } ?? NSScreen.main ?? NSScreen.screens.first

        guard let visible = targetScreen?.visibleFrame else { return }
        let x: CGFloat
        let y: CGFloat
        if let anchor = anchorScreenRect {
            let desiredX = anchor.midX - size.width / 2
            x = min(max(desiredX, visible.minX + 4), visible.maxX - size.width - 4)
            y = anchor.minY - size.height + DropShelfShadowInsets.top - 4
        } else {
            x = visible.midX - size.width / 2
            y = visible.maxY - size.height + DropShelfShadowInsets.top - 6
        }
        panel.setFrameOrigin(NSPoint(x: x, y: y))
    }

    private func startMouseWatchdog() {
        watchdogTask?.cancel()
        watchdogTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .milliseconds(180))
                if Task.isCancelled { return }
                guard let self else { return }
                guard case .awaitingDrop = self.phase else { return }
                let leftMousePressed = (NSEvent.pressedMouseButtons & 1) != 0
                if !leftMousePressed && !self.isAnyDropTargeted {
                    self.scheduleHideAfterGrace()
                    return
                }
            }
        }
    }

    private func scheduleHideAfterGrace() {
        guard hideGraceTask == nil else { return }
        hideGraceTask = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(260))
            if Task.isCancelled { return }
            guard let self else { return }
            self.hideGraceTask = nil
            if case .awaitingDrop = self.phase, !self.isAnyDropTargeted {
                self.hideImmediately()
            }
        }
    }

    private func scheduleAutoHide(afterSeconds: Double) {
        autoHideTask?.cancel()
        autoHideTask = Task { [weak self] in
            try? await Task.sleep(for: .seconds(afterSeconds))
            if Task.isCancelled { return }
            self?.hideImmediately()
        }
    }
}

/// Reusable Plan C shelf card used both by the live `DropShelfController`
/// panel and offscreen visual preview snapshots.
public struct DropShelfCardView: View {
    public let peers: [DiscoveredPeer]
    public let selectedPeerId: String?
    public let hoveredPeerId: String?
    public let isDropTargeted: Bool
    public let isDiscovering: Bool
    public let phase: DropShelfPhase
    public let onClose: () -> Void
    public let onSelectPeer: (DiscoveredPeer) -> Void
    public let onHoverPeer: (DiscoveredPeer, Bool) -> Void
    public let onDropToPeer: (DiscoveredPeer, [URL]) -> Void
    public let onDropTargetChange: (Bool) -> Void
    public let onDropUnified: ([URL]) -> Void

    public init(
        peers: [DiscoveredPeer],
        selectedPeerId: String?,
        hoveredPeerId: String?,
        isDropTargeted: Bool,
        isDiscovering: Bool,
        phase: DropShelfPhase,
        onClose: @escaping () -> Void = {},
        onSelectPeer: @escaping (DiscoveredPeer) -> Void = { _ in },
        onHoverPeer: @escaping (DiscoveredPeer, Bool) -> Void = { _, _ in },
        onDropToPeer: @escaping (DiscoveredPeer, [URL]) -> Void = { _, _ in },
        onDropTargetChange: @escaping (Bool) -> Void = { _ in },
        onDropUnified: @escaping ([URL]) -> Void = { _ in }
    ) {
        self.peers = peers
        self.selectedPeerId = selectedPeerId
        self.hoveredPeerId = hoveredPeerId
        self.isDropTargeted = isDropTargeted
        self.isDiscovering = isDiscovering
        self.phase = phase
        self.onClose = onClose
        self.onSelectPeer = onSelectPeer
        self.onHoverPeer = onHoverPeer
        self.onDropToPeer = onDropToPeer
        self.onDropTargetChange = onDropTargetChange
        self.onDropUnified = onDropUnified
    }

    private var activePeer: DiscoveredPeer? {
        if let hoveredPeerId, let match = peers.first(where: { $0.id == hoveredPeerId }) {
            return match
        }
        if let selectedPeerId, let match = peers.first(where: { $0.id == selectedPeerId }) {
            return match
        }
        return peers.first(where: { $0.sameAccount && !$0.isComputer })
            ?? peers.first(where: { !$0.isComputer })
            ?? peers.first
    }

    private var cardSize: CGSize {
        dropShelfCardSize(peerCount: peers.count)
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                AppBrandIconView(size: 24)
                VStack(alignment: .leading, spacing: 1) {
                    Text("MiConnectLite 快传接收框")
                        .font(.system(size: 13, weight: .semibold))
                    Text(targetLabel)
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
                Spacer()
                Button(action: onClose) {
                    Image(systemName: "xmark.circle.fill")
                        .font(.system(size: 15))
                        .foregroundStyle(.secondary)
                }
                .buttonStyle(.plain)
            }

            if case .awaitingDrop = phase {
                if peers.count >= 2 && peers.count <= dropShelfDirectCardMax {
                    directCardsSection
                } else if peers.count > dropShelfDirectCardMax {
                    pillsAndDropzoneSection
                } else {
                    unifiedDropzone(
                        title: isDropTargeted ? "松开立即发送" : "拖放文件或文件夹到此处",
                        subtitle: "支持多文件，同账号设备免确认直达"
                    )
                }
            } else {
                statusPhaseBox
            }
        }
        .padding(14)
        .frame(width: cardSize.width, height: cardSize.height)
        .miGlassPanel(cornerRadius: 20)
        .clipShape(RoundedRectangle(cornerRadius: 20, style: .continuous))
        .shadow(color: .black.opacity(0.20), radius: 14, x: 0, y: 6)
        .padding(.top, DropShelfShadowInsets.top)
        .padding(.horizontal, DropShelfShadowInsets.horizontal)
        .padding(.bottom, DropShelfShadowInsets.bottom)
    }

    private var directCardsSection: some View {
        HStack(spacing: 8) {
            ForEach(peers) { peer in
                let isHovered = hoveredPeerId == peer.id
                let isSelected = activePeer?.id == peer.id
                ZStack {
                    RoundedRectangle(cornerRadius: 13, style: .continuous)
                        .fill(
                            isHovered
                                ? Color.accentColor.opacity(0.18)
                                : (isSelected ? Color.accentColor.opacity(0.08) : Color.primary.opacity(0.04))
                        )
                        .overlay(
                            RoundedRectangle(cornerRadius: 13, style: .continuous)
                                .strokeBorder(
                                    style: StrokeStyle(
                                        lineWidth: isHovered ? 2 : 1.2,
                                        dash: isHovered ? [] : [5, 3]
                                    )
                                )
                                .foregroundStyle(
                                    isHovered
                                        ? Color.accentColor
                                        : (isSelected ? Color.accentColor.opacity(0.6) : Color.secondary.opacity(0.35))
                                )
                        )

                    VStack(spacing: 5) {
                        Image(systemName: peer.isComputer ? "laptopcomputer" : "iphone")
                            .font(.system(size: 20, weight: .medium))
                            .foregroundStyle(isHovered ? Color.accentColor : .secondary)

                        Text(peer.name)
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundStyle(isHovered ? Color.accentColor : .primary)
                            .lineLimit(1)
                            .truncationMode(.tail)

                        HStack(spacing: 4) {
                            if peer.isComputer {
                                Text("电脑")
                                    .font(.system(size: 9, weight: .semibold))
                                    .padding(.horizontal, 5)
                                    .padding(.vertical, 1)
                                    .background(Color.blue.opacity(0.14), in: Capsule())
                                    .foregroundStyle(.blue)
                            }
                            Text(peer.sameAccount ? "同账号" : "局域网")
                                .font(.system(size: 9, weight: .semibold))
                                .padding(.horizontal, 5)
                                .padding(.vertical, 1)
                                .background(
                                    (peer.sameAccount ? Color.green : Color.orange).opacity(0.16),
                                    in: Capsule()
                                )
                                .foregroundStyle(peer.sameAccount ? .green : .orange)
                        }

                        Text(isHovered ? "松手立即发送" : "拖到此卡片")
                            .font(.system(size: 10, weight: isHovered ? .semibold : .regular))
                            .foregroundStyle(isHovered ? Color.accentColor : .secondary)
                    }
                    .padding(.horizontal, 8)
                    .padding(.vertical, 10)

                    PeerDropTargetView(
                        onHover: { hovered in
                            onHoverPeer(peer, hovered)
                        },
                        onDrop: { urls in
                            onDropToPeer(peer, urls)
                        }
                    )
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .contentShape(RoundedRectangle(cornerRadius: 13, style: .continuous))
                .onTapGesture {
                    onSelectPeer(peer)
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var pillsAndDropzoneSection: some View {
        let columns = [GridItem(.adaptive(minimum: 122, maximum: 180), spacing: 6, alignment: .leading)]
        let targetName = activePeer?.name ?? "设备"

        return VStack(alignment: .leading, spacing: 8) {
            LazyVGrid(columns: columns, alignment: .leading, spacing: 6) {
                ForEach(peers) { peer in
                    let isHovered = hoveredPeerId == peer.id
                    let isSelected = activePeer?.id == peer.id
                    ZStack {
                        HStack(spacing: 5) {
                            Circle()
                                .fill(peer.sameAccount ? Color.green : Color.orange)
                                .frame(width: 6, height: 6)
                            Image(systemName: peer.isComputer ? "laptopcomputer" : "iphone")
                                .font(.system(size: 10))
                                .foregroundStyle(isSelected ? Color.accentColor : .secondary)
                            Text(peer.name)
                                .font(.system(size: 11, weight: isSelected ? .semibold : .regular))
                                .lineLimit(1)
                                .truncationMode(.tail)
                            if peer.isComputer {
                                Text("电脑")
                                    .font(.system(size: 9, weight: .medium))
                                    .foregroundStyle(.blue)
                            }
                            Spacer(minLength: 0)
                        }
                        .padding(.horizontal, 9)
                        .padding(.vertical, 5)
                        .background(
                            Capsule()
                                .fill(
                                    isHovered
                                        ? Color.accentColor.opacity(0.24)
                                        : (isSelected ? Color.accentColor.opacity(0.14) : Color.primary.opacity(0.06))
                                )
                        )
                        .overlay(
                            Capsule()
                                .stroke(
                                    (isHovered || isSelected) ? Color.accentColor : Color.clear,
                                    lineWidth: isHovered ? 1.5 : 1
                                )
                        )

                        PeerDropTargetView(
                            onHover: { hovered in
                                onHoverPeer(peer, hovered)
                            },
                            onDrop: { urls in
                                onDropToPeer(peer, urls)
                            }
                        )
                    }
                    .contentShape(Capsule())
                    .onTapGesture {
                        onSelectPeer(peer)
                    }
                }
            }

            unifiedDropzone(
                title: isDropTargeted ? "松开立即发送到 \(targetName)" : "拖放到此处发送到 \(targetName)",
                subtitle: "拖过上方设备自动切换，或直接松手在胶囊上"
            )
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func unifiedDropzone(title: String, subtitle: String) -> some View {
        ZStack {
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .fill(
                    isDropTargeted
                        ? Color.accentColor.opacity(0.14)
                        : Color.primary.opacity(0.04)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 12, style: .continuous)
                        .strokeBorder(style: StrokeStyle(lineWidth: 1.5, dash: [6, 4]))
                        .foregroundStyle(
                            isDropTargeted ? Color.accentColor : Color.secondary.opacity(0.4)
                        )
                )

            VStack(spacing: 5) {
                Image(systemName: isDropTargeted ? "arrow.down.doc.fill" : "arrow.up.doc")
                    .font(.system(size: 22))
                    .foregroundStyle(isDropTargeted ? Color.accentColor : .secondary)
                Text(title)
                    .font(.system(size: 13, weight: .medium))
                Text(subtitle)
                    .font(.system(size: 10.5))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            .padding(.horizontal, 10)

            FileDropTargetView(
                isTargeted: Binding(
                    get: { isDropTargeted },
                    set: { onDropTargetChange($0) }
                ),
                onDropFiles: onDropUnified
            )
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var statusPhaseBox: some View {
        ZStack {
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .fill(Color.primary.opacity(0.04))
            switch phase {
            case .awaitingDrop:
                EmptyView()
            case let .sending(summary):
                VStack(spacing: 8) {
                    ProgressView().controlSize(.regular)
                    Text("正在发送到 \(activePeer?.name ?? "设备")…")
                        .font(.system(size: 13, weight: .medium))
                    Text(summary)
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
            case let .succeeded(summary):
                VStack(spacing: 6) {
                    Image(systemName: "checkmark.circle.fill")
                        .font(.system(size: 26))
                        .foregroundStyle(.green)
                    Text("发送成功")
                        .font(.system(size: 13, weight: .semibold))
                    Text(summary)
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                        .lineLimit(2)
                }
                .padding(.horizontal, 8)
            case let .failed(message):
                VStack(spacing: 6) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.system(size: 24))
                        .foregroundStyle(.orange)
                    Text("发送失败")
                        .font(.system(size: 13, weight: .semibold))
                    Text(message)
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                        .lineLimit(3)
                }
                .padding(.horizontal, 8)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var targetLabel: String {
        if let peer = activePeer {
            let role = peer.isComputer ? "电脑 · " : ""
            let tag = peer.sameAccount ? "同账号免确认" : "局域网直连"
            if peers.count >= 2 && peers.count <= dropShelfDirectCardMax {
                return "拖到卡片即切目标 · 当前: \(role)\(peer.name) (\(tag))"
            }
            return "目标: \(role)\(peer.name) · \(tag)"
        }
        return isDiscovering ? "正在搜索附近小米设备…" : "松开后自动搜索并发送到附近小米设备"
    }
}

private struct DropShelfView: View {
    @ObservedObject var appModel: AppModel
    @ObservedObject var controller: DropShelfController

    var body: some View {
        DropShelfCardView(
            peers: appModel.peers,
            selectedPeerId: appModel.selectedPeer?.id,
            hoveredPeerId: controller.hoveredPeerId,
            isDropTargeted: controller.isDropTargeted,
            isDiscovering: appModel.isDiscovering,
            phase: controller.phase,
            onClose: { controller.hideImmediately() },
            onSelectPeer: { appModel.selectPeer($0) },
            onHoverPeer: { peer, hovered in
                controller.setHoveredPeer(peer, hovered: hovered)
            },
            onDropToPeer: { peer, urls in
                controller.handleDroppedFiles(urls, targetPeer: peer)
            },
            onDropTargetChange: { controller.isDropTargeted = $0 },
            onDropUnified: { controller.handleDroppedFiles($0) }
        )
    }
}
