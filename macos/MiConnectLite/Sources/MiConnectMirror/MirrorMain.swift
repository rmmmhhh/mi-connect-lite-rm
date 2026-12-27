import AppKit
import Darwin
import Foundation
import MiConnectCore
import MiConnectMirrorKit

private struct MirrorLaunchArgs {
    let target: String?
    let deviceName: String
    let peerLabel: String
    let useAccount: Bool
    let launchCamera: Bool
    let cameraId: UInt32?
    let syncClipboard: Bool

    static func parse(_ args: [String]) -> MirrorLaunchArgs {
        var target: String?
        var deviceName = Host.current().localizedName ?? "MacBook"
        var peerLabel = "小米设备"
        var useAccount = true
        var launchCamera = false
        var cameraId: UInt32?
        var syncClipboard = false

        var idx = 1
        while idx < args.count {
            switch args[idx] {
            case "--target" where idx + 1 < args.count:
                target = args[idx + 1]
                idx += 2
            case "--name" where idx + 1 < args.count:
                deviceName = args[idx + 1]
                idx += 2
            case "--label" where idx + 1 < args.count:
                peerLabel = args[idx + 1]
                idx += 2
            case "--camera" where idx + 1 < args.count:
                launchCamera = true
                let raw = args[idx + 1]
                cameraId = raw == "auto" ? nil : UInt32(raw)
                idx += 2
            case "--no-account":
                useAccount = false
                idx += 1
            case "--clipboard":
                syncClipboard = true
                idx += 1
            default:
                idx += 1
            }
        }
        return MirrorLaunchArgs(
            target: target,
            deviceName: deviceName,
            peerLabel: peerLabel,
            useAccount: useAccount,
            launchCamera: launchCamera,
            cameraId: cameraId,
            syncClipboard: syncClipboard
        )
    }
}

@main
@MainActor
final class MirrorAppDelegate: NSObject, NSApplicationDelegate {
    private var controller: MirrorWindowController?
    private var cameraController: CameraWindowController?
    private var signalSources: [DispatchSourceSignal] = []
    private var awaitingTerminateReply = false

    static func main() {
        let app = NSApplication.shared
        let delegate = MirrorAppDelegate()
        app.delegate = delegate
        app.run()
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        redirectLogsIfBundled()
        NSApp.setActivationPolicy(.regular)
        installApplicationIcon()
        installMainMenu()
        installSignalHandlers()
        DistributedNotificationCenter.default().addObserver(
            self,
            selector: #selector(gesturePreferenceDidChange(_:)),
            name: MirrorGesturePreference.didChange,
            object: Bundle.main.bundleIdentifier,
            suspensionBehavior: .deliverImmediately
        )

        let parsed = MirrorLaunchArgs.parse(CommandLine.arguments)
        let onSessionClosed: () -> Void = { [weak self] in
            guard let self else {
                NSApp.terminate(nil)
                return
            }
            self.controller = nil
            self.cameraController = nil
            if self.awaitingTerminateReply {
                self.awaitingTerminateReply = false
                NSApp.reply(toApplicationShouldTerminate: true)
            } else {
                NSApp.terminate(nil)
            }
        }
        if parsed.launchCamera {
            installMainMenu(quitTitle: "退出手机相机")
            let camController = CameraWindowController(peerLabel: parsed.peerLabel, onClosed: onSessionClosed)
            self.cameraController = camController
            camController.start(
                options: MirrorStartOptions(
                    target: parsed.target,
                    deviceName: parsed.deviceName,
                    useAccount: parsed.useAccount,
                    syncClipboard: parsed.syncClipboard
                ),
                cameraId: parsed.cameraId
            )
            return
        }

        let windowController = MirrorWindowController(peerLabel: parsed.peerLabel, onClose: onSessionClosed)
        self.controller = windowController
        var initialCommand = MirrorCommand(action: .desktop)
        if let index = CommandLine.arguments.firstIndex(of: "--actions"),
           CommandLine.arguments.indices.contains(index + 1),
           let command = MirrorCommand(line: CommandLine.arguments[index + 1]) {
            initialCommand = command
            Task { [weak self] in
                do {
                    for try await line in FileHandle.standardInput.bytes.lines {
                        if let command = MirrorCommand(line: line) {
                            self?.controller?.perform(command)
                        }
                    }
                } catch {
                    NSLog("投屏控制管道已断开")
                }
            }
        }
        windowController.start(
            options: MirrorStartOptions(
                target: parsed.target,
                deviceName: parsed.deviceName,
                useAccount: parsed.useAccount,
                syncClipboard: parsed.syncClipboard
            ), initialCommand: initialCommand
        )
    }

