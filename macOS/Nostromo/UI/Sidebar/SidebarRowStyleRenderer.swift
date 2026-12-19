import AppKit

/// Draws a `SidebarRowStyleSpec.Row` as sublayers of a row's layer and of each bar view's layer. Every layer is
/// created once and reused: a state change only updates properties, inside a transaction with actions
/// disabled so nothing animates. It builds no views. Containers sit below the subviews' own layers, and are
/// detached (kept for reuse) whenever there is nothing to draw, so under Flat the layer tree is untouched.
final class SidebarRowStyleRenderer {
    typealias Spec = SidebarRowStyleSpec

    private let fillLayers = FillLayers()
    private let barLayers = (0..<NavRowHighlight.slotCount).map { _ in BarLayers() }

    /// How many style containers are attached right now (the row's fill, and each bar's). Exposed for tests.
    var attachedContainerCount: Int {
        ([fillLayers.container] + barLayers.map(\.container)).filter { $0.superlayer != nil }.count
    }

    /// Draws `row` (`nil` draws nothing). `rowLayer` and `barHosts` are the row's layer and the four bar views'.
    func apply(_ row: Spec.Row?, rowLayer: CALayer, barHosts: [CALayer]) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        defer { CATransaction.commit() }

        if let fill = row?.fill {
            fillLayers.update(fill)
            attach(fillLayers.container, to: rowLayer)
        } else {
            fillLayers.container.removeFromSuperlayer()
        }
        for (slot, layers) in barLayers.enumerated() {
            if let bar = row?.bars[slot], slot < barHosts.count {
                layers.update(bar)
                attach(layers.container, to: barHosts[slot])
            } else {
                layers.container.removeFromSuperlayer()
            }
        }
    }

    private func attach(_ container: CALayer, to host: CALayer) {
        guard container.superlayer !== host else { return }
        container.removeFromSuperlayer()
        host.insertSublayer(container, at: 0)
    }
}

// MARK: - Layer sets

private func roundedPath(_ rect: CGRect, _ radius: CGFloat) -> CGPath {
    let r = max(0, min(radius, min(rect.width, rect.height) / 2))
    return CGPath(roundedRect: rect, cornerWidth: r, cornerHeight: r, transform: nil)
}

private func apply(_ glow: SidebarRowStyleSpec.Glow, to layer: CALayer, shape: CGRect, radius: CGFloat) {
    layer.frame = shape
    layer.cornerRadius = radius
    // Invisible content: the shadow is drawn from `shadowPath` alone, so there is no offscreen pass.
    layer.backgroundColor = glow.color.withAlpha(0.01).cgColor
    layer.shadowColor = glow.color.cgColor
    layer.shadowOpacity = glow.opacity
    layer.shadowRadius = glow.radius
    layer.shadowOffset = glow.offset
    layer.shadowPath = roundedPath(CGRect(origin: .zero, size: shape.size), radius)
}

private func apply(_ gradient: SidebarRowStyleSpec.Gradient, to layer: CAGradientLayer) {
    layer.colors = gradient.stops.map { $0.color.cgColor }
    layer.locations = gradient.stops.map { NSNumber(value: Double($0.location)) }
    layer.startPoint = gradient.start
    layer.endPoint = gradient.end
}

private func apply(_ part: SidebarRowStyleSpec.Part, to layer: CAShapeLayer) {
    switch part.shape {
    case .roundedRect(let radius): layer.path = roundedPath(part.rect, radius)
    case .ellipse:                 layer.path = CGPath(ellipseIn: part.rect, transform: nil)
    }
    layer.fillColor = part.color.cgColor
    layer.isHidden = false
}

/// A gradient-filled outline: a gradient layer masked by a stroked path.
private final class RimLayers {
    let gradient = CAGradientLayer()
    private let mask = CAShapeLayer()

    init() {
        mask.fillColor = nil
        mask.strokeColor = NSColor.black.cgColor
        gradient.mask = mask
    }

    func update(_ rim: SidebarRowStyleSpec.Rim, in bounds: CGRect) {
        gradient.frame = bounds
        mask.frame = gradient.bounds
        mask.path = roundedPath(rim.rect, rim.cornerRadius)
        mask.lineWidth = rim.width
        apply(rim.gradient, to: gradient)
        gradient.isHidden = false
    }

    func hide() { gradient.isHidden = true }
}

private final class FillLayers {
    let container = CALayer()
    private let glow = CALayer()
    private let body = CAGradientLayer()
    private let highlight = CAGradientLayer()
    private let rim = RimLayers()
    private let lines = [CAShapeLayer(), CAShapeLayer()]
    private let band = CAShapeLayer()

    init() {
        body.masksToBounds = true
        highlight.masksToBounds = true
        band.fillColor = nil
        band.lineCap = .round
        for layer in [glow, body, highlight, rim.gradient] + lines + [band] { container.addSublayer(layer) }
    }

    func update(_ fill: SidebarRowStyleSpec.FillSpec) {
        container.frame = CGRect(origin: .zero, size: CGSize(width: fill.shape.maxX, height: fill.shape.maxY))
        let bounds = container.bounds

        if let g = fill.glow {
            apply(g, to: glow, shape: fill.shape, radius: fill.cornerRadius)
            glow.isHidden = false
        } else {
            glow.isHidden = true
        }

        body.frame = fill.shape
        body.cornerRadius = fill.cornerRadius
        apply(fill.body, to: body)

        if let h = fill.highlight {
            highlight.frame = fill.shape
            highlight.cornerRadius = fill.cornerRadius
            apply(h, to: highlight)
            highlight.isHidden = false
        } else {
            highlight.isHidden = true
        }

        if let r = fill.rim { rim.update(r, in: bounds) } else { rim.hide() }

        for (index, layer) in lines.enumerated() {
            if index < fill.lines.count { apply(fill.lines[index], to: layer) } else { layer.isHidden = true }
        }

        if let b = fill.specularBand {
            let path = CGMutablePath()
            path.move(to: b.from)
            path.addQuadCurve(to: b.to, control: b.control)
            band.path = path
            band.lineWidth = b.width
            band.strokeColor = b.color.cgColor
            band.isHidden = false
        } else {
            band.isHidden = true
        }
    }
}

private final class BarLayers {
    let container = CALayer()
    private let glow = CALayer()
    private let body = CAGradientLayer()
    private let rim = RimLayers()
    private let parts = [CAShapeLayer(), CAShapeLayer()]

    init() {
        body.masksToBounds = true
        for layer in [glow, body, rim.gradient] + parts { container.addSublayer(layer) }
    }

    func update(_ bar: SidebarRowStyleSpec.BarSpec) {
        container.frame = CGRect(origin: .zero, size: bar.frame.size)
        apply(bar.glow, to: glow, shape: bar.shape, radius: bar.cornerRadius)
        body.frame = bar.shape
        body.cornerRadius = bar.cornerRadius
        apply(bar.body, to: body)
        if let r = bar.rim { rim.update(r, in: container.bounds) } else { rim.hide() }
        for (index, layer) in parts.enumerated() {
            if index < bar.parts.count { apply(bar.parts[index], to: layer) } else { layer.isHidden = true }
        }
    }
}
