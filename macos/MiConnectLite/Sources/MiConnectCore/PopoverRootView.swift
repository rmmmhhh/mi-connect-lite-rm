import AppKit
import SwiftUI

public enum RootTab: String, CaseIterable, Identifiable {
    case transfer = "互传"
    case clipboard = "剪贴板"
    case notifications = "通知"
    case account = "账号"
    case settings = "设置"

    public var id: String { rawValue }
}

public struct PopoverRootView: View {
    private enum NotificationSubTab: String, CaseIterable, Identifiable {
        case history = "历史通知"
        case settings = "通知设置"
        var id: String { rawValue }
    }

    @ObservedObject var appModel: AppModel
    @AppStorage(MirrorVolumePreference.key) private var desktopVolume = 0.0
    @State private var isInlineDropTargeted = false
    @State private var notificationSubTab: NotificationSubTab = .history

    public init(appModel: AppModel) {
        self.appModel = appModel
    }

    public var body: some View {
        VStack(spacing: 0) {
            headerBar

            if let banner = appModel.bannerMessage {
                bannerView(text: banner, isError: appModel.bannerIsError)
                    .padding(.horizontal, 14)
                    .padding(.bottom, 8)
            }

            Picker("", selection: $appModel.selectedTab) {
                ForEach(RootTab.allCases) { tab in
                    let label = (tab == .notifications && appModel.unreadNotificationCount > 0)
                        ? "通知•"
                        : tab.rawValue
                    Text(label).tag(tab)
                }
            }
            .pickerStyle(.segmented)
            .controlSize(.large)
            .labelsHidden()
            .padding(.horizontal, 14)
            .padding(.bottom, 10)

            Divider().opacity(0.45)

            Group {
                switch appModel.selectedTab {
                case .transfer:
                    transferTab
                case .clipboard:
                    clipboardTab
                case .notifications:
                    notificationsTab
                case .account:
                    accountTab
                case .settings:
                    settingsTab
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)

            Divider().opacity(0.45)
            footerBar
        }
        .frame(width: 380, height: 540)
        .miGlassPanel(cornerRadius: 22)
    }

    private var headerBar: some View {
        HStack(spacing: 10) {
            AppBrandIconView(size: 24)

            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text("MiConnectLite")
                        .font(.system(size: 13, weight: .semibold))
                    HStack(spacing: 4) {
                        Circle()
                            .fill(appModel.isServiceRunning ? Color.green : Color.secondary)
                            .frame(width: 6, height: 6)
                        Text(appModel.isServiceRunning ? "在线" : "未运行")
                            .font(.system(size: 10, weight: .medium))
                            .foregroundStyle(appModel.isServiceRunning ? Color.primary : Color.secondary)
                    }
                }
                Text(serviceSubtitle)
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }

            Spacer()

            Button {
                if appModel.isServiceRunning {
                    appModel.stopService()
                } else {
                    appModel.startService()
                }
            } label: {
                Text(appModel.isServiceRunning ? "停止" : "启动")
                    .font(.system(size: 11, weight: .medium))
            }
            .miGlassControlButton(
                prominent: !appModel.isServiceRunning,
                tint: appModel.isServiceRunning ? .red : .accentColor
            )
            .controlSize(.small)
            .disabled(appModel.isServiceTransitioning)
        }
        .padding(.horizontal, 14)
        .padding(.top, 12)
        .padding(.bottom, 10)
    }

    private var footerBar: some View {
        HStack(spacing: 12) {
            Button {
                appModel.openLogFile()
            } label: {
                Label("日志", systemImage: "doc.text")
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
            }
            .buttonStyle(.plain)

            Spacer()

            Text("v\(appModel.appVersion)")
                .font(.system(size: 11))
                .foregroundStyle(.secondary)

            Button {
                appModel.shutdown()
                NSApp.terminate(nil)
            } label: {
                Image(systemName: "power")
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(.secondary)
            }
            .buttonStyle(.plain)
            .help("退出 MiConnectLite")
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 8)
    }

    private var serviceSubtitle: String {
        if let status = appModel.serviceStatus, status.running {
            let acct = status.uidHashHex == "0000" ? "未登录" : "账号 \(status.uidHashHex)"
            return "DID \(status.didShort) · 端口 \(status.listenPort) · \(acct)"
        }
        return appModel.isServiceTransitioning ? "正在切换服务状态…" : "原生服务未启动"
    }

    private func bannerView(text: String, isError: Bool) -> some View {
        HStack(spacing: 8) {
            Image(systemName: isError ? "exclamationmark.triangle.fill" : "checkmark.circle.fill")
                .foregroundStyle(isError ? .orange : .green)
            Text(text)
                .font(.system(size: 11))
                .lineLimit(2)
            Spacer()
            Button {
                appModel.bannerMessage = nil
            } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(.secondary)
            }
            .buttonStyle(.plain)
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
        .background(
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .fill((isError ? Color.orange : Color.green).opacity(0.14))
        )
    }

    // MARK: - 互传

    private var transferTab: some View {
        ScrollView(showsIndicators: false) {
            VStack(alignment: .leading, spacing: 12) {
                deviceListSection
                Divider().opacity(0.45)
                sendDropSection
                Divider().opacity(0.45)
                transferHistorySection
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 12)
        }
    }

    private var deviceListSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("附近小米设备")
                    .font(.system(size: 12, weight: .semibold))
                Spacer()
                if appModel.isDiscovering {
                    ProgressView()
                        .controlSize(.small)
                }
                Button {
                    appModel.refreshPeers(strict: true)
                } label: {
                    Label("刷新", systemImage: "arrow.clockwise")
                        .font(.system(size: 11))
                }
                .buttonStyle(.borderless)
                .disabled(appModel.isDiscovering)
            }

            if appModel.peers.isEmpty {
                HStack(spacing: 8) {
                    Image(systemName: "wifi")
                        .foregroundStyle(.secondary)
                    Text("暂未发现设备。请确保手机在同一 Wi-Fi 且已亮屏开启小米互传。")
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                    Spacer()
                }
                .padding(10)
                .miSurfaceRow(cornerRadius: 10)
            } else {
                VStack(spacing: 6) {
                    ForEach(appModel.peers) { peer in
                        let isSelected = appModel.selectedPeer?.id == peer.id
                        VStack(alignment: .leading, spacing: 7) {
                            HStack(spacing: 8) {
                                Image(systemName: peer.isComputer ? "laptopcomputer" : "iphone")
                                    .font(.system(size: 15))
                                    .foregroundStyle(isSelected ? Color.accentColor : .secondary)
                                VStack(alignment: .leading, spacing: 2) {
                                    HStack(spacing: 6) {
                                        Text(peer.name)
                                            .font(.system(size: 12, weight: .medium))
                                            .lineLimit(1)
                                        if peer.isComputer {
                                            Text("电脑")
                                                .font(.system(size: 9, weight: .semibold))
                                                .padding(.horizontal, 5)
                                                .padding(.vertical, 1)
                                                .background(Color.blue.opacity(0.14), in: Capsule())
                                                .foregroundStyle(.blue)
                                        }
                                        if peer.sameAccount {
                                            Text("同账号")
                                                .font(.system(size: 9, weight: .semibold))
                                                .padding(.horizontal, 5)
                                                .padding(.vertical, 1)
                                                .background(Color.green.opacity(0.16), in: Capsule())
                                                .foregroundStyle(.green)
                                        }
                                    }
                                    Text("\(peer.did) · \(peer.socketAddress)")
                                        .font(.system(size: 10))
                                        .foregroundStyle(.secondary)
                                }
                                Spacer()
                                if isSelected {
                                    Image(systemName: "checkmark.circle.fill")
                                        .foregroundStyle(Color.accentColor)
                                }
                            }
                            .contentShape(Rectangle())
                            .onTapGesture {
                                appModel.selectPeer(peer)
                            }
                            if peer.sameAccount && !peer.isComputer {
                                deviceActions(for: peer)
                            }
                        }
                        .padding(8)
                        .miSurfaceRow(cornerRadius: 10, highlighted: isSelected)
                    }
                }
            }
        }
    }

    private func deviceActions(for peer: DiscoveredPeer) -> some View {
        HStack(spacing: 5) {
            ForEach(MirrorAction.allCases, id: \.rawValue) { action in
                let active = action == .desktop && appModel.hasMirror(for: peer)
                Button {
                    appModel.openMirror(for: peer, action: action)
                } label: {
                    Text(active ? "查看投屏" : action.title)
                        .font(.system(size: 11, weight: .medium))
                        .lineLimit(1)
                        .frame(maxWidth: .infinity)
                }
                .miGlassControlButton(prominent: active)
                .controlSize(.small)
            }
            let cameraActive = appModel.hasCamera(for: peer)
            Button {
                appModel.openCamera(device: peer)
            } label: {
                Text(cameraActive ? "查看相机" : "手机相机")
                    .font(.system(size: 11, weight: .medium))
                    .lineLimit(1)
                    .frame(maxWidth: .infinity)
            }
            .miGlassControlButton(prominent: cameraActive)
            .controlSize(.small)
            .disabled(appModel.isMirrorOpen && !cameraActive)
            .help("打开原生手机相机窗口，可切换镜头并嫁接到 OBS 虚拟摄像头")
        }
    }

    private var sendDropSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("发送文件")
                    .font(.system(size: 12, weight: .semibold))
                Spacer()
                if appModel.selectedPeer == nil, appModel.effectiveClipboardTargetAddress != nil {
                    Button {
                        appModel.openMirror()
                    } label: {
                        Label("妙享桌面", systemImage: "iphone.and.arrow.forward")
                            .font(.system(size: 11))
                    }
                    .miGlassControlButton()
                    .controlSize(.small)
                }
                Button("选择文件…") {
                    chooseFilesAndSend()
                }
                .miGlassControlButton(prominent: true)
                .controlSize(.small)
                .disabled(appModel.isSending)
            }

            ZStack {
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .fill(isInlineDropTargeted ? Color.accentColor.opacity(0.14) : Color.primary.opacity(0.035))
                    .overlay(
                        RoundedRectangle(cornerRadius: 10, style: .continuous)
                            .strokeBorder(style: StrokeStyle(lineWidth: 1.2, dash: [5, 3]))
                            .foregroundStyle(isInlineDropTargeted ? Color.accentColor : Color.secondary.opacity(0.35))
                    )

                if appModel.isSending {
                    HStack(spacing: 8) {
                        ProgressView().controlSize(.small)
                        Text("正在发送文件…")
                            .font(.system(size: 12))
                    }
                } else {
                    VStack(spacing: 4) {
                        Image(systemName: "arrow.up.doc.on.clipboard")
                            .font(.system(size: 18))
                            .foregroundStyle(.secondary)
                        Text("拖拽文件到这里，或任意处拖拽触发顶部悬浮框")
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                    }
                }

                FileDropTargetView(isTargeted: $isInlineDropTargeted) { urls in
                    Task {
                        await appModel.sendFiles(urls)
                    }
                }
            }
            .frame(height: 76)
        }
    }

    private var transferHistorySection: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("传输记录")
                    .font(.system(size: 12, weight: .semibold))
                Spacer()
                Button("打开接收目录") {
                    appModel.openInboxFolder()
                }
                .buttonStyle(.borderless)
                .font(.system(size: 11))
            }

            if appModel.transfers.isEmpty {
                Text("本次启动暂无收发记录")
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
                    .padding(.vertical, 4)
            } else {
                VStack(spacing: 6) {
                    ForEach(appModel.transfers) { item in
                        HStack(spacing: 8) {
                            Image(systemName: item.direction == .incoming ? "arrow.down.circle.fill" : "arrow.up.circle.fill")
                                .foregroundStyle(item.direction == .incoming ? .green : .blue)
                            VStack(alignment: .leading, spacing: 2) {
                                Text(item.title)
                                    .font(.system(size: 12, weight: .medium))
                                    .lineLimit(1)
                                HStack(spacing: 6) {
                                    Text(item.detail)
                                    if item.bytes > 0 {
                                        Text("· \(ByteCountFormatter.string(fromByteCount: Int64(item.bytes), countStyle: .file))")
                                    }
                                }
                                .font(.system(size: 10))
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                                if case let .failed(reason) = item.status {
                                    Text(reason)
                                        .font(.system(size: 10))
                                        .foregroundStyle(.orange)
                                        .lineLimit(2)
                                }
                            }
                            Spacer()
                            if let path = item.path, FileManager.default.fileExists(atPath: path) {
                                Button {
                                    NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: path)])
                                } label: {
                                    Image(systemName: "folder")
                                        .font(.system(size: 11))
                                }
                                .buttonStyle(.borderless)
                                .help("在访达中显示")
                            }
                        }
                        .padding(8)
                        .miSurfaceRow(cornerRadius: 10)
                    }
                }
            }
        }
    }

    // MARK: - 剪贴板

    private var clipboardTab: some View {
        ScrollView(showsIndicators: false) {
            VStack(alignment: .leading, spacing: 12) {
                VStack(alignment: .leading, spacing: 8) {
                    Toggle("启用跨设备剪贴板同步", isOn: Binding(
                        get: { appModel.clipboardEnabled },
                        set: { newValue in
                            guard !appModel.isMediaOpen else { return }
                            appModel.clipboardEnabled = newValue
                            appModel.restartService()
                        }
                    ))
                    .font(.system(size: 12, weight: .semibold))
                    .disabled(appModel.isMediaOpen)

                    Text("独立同步使用 00150323 MessageCenter，秒享桌面期间使用投屏通道；已过滤密码管理器敏感类型并做 SHA-256 防回环。")
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)

                    TextField("可选直连地址 (例如 192.168.1.2:38911)", text: $appModel.manualPeerAddress)
                        .textFieldStyle(.roundedBorder)
                        .font(.system(size: 11))

                    HStack(spacing: 8) {
                        Button {
                            appModel.connectClipboard()
                        } label: {
                            if appModel.isMediaOpen {
                                Text(appModel.clipboardEnabled ? "投屏中自动同步剪贴板" : "投屏中剪贴板已关闭")
                            } else if appModel.isConnectingClipboard {
                                HStack(spacing: 4) {
                                    ProgressView().controlSize(.mini)
                                    Text("正在连接…")
                                }
                            } else {
                                Text(appModel.serviceStatus?.clipboardActive == true ? "重新连接剪贴板" : "主动连接手机剪贴板")
                            }
                        }
                        .miGlassControlButton(prominent: true)
                        .controlSize(.small)
                        .disabled(
                            appModel.isMediaOpen
                                || !appModel.isServiceRunning
                                || appModel.isConnectingClipboard
                                || appModel.effectiveClipboardTargetAddress == nil
                        )
                        .help("秒享桌面期间由投屏通道负责剪贴板；退出投屏后可恢复独立连接")

                        if appModel.serviceStatus?.clipboardActive == true {
                            Button("断开") {
                                appModel.disconnectClipboard()
                            }
                            .miGlassControlButton()
                            .controlSize(.small)
                            .disabled(appModel.isMediaOpen)
                        }
                    }

                    if let status = appModel.serviceStatus {
                        HStack(spacing: 6) {
                            Circle()
                                .fill((status.meshSynced || status.clipboardActive) ? Color.green : Color.secondary)
                                .frame(width: 7, height: 7)
                            Text(clipboardStatusText(status))
                                .font(.system(size: 11))
                                .foregroundStyle(.secondary)
                        }
                        if let err = status.lastError, !err.isEmpty {
                            Text("最近错误: \(err)")
                                .font(.system(size: 10))
                                .foregroundStyle(.orange)
                                .lineLimit(2)
                        }
                    }
                }

                Divider().opacity(0.45)

                VStack(alignment: .leading, spacing: 8) {
                    Text("剪贴板同步日志")
                        .font(.system(size: 12, weight: .semibold))

                    if appModel.clipboardLogs.isEmpty {
                        Text("暂未收到或发出剪贴板更新")
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                    } else {
                        VStack(spacing: 6) {
                            ForEach(appModel.clipboardLogs) { item in
                                HStack(alignment: .top, spacing: 8) {
                                    Image(systemName: item.direction == .incoming ? "doc.on.clipboard.fill" : "arrow.up.forward.square")
                                        .foregroundStyle(item.direction == .incoming ? .green : .blue)
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(item.summary)
                                            .font(.system(size: 11, weight: .medium))
                                        Text(item.detail)
                                            .font(.system(size: 11))
                                            .foregroundStyle(.secondary)
                                            .lineLimit(3)
                                    }
                                    Spacer()
                                }
                                .padding(8)
                                .miSurfaceRow(cornerRadius: 10)
                            }
                        }
                    }
                }
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 12)
        }
    }

    private func clipboardStatusText(_ status: ServiceStatus) -> String {
        if status.meshSynced {
            return "00150323 Mesh 已同步"
        }
        if status.clipboardActive, let addr = status.clipboardPeerAddr {
            return "已连接至 \(addr)"
        }
        return "等待手机或主动连接建立剪贴板通道"
    }

    // MARK: - 通知

    private var notificationsTab: some View {
        let filtered = appModel.notificationHistory.items.filter {
            appModel.notificationFilter.matches($0.category)
        }
        return VStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 8) {
                    Picker("", selection: $notificationSubTab) {
                        ForEach(NotificationSubTab.allCases) { sub in
                            Text(sub.rawValue).tag(sub)
                        }
                    }
                    .pickerStyle(.segmented)
                    .controlSize(.small)
                    .labelsHidden()
                    .fixedSize()

                    Spacer(minLength: 0)

                    Button("清空") {
                        appModel.clearResolvedNotifications()
                    }
                    .miGlassControlButton()
                    .controlSize(.small)
                    .disabled(appModel.notificationHistory.items.isEmpty || notificationSubTab != .history)
                    .opacity(notificationSubTab == .history ? 1 : 0)
                    .allowsHitTesting(notificationSubTab == .history)
                }

                if notificationSubTab == .history {
                    HStack(spacing: 5) {
                        ForEach(NotificationFilter.allCases) { filter in
                            let selected = appModel.notificationFilter == filter
                            Button {
                                appModel.notificationFilter = filter
                            } label: {
                                Text(filter.label)
                                    .font(.system(size: 10.5, weight: selected ? .semibold : .regular))
                                    .padding(.horizontal, 8)
                                    .padding(.vertical, 3)
                                    .background(
                                        selected ? Color.accentColor.opacity(0.20) : Color.secondary.opacity(0.10),
                                        in: Capsule()
                                    )
                                    .foregroundStyle(selected ? Color.accentColor : Color.secondary)
                            }
                            .buttonStyle(.plain)
                        }
                        Spacer()
                    }
                }
            }
            .padding(.horizontal, 14)
            .padding(.top, 10)
            .padding(.bottom, 8)

            Divider().opacity(0.35)

            if notificationSubTab == .settings {
                ScrollView(showsIndicators: false) {
                    VStack(alignment: .leading, spacing: 12) {
                        notificationSettingsCard
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 12)
                }
            } else {
                ScrollView(showsIndicators: false) {
                    if filtered.isEmpty {
                        VStack(spacing: 8) {
                            Image(systemName: "bell.slash")
                                .font(.system(size: 24))
                                .foregroundStyle(.secondary.opacity(0.7))
                            Text("暂无历史通知")
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(.secondary)
                            Text("文件传输、审批请求、连接状态、剪贴板与手机通知都会汇总在这里，点击即可执行对应操作。")
                                .font(.system(size: 10.5))
                                .foregroundStyle(.secondary.opacity(0.85))
                                .multilineTextAlignment(.center)
                                .padding(.horizontal, 18)
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 48)
                    } else {
                        LazyVStack(spacing: 8) {
                            ForEach(filtered) { item in
                                notificationHistoryCard(item)
                            }
                        }
                        .padding(.horizontal, 14)
                        .padding(.vertical, 10)
                    }
                }
            }
        }
        .onAppear {
            appModel.markNotificationsRead()
        }
    }

    private func categorySoundChip(title: String, isOn: Binding<Bool>) -> some View {
        Button {
            isOn.wrappedValue.toggle()
        } label: {
            HStack(spacing: 3) {
                Image(systemName: isOn.wrappedValue ? "speaker.wave.2.fill" : "speaker.slash.fill")
                    .font(.system(size: 9))
                Text(title)
                    .font(.system(size: 10, weight: isOn.wrappedValue ? .semibold : .regular))
            }
            .padding(.horizontal, 7)
            .padding(.vertical, 3)
            .background(
                isOn.wrappedValue ? Color.accentColor.opacity(0.20) : Color.secondary.opacity(0.10),
                in: Capsule()
            )
            .foregroundStyle(isOn.wrappedValue ? Color.accentColor : Color.secondary)
        }
        .buttonStyle(.plain)
    }

    private var notificationSettingsCard: some View {
        settingsCard(title: "通知与同步", systemImage: "bell.badge") {
            VStack(alignment: .leading, spacing: 6) {
                HStack {
                    Text("通知样式")
                        .font(.system(size: 11.5, weight: .medium))
                    Spacer()
                    Picker("", selection: $appModel.notificationStyle) {
                        ForEach(NotificationStyle.allCases) { style in
                            Text(style.label).tag(style)
                        }
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                    .frame(width: 204)
                }
                Text(appModel.notificationStyle.summary)
                    .font(.system(size: 10))
                    .foregroundStyle(.secondary)
            }

            Divider().opacity(0.35)

            VStack(alignment: .leading, spacing: 6) {
                HStack {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("通知提示音总开关")
                            .font(.system(size: 11.5, weight: .medium))
                        Text("可按分类单独开关声音，并选择系统音效或自定义音频")
                            .font(.system(size: 10))
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    Button("试听") {
                        appModel.previewNotificationSound()
                    }
                    .miGlassControlButton()
                    .controlSize(.small)
                    .disabled(!appModel.notificationPrefs.soundEnabled)

                    Toggle("", isOn: Binding(
                        get: { appModel.notificationPrefs.soundEnabled },
                        set: { appModel.notificationPrefs.soundEnabled = $0 }
                    ))
                    .toggleStyle(.switch)
                    .labelsHidden()
                    .controlSize(.small)
                }

                if appModel.notificationPrefs.soundEnabled {
                    VStack(alignment: .leading, spacing: 6) {
                        Text("分类声音提醒")
                            .font(.system(size: 10, weight: .medium))
                            .foregroundStyle(.secondary)
                        HStack(spacing: 5) {
                            categorySoundChip(
                                title: "文件",
                                isOn: Binding(
                                    get: { appModel.notificationPrefs.soundFile },
                                    set: { appModel.notificationPrefs.soundFile = $0 }
                                )
                            )
                            categorySoundChip(
                                title: "连接",
                                isOn: Binding(
                                    get: { appModel.notificationPrefs.soundConnection },
                                    set: { appModel.notificationPrefs.soundConnection = $0 }
                                )
                            )
                            categorySoundChip(
                                title: "剪贴板",
                                isOn: Binding(
                                    get: { appModel.notificationPrefs.soundClipboard },
                                    set: { appModel.notificationPrefs.soundClipboard = $0 }
                                )
                            )
                            categorySoundChip(
                                title: "手机通知",
                                isOn: Binding(
                                    get: { appModel.notificationPrefs.soundPhone },
                                    set: { appModel.notificationPrefs.soundPhone = $0 }
                                )
                            )
                        }

                        let systemSounds = NotificationHelper.availableSystemSounds()
                        let activePath = NotificationHelper.resolvedSystemSoundPath(for: appModel.notificationPrefs.sound) ?? ""
                        let isKnownSystemSound = systemSounds.contains { $0.filePath == activePath }

                        HStack(spacing: 6) {
                            Text("系统音效")
                                .font(.system(size: 10.5))
                                .foregroundStyle(.secondary)
                            Picker("", selection: Binding<String>(
                                get: { isKnownSystemSound ? activePath : "__custom__" },
                                set: { nextPath in
                                    guard nextPath != "__custom__" else { return }
                                    appModel.notificationPrefs.sound = .customFile(nextPath)
                                    if appModel.notificationPrefs.soundEnabled {
                                        NotificationHelper.playSound(for: appModel.notificationPrefs)
                                    }
                                }
                            )) {
                                ForEach(systemSounds) { sound in
                                    Text(sound.name).tag(sound.filePath)
                                }
                                if !isKnownSystemSound, let customPath = appModel.notificationPrefs.customSoundPath {
                                    Text(URL(fileURLWithPath: customPath).lastPathComponent).tag("__custom__")
                                }
                            }
                            .labelsHidden()
                            .controlSize(.small)
                            .frame(maxWidth: 140)

                            Spacer()

                            Button("自定义音频…") {
                                appModel.chooseCustomSoundFile()
                            }
                            .miGlassControlButton()
                            .controlSize(.small)
                        }
                    }
                }
            }

            Divider().opacity(0.35)

            VStack(alignment: .leading, spacing: 6) {
                HStack {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("弹窗停留时效")
                            .font(.system(size: 11.5, weight: .medium))
                        Text("默认 \(NotificationPreferences.defaultDurationSecs) 秒（范围 \(NotificationPreferences.minDurationSecs)–\(NotificationPreferences.maxDurationSecs) 秒）")
                            .font(.system(size: 10))
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    Button("−") {
                        appModel.adjustNotificationDuration(by: -1)
                    }
                    .miGlassControlButton()
                    .controlSize(.small)
                    .disabled(appModel.notificationPrefs.durationSecs <= NotificationPreferences.minDurationSecs)

                    Text("\(appModel.notificationPrefs.durationSecs) 秒")
                        .font(.system(size: 11, weight: .semibold, design: .monospaced))
                        .frame(minWidth: 36)

                    Button("+") {
                        appModel.adjustNotificationDuration(by: 1)
                    }
                    .miGlassControlButton()
                    .controlSize(.small)
                    .disabled(appModel.notificationPrefs.durationSecs >= NotificationPreferences.maxDurationSecs)
                }

                HStack(spacing: 5) {
                    ForEach([UInt16(3), 6, 10, 15], id: \.self) { sec in
                        let selected = appModel.notificationPrefs.durationSecs == sec
                        Button {
                            appModel.setNotificationDuration(sec)
                        } label: {
                            Text("\(sec)秒")
                                .font(.system(size: 10, weight: selected ? .semibold : .regular))
                                .padding(.horizontal, 7)
                                .padding(.vertical, 2)
                                .background(
                                    selected ? Color.accentColor.opacity(0.20) : Color.secondary.opacity(0.10),
                                    in: Capsule()
                                )
                                .foregroundStyle(selected ? Color.accentColor : Color.secondary)
                        }
                        .buttonStyle(.plain)
                    }
                    Spacer()
                    if appModel.notificationPrefs.durationSecs != NotificationPreferences.defaultDurationSecs {
                        Button("恢复默认") {
                            appModel.resetNotificationDuration()
                        }
                        .buttonStyle(.link)
                        .font(.system(size: 10))
                    }
                }
            }

            Divider().opacity(0.35)

            settingsToggleRow(
                title: "接收文件通知（手机 → 电脑）",
                detail: "显示传入文件实时进度、速率与接收完成提醒",
                isOn: Binding(
                    get: { appModel.notificationPrefs.notifyFileReceive },
                    set: { appModel.notificationPrefs.notifyFileReceive = $0 }
                )
            )
            settingsToggleRow(
                title: "发送文件通知（电脑 → 手机）",
                detail: "显示发出文件实时进度及发送完成/失败提醒",
                isOn: Binding(
                    get: { appModel.notificationPrefs.notifyFileSend },
                    set: { appModel.notificationPrefs.notifyFileSend = $0 }
                )
            )
            settingsToggleRow(
                title: "接收文件需电脑端批准",
                detail: "开启后手机发来文件时先弹窗询问，点击「接受」后才开始接收",
                isOn: Binding(
                    get: { appModel.notificationPrefs.requireTransferApproval },
                    set: { appModel.notificationPrefs.requireTransferApproval = $0 }
                )
            )
            settingsToggleRow(
                title: "远程连接状态通知",
                detail: "远端手机连上或断开连接时弹出提醒",
                isOn: Binding(
                    get: { appModel.notificationPrefs.notifyConnection },
                    set: { appModel.notificationPrefs.notifyConnection = $0 }
                )
            )
            settingsToggleRow(
                title: "剪贴板同步通知",
                detail: "手机与电脑同步新剪贴板内容时提醒，点击可复制",
                isOn: Binding(
                    get: { appModel.notificationPrefs.notifyClipboard },
                    set: { appModel.notificationPrefs.notifyClipboard = $0 }
                )
            )

            Divider().opacity(0.35)

            settingsToggleRow(
                title: "同步手机锁屏通知",
                detail: "锁屏期间推送手机应用通知，短信验证码自动复制",
                isOn: Binding(
                    get: { appModel.notificationSync },
                    set: { appModel.setNotificationSync($0) }
                ),
                disabled: appModel.isServiceTransitioning
            )
            if appModel.notificationSync {
                VStack(alignment: .leading, spacing: 6) {
                    Text(appModel.useAccount ? appModel.notificationStatus : "请启用小米账号并登录")
                        .font(.system(size: 10))
                        .foregroundStyle(.secondary)
                    if let warning = appModel.notificationWarning {
                        Text(warning)
                            .font(.system(size: 10))
                            .foregroundStyle(.orange)
                    }
                    HStack(spacing: 8) {
                        Button("编辑订阅名单 (JSON)") {
                            appModel.openNotificationConfigFile()
                        }
                        .miGlassControlButton()
                        .controlSize(.small)
                        Button("重新加载名单") {
                            appModel.reloadNotificationConfig()
                        }
                        .miGlassControlButton()
                        .controlSize(.small)
                        .disabled(appModel.isServiceTransitioning)
                    }
                }
                .padding(.top, 2)
            }
        }
    }

    private func notificationHistoryCard(_ item: NotificationRecord) -> some View {
        let accentColor: Color = if item.approval == .pending {
            .orange
        } else if item.success {
            .green
        } else {
            .accentColor
        }
        return VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .top, spacing: 8) {
                Image(systemName: item.category.symbol)
                    .font(.system(size: 15))
                    .foregroundStyle(accentColor)
                    .padding(.top, 1)

                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 5) {
                        Text(item.title)
                            .font(.system(size: 11.5, weight: .semibold))
                            .lineLimit(1)
                        Text(item.category.label)
                            .font(.system(size: 9.5, weight: .medium))
                            .padding(.horizontal, 5)
                            .padding(.vertical, 1)
                            .background(accentColor.opacity(0.14), in: Capsule())
                            .foregroundStyle(accentColor)
                        Spacer(minLength: 4)
                        Text(item.timeLabel)
                            .font(.system(size: 10, design: .monospaced))
                            .foregroundStyle(.secondary)
                        Button {
                            appModel.removeNotificationHistoryItem(id: item.id)
                        } label: {
                            Image(systemName: "xmark")
                                .font(.system(size: 9, weight: .semibold))
                                .foregroundStyle(.secondary)
                        }
                        .buttonStyle(.plain)
                    }

                    if let subtitle = item.subtitle, !subtitle.isEmpty {
                        Text(subtitle)
                            .font(.system(size: 10.5, weight: .medium))
                            .foregroundStyle(accentColor)
                            .lineLimit(1)
                    }
                    if !item.body.isEmpty {
                        Text(item.body)
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                            .lineLimit(2)
                    }
                }
            }

            if item.approval == .pending, case let .approveTransfer(offerId) = item.action {
                HStack(spacing: 8) {
                    Button("接受") {
                        appModel.respondFileOffer(offerId: offerId, accept: true)
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)

                    Button("拒绝") {
                        appModel.respondFileOffer(offerId: offerId, accept: false)
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)

                    Spacer()
                }
                .padding(.leading, 23)
            }
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .miSurfaceRow(cornerRadius: 12, highlighted: item.approval == .pending)
        .contentShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
        .onTapGesture {
            if item.approval != .pending, let action = item.action {
                appModel.executeNotificationAction(action)
            }
        }
    }

    // MARK: - 账号

    private var accountTab: some View {
        ScrollView(showsIndicators: false) {
            VStack(alignment: .leading, spacing: 12) {
                accountStatusCard
                Divider().opacity(0.45)
                qrLoginSection
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 12)
        }
    }

    private var accountStatusCard: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("当前小米账号凭据")
                    .font(.system(size: 12, weight: .semibold))
                Spacer()
                Button("刷新状态") {
                    appModel.refreshAccountStatus()
                }
                .buttonStyle(.borderless)
                .font(.system(size: 11))
            }

            if let acct = appModel.accountStatus {
                VStack(alignment: .leading, spacing: 5) {
                    infoRow("登录状态", acct.loggedIn ? "已登录（\(acct.source)）" : "未登录")
                    if let uid = acct.userIdMasked {
                        infoRow("小米账号", uid)
                    }
                    infoRow("UID Hash", acct.uidHashHex)
                    infoRow(
                        "云端证书",
                        acct.certEnrolled
                            ? "已签发（\(acct.deviceType.flatMap { UInt8(exactly: $0) }.map { appModel.deviceIdentityLabel(for: $0) } ?? "Cert2/Cert3")）"
                            : "未签发"
                    )
                    if let did = acct.didShort {
                        infoRow("设备 DID", did)
                    }
                    Text("凭据路径: \(acct.accountPath)")
                        .font(.system(size: 10))
                        .foregroundStyle(.secondary)
                        .textSelection(.enabled)
                }

                if acct.loggedIn {
                    HStack(spacing: 8) {
                        Button(acct.certEnrolled ? "刷新设备证书" : "签发设备证书") {
                            appModel.enrollCert(force: acct.certEnrolled)
                        }
                        .miGlassControlButton()
                        .controlSize(.small)

                        Button("退出账号") {
                            appModel.logout(removeCert: true)
                        }
                        .miGlassControlButton(tint: .red)
                        .controlSize(.small)
                    }
                    .padding(.top, 2)
                }
            } else {
                ProgressView()
                    .controlSize(.small)
            }
        }
    }

    private var qrLoginSection: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("小米账号扫码登录")
                .font(.system(size: 12, weight: .semibold))

            switch appModel.qrState {
            case .idle:
                Text("使用手机小米账号 / 浏览器扫一扫确认登录，自动保存凭据（0600 权限）并签发同账号设备证书，开启免确认互传。")
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
                Button("生成登录二维码") {
                    appModel.startQrLogin()
                }
                .miGlassControlButton(prominent: true)
                .controlSize(.small)
            case .starting, .enrolling:
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text(appModel.qrState == .enrolling ? "正在签发设备证书…" : "正在向小米 Passport 请求二维码…")
                        .font(.system(size: 12))
                }
            case let .waitingScan(session, remaining):
                VStack(spacing: 8) {
                    QRCodeView(content: session.loginUrl, size: 170)
                        .padding(8)
                        .background(Color.white, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    Text(session.qrTips.isEmpty ? "请使用手机扫描二维码并确认登录" : session.qrTips)
                        .font(.system(size: 11))
                        .multilineTextAlignment(.center)
                    Text("剩余有效期 \(remaining)s")
                        .font(.system(size: 11, weight: .medium))
                        .foregroundStyle(.secondary)
                    HStack(spacing: 8) {
                        Button("浏览器打开") {
                            if let url = URL(string: session.qrImageUrl) {
                                NSWorkspace.shared.open(url)
                            }
                        }
                        .miGlassControlButton()
                        .controlSize(.small)
                        Button("刷新二维码") {
                            appModel.startQrLogin()
                        }
                        .miGlassControlButton()
                        .controlSize(.small)
                        Button("取消") {
                            appModel.cancelQrLogin()
                        }
                        .buttonStyle(.borderless)
                        .controlSize(.small)
                    }
                }
                .frame(maxWidth: .infinity)
            case let .failed(message):
                VStack(alignment: .leading, spacing: 8) {
                    Text("登录失败: \(message)")
                        .font(.system(size: 11))
                        .foregroundStyle(.orange)
                    Button("重新生成二维码") {
                        appModel.startQrLogin()
                    }
                    .miGlassControlButton(prominent: true)
                    .controlSize(.small)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    // MARK: - 设置

    private var settingsTab: some View {
        ScrollView(showsIndicators: false) {
            VStack(alignment: .leading, spacing: 12) {
                settingsCard(title: "设备与隐私", systemImage: "desktopcomputer") {
                    VStack(alignment: .leading, spacing: 6) {
                        Text("本机名称")
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(.secondary)
                        HStack(spacing: 8) {
                            TextField("设备名称", text: $appModel.deviceName)
                                .textFieldStyle(.roundedBorder)
                                .font(.system(size: 11))
                            Button("应用") {
                                appModel.restartService()
                            }
                            .miGlassControlButton()
                            .controlSize(.small)
                        }
                    }

                    Divider().opacity(0.35)

                    VStack(alignment: .leading, spacing: 6) {
                        Text("手机端设备标识")
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(.secondary)
                        Picker("设备标识符", selection: Binding(
                            get: { appModel.deviceType },
                            set: { appModel.selectDeviceType($0) }
                        )) {
                            ForEach(appModel.deviceIdentityOptions) { option in
                                Text(option.label).tag(option.deviceType)
                            }
                        }
                        .labelsHidden()
                        .disabled(appModel.isUpdatingDeviceType)
                        Text("预计显示：\(appModel.deviceIdentityPreview(for: appModel.deviceType))（已登录时自动重签证书）")
                            .font(.system(size: 10))
                            .foregroundStyle(.secondary)
                    }

                    Divider().opacity(0.35)

                    settingsToggleRow(
                        title: "允许所有人发现",
                        detail: appModel.discoverableByEveryone
                            ? "已开启：同一局域网内所有小米手机都能在互传列表中看到本机。"
                            : "已关闭（仅自己可见）：不向全网组播，仅单播回复同账号手机并拦截陌生设备连接。",
                        isOn: Binding(
                            get: { appModel.discoverableByEveryone },
                            set: {
                                appModel.discoverableByEveryone = $0
                                appModel.restartService()
                            }
                        )
                    )
                    if !appModel.discoverableByEveryone && (!appModel.useAccount || appModel.accountStatus?.loggedIn != true) {
                        Text("当前未启用或未登录小米账号，需登录账号或开启“允许所有人发现”才能被手机搜到。")
                            .font(.system(size: 10))
                            .foregroundStyle(.orange)
                    }

                    Divider().opacity(0.35)

                    settingsToggleRow(
                        title: "使用小米账号证书",
                        detail: "同账号设备互传免确认，并支持投屏、相机与通知同步",
                        isOn: Binding(
                            get: { appModel.useAccount },
                            set: {
                                appModel.useAccount = $0
                                appModel.restartService()
                            }
                        )
                    )
                }

                settingsCard(title: "文件传输", systemImage: "arrow.down.doc") {
                    VStack(alignment: .leading, spacing: 6) {
                        Text("接收目录")
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(.secondary)
                        HStack(spacing: 8) {
                            Text(appModel.inboxDir)
                                .font(.system(size: 11))
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                                .truncationMode(.middle)
                            Spacer()
                            Button("更改…") {
                                chooseInboxDirectory()
                            }
                            .miGlassControlButton()
                            .controlSize(.small)
                        }
                        Text("默认使用 ~/MiConnect（避开系统“下载”文件夹权限弹窗）")
                            .font(.system(size: 10))
                            .foregroundStyle(.secondary)
                    }

                    Divider().opacity(0.35)

                    settingsToggleRow(
                        title: "自动接收手机发来的文件",
                        detail: "无需逐次点击确认，直接保存到接收目录",
                        isOn: Binding(
                            get: { appModel.autoAccept },
                            set: {
                                appModel.autoAccept = $0
                                appModel.restartService()
                            }
                        )
                    )

                    Divider().opacity(0.35)

                    settingsToggleRow(
                        title: "拖拽文件自动弹出顶部接收框",
                        detail: "在访达中拖拽文件时自动呼出快传拖放栏",
                        isOn: $appModel.dragAutoPopupEnabled
                    )
                }

                settingsCard(title: "妙享桌面与安全", systemImage: "iphone.and.arrow.forward") {
                    VStack(alignment: .leading, spacing: 4) {
                        HStack(spacing: 12) {
                            Text("默认音量")
                                .font(.system(size: 12))
                                .fixedSize()
                            Slider(value: Binding(
                                get: { desktopVolume },
                                set: { desktopVolume = $0.rounded() }
                            ), in: 0...100)
                            .accessibilityLabel("默认音量")
                            .accessibilityValue("\(Int(desktopVolume))%")
                            Text(desktopVolume == 0 ? "静音" : "\(Int(desktopVolume))%")
                                .font(.system(size: 11))
                                .monospacedDigit()
                                .foregroundStyle(.secondary)
                                .frame(width: 34, alignment: .trailing)
                        }
                        Text("仅用于新打开的妙享桌面，不改变手机音量")
                            .font(.system(size: 10))
                            .foregroundStyle(.secondary)
                    }

                    Divider().opacity(0.35)

                    settingsToggleRow(
                        title: "接管三指手势",
                        detail: "在投屏窗口内用三指滑动返回桌面/切换应用",
                        isOn: $appModel.mirrorGestureTakeoverEnabled
                    )
                    if appModel.mirrorGestureTakeoverEnabled {
                        Button("系统手势授权…") {
                            appModel.openMirrorGesturePermissionSettings()
                        }
                        .buttonStyle(.link)
                        .font(.system(size: 11))
                    }

                    Divider().opacity(0.35)

                    trustUnlockSettingsSection
                }

                settingsCard(title: "通用与关于", systemImage: "gearshape") {
                    settingsToggleRow(
                        title: "登录时自动启动",
                        detail: "开机登录后自动驻留菜单栏",
                        isOn: Binding(
                            get: { appModel.startsAtLogin },
                            set: { appModel.setStartsAtLogin($0) }
                        ),
                        disabled: !appModel.canStartAtLogin
                    )
                    if appModel.loginItemNeedsApproval {
                        Button("前往系统设置允许登录时启动") {
                            appModel.openLoginItemSettings()
                        }
                        .buttonStyle(.link)
                        .font(.system(size: 11))
                    }
                    if let error = appModel.loginItemError {
                        Text(error)
                            .font(.system(size: 10))
                            .foregroundStyle(.orange)
                    }

                    Divider().opacity(0.35)

                    aboutSection
                }
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 12)
        }
        .onAppear {
            appModel.refreshLoginItemStatus()
            appModel.syncTrustCapability()
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            appModel.refreshLoginItemStatus()
            appModel.syncTrustCapability()
        }
    }

    private func settingsCard<Content: View>(
        title: String,
        systemImage: String,
        @ViewBuilder content: () -> Content
    ) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Label(title, systemImage: systemImage)
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(.secondary)
                .padding(.horizontal, 2)

            VStack(alignment: .leading, spacing: 10) {
                content()
            }
            .padding(11)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                RoundedRectangle(cornerRadius: 11, style: .continuous)
                    .fill(Color.primary.opacity(0.045))
            )
            .overlay(
                RoundedRectangle(cornerRadius: 11, style: .continuous)
                    .strokeBorder(Color.primary.opacity(0.08), lineWidth: 0.75)
            )
        }
    }

    private func settingsToggleRow(
        title: String,
        detail: String,
        isOn: Binding<Bool>,
        disabled: Bool = false
    ) -> some View {
        HStack(alignment: .top, spacing: 10) {
            VStack(alignment: .leading, spacing: 2) {
                Text(title)
                    .font(.system(size: 12))
                Text(detail)
                    .font(.system(size: 10))
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Spacer(minLength: 4)
            Toggle("", isOn: isOn)
                .labelsHidden()
                .toggleStyle(.switch)
                .controlSize(.mini)
                .disabled(disabled)
        }
    }

    private var trustUnlockSettingsSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Label("跨端触控 ID 解锁", systemImage: "touchid")
                    .font(.system(size: 12, weight: .semibold))
                Spacer()
                Text(trustBadgeTitle)
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(trustBadgeColor)
            }

            Text("开启妙享桌面时如遇手机锁屏，将使用本机独立 RSA-2048 密钥（~/.config/mcl/trust_rsa.key）与 Mac 触控 ID 完成解锁。")
                .font(.system(size: 11))
                .foregroundStyle(.secondary)

            VStack(alignment: .leading, spacing: 4) {
                infoRow("生物识别", appModel.touchIdAvailable ? "Mac 触控 ID 可用" : "当前设备未启用触控 ID")
                infoRow("本机密钥", appModel.hasLocalTrustKey ? "独立 RSA-2048 已保存 (0600)" : "尚未生成（首次绑定时创建）")
            }

            Button("重置触控 ID 绑定") {
                appModel.resetTrustBinding()
            }
            .miGlassControlButton()
            .controlSize(.small)
            .disabled(!appModel.hasLocalTrustKey)
        }
    }

    private var trustBadgeTitle: String {
        if !appModel.touchIdAvailable {
            return "触控 ID 不可用"
        }
        return appModel.hasLocalTrustKey ? "密钥已就绪" : "待首次绑定"
    }

    private var trustBadgeColor: Color {
        if !appModel.touchIdAvailable {
            return .orange
        }
        return appModel.hasLocalTrustKey ? .green : .secondary
    }

    private var aboutSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 10) {
                AppBrandIconView(size: 26)
                VStack(alignment: .leading, spacing: 2) {
                    Text("MiConnectLite v\(appModel.appVersion)")
                        .font(.system(size: 12, weight: .semibold))
                    Text("独立第三方跨端互操作客户端（Rust + SwiftUI，非官方）")
                        .font(.system(size: 10))
                        .foregroundStyle(.secondary)
                }
                Spacer()
            }

            HStack(spacing: 8) {
                Button {
                    appModel.openGitHubRepository()
                } label: {
                    Label("GitHub", systemImage: "arrow.up.right.square")
                        .font(.system(size: 11))
                }
                .miGlassControlButton()
                .controlSize(.small)

                Button {
                    appModel.checkForUpdates()
                } label: {
                    HStack(spacing: 5) {
                        if case .checking = appModel.updateState {
                            ProgressView()
                                .controlSize(.mini)
                        } else {
                            Image(systemName: "arrow.triangle.2.circlepath")
                        }
                        Text("检查更新")
                    }
                    .font(.system(size: 11))
                }
                .miGlassControlButton()
                .controlSize(.small)
                .disabled(appModel.updateState == .checking)

                Spacer()
            }

            updateStatusView
            Text("每 7 天自动检查更新")
                .font(.system(size: 10))
                .foregroundStyle(.secondary)
        }
    }

    @ViewBuilder
    private var updateStatusView: some View {
        switch appModel.updateState {
        case .idle:
            EmptyView()
        case .checking:
            Text("正在从 GitHub 检查更新…")
                .font(.system(size: 10))
                .foregroundStyle(.secondary)
        case let .upToDate(current, latest):
            Text(
                latest == nil
                    ? "当前版本 v\(current)（GitHub 暂未发布正式 Release）"
                    : "已是最新版本（v\(current)）"
            )
            .font(.system(size: 10))
            .foregroundStyle(.secondary)
        case let .updateAvailable(latest, url, _):
            HStack(spacing: 6) {
                Text("发现新版本 \(latest)")
                    .font(.system(size: 10, weight: .medium))
                    .foregroundStyle(.green)
                Spacer()
                Button("前往下载") {
                    appModel.openURL(url)
                }
                .buttonStyle(.link)
                .font(.system(size: 10, weight: .medium))
            }
        case let .failed(message):
            Text(message)
                .font(.system(size: 10))
                .foregroundStyle(.orange)
                .lineLimit(2)
        }
    }

    private func infoRow(_ title: String, _ value: String) -> some View {
        HStack {
            Text(title)
                .font(.system(size: 11))
                .foregroundStyle(.secondary)
                .frame(width: 68, alignment: .leading)
            Text(value)
                .font(.system(size: 11, weight: .medium))
                .lineLimit(1)
            Spacer()
        }
    }

    private func chooseFilesAndSend() {
        let panel = NSOpenPanel()
        panel.canChooseFiles = true
        panel.canChooseDirectories = true
        panel.allowsMultipleSelection = true
        panel.prompt = "发送到手机"
        NSApp.activate(ignoringOtherApps: true)
        if panel.runModal() == .OK, !panel.urls.isEmpty {
            let urls = panel.urls
            Task {
                await appModel.sendFiles(urls)
            }
        }
    }

    private func chooseInboxDirectory() {
        let panel = NSOpenPanel()
        panel.canChooseFiles = false
        panel.canChooseDirectories = true
        panel.canCreateDirectories = true
        panel.allowsMultipleSelection = false
        panel.prompt = "选择目录"
        NSApp.activate(ignoringOtherApps: true)
        if panel.runModal() == .OK, let url = panel.url {
            appModel.setCustomInboxDir(url.path)
            appModel.restartService()
        }
    }
}
