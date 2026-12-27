import AppKit
import AVFoundation
import Foundation
import MiConnectCore
import SwiftUI
import UniformTypeIdentifiers

@MainActor
private final class MirrorCanvasNSView: NSView, @preconcurrency NSTextInputClient, NSDraggingSource {
    let displayLayer = AVSampleBufferDisplayLayer()
    var phoneSize = CGSize(width: 1080, height: 2400) {
        didSet {
            if phoneSize != oldValue { cancelPointerInput() }
        }
    }
    var onTouch: ((MirrorTouchAction, Int32, Int32) -> Void)?
    var onTouchFrame: ((UInt32, [MirrorTouchPoint]) -> Void)?
    var onMouse: ((MirrorMouseAction, Int32, Int32, Int32) -> Void)?
    var onCommand: ((MirrorCommandType, Bool) -> Void)?
    var onKey: ((Int32, Int32, Bool, String?) -> Void)?
    var onDrag: ((UInt64, MirrorDragAction, Int32, Int32, [MirrorDragFile], String?) -> Void)?
    enum ZoomAction {
        case smaller
        case larger
        case reset
    }

    var onCloseWindow: (() -> Void)?
    var onZoomCommand: ((ZoomAction) -> Void)?

    private var markedText = NSMutableAttributedString()
    private var markedRangeStorage = NSRange(location: NSNotFound, length: 0)
    private var selectedRangeStorage = NSRange(location: 0, length: 0)
    private var lastClickPointInView: NSPoint?
    private var lastMouseEvent: NSEvent?
    private var mousePoint: MirrorTouchPoint?
    private var activeIncomingDragSessionId: UInt64?
    private var lastIncomingDragPoint: (Int32, Int32)?
    private var fallbackDragSessionCounter: UInt64 = 100_000
    private var activePhoneDragSessionId: UInt64?
    private var activePhoneDragCoordinator: PhoneDragPromiseCoordinator?
    private var phoneDragLeftWindow = false
    private var trackpadPoint: NSPoint?
    private var lastTrackpadTouch: MirrorTouchPoint?
    private var trackpadScrollStart = MirrorTrackpadScrollStart()
    private var trackpadNavigation = MirrorTrackpadNavigation()
    private var indirectTouchCount = 0
    private var capturesDockSwipe = false
    private weak var activeTransformRecognizer: NSGestureRecognizer?
    private var trackpadTransform: MirrorTrackpadTransform?
    private var lastTransformPoints: [MirrorTouchPoint] = []
    private var wheelRemainder = NSPoint.zero
    private var directTouches: [(touch: NSTouch, point: MirrorTouchPoint)] = []

    override var acceptsFirstResponder: Bool { true }
    override var mouseDownCanMoveWindow: Bool { false }
    override var preservesContentDuringLiveResize: Bool { true }

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        allowedTouchTypes = [.direct, .indirect]
        let magnification = NSMagnificationGestureRecognizer(target: self, action: #selector(handleMagnification(_:)))
        let rotation = NSRotationGestureRecognizer(target: self, action: #selector(handleRotation(_:)))
        for recognizer in [magnification, rotation] as [NSGestureRecognizer] {
            // Forward direct touchscreen contacts through touchesBegan/Moved/Ended.
            recognizer.allowedTouchTypes = []
            addGestureRecognizer(recognizer)
        }
        wantsLayer = true
        layerContentsPlacement = .scaleProportionallyToFit
        layerContentsRedrawPolicy = .never
        layer = CALayer()
        layer?.isOpaque = true
        layer?.backgroundColor = NSColor.black.cgColor
        layer?.masksToBounds = true
        displayLayer.videoGravity = .resizeAspect
        displayLayer.isOpaque = true
        displayLayer.masksToBounds = true
        displayLayer.backgroundColor = NSColor.black.cgColor
        displayLayer.actions = [
            "bounds": NSNull(),
            "position": NSNull(),
            "frame": NSNull(),
        ]
        layer?.addSublayer(displayLayer)
        registerForDraggedTypes([.fileURL, .png, .tiff, .string])
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    private func syncDisplayLayerFrame(_ rect: NSRect) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        displayLayer.frame = rect
        CATransaction.commit()
    }

    override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        syncDisplayLayerFrame(NSRect(origin: .zero, size: newSize))
    }

    override func layout() {
        super.layout()
        syncDisplayLayerFrame(bounds)
    }

    var videoRect: NSRect {
        guard phoneSize.width > 0, phoneSize.height > 0, bounds.width > 0, bounds.height > 0 else {
            return .zero
        }
        let videoAspect = phoneSize.width / phoneSize.height
        let viewAspect = bounds.width / bounds.height
        if viewAspect > videoAspect {
            let h = bounds.height
            let w = h * videoAspect
            return NSRect(x: bounds.midX - w / 2, y: bounds.minY, width: w, height: h)
        } else {
            let w = bounds.width
            let h = w / videoAspect
            return NSRect(x: bounds.minX, y: bounds.midY - h / 2, width: w, height: h)
        }
    }

    private func phonePoint(_ pt: NSPoint, id: Int32 = 0) -> MirrorTouchPoint? {
        let contentRect = videoRect
        guard !contentRect.isEmpty else { return nil }
        let normX = min(max((pt.x - contentRect.minX) / contentRect.width, 0), 1)
        // AppKit Y=0 is bottom; Android Y=0 is top.
        let normY = min(max(1.0 - (pt.y - contentRect.minY) / contentRect.height, 0), 1)
        return MirrorTouchPoint(
            id: id,
            x: Int32(min((normX * phoneSize.width).rounded(), phoneSize.width - 1)),
            y: Int32(min((normY * phoneSize.height).rounded(), phoneSize.height - 1))
        )
    }

    override func mouseDown(with event: NSEvent) {
        guard directTouches.isEmpty, mousePoint == nil else { return }
        finishTrackpadTouch(.cancel)
        finishTrackpadTransform(cancelled: true)
        window?.makeFirstResponder(self)
        let location = convert(event.locationInWindow, from: nil)
        guard let point = phonePoint(location) else { return }
        lastClickPointInView = location
        lastMouseEvent = event
        mousePoint = point
        onMouse?(.leftDown, point.x, point.y, 0)
    }

    override func mouseDragged(with event: NSEvent) {
        lastMouseEvent = event
        guard mousePoint != nil, let point = phonePoint(convert(event.locationInWindow, from: nil)) else { return }
        mousePoint = point
        onMouse?(.move, point.x, point.y, 0)
    }

    override func mouseUp(with event: NSEvent) {
        lastMouseEvent = event
        guard let previous = mousePoint else { return }
        let point = phonePoint(convert(event.locationInWindow, from: nil)) ?? previous
        mousePoint = nil
        onMouse?(.leftUp, point.x, point.y, 0)
    }

    // MARK: - NSDraggingDestination (Mac -> Phone drag-in)

