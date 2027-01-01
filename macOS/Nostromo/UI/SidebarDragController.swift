import AppKit

/// A finished drag that ended on a legal place.
struct SidebarDrop {
    let subject: DragSubject
    let target: DropTarget
    /// The target scope's entries as the operator saw them.
    let snapshotIds: [String]
}

/// What the drag needs from the list it works on.
protocol SidebarDragHost: AnyObject {
    /// The list's flipped document view, inside a scroll view.
    var dragDocumentView: NSView { get }
    /// The rows as laid out now.
    func dragSnapshot() -> SidebarDragSnapshot
    /// The view the operator grabbed, and every view that moves with it.
    func dragViews(for subject: DragSubject) -> (grabbed: NSView, all: [NSView])?
    func dragDidStart()
    /// `drop` is nil when the drag was cancelled or ended where it may not go.
    func dragDidEnd(_ drop: SidebarDrop?)
}

/// Forwards the left button to the drag controller. It recognizes only once the pointer has moved past the
/// drag threshold; until then a release fails it, and the row's click goes ahead as ever.
final class SidebarDragGestureRecognizer: NSGestureRecognizer {

    weak var controller: SidebarDragController?

    override func mouseDown(with event: NSEvent) {
        guard !event.modifierFlags.contains(.control), controller?.press(at: event.locationInWindow) == true else {
            state = .failed
            return
        }
    }

    override func mouseDragged(with event: NSEvent) {
        guard let controller else { return }
        controller.drag(to: event.locationInWindow)
        if controller.isDragging { state = state == .possible ? .began : .changed }
    }

    override func mouseUp(with event: NSEvent) {
        controller?.release(at: event.locationInWindow)
        state = state == .possible ? .failed : .ended
    }
}

/// One list's mouse drag: the row following the pointer, the insertion line, auto-scroll and the ways out.
/// A custom in-list drag (not `NSDraggingSession`): the drop never leaves the list. Points are in window
/// coordinates.
final class SidebarDragController: NSObject, NSGestureRecognizerDelegate {

    static let lineTrailingInset: CGFloat = 8
    private static let lineHeight: CGFloat = 2
    private static let draggedAlpha: CGFloat = 0.4
    private static let escapeKeyCode: UInt16 = 53

    var installKeyMonitor: (@escaping (NSEvent) -> NSEvent?) -> Any? = {
        NSEvent.addLocalMonitorForEvents(matching: .keyDown, handler: $0)
    }
    var removeKeyMonitor: (Any) -> Void = { NSEvent.removeMonitor($0) }

    private struct Press {
        let point: NSPoint
        let subject: DragSubject
    }

    private struct Live {
        let subject: DragSubject
        let snapshot: SidebarDragSnapshot
        /// How far below the grabbed row's top the press was.
        let grabOffset: CGFloat
        let dimmed: [NSView]
        let overlay: NSView
        let line: NSView
        var pointer: NSPoint
        var target: DropTarget?
    }

    private weak var host: SidebarDragHost?
    private var pressed: Press?
    private var live: Live?
    private var keyMonitor: Any?
    private var observers: [NSObjectProtocol] = []
    private var autoScrollTimer: Timer?

    var isDragging: Bool { live != nil }
    var currentTarget: DropTarget? { live?.target }
    var insertionLine: NSView? { live?.target == nil ? nil : live?.line }
    var overlay: NSView? { live?.overlay }
    var isKeyMonitorInstalled: Bool { keyMonitor != nil }

    init(host: SidebarDragHost) {
        self.host = host
        super.init()
        let recognizer = SidebarDragGestureRecognizer(target: nil, action: nil)
        recognizer.controller = self
        recognizer.delegate = self
        // Views get a press's mouse events only if it turns out not to be a drag: otherwise the button's
        // release could reach whatever is under the pointer.
        recognizer.delaysPrimaryMouseButtonEvents = true
        host.dragDocumentView.addGestureRecognizer(recognizer)
    }

    deinit { stopListening() }

    /// A row's click waits for the drag to fail, which it does on a release before the threshold.
    func gestureRecognizer(_ gestureRecognizer: NSGestureRecognizer,
                           shouldBeRequiredToFailBy otherGestureRecognizer: NSGestureRecognizer) -> Bool {
        otherGestureRecognizer is NSClickGestureRecognizer
    }

