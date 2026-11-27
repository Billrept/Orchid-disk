// The sunburst: drawing, zoom/pan, hit testing and native context menu.
//
// One transform serves drawing and hit testing. The engine owns it:
// `screen = chart * scale + (tx, ty)`, relative to the view centre, with the
// circle fitted to the view (outermost ring = fit radius at scale 1). This
// view draws through exactly that transform and asks the engine to hit-test
// screen points through its inverse, so the arc under the pointer is the arc
// that is drawn there. The view is flipped (y down) to match the engine's
// "0 = 12 o'clock, clockwise" turns.
//
// Arcs shorter than the documented threshold (Engine.minArcPoints, at the fit
// scale) are not in the layout, so they are neither drawn nor hit. The
// threshold is not re-evaluated while pinching.

import AppKit
import SwiftUI

final class SunburstView: NSView {
    weak var model: AppModel?
    private var segments: [SegmentInfo] = []
    private var ringWidth: CGFloat = 0
    private var viewport = Viewport()
    private var fitRadius: CGFloat = 0
    /// Revision last drawn, so SwiftUI updates only rebuild when needed.
    private var builtRevision = -1

    // Drag state: a click selects on mouse-up, a drag while zoomed pans.
    private var downPoint: CGPoint?
    private var lastDrag: CGPoint?
    private var dragged = false
    private var downClicks = 0

    override var isFlipped: Bool { true }
    override var acceptsFirstResponder: Bool { true }
    override var intrinsicContentSize: NSSize { NSSize(width: 360, height: 360) }

    override init(frame: NSRect) {
        super.init(frame: frame)
        setAccessibilityRole(.group)
        setAccessibilityLabel("Sunburst chart of disk usage by folder")
        setAccessibilityHelp("Click a segment to select it. Right-click or Control-click for actions. Pinch to zoom. Use the list for keyboard access.")
        focusRingType = .exterior
    }

    required init?(coder: NSCoder) { fatalError() }

    override func drawFocusRingMask() { bounds.fill() }
    override var focusRingMaskBounds: NSRect { bounds }

    // MARK: layout and state

    private var center: CGPoint { CGPoint(x: bounds.midX, y: bounds.midY) }
    private var wantedFitRadius: CGFloat { max(0, min(bounds.width, bounds.height) / 2 - Space.s05) }

    /// Rebuilds the engine layout when the tree, selection or size changed.
    func refresh(revision: Int) {
        guard let model else { return }
        // Named for the metric the arcs are measured in.
        setAccessibilityLabel("Sunburst chart of \(model.state.metric.name.lowercased()) by folder")
        let fit = wantedFitRadius
        let sizeChanged = abs(fit - fitRadius) > 0.5
        if revision != builtRevision || sizeChanged {
            builtRevision = revision
            fitRadius = fit
            segments = model.chart.available ? model.engine.layout(fitRadius: Double(fit)) : []
            ringWidth = CGFloat(model.engine.layoutRingWidth)
        }
        viewport = model.viewport
        needsDisplay = true
    }