    private func dragSessionId(for info: NSDraggingInfo) -> UInt64 {
        if info.draggingSequenceNumber > 0 {
            return UInt64(info.draggingSequenceNumber)
        }
        fallbackDragSessionCounter += 1
        return fallbackDragSessionCounter
    }

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        guard onDrag != nil, activePhoneDragSessionId == nil else { return [] }
        let sessionId = dragSessionId(for: sender)
        let extracted = MirrorDragPayloadExtractor.extract(
            from: sender,
            materializeImages: false,
            sessionId: sessionId
        )
        guard !extracted.isEmpty else { return [] }
        let location = convert(sender.draggingLocation, from: nil)
        let pt = phonePoint(location) ?? MirrorTouchPoint(id: 0, x: 0, y: 0)
        activeIncomingDragSessionId = sessionId
        lastIncomingDragPoint = (pt.x, pt.y)
        onDrag?(sessionId, .start, 0, 0, extracted.files, extracted.text)
        onDrag?(sessionId, .enter, 0, 0, extracted.files, extracted.text)
        return .copy
    }

    override func draggingUpdated(_ sender: NSDraggingInfo) -> NSDragOperation {
        guard let sessionId = activeIncomingDragSessionId else { return [] }
        let location = convert(sender.draggingLocation, from: nil)
        if let pt = phonePoint(location) {
            if lastIncomingDragPoint?.0 != pt.x || lastIncomingDragPoint?.1 != pt.y {
                lastIncomingDragPoint = (pt.x, pt.y)
                onDrag?(sessionId, .move, pt.x, pt.y, [], nil)
            }
        }
        return .copy
    }

    override func draggingExited(_ sender: NSDraggingInfo?) {
        guard let sessionId = activeIncomingDragSessionId else { return }
        let pt = lastIncomingDragPoint ?? (0, 0)
        onDrag?(sessionId, .leave, pt.0, pt.1, [], nil)
        activeIncomingDragSessionId = nil
        lastIncomingDragPoint = nil
    }

    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        let sessionId = activeIncomingDragSessionId ?? dragSessionId(for: sender)
        activeIncomingDragSessionId = nil
        lastIncomingDragPoint = nil
        let location = convert(sender.draggingLocation, from: nil)
        let pt = phonePoint(location) ?? MirrorTouchPoint(id: 0, x: 0, y: 0)
        let extracted = MirrorDragPayloadExtractor.extract(
            from: sender,
            materializeImages: true,
            sessionId: sessionId
        )
        guard !extracted.isEmpty else {
            onDrag?(sessionId, .cancel, pt.x, pt.y, [], nil)
            return false
        }
        onDrag?(sessionId, .drop, pt.x, pt.y, extracted.files, extracted.text)
        return true
    }

    override func draggingEnded(_ sender: NSDraggingInfo) {
        if let sessionId = activeIncomingDragSessionId {
            activeIncomingDragSessionId = nil
            lastIncomingDragPoint = nil
            onDrag?(sessionId, .cancel, 0, 0, [], nil)
        }
    }

    // MARK: - NSDraggingSource (Phone -> Mac drag-out)

    func beginPhoneDragOut(
        coordinator: PhoneDragPromiseCoordinator,
        files: [MirrorDragFile],
        text: String?,
        shadowImage: NSImage?
    ) {
        guard activePhoneDragSessionId == nil else { return }
        guard let event = lastMouseEvent ?? NSApp.currentEvent else { return }
        // Stop forwarding raw touch moves while AppKit owns the drag-out session.
        mousePoint = nil
        activePhoneDragSessionId = coordinator.sessionId
        activePhoneDragCoordinator = coordinator
        phoneDragLeftWindow = false

        let origin = lastClickPointInView ?? NSPoint(x: bounds.midX, y: bounds.midY)
        var items: [NSDraggingItem] = []

        if !files.isEmpty {
            for (idx, file) in files.enumerated() {
                let uti = MirrorDragPayloadExtractor.utiString(forFilename: file.name)
                let provider = NSFilePromiseProvider(fileType: uti, delegate: coordinator)
                provider.userInfo = idx
                let item = NSDraggingItem(pasteboardWriter: provider)
                let preview = shadowImage ?? NSWorkspace.shared.icon(for: UTType(uti) ?? .data)
                let previewSize = NSSize(width: 64, height: 64)
                let frame = NSRect(
                    x: origin.x - previewSize.width / 2 + CGFloat(idx * 6),
                    y: origin.y - previewSize.height / 2 - CGFloat(idx * 6),
                    width: previewSize.width,
                    height: previewSize.height
                )
                item.setDraggingFrame(frame, contents: preview)
                items.append(item)
            }
        } else if let text, !text.isEmpty {
            let item = NSDraggingItem(pasteboardWriter: text as NSString)
            let preview = shadowImage ?? NSWorkspace.shared.icon(for: .plainText)
            let frame = NSRect(x: origin.x - 32, y: origin.y - 32, width: 64, height: 64)
            item.setDraggingFrame(frame, contents: preview)
            items.append(item)
        }

        guard !items.isEmpty else {
            activePhoneDragSessionId = nil
            activePhoneDragCoordinator = nil
            return
        }
        beginDraggingSession(with: items, event: event, source: self)
    }

    func draggingSession(
        _ session: NSDraggingSession,
        sourceOperationMaskFor context: NSDraggingContext
    ) -> NSDragOperation {
        .copy
    }

    func draggingSession(_ session: NSDraggingSession, willBeginAt screenPoint: NSPoint) {
        guard let sessionId = activePhoneDragSessionId else { return }
        onDrag?(sessionId, .enter, 0, 0, [], nil)
    }

    func draggingSession(_ session: NSDraggingSession, movedTo screenPoint: NSPoint) {
        guard let sessionId = activePhoneDragSessionId, let window else { return }
        let inside = window.frame.contains(screenPoint)
        if !inside && !phoneDragLeftWindow {
            phoneDragLeftWindow = true
            onDrag?(sessionId, .leave, 0, 0, [], nil)
        }
    }

    func draggingSession(
        _ session: NSDraggingSession,
        endedAt screenPoint: NSPoint,
        operation: NSDragOperation
    ) {
        guard let sessionId = activePhoneDragSessionId else { return }
        let coordinator = activePhoneDragCoordinator
        activePhoneDragSessionId = nil
        activePhoneDragCoordinator = nil
        phoneDragLeftWindow = false
        if operation.isEmpty {
            coordinator?.cancel()
            onDrag?(sessionId, .cancel, 0, 0, [], nil)
        } else {
            onDrag?(sessionId, .finish, 0, 0, [], nil)
        }
    }

    override func rightMouseDown(with event: NSEvent) {
        onCommand?(.back, true)
    }

    override func rightMouseUp(with event: NSEvent) {
        onCommand?(.back, false)
    }

    override func scrollWheel(with event: NSEvent) {
        guard mousePoint == nil, directTouches.isEmpty else { return }
        let location = convert(event.locationInWindow, from: nil)
        if event.hasPreciseScrollingDeltas && (!event.phase.isEmpty || !event.momentumPhase.isEmpty) {
            guard trackpadTransform == nil, !capturesDockSwipe, !trackpadNavigation.isTracking else { return }
            handleTrackpadScroll(event, location: location)
            return
        }
        guard let point = phonePoint(location) else { return }
        wheelRemainder.x += event.scrollingDeltaX
        wheelRemainder.y += event.scrollingDeltaY
        let dx = Int32(wheelRemainder.x.rounded(.towardZero))
        let dy = Int32(wheelRemainder.y.rounded(.towardZero))
        wheelRemainder.x -= CGFloat(dx)
        wheelRemainder.y -= CGFloat(dy)
        if dx != 0 {
            onMouse?(dx > 0 ? .wheelLeft : .wheelRight, point.x, point.y, dx)
        }
        if dy != 0 {
            onMouse?(dy > 0 ? .wheelForward : .wheelBackward, point.x, point.y, dy)
        }
    }

    private func handleTrackpadScroll(_ event: NSEvent, location: NSPoint) {
        guard event.momentumPhase.isEmpty, !event.phase.contains(.mayBegin) else { return }
        if event.phase.contains(.cancelled) {
            finishTrackpadTouch(.cancel)
            return
        }
        if event.phase.contains(.began) {
            finishTrackpadTouch(.cancel)
        }
        let direction: CGFloat = event.isDirectionInvertedFromDevice ? -1 : 1
        var delta = CGPoint(x: -event.scrollingDeltaX * direction, y: event.scrollingDeltaY * direction)
        if delta != .zero {
            let rect = videoRect
            if lastTrackpadTouch == nil, !event.phase.contains(.ended),
               let start = trackpadScrollStart.accumulate(delta, at: location, in: rect),
               let point = phonePoint(start.position)
            {
                lastTrackpadTouch = point
                trackpadPoint = start.position
                delta = start.delta
                onTouch?(.down, point.x, point.y)
            }
            if let previous = lastTrackpadTouch, var position = trackpadPoint {
                position.x = min(max(position.x + delta.x, rect.minX), rect.maxX)
                position.y = min(max(position.y + delta.y, rect.minY), rect.maxY)
                trackpadPoint = position
                if let point = phonePoint(position), point != previous {
                    lastTrackpadTouch = point
                    onTouch?(.move, point.x, point.y)
                }
            }
        }
        if event.phase.contains(.ended) {
            finishTrackpadTouch(.up)
        }
    }

    private func finishTrackpadTouch(_ action: MirrorTouchAction) {
        if let point = lastTrackpadTouch {
            onTouch?(action, point.x, point.y)
        }
        lastTrackpadTouch = nil
        trackpadPoint = nil
        trackpadScrollStart = MirrorTrackpadScrollStart()
    }

    @objc private func handleMagnification(_ recognizer: NSMagnificationGestureRecognizer) {
        handleTrackpadTransform(
            recognizer, kind: .pinch,
            scale: MirrorTrackpadTransform.scale(forMagnification: recognizer.magnification), rotation: 0
        )
    }

    @objc private func handleRotation(_ recognizer: NSRotationGestureRecognizer) {
        handleTrackpadTransform(recognizer, kind: .rotation, scale: 1, rotation: recognizer.rotation)
    }

    private func handleTrackpadTransform(
        _ recognizer: NSGestureRecognizer, kind: MirrorTrackpadTransform.Kind, scale: CGFloat, rotation: CGFloat
    ) {
        if recognizer.state == .began {
            let location = recognizer.location(in: self)
            guard activeTransformRecognizer == nil, onTouchFrame != nil, mousePoint == nil,
                  !capturesDockSwipe, !trackpadNavigation.isTracking,
                  directTouches.isEmpty, videoRect.contains(location), let anchor = phonePoint(location)
            else { return }

            finishTrackpadTouch(.cancel)
            let transform = MirrorTrackpadTransform(anchor: anchor, phoneSize: phoneSize, kind: kind)
            let points = transform.points()
            activeTransformRecognizer = recognizer
            trackpadTransform = transform
            lastTransformPoints = points
            onTouchFrame?(0, [points[0]])
            onTouchFrame?(5 | (1 << 8), points)
        }

        guard activeTransformRecognizer === recognizer, let transform = trackpadTransform else { return }
        if recognizer.state == .cancelled || recognizer.state == .failed {
            finishTrackpadTransform(cancelled: true)
            return
        }
        if recognizer.state == .ended {
            // AppKit can reset the recognizer's values when the fingers lift.
            finishTrackpadTransform(cancelled: false)
        } else if scale.isFinite, rotation.isFinite {
            let points = transform.points(scale: scale, rotation: rotation)
            if points != lastTransformPoints {
                lastTransformPoints = points
                onTouchFrame?(2, points)
            }
        }
    }

    private func finishTrackpadTransform(cancelled: Bool) {
        guard trackpadTransform != nil else { return }
        if cancelled {
            onTouchFrame?(3, lastTransformPoints)
        } else {
            onTouchFrame?(6 | (1 << 8), lastTransformPoints)
            onTouchFrame?(1, [lastTransformPoints[0]])
        }
        activeTransformRecognizer = nil
        trackpadTransform = nil
        lastTransformPoints = []
    }

    override func touchesBegan(with event: NSEvent) {
        updateTrackpadNavigation(event)
        updateDirectTouchLocations(event)
        for touch in event.touches(matching: .began, in: self) where touch.type == .direct {
            let location = touch.location(in: self)
            guard videoRect.contains(location), directTouchIndex(touch) == nil,
                  let id = (0..<32).first(where: { candidate in
                      !directTouches.contains(where: { $0.point.id == candidate })
                  }),
                  let point = phonePoint(location, id: id)
            else { continue }

            if directTouches.isEmpty {
                cancelPointerInput()
                window?.makeFirstResponder(self)
                lastClickPointInView = location
            }
            let index = UInt32(directTouches.count)
            directTouches.append((touch, point))
            sendDirectTouchAction(index == 0 ? 0 : 5 | (index << 8))
        }
    }

    override func touchesMoved(with event: NSEvent) {
        updateTrackpadNavigation(event)
        guard !directTouches.isEmpty, updateDirectTouchLocations(event) else { return }
        sendDirectTouchAction(2)
    }

    override func touchesEnded(with event: NSEvent) {
        updateTrackpadNavigation(event)
        updateDirectTouchLocations(event)
        for touch in event.touches(matching: .ended, in: self) where touch.type == .direct {
            guard let index = directTouchIndex(touch) else { continue }
            sendDirectTouchAction(directTouches.count == 1 ? 1 : 6 | (UInt32(index) << 8))
            directTouches.remove(at: index)
        }
    }

    override func touchesCancelled(with event: NSEvent) {
        updateTrackpadNavigation(event)
        guard !directTouches.isEmpty else { return }
        updateDirectTouchLocations(event)
        sendDirectTouchAction(3)
        directTouches.removeAll()
    }

    private func updateTrackpadNavigation(_ event: NSEvent) {
        guard event.touches(matching: .any, in: self).contains(where: { $0.type == .indirect }) else { return }
        let wasTracking = trackpadNavigation.isTracking
        let points = event.touches(matching: .touching, in: self)
            .filter { $0.type == .indirect }
            .map(\.normalizedPosition)
        indirectTouchCount = points.count
        guard !capturesDockSwipe else { return }
        let command = trackpadNavigation.update(points)
        if trackpadNavigation.isTracking && !wasTracking {
            finishTrackpadTouch(.cancel)
            finishTrackpadTransform(cancelled: true)
        }
        if let command { sendNavigation(command) }
    }

    private func directTouchIndex(_ touch: NSTouch) -> Int? {
        directTouches.firstIndex { $0.touch.identity.isEqual(touch.identity) }
    }

    @discardableResult
    private func updateDirectTouchLocations(_ event: NSEvent) -> Bool {
        var moved = false
        for touch in event.touches(matching: .any, in: self) where touch.type == .direct {
            guard let index = directTouchIndex(touch),
                  let point = phonePoint(touch.location(in: self), id: directTouches[index].point.id)
            else { continue }
            let previous = directTouches[index].point
            moved = moved || previous.x != point.x || previous.y != point.y
            directTouches[index].point = point
        }
        return moved
    }

    private func sendDirectTouchAction(_ action: UInt32) {
        onTouchFrame?(action, directTouches.map(\.point))
    }

    func beginDockSwipe(fingerCount: Int?) -> Bool {
        guard onCommand != nil, (fingerCount ?? indirectTouchCount) == 3,
              NSApp.isActive, let window, window.isKeyWindow else {
            return false
        }
        let cursor = convert(window.convertPoint(fromScreen: NSEvent.mouseLocation), from: nil)
        guard videoRect.contains(cursor) else { return false }
        capturesDockSwipe = true
        finishTrackpadTouch(.cancel)
        finishTrackpadTransform(cancelled: true)
        return true
    }

    func sendDockSwipeNavigation(_ command: MirrorCommandType) {
        guard capturesDockSwipe, !trackpadNavigation.hasTriggered, NSApp.isActive, window?.isKeyWindow == true else {
            return
        }
        sendNavigation(command)
    }

    func endDockSwipe() {
        capturesDockSwipe = false
        trackpadNavigation = MirrorTrackpadNavigation()
        indirectTouchCount = 0
    }

    private func sendNavigation(_ command: MirrorCommandType) {
        onCommand?(command, true)
        onCommand?(command, false)
    }

    func cancelPointerInput() {
        endDockSwipe()
        if let point = mousePoint {
            onTouch?(.cancel, point.x, point.y)
            mousePoint = nil
        }
        finishTrackpadTouch(.cancel)
        finishTrackpadTransform(cancelled: true)
        if !directTouches.isEmpty {
            sendDirectTouchAction(3)
            directTouches.removeAll()
        }
        wheelRemainder = .zero
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        guard window?.firstResponder === self, !hasMarkedText() else {
            return super.performKeyEquivalent(with: event)
        }
        let mods = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        guard mods.contains(.command), !mods.contains(.control), !mods.contains(.option) else {
            return super.performKeyEquivalent(with: event)
        }
        switch event.charactersIgnoringModifiers?.lowercased() {
        case "v":
            if let text = NSPasteboard.general.string(forType: .string), !text.isEmpty {
                onKey?(0, 0, true, text)
                return true
            }
            return false
        case "c":
            sendAndroidKeyTap(code: 31, meta: 0x3000)
            return true
        case "x":
            sendAndroidKeyTap(code: 52, meta: 0x3000)
            return true
        case "a":
            sendAndroidKeyTap(code: 29, meta: 0x3000)
            return true
        case "z":
            sendAndroidKeyTap(code: 54, meta: 0x3000)
            return true
        case "w":
            onCloseWindow?()
            return true
        case "-":
            if let onZoomCommand {
                onZoomCommand(.smaller)
                return true
            }
            return super.performKeyEquivalent(with: event)
        case "=", "+":
            if let onZoomCommand {
                onZoomCommand(.larger)
                return true
            }
            return super.performKeyEquivalent(with: event)
        case "0":
            if let onZoomCommand {
                onZoomCommand(.reset)
                return true
            }
            return super.performKeyEquivalent(with: event)
        default:
            return super.performKeyEquivalent(with: event)
        }
    }

    override func keyDown(with event: NSEvent) {
        interpretKeyEvents([event])
    }

    private func sendAndroidKeyTap(code: Int32, meta: Int32 = 0) {
        onKey?(code, meta, true, nil)
        onKey?(code, meta, false, nil)
    }

    // MARK: - NSTextInputClient

    func insertText(_ string: Any, replacementRange: NSRange) {
        let resolved: String
        if let attr = string as? NSAttributedString {
            resolved = attr.string
        } else if let str = string as? String {
            resolved = str
        } else {
            return
        }
        markedText = NSMutableAttributedString()
        markedRangeStorage = NSRange(location: NSNotFound, length: 0)
        selectedRangeStorage = NSRange(location: 0, length: 0)
        guard !resolved.isEmpty else { return }
        onKey?(0, 0, true, resolved)
    }

    func setMarkedText(_ string: Any, selectedRange: NSRange, replacementRange: NSRange) {
        if let attr = string as? NSAttributedString {
            markedText = NSMutableAttributedString(attributedString: attr)
        } else if let str = string as? String {
            markedText = NSMutableAttributedString(string: str)
        } else {
            markedText = NSMutableAttributedString()
        }
        markedRangeStorage = markedText.length > 0
            ? NSRange(location: 0, length: markedText.length)
            : NSRange(location: NSNotFound, length: 0)
        selectedRangeStorage = selectedRange
    }

    func unmarkText() {
        markedText = NSMutableAttributedString()
        markedRangeStorage = NSRange(location: NSNotFound, length: 0)
        selectedRangeStorage = NSRange(location: 0, length: 0)
    }

    func hasMarkedText() -> Bool {
        markedRangeStorage.location != NSNotFound && markedText.length > 0
    }

    func markedRange() -> NSRange {
        markedRangeStorage
    }

    func selectedRange() -> NSRange {
        selectedRangeStorage
    }

    func attributedSubstring(
        forProposedRange range: NSRange,
        actualRange: NSRangePointer?
    ) -> NSAttributedString? {
        nil
    }

    func validAttributesForMarkedText() -> [NSAttributedString.Key] {
        [.underlineStyle, .foregroundColor]
    }

    func firstRect(forCharacterRange range: NSRange, actualRange: NSRangePointer?) -> NSRect {
        guard let window else { return .zero }
        let anchor = lastClickPointInView ?? NSPoint(x: bounds.midX, y: max(24, bounds.minY + 36))
        let localRect = NSRect(x: anchor.x, y: anchor.y, width: 1, height: 18)
        let inWindow = convert(localRect, to: nil)
        return window.convertToScreen(inWindow)
    }

    func characterIndex(for point: NSPoint) -> Int {
        NSNotFound
    }

    override func doCommand(by selector: Selector) {
        switch selector {
        case #selector(insertNewline(_:)), #selector(insertNewlineIgnoringFieldEditor(_:)):
            sendAndroidKeyTap(code: 66)
        case #selector(deleteBackward(_:)):
            sendAndroidKeyTap(code: 67)
        case #selector(deleteForward(_:)):
            sendAndroidKeyTap(code: 112)
        case #selector(insertTab(_:)):
            sendAndroidKeyTap(code: 61)
        case #selector(insertBacktab(_:)):
            sendAndroidKeyTap(code: 61, meta: 1)
        case #selector(moveLeft(_:)):
            sendAndroidKeyTap(code: 21)
        case #selector(moveRight(_:)):
            sendAndroidKeyTap(code: 22)
        case #selector(moveUp(_:)):
            sendAndroidKeyTap(code: 19)
        case #selector(moveDown(_:)):
            sendAndroidKeyTap(code: 20)
        case #selector(moveToBeginningOfLine(_:)), #selector(moveToBeginningOfDocument(_:)):
            sendAndroidKeyTap(code: 122)
        case #selector(moveToEndOfLine(_:)), #selector(moveToEndOfDocument(_:)):
            sendAndroidKeyTap(code: 123)
        case #selector(scrollPageUp(_:)), #selector(pageUp(_:)):
            sendAndroidKeyTap(code: 92)
        case #selector(scrollPageDown(_:)), #selector(pageDown(_:)):
            sendAndroidKeyTap(code: 93)
        case #selector(cancelOperation(_:)):
            onCommand?(.back, true)
            onCommand?(.back, false)
        default:
            break
        }
    }
}