    // MARK: - The pointer

    /// The button went down. False when there is nothing to drag there.
    @discardableResult
    func press(at point: NSPoint) -> Bool {
        cancel()
        guard let host, visibleListContains(point) else { return false }
        let y = host.dragDocumentView.convert(point, from: nil).y
        guard let subject = host.dragSnapshot().subject(atY: y) else { return false }
        pressed = Press(point: point, subject: subject)
        return true
    }

    func drag(to point: NSPoint) {
        if live == nil {
            guard let pressed, SidebarDrag.isDrag(from: pressed.point, to: point) else { return }
            begin(pressed, pointer: point)
        }
        live?.pointer = point
        update()
    }

    func release(at point: NSPoint) {
        pressed = nil
        guard live != nil else { return }
        live?.pointer = point
        update()
        end(dropping: true)
    }

    func cancel() {
        pressed = nil
        end(dropping: false)
    }

    // MARK: - Lifecycle

    private func begin(_ press: Press, pointer: NSPoint) {
        pressed = nil
        guard let host else { return }
        let snapshot = host.dragSnapshot()
        guard let frame = snapshot.frame(of: press.subject),
              let views = host.dragViews(for: press.subject) else { return }
        let document = host.dragDocumentView
        let pressY = document.convert(press.point, from: nil).y

        let overlay = SidebarDragOverlayView(of: views.grabbed)
        let line = SidebarDragPassThroughView()
        line.wantsLayer = true
        line.layer?.backgroundColor = Theme.cornflower.cgColor
        line.isHidden = true
        document.addSubview(overlay)
        document.addSubview(line)
        views.all.forEach { $0.alphaValue = Self.draggedAlpha }

        live = Live(subject: press.subject, snapshot: snapshot,
                    grabOffset: min(max(pressY - frame.minY, 0), frame.height),
                    dimmed: views.all, overlay: overlay, line: line, pointer: pointer, target: nil)
        startListening()
        host.dragDidStart()
    }

    private func end(dropping: Bool) {
        guard let ended = live else { return }
        live = nil
        stopListening()
        ended.overlay.removeFromSuperview()
        ended.line.removeFromSuperview()
        ended.dimmed.forEach { $0.alphaValue = 1 }
        let drop = (dropping ? ended.target : nil).map {
            SidebarDrop(subject: ended.subject, target: $0, snapshotIds: ended.snapshot.ids(in: $0.scope))
        }
        host?.dragDidEnd(drop)
    }

    private func startListening() {
        keyMonitor = installKeyMonitor { [weak self] event in
            guard let self, self.isDragging, event.keyCode == Self.escapeKeyCode else { return event }
            // A held Esc must not auto-repeat into whatever has the keyboard once this monitor is gone.
            (self.host?.dragDocumentView.window as? NostromoWindow)?.swallowKeyRepeats(of: event.keyCode)
            self.cancel()
            return nil
        }
        guard let document = host?.dragDocumentView else { return }
        let center = NotificationCenter.default
        if let window = document.window {
            observers.append(center.addObserver(forName: NSWindow.didResignKeyNotification, object: window,
                                                queue: nil) { [weak self] _ in self?.cancel() })
        }
        // A context menu opened mid-drag swallows the button's release: the drag must not outlive it.
        observers.append(center.addObserver(forName: NSMenu.didBeginTrackingNotification, object: nil,
                                            queue: nil) { [weak self] _ in self?.cancel() })
        // The wheel can scroll the list under a held pointer.
        if let clip = document.enclosingScrollView?.contentView {
            clip.postsBoundsChangedNotifications = true
            observers.append(center.addObserver(forName: NSView.boundsDidChangeNotification, object: clip,
                                                queue: nil) { [weak self] _ in self?.update() })
        }
    }

    private func stopListening() {
        if let keyMonitor { removeKeyMonitor(keyMonitor) }
        keyMonitor = nil
        observers.forEach { NotificationCenter.default.removeObserver($0) }
        observers = []
        autoScrollTimer?.invalidate()
        autoScrollTimer = nil
    }

    // MARK: - Following the pointer