    override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        if let model { refresh(revision: builtRevision < 0 ? model.revision : builtRevision) }
    }

    /// Screen point (this view's flipped coordinates) relative to the centre.
    private func relative(_ location: CGPoint) -> CGPoint {
        CGPoint(x: location.x - center.x, y: location.y - center.y)
    }

    func itemPath(at location: CGPoint) -> ItemPath? {
        guard let model, model.chart.available else { return nil }
        let p = relative(location)
        return model.engine.hitTest(x: Double(p.x), y: Double(p.y))
    }

    // MARK: drawing (chart space, through the engine viewport)

    private func point(_ turns: Double, _ radius: CGFloat) -> CGPoint {
        let angle = turns * 2 * .pi - .pi / 2
        return CGPoint(x: CGFloat(cos(angle)) * radius, y: CGFloat(sin(angle)) * radius)
    }

    private func arcPath(_ seg: SegmentInfo) -> CGPath {
        let inner = CGFloat(seg.depth) * ringWidth
        let outer = inner + ringWidth
        let path = CGMutablePath()
        if seg.depth == 0 {
            path.addEllipse(in: CGRect(x: -outer, y: -outer, width: outer * 2, height: outer * 2))
            return path
        }
        let span = seg.end - seg.start
        let steps = min(720, max(4, Int(Double(outer) * viewport.scale * 2 * .pi * span / 3)))
        path.move(to: point(seg.start, outer))
        for i in 1...steps { path.addLine(to: point(seg.start + span * Double(i) / Double(steps), outer)) }
        for i in stride(from: steps, through: 0, by: -1) {
            path.addLine(to: point(seg.start + span * Double(i) / Double(steps), inner))
        }
        path.closeSubpath()
        return path
    }

    override func draw(_ dirtyRect: NSRect) {
        guard let ctx = NSGraphicsContext.current?.cgContext, let model, ringWidth > 0 else { return }
        let scale = CGFloat(viewport.scale)
        let line = resolved(Carbon.background, in: self)
        let focus = resolved(Carbon.focus, in: self)

        ctx.saveGState()
        ctx.clip(to: bounds)
        ctx.translateBy(x: center.x + CGFloat(viewport.tx), y: center.y + CGFloat(viewport.ty))
        ctx.scaleBy(x: scale, y: scale)
        let hairline = 1 / scale

        for seg in segments {
            let path = arcPath(seg)
            let fillColor = Carbon.series(seg.branch)
            ctx.setFillColor(resolved(fillColor, in: self))
            ctx.addPath(path); ctx.fillPath()
            ctx.setStrokeColor(line); ctx.setLineWidth(hairline)
            ctx.addPath(path); ctx.strokePath()
            // Incomplete folders get a dashed edge so the cue is not color-only.
            if seg.incomplete && seg.depth > 0 {
                ctx.saveGState()
                ctx.setStrokeColor(resolved(Carbon.supportWarning, in: self)); ctx.setLineWidth(2 / scale)
                ctx.setLineDash(phase: 0, lengths: [4 / scale, 3 / scale])
                ctx.addPath(path); ctx.strokePath()
                ctx.restoreGState()
            }
        }
        // Selection and keyboard cursor are drawn last so neighbours cannot hide them.
        for seg in segments where seg.depth > 0 && seg.selected {
            outline(seg, ctx, focus, width: 3 / scale)
        }
        if let cursor = model.chart.cursor,
           let seg = segments.first(where: { $0.depth == 1 && $0.branch == cursor }) {
            outline(seg, ctx, resolved(Carbon.interactive, in: self), width: 2 / scale)
        }
        ctx.restoreGState()

        drawCenterLabel(model, scale: scale)
        model.reportDrawn()
    }

    private func outline(_ seg: SegmentInfo, _ ctx: CGContext, _ color: CGColor, width: CGFloat) {
        ctx.setStrokeColor(color); ctx.setLineWidth(width); ctx.setLineDash(phase: 0, lengths: [])
        ctx.addPath(arcPath(seg)); ctx.strokePath()
    }

    private func drawCenterLabel(_ model: AppModel, scale: CGFloat) {
        let size = Engine.formatBytes(model.chart.drillSize)
        let name = model.crumbs.last?.label ?? model.reportLabel
        let paragraph = NSMutableParagraphStyle()
        paragraph.alignment = .center
        paragraph.lineBreakMode = .byTruncatingMiddle
        let c = CGPoint(x: center.x + CGFloat(viewport.tx), y: center.y + CGFloat(viewport.ty))
        let width = max(40, ringWidth * scale * 2 - Space.s03)
        (name as NSString).draw(in: NSRect(x: c.x - width / 2, y: c.y - 18, width: width, height: 18),
                                withAttributes: [.font: TypeStyle.label01, .foregroundColor: Carbon.textPrimary,
                                                 .paragraphStyle: paragraph])
        (size as NSString).draw(in: NSRect(x: c.x - width / 2, y: c.y + 2, width: width, height: 16),
                                withAttributes: [.font: TypeStyle.label01, .foregroundColor: Carbon.textSecondary,
                                                 .paragraphStyle: paragraph])
    }

    // MARK: mouse

    override func mouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        // Control-click is a context click on macOS: same menu as right-click.
        if event.modifierFlags.contains(.control) {
            if let menu = menu(for: event) { NSMenu.popUpContextMenu(menu, with: event, for: self) }
            return
        }
        let point = convert(event.locationInWindow, from: nil)
        downPoint = point
        lastDrag = point
        dragged = false
        downClicks = event.clickCount
    }

    override func mouseDragged(with event: NSEvent) {
        guard let model, let last = lastDrag, viewport.isZoomed else { return }
        let point = convert(event.locationInWindow, from: nil)
        if let down = downPoint, hypot(point.x - down.x, point.y - down.y) < 3, !dragged { return }
        dragged = true
        model.pan(dx: Double(point.x - last.x), dy: Double(point.y - last.y))
        lastDrag = point
        viewport = model.viewport
        needsDisplay = true
    }

    override func mouseUp(with event: NSEvent) {
        defer { downPoint = nil; lastDrag = nil; dragged = false }
        guard !dragged, let model, let down = downPoint, let path = itemPath(at: down) else { return }
        if path.count == model.chart.drillLength {
            // The centre disc: go up one level, like the Left key.
            model.navigate(.drillOut)
        } else if let ref = model.ref(path) {
            if downClicks == 2, isDirectory(path) {
                model.drill(to: path)
            } else {
                model.select(ref)
            }
        }
    }

    /// Whether the item is a folder, as the engine says: Expand is offered
    /// for directories only.
    private func isDirectory(_ path: ItemPath) -> Bool {
        guard let model, let ref = model.ref(path),
              case .success(let actions) = model.engine.actions(for: ref.path, resultID: ref.resultID)
        else { return false }
        return actions.contains(.expand)
    }

    // MARK: pinch and scroll (zoom about the pointer; no folder change)

    override func magnify(with event: NSEvent) {
        guard let model else { return }
        let p = relative(convert(event.locationInWindow, from: nil))
        model.zoom(aboutX: Double(p.x), y: Double(p.y), factor: 1 + Double(event.magnification))
        viewport = model.viewport
        needsDisplay = true
    }

    /// Two-finger scroll pans while zoomed; at the fitted scale it does nothing.
    override func scrollWheel(with event: NSEvent) {
        guard let model, viewport.isZoomed else { super.scrollWheel(with: event); return }
        model.pan(dx: Double(event.scrollingDeltaX), dy: Double(event.scrollingDeltaY))
        viewport = model.viewport
        needsDisplay = true
    }

    // MARK: context menu (native NSMenu; built for the item under the pointer)

    /// Called by AppKit for right-click and Control-click, with the event that
    /// opened the menu, so the target is the item at that exact point. A miss
    /// (outside the rings, or on a list-only tiny item) offers no menu.
    override func menu(for event: NSEvent) -> NSMenu? {
        guard let model, let path = itemPath(at: convert(event.locationInWindow, from: nil)) else { return nil }
        return ContextMenuBuilder.menu(for: path, model: model)
    }

    // MARK: keyboard

    override func keyDown(with event: NSEvent) {
        if !KeyRouter.handle(event, model: model) { super.keyDown(with: event) }
    }

    override func accessibilityValue() -> Any? {
        guard let model, model.chart.available else { return "No scan result" }
        return "\(model.crumbs.last?.label ?? model.reportLabel), \(Engine.formatBytes(model.chart.drillSize))"
    }
}

struct SunburstRepresentable: NSViewRepresentable {
    @ObservedObject var model: AppModel

    func makeNSView(context: Context) -> SunburstView {
        let view = SunburstView(frame: .zero)
        view.model = model
        return view
    }

    func updateNSView(_ view: SunburstView, context: Context) {
        view.model = model
        _ = model.viewport
        view.refresh(revision: model.revision)
    }
}