public enum MirrorWindowLayout {
    public static let topBarHeight: CGFloat = 28
    public static let bottomDockAreaHeight: CGFloat = 54

    public static var chromeVerticalHeight: CGFloat {
        topBarHeight + bottomDockAreaHeight
    }

    /// Delegates virtual display pixel & density computation to Rust `mc-core::mirror`.
    public static func applicationViewport(
        _ size: CGSize,
        scale: MirrorAppDisplayScale = .defaultScale
    ) -> MirrorAppViewport {
        RustCore.applicationViewport(logicalSize: size, scale: scale)
    }

    public static func fittedContentSize(
        forPhoneSize phoneSize: CGSize,
        currentContentHeight: CGFloat? = nil,
        visibleFrame: NSRect
    ) -> NSSize {
        let aspect = max(0.25, min(4.0, phoneSize.width / max(1, phoneSize.height)))
        let maxCanvasH = max(360, (visibleFrame.height) - chromeVerticalHeight)
        let maxCanvasW = max(240, visibleFrame.width * 0.86)
        let preferredCanvasH = currentContentHeight.map { max(360, $0 - chromeVerticalHeight) } ?? maxCanvasH
        var canvasH = min(maxCanvasH, max(360, preferredCanvasH))
        var canvasW = canvasH * aspect
        if canvasW > maxCanvasW {
            let scale = maxCanvasW / canvasW
            canvasW *= scale
            canvasH *= scale
        }
        return NSSize(
            width: max(220, canvasW.rounded()),
            height: (canvasH + chromeVerticalHeight).rounded()
        )
    }

    public static func aspectLockedContentSize(
        forProposedContentSize proposed: NSSize,
        phoneSize: CGSize,
        preferWidth: Bool = false
    ) -> NSSize {
        let aspect = max(0.25, min(4.0, phoneSize.width / max(1, phoneSize.height)))
        let canvasH: CGFloat
        if preferWidth {
            let canvasW = max(220, proposed.width)
            canvasH = max(320, (canvasW / aspect).rounded())
        } else {
            canvasH = max(320, proposed.height - chromeVerticalHeight)
        }
        let canvasW = max(220, (canvasH * aspect).rounded())
        return NSSize(width: canvasW, height: (canvasH + chromeVerticalHeight).rounded())
    }
}

@MainActor
private final class MirrorWindowDragView: NSView {
    private var dragStart: (cursor: NSPoint, origin: NSPoint)?

    override func hitTest(_ point: NSPoint) -> NSView? {
        super.hitTest(point) == nil ? nil : self
    }

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func mouseDown(with event: NSEvent) {
        guard let window else { return }
        dragStart = (window.convertPoint(toScreen: event.locationInWindow), window.frame.origin)
    }

    override func mouseDragged(with event: NSEvent) {
        guard let window, let dragStart else { return }
        let cursor = window.convertPoint(toScreen: event.locationInWindow)
        window.setFrameOrigin(NSPoint(
            x: dragStart.origin.x + cursor.x - dragStart.cursor.x,
            y: dragStart.origin.y + cursor.y - dragStart.cursor.y
        ))
    }

    override func mouseUp(with event: NSEvent) {
        dragStart = nil
    }
}