    private func visibleListContains(_ point: NSPoint) -> Bool {
        guard let clip = host?.dragDocumentView.enclosingScrollView?.contentView, clip.window != nil else { return false }
        return clip.bounds.contains(clip.convert(point, from: nil))
    }

    /// Places the overlay and the insertion line for where the pointer is now.
    private func update() {
        guard var current = live, let document = host?.dragDocumentView else { return }
        let y = document.convert(current.pointer, from: nil).y
        current.overlay.frame.origin.y = y - current.grabOffset
        current.target = visibleListContains(current.pointer)
            ? SidebarDrag.target(for: current.subject, atY: y, in: current.snapshot)
            : nil
        if let target = current.target {
            let x = NavTabItem.barsWidth + (current.snapshot.isIndented(target) ? Theme.navChildIndent : 0)
            let top = current.snapshot.lineY(for: target) - Self.lineHeight / 2
            current.line.frame = NSRect(x: x, y: min(max(top, 0), document.bounds.height - Self.lineHeight),
                                        width: document.bounds.width - x - Self.lineTrailingInset,
                                        height: Self.lineHeight)
        }
        current.line.isHidden = current.target == nil
        live = current
        updateAutoScrollTimer()
    }

    // MARK: - Auto-scroll

    private var autoScrollSpeed: CGFloat {
        guard let live, let clip = host?.dragDocumentView.enclosingScrollView?.contentView else { return 0 }
        let point = clip.convert(live.pointer, from: nil)
        guard point.x >= clip.bounds.minX, point.x <= clip.bounds.maxX else { return 0 }
        return SidebarDrag.autoScrollSpeed(pointerY: point.y - clip.bounds.minY, visibleHeight: clip.bounds.height)
    }

    private func updateAutoScrollTimer() {
        guard autoScrollSpeed != 0 else {
            autoScrollTimer?.invalidate()
            autoScrollTimer = nil
            return
        }
        guard autoScrollTimer == nil else { return }
        let timer = Timer(timeInterval: 1.0 / 60, repeats: true) { [weak self] _ in self?.autoScrollTick() }
        RunLoop.main.add(timer, forMode: .common)
        autoScrollTimer = timer
    }

    func autoScrollTick() {
        let speed = autoScrollSpeed
        guard speed != 0, let scroll = host?.dragDocumentView.enclosingScrollView else { return }
        let clip = scroll.contentView
        var bounds = clip.bounds
        bounds.origin.y += speed
        let origin = clip.constrainBoundsRect(bounds).origin
        guard origin != clip.bounds.origin else { return }
        clip.scroll(to: origin)
        scroll.reflectScrolledClipView(clip)
        update()
    }
}

/// Draws over the list without taking its clicks, and is not part of it for VoiceOver.
private class SidebarDragPassThroughView: NSView {
    override init(frame: NSRect) {
        super.init(frame: frame)
        setAccessibilityElement(false)
    }

    required init?(coder: NSCoder) { fatalError() }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }
}

/// A picture of the grabbed row or header that follows the pointer. It starts after the bar slots, so it
/// never covers another row's bars.
private final class SidebarDragOverlayView: SidebarDragPassThroughView {

    private let image: NSImage
    /// Where in the picture drawing starts: a row's bar slots are left out of it.
    private let sourceX: CGFloat

    init(of view: NSView) {
        image = NSImage(size: view.bounds.size)
        if let bitmap = view.bitmapImageRepForCachingDisplay(in: view.bounds) {
            view.cacheDisplay(in: view.bounds, to: bitmap)
            image.addRepresentation(bitmap)
        }
        sourceX = view is NavTabItem ? NavTabItem.barsWidth : 0
        super.init(frame: NSRect(x: NavTabItem.barsWidth, y: view.frame.minY,
                                 width: view.frame.width - NavTabItem.barsWidth, height: view.frame.height))
        wantsLayer = true
        layer?.backgroundColor = Theme.bgBar.withAlphaComponent(0.9).cgColor
        layer?.cornerRadius = 4
    }

    required init?(coder: NSCoder) { fatalError() }

    override func draw(_ dirtyRect: NSRect) {
        image.draw(in: bounds, from: NSRect(x: sourceX, y: 0, width: bounds.width, height: bounds.height),
                   operation: .sourceOver, fraction: 1, respectFlipped: true, hints: nil)
    }
}