    private func installApplicationIcon() {
        if let icon = Bundle.main.image(forResource: "AppIcon")
            ?? Bundle.main.url(forResource: "AppIcon", withExtension: "icns").flatMap(NSImage.init(contentsOf:))
        {
            NSApp.applicationIconImage = icon
        }
    }

    private func installMainMenu(quitTitle: String = "退出妙享桌面") {
        let mainMenu = NSMenu()

        let appItem = NSMenuItem()
        let appMenu = NSMenu()
        appMenu.addItem(withTitle: quitTitle, action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        appItem.submenu = appMenu
        mainMenu.addItem(appItem)

        let viewItem = NSMenuItem()
        let viewMenu = NSMenu(title: "显示")
        viewMenu.addItem(
            withTitle: "缩小界面（更紧凑）",
            action: #selector(MirrorWindowController.zoomOutAppDisplay(_:)),
            keyEquivalent: "-"
        )
        viewMenu.addItem(
            withTitle: "放大界面",
            action: #selector(MirrorWindowController.zoomInAppDisplay(_:)),
            keyEquivalent: "="
        )
        viewMenu.addItem(
            withTitle: "恢复高清平板默认",
            action: #selector(MirrorWindowController.resetAppDisplayScale(_:)),
            keyEquivalent: "0"
        )
        viewItem.submenu = viewMenu
        mainMenu.addItem(viewItem)

        let windowItem = NSMenuItem()
        let windowMenu = NSMenu(title: "窗口")
        windowMenu.addItem(withTitle: "最小化", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        windowMenu.addItem(withTitle: "关闭窗口", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
        windowItem.submenu = windowMenu
        mainMenu.addItem(windowItem)

        NSApp.mainMenu = mainMenu
        NSApp.windowsMenu = windowMenu
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if let cameraController {
            cameraController.bringToFront()
        } else {
            controller?.bringToFront()
        }
        return true
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        false
    }

    func applicationDidBecomeActive(_ notification: Notification) {
        controller?.refreshWindowGestures()
    }

    func applicationDidResignActive(_ notification: Notification) {
        controller?.refreshWindowGestures()
    }

    @objc private func gesturePreferenceDidChange(_ notification: Notification) {
        controller?.refreshWindowGestures()
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        if let cameraController, cameraController.hasPendingTeardown {
            awaitingTerminateReply = true
            cameraController.close()
            scheduleTerminateFallback()
            return .terminateLater
        }
        guard let controller, controller.hasPendingTeardown else {
            return .terminateNow
        }
        awaitingTerminateReply = true
        controller.close()
        scheduleTerminateFallback()
        return .terminateLater
    }

    private func scheduleTerminateFallback() {
        DispatchQueue.main.asyncAfter(deadline: .now() + 2.0) { [weak self] in
            guard let self, self.awaitingTerminateReply else { return }
            self.awaitingTerminateReply = false
            NSApp.reply(toApplicationShouldTerminate: true)
        }
    }

    private func installSignalHandlers() {
        for sig in [SIGINT, SIGTERM] {
            signal(sig, SIG_IGN)
            let source = DispatchSource.makeSignalSource(signal: sig, queue: .main)
            source.setEventHandler { [weak self] in
                self?.cameraController?.close()
                self?.controller?.close()
            }
            source.resume()
            signalSources.append(source)
        }
    }

    private func redirectLogsIfBundled() {
        let exePath = Bundle.main.executablePath ?? CommandLine.arguments.first ?? ""
        guard exePath.contains(".app/") else { return }
        let logDir = FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/Logs/mcl")
        try? FileManager.default.createDirectory(at: logDir, withIntermediateDirectories: true)
        let logURL = logDir.appendingPathComponent("miconnectlite.log")
        logURL.path.withCString { cPath in
            _ = freopen(cPath, "a", stdout)
            _ = freopen(cPath, "a", stderr)
            setlinebuf(stdout)
            setlinebuf(stderr)
        }
    }
}