/// Phone mirror window powered by Rust `mc_mirror` + VideoToolbox, hosted inside
/// the on-demand `MiConnectMirror` helper executable so closing releases 100% of resources.
@MainActor
public final class MirrorWindowController: NSWindowController, NSWindowDelegate {
    private let peerLabel: String
    private let appTitle: String?
    private var pendingAction: MirrorAction?
    private var mainOptions: MirrorStartOptions?
    private var applicationOnly = false {
        didSet {
            guard oldValue != applicationOnly else { return }
            if applicationOnly {
                window?.orderOut(nil)
                audioPlayer.reset()
            } else if let streamID {
                audioPlayer.begin(streamID: streamID)
            }
        }
    }
    private var picker: NSWindow?
    private var connectionPanel: NSPanel?
    private let connectionPromptModel = MirrorConnectionPromptModel()
    private var userSized = false
    private var requestedLandscape = false
    private var appliedInitialDisplayScale = false
    private var displayScale: MirrorAppDisplayScale = MirrorAppDisplayPreference.scale()
    private var appWindow: MirrorWindowController?
    private let appsButton = MirrorDockButton()
    private let displayScaleButton = MirrorDockButton()
    private let canvasView = MirrorCanvasNSView()
    private lazy var dockSwipeTap = MirrorDockSwipeTap(
        beginCapture: { [weak self] fingerCount in self?.canvasView.beginDockSwipe(fingerCount: fingerCount) == true },
        onNavigation: { [weak self] command in self?.canvasView.sendDockSwipeNavigation(command) },
        endCapture: { [weak self] in self?.canvasView.endDockSwipe() }
    )
    private let renderer: MirrorVideoRenderer
    private let audioPlayer = MirrorAudioPlayer()
    private let titleLabel = NSTextField(labelWithString: "")
    private let statusIconView = NSImageView()
    private let statusLabel = NSTextField(labelWithString: "正在连接秒享桌面…")
    private let trustActionButton = NSButton()
    internal var statusPill = NSView()
    private let trustButton = MirrorDockButton()
    private let pinButton = MirrorDockButton()
    private var session: ManagedMirrorSession?
    private var streamID: UUID?
    private var isPinned = false
    private var isClosing = false
    private var isStoppingSession = false
    private var stopCompletions: [@MainActor @Sendable () -> Void] = []
    private var isStreaming = false {
        didSet {
            appsButton.isEnabled = isStreaming
            if appTitle != nil {
                canvasView.isHidden = !isStreaming
                if isStreaming, window?.isKeyWindow == true { focusCanvas() }
            }
        }
    }
    private var trustLocked = false
    private var trustBound = false
    private var trustEnableStatus: UInt32 = 0
    private var trustAuthenticating = false
    private var lastFittedPhoneSize: CGSize = .zero
    private var liveResizePreferWidth: Bool?
    private var statusAutoHideWorkItem: DispatchWorkItem?
    private var phoneDragCoordinator: PhoneDragPromiseCoordinator?
    private var pendingPhoneDragShadow: NSImage?
    private let onClose: () -> Void

    public init(peerLabel: String, appTitle: String? = nil, onClose: @escaping () -> Void) {
        self.peerLabel = peerLabel
        self.appTitle = appTitle
        self.renderer = MirrorVideoRenderer(displayLayer: canvasView.displayLayer)
        self.onClose = onClose

        let visible = NSScreen.main?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        let initialSize = MirrorWindowLayout.fittedContentSize(
            forPhoneSize: CGSize(width: 9, height: 20),
            currentContentHeight: appTitle == nil ? nil : 802,
            visibleFrame: visible
        )
        let window = NSWindow(
            contentRect: NSRect(origin: .zero, size: initialSize),
            styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        window.title = "\(appTitle ?? "妙享桌面") · \(peerLabel)"
        window.titlebarAppearsTransparent = true
        window.titleVisibility = .hidden
        // Move via the title bar view so AppKit's edge-tiling drag never starts.
        window.isMovable = false
        window.isOpaque = true
        window.backgroundColor = .windowBackgroundColor
        window.isReleasedWhenClosed = false
        window.minSize = NSSize(width: 240, height: (appTitle == nil ? 420 : 200) + MirrorWindowLayout.chromeVerticalHeight)
        window.center()

        super.init(window: window)
        window.delegate = self
        canvasView.onCloseWindow = { [weak self] in
            self?.window?.close()
        }
        if appTitle != nil {
            canvasView.onZoomCommand = { [weak self] action in
                switch action {
                case .smaller: self?.zoomOutAppDisplay(nil)
                case .larger: self?.zoomInAppDisplay(nil)
                case .reset: self?.resetAppDisplayScale(nil)
                }
            }
        }
        setupUI(in: window)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    public var hasPendingTeardown: Bool {
        session != nil || isStoppingSession
    }

    public func focusCanvas() {
        window?.makeFirstResponder(canvasView)
    }

    public func bringToFront() {
        guard let window, !isClosing else { return }
        if applicationOnly {
            if let appWindow {
                appWindow.bringToFront()
            }
            if let picker {
                if picker.isMiniaturized {
                    picker.deminiaturize(nil)
                }
                NSApp.activate(ignoringOtherApps: true)
                picker.makeKeyAndOrderFront(nil)
            }
            if let connectionPanel {
                NSApp.activate(ignoringOtherApps: true)
                connectionPanel.makeKeyAndOrderFront(nil)
            }
            return
        }
        NSApp.activate(ignoringOtherApps: true)
        if window.isMiniaturized {
            window.deminiaturize(nil)
        }
        if !isPinned {
            window.level = .floating
        }
        window.makeKeyAndOrderFront(nil)
        window.orderFrontRegardless()
        if !isPinned {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.1) { [weak self] in
                guard let self, !self.isPinned, !self.isClosing else { return }
                self.window?.level = .normal
            }
        }
        focusCanvas()
    }

    public func windowDidBecomeKey(_ notification: Notification) {
        guard notification.object as? NSWindow === window else { return }
        focusCanvas()
        refreshWindowGestures()
    }

    public func refreshWindowGestures() {
        guard !isClosing else { return }
        guard MirrorGesturePreference.isEnabled else {
            dockSwipeTap.stop()
            return
        }
        let focused = NSApp.isActive && window?.isKeyWindow == true
        if focused, AXIsProcessTrusted() || CGPreflightListenEventAccess() {
            dockSwipeTap.start()
        }
        dockSwipeTap.setContactTracking(focused)
    }

    public func windowWillStartLiveResize(_ notification: Notification) {
        liveResizePreferWidth = nil
    }

    private var lastResizeTime: TimeInterval = 0
    private var lastViewport: (UInt32, UInt32, UInt32)?

    public func windowDidResize(_ notification: Notification) {
        guard window?.inLiveResize == true,
              ProcessInfo.processInfo.systemUptime - lastResizeTime >= 0.18 else { return }
        resizeApplication(notification)
    }

    public func windowDidEndLiveResize(_ notification: Notification) {
        liveResizePreferWidth = nil
        resizeApplication(notification)
    }

    private func resizeApplication(_ notification: Notification) {
        guard let window, notification.object as? NSWindow === window,
              appTitle != nil, isStreaming else { return }
        userSized = true
        applyApplicationViewport(force: false)
    }

    private func applyApplicationViewport(force: Bool, showToast: Bool = false) {
        guard let window, appTitle != nil, isStreaming else { return }
        window.contentView?.layoutSubtreeIfNeeded()
        let viewport = MirrorWindowLayout.applicationViewport(canvasView.bounds.size, scale: displayScale)
        let key = (viewport.width, viewport.height, viewport.density)
        if !force, let lastViewport, lastViewport == key { return }
        lastViewport = key
        lastResizeTime = ProcessInfo.processInfo.systemUptime
        session?.resizeApplication(width: viewport.width, height: viewport.height, density: viewport.density)
        if showToast {
            showDisplayScaleToast(viewport)
        }
    }

    private func showDisplayScaleToast(_ viewport: MirrorAppViewport) {
        guard !trustLocked && !trustAuthenticating else { return }
        statusAutoHideWorkItem?.cancel()
        updateStatus("\(displayScale.shortLabel) · \(viewport.width)×\(viewport.height)", hidden: false, symbol: "textformat.size")
        let hideWork = DispatchWorkItem { [weak self] in
            guard let self, !self.trustLocked, !self.trustAuthenticating, self.isStreaming else { return }
            self.updateStatus("", hidden: true)
        }
        statusAutoHideWorkItem = hideWork
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.8, execute: hideWork)
    }

    internal func showDragToast(phase: String, message: String) {
        guard !trustLocked && !trustAuthenticating else { return }
        statusAutoHideWorkItem?.cancel()
        if phase == "sent" {
            updateStatus("", hidden: true)
            return
        }
        guard !message.isEmpty else { return }
        let symbol: String
        let autoHideDelay: TimeInterval?
        switch phase {
        case "sending":
            symbol = "arrow.up.doc"
            autoHideDelay = nil
        case "failed":
            symbol = "exclamationmark.triangle"
            autoHideDelay = 3.5
        default:
            symbol = "doc"
            autoHideDelay = 2.0
        }
        updateStatus(message, hidden: false, symbol: symbol)
        if let delay = autoHideDelay {
            let hideWork = DispatchWorkItem { [weak self] in
                guard let self, !self.trustLocked, !self.trustAuthenticating, self.isStreaming else { return }
                self.updateStatus("", hidden: true)
            }
            statusAutoHideWorkItem = hideWork
            DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: hideWork)
        }
    }

    private func handleDragFromPhone(
        sessionId: UInt64,
        action: String,
        files: [MirrorDragFile],
        text: String?,
        shadowBase64: String?
    ) {
        let shadowImage: NSImage? = shadowBase64
            .flatMap { Data(base64Encoded: $0) }
            .flatMap { NSImage(data: $0) }

        switch action {
        case "shadow":
            if let shadowImage {
                pendingPhoneDragShadow = shadowImage
            }
        case "start":
            guard !files.isEmpty || !(text?.isEmpty ?? true) else { return }
            phoneDragCoordinator?.cancel()
            let coordinator = PhoneDragPromiseCoordinator(sessionId: sessionId, files: files)
            phoneDragCoordinator = coordinator
            let preview = shadowImage ?? pendingPhoneDragShadow
            pendingPhoneDragShadow = nil
            canvasView.beginPhoneDragOut(
                coordinator: coordinator,
                files: files,
                text: text,
                shadowImage: preview
            )
        case "cancel", "clean":
            if phoneDragCoordinator?.sessionId == sessionId {
                phoneDragCoordinator?.cancel()
                phoneDragCoordinator = nil
            }
            pendingPhoneDragShadow = nil
        case "finish":
            pendingPhoneDragShadow = nil
        default:
            break
        }
    }

    public func windowWillResize(_ sender: NSWindow, to frameSize: NSSize) -> NSSize {
        if sender !== window || appTitle != nil { return frameSize }
        let proposedContent = sender.contentRect(forFrameRect: NSRect(origin: .zero, size: frameSize)).size
        let currentFrame = sender.frame
        let preferWidth: Bool
        if let locked = liveResizePreferWidth {
            preferWidth = locked
        } else {
            let dw = abs(frameSize.width - currentFrame.width)
            let dh = abs(frameSize.height - currentFrame.height)
            if dw >= 1.0 || dh >= 1.0 {
                let computed = (dh < 1.0) || (dw > dh * 1.5)
                liveResizePreferWidth = computed
                preferWidth = computed
            } else {
                preferWidth = false
            }
        }
        let lockedContent = MirrorWindowLayout.aspectLockedContentSize(
            forProposedContentSize: proposedContent,
            phoneSize: canvasView.phoneSize,
            preferWidth: preferWidth
        )
        return sender.frameRect(forContentRect: NSRect(origin: .zero, size: lockedContent)).size
    }

    private func fitWindowToPhoneSize(_ size: CGSize, animated: Bool) {
        guard !userSized, size.width > 0, size.height > 0, size != lastFittedPhoneSize else { return }
        guard let window, !window.inLiveResize else { return }
        lastFittedPhoneSize = size

        let visible = (window.screen ?? NSScreen.main)?.visibleFrame
            ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        let currentContentHeight = appTitle == nil ? nil : window.frame.height
        let targetContentSize = MirrorWindowLayout.fittedContentSize(
            forPhoneSize: size,
            currentContentHeight: currentContentHeight,
            visibleFrame: visible
        )
        let oldFrame = window.frame
        var newFrame = window.frameRect(forContentRect: NSRect(origin: .zero, size: targetContentSize))
        newFrame.origin.x = (oldFrame.midX - newFrame.width * 0.5).rounded()
        newFrame.origin.y = (oldFrame.maxY - newFrame.height).rounded()
        if newFrame.maxX > visible.maxX {
            newFrame.origin.x = visible.maxX - newFrame.width
        }
        if newFrame.minX < visible.minX {
            newFrame.origin.x = visible.minX
        }
        if newFrame.minY < visible.minY {
            newFrame.origin.y = visible.minY
        }
        if newFrame.maxY > visible.maxY {
            newFrame.origin.y = visible.maxY - newFrame.height
        }
        window.setFrame(newFrame, display: true, animate: animated)
    }

    private var selectedApp: (package: String, title: String)?

    public func start(options: MirrorStartOptions, initialCommand: MirrorCommand = MirrorCommand(action: .desktop)) {
        mainOptions = options
        perform(initialCommand)
    }

    private var openPackage: String?

    public func perform(_ command: MirrorCommand) {
        if let target = command.application, command.action == .application {
            if openPackage == target.package, let appWindow {
                appWindow.bringToFront()
                return
            }
            if appWindow == nil {
                let panel = picker
                picker = nil
                panel?.delegate = nil
                panel?.close()
                selectedApp = (target.package, target.name)
            }
        }
        performDeviceAction(command.action)
    }

    private func connectIfNeeded() {
        guard session == nil, let options = mainOptions else { return }
        let capability = TrustKeyStore.default.currentCapability()
        start(display: .main(MirrorStartOptions(
            target: options.target, deviceName: options.deviceName,
            width: options.width, height: options.height, useAccount: options.useAccount,
            trustRsaPubPKCS1Hex: capability.publicKeyPKCS1Hex,
            touchIdAvailable: capability.touchIdAvailable,
            syncClipboard: options.syncClipboard
        )))
    }

    private func start(display: ManagedMirrorSession.Display) {
        stopSession()
        updateStatus(appTitle == nil ? "正在连接控制通道…" : "正在等待手机创建应用窗口…", hidden: false, symbol: "antenna.radiowaves.left.and.right")
        let streamID = UUID()
        self.streamID = streamID
        renderer.begin(streamID: streamID)
        if !applicationOnly { audioPlayer.begin(streamID: streamID) }

        do {
            let newSession = try ManagedMirrorSession(
                display: display,
                onVideo: { [renderer] data, codec, pts, isKeyframe in
                    renderer.enqueue(
                        annexB: data,
                        codec: codec,
                        pts90kHz: pts,
                        isKeyframe: isKeyframe,
                        streamID: streamID
                    )
                },
                onAudio: { [audioPlayer] packet in
                    audioPlayer.enqueue(packet, streamID: streamID)
                },
                onState: { [weak self] state in
                    Task { @MainActor [weak self] in
                        guard let self, self.streamID == streamID else { return }
                        self.handleState(state)
                    }
                }
            )
            self.session = newSession
            refreshTrustDockButton()
            canvasView.onTouch = { [weak newSession] action, x, y in
                newSession?.sendTouch(action: action, x: x, y: y)
            }
            canvasView.onTouchFrame = { [weak newSession] action, points in
                newSession?.sendTouchFrame(action: action, points: points)
            }
            canvasView.onMouse = { [weak newSession] action, x, y, delta in
                newSession?.sendMouse(action: action, x: x, y: y, scrollDelta: delta)
            }
            canvasView.onCommand = { [weak newSession] cmd, down in
                newSession?.sendCommand(cmd, down: down)
            }
            canvasView.onKey = { [weak newSession] code, meta, down, text in
                newSession?.sendKey(code: code, meta: meta, down: down, text: text)
            }
            canvasView.onDrag = { [weak newSession] sessionId, action, x, y, files, text in
                newSession?.sendDrag(
                    sessionId: sessionId,
                    action: action,
                    x: x,
                    y: y,
                    files: files,
                    text: text
                )
            }
        } catch {
            self.streamID = nil
            renderer.reset()
            audioPlayer.reset()
            if applicationOnly { showConnectionFailure(error.localizedDescription) }
            updateStatus("连接失败: \(error.localizedDescription)", hidden: false, symbol: "exclamationmark.triangle")
        }
    }

    public func stopSession(completion: (@MainActor @Sendable () -> Void)? = nil) {
        dismissConnectionPanel()
        picker?.close()
        appWindow?.close()
        let active = session
        session = nil
        streamID = nil
        isStreaming = false
        appliedInitialDisplayScale = false
        trustLocked = false
        trustAuthenticating = false
        phoneDragCoordinator?.cancel()
        phoneDragCoordinator = nil
        pendingPhoneDragShadow = nil
        refreshTrustDockButton()
        canvasView.cancelPointerInput()
        canvasView.onTouch = nil
        canvasView.onTouchFrame = nil
        canvasView.onMouse = nil
        canvasView.onCommand = nil
        canvasView.onKey = nil
        renderer.reset()
        audioPlayer.reset()
        guard let active else {
            if isStoppingSession {
                if let completion {
                    stopCompletions.append(completion)
                }
                return
            }
            completion?()
            return
        }
        if let completion {
            stopCompletions.append(completion)
        }
        isStoppingSession = true
        Task.detached {
            active.stop()
            await MainActor.run { [weak self] in
                guard let self else { return }
                self.isStoppingSession = false
                let callbacks = self.stopCompletions
                self.stopCompletions.removeAll()
                for callback in callbacks {
                    callback()
                }
            }
        }
    }

    public func windowWillClose(_ notification: Notification) {
        if let connectionPanel, notification.object as? NSWindow === connectionPanel {
            self.connectionPanel = nil
            close()
            return
        }
        if let picker, notification.object as? NSWindow === picker {
            self.picker = nil
            if applicationOnly && appWindow == nil { close() }
            return
        }
        guard !isClosing else { return }
        isClosing = true
        dockSwipeTap.stop()
        stopSession { [weak self] in
            self?.onClose()
        }
    }

    public override func close() {
        guard !isClosing else { return }
        if window?.isVisible == true {
            super.close()
        } else {
            isClosing = true
            dockSwipeTap.stop()
            stopSession { [weak self] in
                self?.onClose()
            }
        }
    }

    private func handleState(_ state: MirrorStateEvent) {
        switch state {
        case .connecting:
            isStreaming = false
            updateStatus("正在建立加密连接…", hidden: false, symbol: "antenna.radiowaves.left.and.right")
        case .awaitingPhoneConfirmation:
            isStreaming = false
            updateStatus("请在手机上解锁并点击「允许」开启投屏", hidden: false, symbol: "iphone.radiowaves.left.and.right")
        case let .configured(_, _, width, height, _, _):
            isStreaming = false
            if width > 0 && height > 0 {
                let sz = CGSize(width: CGFloat(width), height: CGFloat(height))
                canvasView.phoneSize = sz
                fitWindowToPhoneSize(sz, animated: true)
            }
            updateStatus("手机已就绪，正在拉取视频流…", hidden: false, symbol: "video")
        case let .streaming(width, height, codec):
            isStreaming = true
            if width > 0 && height > 0 {
                let sz = CGSize(width: CGFloat(width), height: CGFloat(height))
                canvasView.phoneSize = sz
                fitWindowToPhoneSize(sz, animated: true)
            }
            if trustLocked || trustAuthenticating {
                updateTrustStatusPill(message: nil)
            } else {
                statusAutoHideWorkItem?.cancel()
                updateStatus("\(codec.uppercased()) · \(width)×\(height)", hidden: true)
            }
            if appTitle != nil && !userSized && !requestedLandscape && width < height {
                requestedLandscape = true
                let bounds = canvasView.bounds.size
                let landscapeCanvas = bounds.width >= bounds.height
                    ? bounds
                    : CGSize(width: bounds.height, height: bounds.width)
                let viewport = MirrorWindowLayout.applicationViewport(landscapeCanvas, scale: displayScale)
                lastViewport = (viewport.width, viewport.height, viewport.density)
                session?.resizeApplication(width: viewport.width, height: viewport.height, density: viewport.density)
            } else if appTitle != nil && !appliedInitialDisplayScale && width >= height {
                appliedInitialDisplayScale = true
                // HyperOS ignores custom viewport sizing on RequestAppScreen(Open) and opens at
                // 3048x2032; immediately apply the user's saved scale tier via ProtoScreenAction::Resize
                // (type 12) so every launch restores the last selected tier reliably.
                applyApplicationViewport(force: true)
            }
            runPendingAction()
        case let .trustStatus(locked, bound, enableStatus, authenticating, message):
            let wasLocked = trustLocked
            let wasAuthenticating = trustAuthenticating
            trustLocked = locked
            trustBound = bound
            trustEnableStatus = enableStatus
            trustAuthenticating = authenticating
            refreshTrustDockButton()
            statusAutoHideWorkItem?.cancel()
            if wasLocked && !locked {
                renderer.refreshAfterUnlock()
            }
            if (wasLocked && !locked) || (wasAuthenticating && !authenticating) {
                bringToFront()
            }
            if locked || authenticating {
                updateTrustStatusPill(message: message.isEmpty ? nil : message)
                if applicationOnly && pendingAction != nil {
                    showConnectionPanelIfNeeded()
                }
            } else if !message.isEmpty {
                updateTrustStatusPill(message: message)
                if isStreaming {
                    let hideWork = DispatchWorkItem { [weak self] in
                        guard let self, !self.trustLocked, !self.trustAuthenticating, self.isStreaming else {
                            return
                        }
                        self.updateStatus("", hidden: true)
                    }
                    statusAutoHideWorkItem = hideWork
                    DispatchQueue.main.asyncAfter(deadline: .now() + 2.5, execute: hideWork)
                }
            } else if isStreaming {
                updateStatus("", hidden: true)
            }
            runPendingAction()
        case let .trustAuthRequest(requestId, operation, _, payloadHex):
            handleTrustAuthRequest(
                requestId: requestId,
                operation: operation,
                payloadHex: payloadHex
            )
        case .dragAcceptable:
            // Phone already displays its own native drop indicator; no Mac overlay border needed.
            break
        case let .dragStatus(_, phase, message):
            showDragToast(phase: phase, message: message)
        case let .dragFromPhone(sessionId, _, action, files, text, shadowBase64):
            handleDragFromPhone(
                sessionId: sessionId,
                action: action,
                files: files,
                text: text,
                shadowBase64: shadowBase64
            )
        case let .dragFileReceived(sessionId, filename, path, _):
            phoneDragCoordinator?.deliverReceivedFile(
                sessionId: sessionId,
                filename: filename,
                path: path
            )
        case let .stopped(reason):
            phoneDragCoordinator?.cancel()
            phoneDragCoordinator = nil
            pendingPhoneDragShadow = nil
            if applicationOnly && !isClosing { showConnectionFailure(reason) }
            isStreaming = false
            audioPlayer.reset()
            canvasView.cancelPointerInput()
            statusAutoHideWorkItem?.cancel()
            updateStatus(reason == "stopped" ? "投屏已断开" : "连接结束: \(reason)", hidden: false, symbol: "xmark.circle")
        }
    }

    public func windowDidResignKey(_ notification: Notification) {
        dockSwipeTap.setContactTracking(false)
        canvasView.cancelPointerInput()
    }

    private func handleTrustAuthRequest(
        requestId: UInt64,
        operation: String,
        payloadHex: String
    ) {
        guard let activeSession = session else { return }
        let store = TrustKeyStore.default
        let targetName = peerLabel
        print("-> Mirror TrustAuthRequest id=\(requestId) op=\(operation)")

        if operation == "bind" {
            Task.detached {
                do {
                    let pubHex = try store.ensureKeyPairAndExportPublicKeyHex()
                    let cap = store.currentCapability()
                    _ = activeSession.updateTrustCapability(
                        rsaPubPKCS1Hex: pubHex,
                        touchIdAvailable: cap.touchIdAvailable
                    )
                    _ = activeSession.submitTrustResponse(
                        requestId: requestId,
                        ok: true,
                        dataHex: pubHex,
                        errorCode: 0
                    )
                    print("-> Mirror TrustAuthRequest bind key ready id=\(requestId)")
                } catch {
                    print("<- Mirror TrustAuthRequest bind failed id=\(requestId) err=\(error)")
                    _ = activeSession.submitTrustResponse(
                        requestId: requestId,
                        ok: false,
                        dataHex: "",
                        errorCode: 1
                    )
                }
            }
        } else if operation == "auth" {
            Task.detached {
                let reason = "解锁 \(targetName) 以便开启妙享桌面"
                let result = await store.authenticateAndSign(payloadHex: payloadHex, reason: reason)
                switch result {
                case let .success(sigHex):
                    print("-> Mirror TrustAuthRequest TouchID sign ok id=\(requestId)")
                    _ = activeSession.submitTrustResponse(
                        requestId: requestId,
                        ok: true,
                        dataHex: sigHex,
                        errorCode: 0
                    )
                case let .failure(failure):
                    print("<- Mirror TrustAuthRequest TouchID sign failed id=\(requestId) failure=\(failure)")
                    _ = activeSession.submitTrustResponse(
                        requestId: requestId,
                        ok: false,
                        dataHex: "",
                        errorCode: failure.wireErrorCode
                    )
                    if failure == .biometryChanged {
                        let cap = store.currentCapability()
                        _ = activeSession.updateTrustCapability(
                            rsaPubPKCS1Hex: cap.publicKeyPKCS1Hex,
                            touchIdAvailable: cap.touchIdAvailable
                        )
                    }
                }
                await MainActor.run { [weak self] in
                    self?.bringToFront()
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) { [weak self] in
                        self?.bringToFront()
                    }
                }
            }
        }
    }

    private func updateTrustStatusPill(message: String?) {
        if trustAuthenticating {
            updateStatus(
                message ?? "正在验证 Mac 触控 ID…",
                hidden: false,
                symbol: "touchid"
            )
            return
        }
        if trustLocked {
            if trustBound {
                updateStatus(
                    message ?? "手机已锁屏，可使用触控 ID 解锁",
                    hidden: false,
                    showTrustAction: true,
                    actionTitle: "使用触控 ID 解锁",
                    symbol: "touchid"
                )
            } else {
                updateStatus(
                    message ?? "手机已锁屏，绑定后可用触控 ID 解锁",
                    hidden: false,
                    showTrustAction: true,
                    actionTitle: "绑定触控 ID 解锁",
                    symbol: "lock.shield"
                )
            }
            return
        }
        if let message, !message.isEmpty {
            updateStatus(message, hidden: false, symbol: "touchid")
        }
    }

    private func updateStatus(
        _ text: String,
        hidden: Bool,
        showTrustAction: Bool = false,
        actionTitle: String? = nil,
        symbol: String? = nil
    ) {
        statusLabel.stringValue = text
        if let symbol {
            statusIconView.image = NSImage(systemSymbolName: symbol, accessibilityDescription: text)
            statusIconView.isHidden = false
        } else {
            statusIconView.isHidden = true
        }
        if let actionTitle {
            trustActionButton.title = actionTitle
        }
        trustActionButton.isHidden = !showTrustAction
        trustActionButton.isEnabled = !trustAuthenticating
        syncConnectionPromptModel(
            detail: (!hidden && !text.isEmpty) ? text : connectionPromptModel.detail,
            showTrustAction: showTrustAction,
            actionTitle: actionTitle
        )
        if let connectionPanel {
            connectionPanel.level = (trustLocked || trustAuthenticating) ? .floating : .normal
            if showTrustAction {
                NSApp.activate(ignoringOtherApps: true)
                connectionPanel.makeKeyAndOrderFront(nil)
            }
        }
        statusPill.isHidden = hidden
    }

    private func syncConnectionPromptModel(
        detail: String,
        showTrustAction: Bool,
        actionTitle: String?
    ) {
        let launchTarget = appTitle ?? pendingAction?.title ?? "独立应用"
        if trustAuthenticating {
            connectionPromptModel.kind = .authenticating
            connectionPromptModel.title = "正在验证身份"
            connectionPromptModel.badge = "正在验证"
            connectionPromptModel.canTrustAction = false
        } else if trustLocked {
            connectionPromptModel.kind = .waitingUnlock
            connectionPromptModel.title = "正在打开 \(launchTarget)"
            connectionPromptModel.badge = "手机已锁屏"
            connectionPromptModel.canTrustAction = showTrustAction
        } else {
            connectionPromptModel.kind = .connecting
            connectionPromptModel.title = "正在打开 \(launchTarget)"
            connectionPromptModel.badge = "连接中"
            connectionPromptModel.canTrustAction = showTrustAction
        }
        connectionPromptModel.subtitle = peerLabel
        connectionPromptModel.detail = detail
        if let actionTitle {
            connectionPromptModel.actionTitle = actionTitle
        } else {
            connectionPromptModel.actionTitle = trustBound ? "使用触控 ID 解锁" : "绑定触控 ID 解锁"
        }
    }

    private func makeGlassContainer(with content: NSView, cornerRadius: CGFloat, tint: NSColor? = nil) -> NSView {
        #if compiler(>=6.2)
        if #available(macOS 26.0, *) {
            let glass = NSGlassEffectView()
            glass.style = .regular
            glass.cornerRadius = cornerRadius
            if let tint {
                glass.tintColor = tint
            }
            glass.contentView = content
            return glass
        }
        #endif
        let fx = NSVisualEffectView()
        fx.material = .hudWindow
        fx.blendingMode = .withinWindow
        fx.state = .active
        if cornerRadius > 0 {
            fx.wantsLayer = true
            fx.layer?.cornerRadius = cornerRadius
            fx.layer?.masksToBounds = true
        }
        fx.addSubview(content)
        return fx
    }

    private func setupUI(in window: NSWindow) {
        let contentHost = NSView()
        contentHost.wantsLayer = true

        let topBar = MirrorWindowDragView()
        topBar.translatesAutoresizingMaskIntoConstraints = false
        titleLabel.stringValue = window.title
        titleLabel.font = .systemFont(ofSize: 12, weight: .semibold)
        titleLabel.textColor = .secondaryLabelColor
        titleLabel.alignment = .center
        titleLabel.lineBreakMode = .byTruncatingTail
        titleLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        titleLabel.translatesAutoresizingMaskIntoConstraints = false
        topBar.addSubview(titleLabel)

        let backBtn = makeNavButton(symbol: "chevron.backward", tooltip: "返回 (Esc)") { [weak self] in
            self?.session?.sendCommand(.back, down: true)
            self?.session?.sendCommand(.back, down: false)
        }
        let homeBtn = makeNavButton(symbol: "circle", tooltip: "主页") { [weak self] in
            self?.session?.sendCommand(.home, down: true)
            self?.session?.sendCommand(.home, down: false)
        }
        let menuBtn = makeNavButton(symbol: "square.stack", tooltip: "最近任务") { [weak self] in
            self?.session?.sendCommand(.menu, down: true)
            self?.session?.sendCommand(.menu, down: false)
        }
        configureTrustButton()
        configurePinButton()
        let closeBtn = makeNavButton(symbol: "xmark.circle", tooltip: "断开并关闭") { [weak self] in
            self?.window?.close()
        }

        appsButton.image = NSImage(systemSymbolName: "rectangle.on.rectangle", accessibilityDescription: "应用窗口与接力")
        appsButton.toolTip = "独立应用窗口与应用接力"
        appsButton.target = self
        appsButton.action = #selector(showApplications)
        appsButton.isEnabled = false
        configureDisplayScaleButton()
        let controls = appTitle == nil
            ? [backBtn, homeBtn, menuBtn, appsButton, volumeButton, trustButton, pinButton, closeBtn]
            : [backBtn, displayScaleButton, volumeButton, pinButton, closeBtn]
        let stack = NSStackView(views: controls)
        stack.orientation = .horizontal
        stack.distribution = .fillEqually
        stack.spacing = 6
        stack.translatesAutoresizingMaskIntoConstraints = false
        NSLayoutConstraint.activate(stack.arrangedSubviews.map { $0.heightAnchor.constraint(equalTo: stack.heightAnchor) })
        let toolbar = makeGlassContainer(with: stack, cornerRadius: 19)
        toolbar.translatesAutoresizingMaskIntoConstraints = false

        let bottomDockTray = NSView()
        bottomDockTray.translatesAutoresizingMaskIntoConstraints = false
        bottomDockTray.addSubview(toolbar)

        statusIconView.symbolConfiguration = NSImage.SymbolConfiguration(pointSize: 13, weight: .semibold)
        statusIconView.contentTintColor = .white
        statusIconView.isHidden = true
        statusIconView.setContentHuggingPriority(.required, for: .horizontal)
        statusIconView.setContentCompressionResistancePriority(.required, for: .horizontal)
        statusIconView.translatesAutoresizingMaskIntoConstraints = false

        statusLabel.font = .systemFont(ofSize: 12, weight: .medium)
        statusLabel.textColor = .white
        statusLabel.alignment = .center
        statusLabel.lineBreakMode = .byCharWrapping
        statusLabel.maximumNumberOfLines = 2
        statusLabel.usesSingleLineMode = false
        statusLabel.cell?.wraps = true
        statusLabel.cell?.truncatesLastVisibleLine = true
        statusLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        statusLabel.translatesAutoresizingMaskIntoConstraints = false

        let topRow = NSStackView(views: [statusIconView, statusLabel])
        topRow.orientation = .horizontal
        topRow.alignment = .centerY
        topRow.spacing = 7
        topRow.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        topRow.translatesAutoresizingMaskIntoConstraints = false

        trustActionButton.bezelStyle = .rounded
        #if compiler(>=6.2)
        if #available(macOS 26.0, *) {
            trustActionButton.bezelStyle = .glass
        }
        #endif
        trustActionButton.title = "使用触控 ID 解锁"
        trustActionButton.image = NSImage(systemSymbolName: "touchid", accessibilityDescription: "触控 ID")
        trustActionButton.imagePosition = .imageLeading
        trustActionButton.contentTintColor = .white
        trustActionButton.font = .systemFont(ofSize: 12, weight: .semibold)
        trustActionButton.target = self
        trustActionButton.action = #selector(triggerTrustAction)
        trustActionButton.isHidden = true
        trustActionButton.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        trustActionButton.translatesAutoresizingMaskIntoConstraints = false

        let statusStack = NSStackView(views: [topRow, trustActionButton])
        statusStack.orientation = .vertical
        statusStack.alignment = .centerX
        statusStack.spacing = 8
        statusStack.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        statusStack.translatesAutoresizingMaskIntoConstraints = false

        statusPill = makeGlassContainer(
            with: statusStack,
            cornerRadius: 18,
            tint: NSColor.black.withAlphaComponent(0.35)
        )
        statusPill.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        statusPill.translatesAutoresizingMaskIntoConstraints = false

        canvasView.translatesAutoresizingMaskIntoConstraints = false
        contentHost.addSubview(topBar)
        contentHost.addSubview(canvasView)
        contentHost.addSubview(bottomDockTray)
        contentHost.addSubview(statusPill)

        let titleCenter = titleLabel.centerXAnchor.constraint(equalTo: topBar.centerXAnchor)
        titleCenter.priority = .defaultHigh

        NSLayoutConstraint.activate([
            topBar.topAnchor.constraint(equalTo: contentHost.topAnchor),
            topBar.leadingAnchor.constraint(equalTo: contentHost.leadingAnchor),
            topBar.trailingAnchor.constraint(equalTo: contentHost.trailingAnchor),
            topBar.heightAnchor.constraint(equalToConstant: MirrorWindowLayout.topBarHeight),

            titleLabel.centerYAnchor.constraint(equalTo: topBar.centerYAnchor),
            titleCenter,
            titleLabel.leadingAnchor.constraint(greaterThanOrEqualTo: topBar.leadingAnchor, constant: 72),
            titleLabel.trailingAnchor.constraint(lessThanOrEqualTo: topBar.trailingAnchor, constant: -16),

            canvasView.topAnchor.constraint(equalTo: topBar.bottomAnchor),
            canvasView.leadingAnchor.constraint(equalTo: contentHost.leadingAnchor),
            canvasView.trailingAnchor.constraint(equalTo: contentHost.trailingAnchor),
            canvasView.bottomAnchor.constraint(equalTo: bottomDockTray.topAnchor),

            bottomDockTray.leadingAnchor.constraint(equalTo: contentHost.leadingAnchor),
            bottomDockTray.trailingAnchor.constraint(equalTo: contentHost.trailingAnchor),
            bottomDockTray.bottomAnchor.constraint(equalTo: contentHost.bottomAnchor),
            bottomDockTray.heightAnchor.constraint(equalToConstant: MirrorWindowLayout.bottomDockAreaHeight),

            toolbar.leadingAnchor.constraint(equalTo: bottomDockTray.leadingAnchor, constant: 10),
            toolbar.trailingAnchor.constraint(equalTo: bottomDockTray.trailingAnchor, constant: -10),
            toolbar.centerYAnchor.constraint(equalTo: bottomDockTray.centerYAnchor),
            toolbar.heightAnchor.constraint(equalToConstant: 38),

            stack.leadingAnchor.constraint(equalTo: toolbar.leadingAnchor, constant: 10),
            stack.trailingAnchor.constraint(equalTo: toolbar.trailingAnchor, constant: -10),
            stack.topAnchor.constraint(equalTo: toolbar.topAnchor, constant: 3),
            stack.bottomAnchor.constraint(equalTo: toolbar.bottomAnchor, constant: -3),

            statusPill.centerXAnchor.constraint(equalTo: canvasView.centerXAnchor),
            statusPill.centerYAnchor.constraint(equalTo: canvasView.centerYAnchor),
            statusPill.widthAnchor.constraint(lessThanOrEqualTo: canvasView.widthAnchor, constant: -36),

            statusStack.topAnchor.constraint(equalTo: statusPill.topAnchor, constant: 10),
            statusStack.bottomAnchor.constraint(equalTo: statusPill.bottomAnchor, constant: -10),
            statusStack.leadingAnchor.constraint(equalTo: statusPill.leadingAnchor, constant: 14),
            statusStack.trailingAnchor.constraint(equalTo: statusPill.trailingAnchor, constant: -14),
        ])

        window.contentView = contentHost
    }

    private func configureTrustButton() {
        trustButton.image = NSImage(systemSymbolName: "touchid", accessibilityDescription: "触控 ID 解锁")
        trustButton.target = self
        trustButton.action = #selector(triggerTrustAction)
        refreshTrustDockButton()
    }

    private func refreshTrustDockButton() {
        trustButton.isEnabled = session != nil && !trustAuthenticating
        if trustAuthenticating {
            trustButton.contentTintColor = .systemBlue
        } else if trustBound {
            trustButton.contentTintColor = .systemGreen
        } else {
            trustButton.contentTintColor = .secondaryLabelColor
        }
        trustButton.toolTip = trustBound ? "使用 Mac 触控 ID 解锁手机" : "绑定 Mac 触控 ID 跨端解锁"
    }

    @objc private func triggerTrustAction() {
        session?.sendTrustAction(bind: !trustBound, unlockUI: true)
    }

    private func showConnectionPanelIfNeeded() {
        guard applicationOnly, pendingAction != nil, !isClosing else { return }
        syncConnectionPromptModel(
            detail: connectionPromptModel.detail,
            showTrustAction: trustLocked && !trustAuthenticating,
            actionTitle: nil
        )
        if let existing = connectionPanel {
            existing.level = (trustLocked || trustAuthenticating) ? .floating : .normal
            NSApp.activate(ignoringOtherApps: true)
            existing.makeKeyAndOrderFront(nil)
            return
        }
        let panel = NSPanel(
            contentRect: NSRect(x: 0, y: 0, width: 432, height: 224),
            styleMask: [.titled, .closable, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        panel.title = peerLabel
        panel.titleVisibility = .hidden
        panel.titlebarAppearsTransparent = true
        panel.isMovableByWindowBackground = true
        panel.level = (trustLocked || trustAuthenticating) ? .floating : .normal
        panel.isReleasedWhenClosed = false
        panel.delegate = self

        let promptView = MirrorConnectionPromptView(
            model: connectionPromptModel,
            onTrustAction: { [weak self] in
                self?.triggerTrustAction()
            },
            onCancel: { [weak self] in
                self?.dismissConnectionPanel()
                self?.close()
            }
        )
        panel.contentView = NSHostingView(rootView: promptView)
        panel.center()
        connectionPanel = panel
        NSApp.activate(ignoringOtherApps: true)
        panel.makeKeyAndOrderFront(nil)
    }

    private func dismissConnectionPanel() {
        connectionPanel?.delegate = nil
        connectionPanel?.close()
        connectionPanel = nil
    }

    private func showConnectionFailure(_ reason: String) {
        dismissConnectionPanel()
        let alert = NSAlert()
        alert.messageText = "无法连接到手机应用"
        alert.informativeText = reason
        NSApp.activate(ignoringOtherApps: true)
        alert.runModal()
        close()
    }

    private func runPendingAction() {
        guard isStreaming, !trustLocked, !trustAuthenticating, let action = pendingAction else { return }
        pendingAction = nil
        performDeviceAction(action)
    }

    public func performDeviceAction(_ action: MirrorAction) {
        if action == .desktop {
            if !hasOpenedDesktop {
                hasOpenedDesktop = true
                volumeSlider.integerValue = MirrorVolumePreference.percent()
                changeVolume(volumeSlider)
            }
            applicationOnly = false
            selectedApp = nil
            pendingAction = nil
            connectIfNeeded()
            dismissConnectionPanel()
            bringToFront()
            return
        }
        if let picker {
            picker.makeKeyAndOrderFront(nil)
            return
        }
        if action == .handoff || action == .application || window?.isVisible != true {
            applicationOnly = true
        }
        guard isStreaming, !trustLocked, !trustAuthenticating else {
            if action == .application && selectedApp == nil && appWindow == nil {
                choosePackage()
                return
            }
            pendingAction = action
            connectIfNeeded()
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { [weak self] in
                self?.showConnectionPanelIfNeeded()
            }
            return
        }
        dismissConnectionPanel()
        if let appWindow {
            appWindow.bringToFront()
            if action == .handoff && appWindow.appTitle == "应用接力" { return }
            if let window = appWindow.window, window.attachedSheet == nil {
                let alert = NSAlert()
                alert.messageText = "已有独立窗口"
                alert.informativeText = "每台手机同时支持一个独立窗口。请先关闭现有窗口再打开其他应用。"
                alert.beginSheetModal(for: window)
            }
            return
        }
        guard window?.attachedSheet == nil else { return }
        switch action {
        case .desktop: break
        case .application:
            if let selectedApp {
                self.selectedApp = nil
                openApplication(package: selectedApp.package, title: selectedApp.title)
            } else {
                choosePackage()
            }
        case .handoff: continueTask()
        }
    }

    @objc private func showApplications() {
        let menu = NSMenu()
        if appTitle == nil {
            if appWindow != nil {
                menu.addItem(withTitle: "显示独立窗口", action: #selector(showChild), keyEquivalent: "").target = self
            } else {
                menu.addItem(withTitle: "接力手机当前应用", action: #selector(continueTask), keyEquivalent: "").target = self
                menu.addItem(withTitle: "最近使用的手机应用…", action: #selector(choosePackage), keyEquivalent: "").target = self
            }
        }
        menu.popUp(positioning: nil, at: NSPoint(x: 0, y: appsButton.bounds.maxY), in: appsButton)
    }

    @objc private func showChild() { appWindow?.bringToFront() }

    @objc private func continueTask() {
        applicationOnly = true
        openApplication(package: "", title: "应用接力")
    }

    @objc private func choosePackage() {
        guard let options = mainOptions else { return }
        if let picker { picker.makeKeyAndOrderFront(nil); return }
        let view = RecentAppsView(options: options) { [weak self] package, name in
            guard let self else { return }
            self.picker?.delegate = nil
            self.picker?.close()
            self.picker = nil
            if self.applicationOnly {
                self.selectedApp = (package, name)
                self.performDeviceAction(.application)
            } else {
                self.openApplication(package: package, title: name)
            }
        }
        let panel = NSWindow(contentViewController: NSHostingController(rootView: view))
        panel.title = "独立窗口 · \(peerLabel)"
        panel.styleMask = [.titled, .closable]
        panel.isReleasedWhenClosed = false
        panel.delegate = self
        panel.center()
        picker = panel
        NSApp.activate(ignoringOtherApps: true)
        panel.makeKeyAndOrderFront(nil)
    }

    private func openApplication(package: String, title: String) {
        guard isStreaming, let session, appWindow == nil else { return }
        let child = MirrorWindowController(peerLabel: peerLabel, appTitle: title) { [weak self] in
            self?.openPackage = nil
            self?.appWindow = nil
            if self?.applicationOnly == true { self?.close() }
        }
        openPackage = package
        appWindow = child
        if !applicationOnly, let frame = window?.frame {
            child.window?.setFrameTopLeftPoint(NSPoint(x: frame.maxX + 12, y: frame.maxY))
        }
        child.fitWindowToPhoneSize(CGSize(width: 3, height: 2), animated: false)
        if applicationOnly { child.window?.center() }
        child.window?.contentView?.layoutSubtreeIfNeeded()
        let initialViewport = MirrorWindowLayout.applicationViewport(
            child.canvasView.bounds.size,
            scale: child.displayScale
        )
        child.lastViewport = (initialViewport.width, initialViewport.height, initialViewport.density)
        child.showWindow(nil)
        child.bringToFront()
        child.start(display: .application(parent: session, package: package, viewport: initialViewport))
    }

    private var hasOpenedDesktop = false
    private lazy var volumeSlider = NSSlider(
        value: 0, minValue: 0, maxValue: 100, target: self, action: #selector(changeVolume)
    )
    private lazy var volumeButton = makeNavButton(
        symbol: "speaker.slash.fill", tooltip: "本机投屏音量（静音）"
    ) { [weak self] in self?.showVolume() }
    private let volumePopover = NSPopover()
    private let volumeLabel = NSTextField(labelWithString: "0%")

    private func showVolume() {
        if volumePopover.isShown { volumePopover.performClose(nil); return }
        if volumePopover.contentViewController == nil {
            let slider = volumeSlider
            slider.setAccessibilityLabel("本机投屏音量")
            slider.isContinuous = true
            slider.frame = NSRect(x: 12, y: 10, width: 152, height: 24)
            volumeLabel.frame = NSRect(x: 170, y: 12, width: 48, height: 20)
            let controller = NSViewController()
            controller.view = NSView(frame: NSRect(x: 0, y: 0, width: 222, height: 44))
            controller.view.addSubview(slider)
            controller.view.addSubview(volumeLabel)
            volumePopover.behavior = .transient
            volumePopover.contentViewController = controller
        }
        volumePopover.show(relativeTo: volumeButton.bounds, of: volumeButton, preferredEdge: .maxY)
    }

    @objc private func changeVolume(_ sender: NSSlider) {
        let percent = Int(sender.doubleValue.rounded())
        audioPlayer.setVolume(Float(percent) / 100)
        volumeLabel.stringValue = "\(percent)%"
        let symbol = percent == 0 ? "speaker.slash.fill" : "speaker.wave.2.fill"
        volumeButton.toolTip = "本机投屏音量 \(percent)%"
        volumeButton.image = NSImage(systemSymbolName: symbol, accessibilityDescription: volumeButton.toolTip)
    }

    private func configureDisplayScaleButton() {
        displayScaleButton.image = NSImage(systemSymbolName: "textformat.size", accessibilityDescription: "显示缩放与平板密度")
        displayScaleButton.contentTintColor = .labelColor
        displayScaleButton.target = self
        displayScaleButton.action = #selector(showDisplayScaleMenu)
        refreshDisplayScaleButton()
    }

    private func refreshDisplayScaleButton() {
        displayScaleButton.toolTip = "显示密度：\(displayScale.shortLabel)（⌘- 缩小 / ⌘+ 放大）"
    }

    @objc private func showDisplayScaleMenu() {
        let menu = NSMenu()
        let header = NSMenuItem(title: "独立窗口显示密度", action: nil, keyEquivalent: "")
        header.isEnabled = false
        menu.addItem(header)
        for preset in MirrorAppDisplayScale.allCases {
            let item = NSMenuItem(
                title: preset.title,
                action: #selector(selectDisplayScaleMenuItem(_:)),
                keyEquivalent: ""
            )
            item.target = self
            item.representedObject = preset.rawValue
            item.state = preset == displayScale ? .on : .off
            menu.addItem(item)
        }
        menu.addItem(.separator())
        let smallerItem = NSMenuItem(title: "缩小界面", action: #selector(zoomOutAppDisplay(_:)), keyEquivalent: "-")
        smallerItem.target = self
        smallerItem.isEnabled = displayScale.smallerUI != displayScale
        menu.addItem(smallerItem)

        let largerItem = NSMenuItem(title: "放大界面", action: #selector(zoomInAppDisplay(_:)), keyEquivalent: "+")
        largerItem.target = self
        largerItem.isEnabled = displayScale.largerUI != displayScale
        menu.addItem(largerItem)

        let resetItem = NSMenuItem(title: "恢复高清平板默认", action: #selector(resetAppDisplayScale(_:)), keyEquivalent: "0")
        resetItem.target = self
        resetItem.isEnabled = displayScale != .defaultScale
        menu.addItem(resetItem)

        menu.popUp(positioning: nil, at: NSPoint(x: 0, y: displayScaleButton.bounds.maxY), in: displayScaleButton)
    }

    @objc private func selectDisplayScaleMenuItem(_ sender: NSMenuItem) {
        guard let raw = sender.representedObject as? String,
              let scale = MirrorAppDisplayScale(rawValue: raw)
        else { return }
        applyDisplayScale(scale)
    }

    @objc public func zoomOutAppDisplay(_ sender: Any?) {
        guard appTitle != nil else { return }
        applyDisplayScale(displayScale.smallerUI)
    }

    @objc public func zoomInAppDisplay(_ sender: Any?) {
        guard appTitle != nil else { return }
        applyDisplayScale(displayScale.largerUI)
    }

    @objc public func resetAppDisplayScale(_ sender: Any?) {
        guard appTitle != nil else { return }
        applyDisplayScale(.defaultScale)
    }

    private func applyDisplayScale(_ scale: MirrorAppDisplayScale) {
        displayScale = scale
        MirrorAppDisplayPreference.setScale(scale)
        refreshDisplayScaleButton()
        applyApplicationViewport(force: true, showToast: true)
    }

    private func configurePinButton() {
        pinButton.image = NSImage(systemSymbolName: "pin", accessibilityDescription: "置顶")
        pinButton.contentTintColor = .secondaryLabelColor
        pinButton.toolTip = "窗口置顶"
        pinButton.target = self
        pinButton.action = #selector(togglePin)
    }

    @objc private func togglePin() {
        isPinned.toggle()
        window?.level = isPinned ? .floating : .normal
        pinButton.image = NSImage(
            systemSymbolName: isPinned ? "pin.fill" : "pin",
            accessibilityDescription: "置顶"
        )
        pinButton.contentTintColor = isPinned ? .controlAccentColor : .secondaryLabelColor
    }

    private func makeNavButton(
        symbol: String,
        tooltip: String,
        action: @escaping @MainActor () -> Void
    ) -> NSButton {
        let btn = ActionButton(actionBlock: action)
        btn.image = NSImage(systemSymbolName: symbol, accessibilityDescription: tooltip)
        btn.contentTintColor = .labelColor
        btn.toolTip = tooltip
        return btn
    }
}

@MainActor
private class MirrorDockButton: NSButton {
    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        cell = MirrorDockButtonCell(textCell: "")
        setButtonType(.momentaryLight)
        isBordered = false
        bezelStyle = .accessoryBarAction
        imagePosition = .imageOnly
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }
}

@MainActor
private final class MirrorDockButtonCell: NSButtonCell {
    override func draw(withFrame cellFrame: NSRect, in controlView: NSView) {
        if isHighlighted && isEnabled {
            let highlight = cellFrame.insetBy(dx: 1, dy: 1)
            NSColor.labelColor.withAlphaComponent(0.18).setFill()
            NSBezierPath(roundedRect: highlight, xRadius: 10, yRadius: 10).fill()
        }
        super.draw(withFrame: cellFrame, in: controlView)
    }
}

@MainActor
private final class ActionButton: MirrorDockButton {
    private let actionBlock: @MainActor () -> Void

    init(actionBlock: @escaping @MainActor () -> Void) {
        self.actionBlock = actionBlock
        super.init(frame: .zero)
        target = self
        action = #selector(handleTap)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    @objc private func handleTap() {
        actionBlock()
    }
}

@MainActor
private final class MirrorConnectionPromptModel: ObservableObject {
    enum Kind {
        case connecting
        case waitingUnlock
        case authenticating
    }

    @Published var kind: Kind = .connecting
    @Published var title: String = "正在连接手机"
    @Published var badge: String = "连接中"
    @Published var subtitle: String = ""
    @Published var detail: String = "正在连接手机…"
    @Published var canTrustAction: Bool = false
    @Published var actionTitle: String = "使用触控 ID 解锁"
}

private struct MirrorConnectionPromptView: View {
    @ObservedObject var model: MirrorConnectionPromptModel
    let onTrustAction: () -> Void
    let onCancel: () -> Void

    private var accentColor: Color {
        switch model.kind {
        case .waitingUnlock: return .orange
        case .authenticating, .connecting: return .accentColor
        }
    }

    private var symbolName: String {
        switch model.kind {
        case .waitingUnlock: return "lock.fill"
        case .authenticating: return "touchid"
        case .connecting: return "iphone"
        }
    }

    var body: some View {
        VStack(spacing: 0) {
            Rectangle()
                .fill(accentColor)
                .frame(height: 4)

            VStack(alignment: .leading, spacing: 14) {
                HStack(alignment: .center, spacing: 12) {
                    ZStack {
                        RoundedRectangle(cornerRadius: 10, style: .continuous)
                            .fill(accentColor.opacity(0.14))
                            .frame(width: 38, height: 38)
                        if model.kind == .connecting {
                            ProgressView()
                                .controlSize(.small)
                        } else {
                            Image(systemName: symbolName)
                                .font(.system(size: 17, weight: .semibold))
                                .foregroundStyle(accentColor)
                        }
                    }

                    VStack(alignment: .leading, spacing: 3) {
                        HStack(spacing: 7) {
                            Text(model.title)
                                .font(.system(size: 15, weight: .semibold))
                                .lineLimit(1)
                            Text(model.badge)
                                .font(.system(size: 11, weight: .semibold))
                                .padding(.horizontal, 7)
                                .padding(.vertical, 2)
                                .background(accentColor.opacity(0.15), in: Capsule())
                                .foregroundStyle(accentColor)
                        }
                        if !model.subtitle.isEmpty {
                            Text(model.subtitle)
                                .font(.system(size: 12))
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                        }
                    }
                    Spacer(minLength: 0)
                }

                Text(model.detail)
                    .font(.system(size: 13))
                    .foregroundStyle(.primary)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(12)
                    .background(
                        RoundedRectangle(cornerRadius: 10, style: .continuous)
                            .fill(Color.primary.opacity(0.04))
                    )
                    .overlay(
                        RoundedRectangle(cornerRadius: 10, style: .continuous)
                            .strokeBorder(Color.primary.opacity(0.08), lineWidth: 1)
                    )

                Spacer(minLength: 0)

                HStack(spacing: 8) {
                    Spacer()
                    Button("取消", action: onCancel)
                        .controlSize(.regular)

                    if model.canTrustAction {
                        Button(action: onTrustAction) {
                            Label(model.actionTitle, systemImage: "touchid")
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.regular)
                        .keyboardShortcut(.defaultAction)
                    }
                }
            }
            .padding(.top, 26)
            .padding(.horizontal, 20)
            .padding(.bottom, 18)
        }
        .frame(width: 432, height: 224)
        .background(Color(nsColor: .windowBackgroundColor))
    }
}
