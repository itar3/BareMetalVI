import SwiftUI

/// A look for the whole launcher. Every picture in it is drawn in code: no stock images, no
/// fonts beyond the system's.
struct Theme: Identifiable, Equatable {
    var id: String
    var name: String
    var skyTop: Color
    var skyBottom: Color
    var sunTop: Color
    var sunBottom: Color
    var grid: Color
    var horizonGlow: Color
    var palm: Color
    /// The wordmark's fill, top to bottom.
    var letters: [Color]
    /// The thin outline and glow around the wordmark.
    var outline: Color
    var glow: Color
    /// The accent for controls (replaces the system blue).
    var accent: Color
    /// The secondary neon, for selected chips and links.
    var neon: Color
    var play: [Color]
    var stop: [Color]
    /// Dark glass panels.
    var panel: Color
    /// The tint of the game's own picture when it sits behind the scene.
    var artTint: Color
    var showSun = true
    var showPalms = true

    static let neonSunset = Theme(
        id: "neonSunset", name: "Neon Sunset",
        skyTop: Color(red: 0.10, green: 0.03, blue: 0.22), skyBottom: Color(red: 0.55, green: 0.10, blue: 0.45),
        sunTop: Color(red: 1.00, green: 0.82, blue: 0.30), sunBottom: Color(red: 1.00, green: 0.22, blue: 0.55),
        grid: Color(red: 1.00, green: 0.35, blue: 0.80), horizonGlow: Color(red: 1.00, green: 0.45, blue: 0.55),
        palm: Color(red: 0.06, green: 0.01, blue: 0.12),
        letters: [Color(red: 1.00, green: 0.30, blue: 0.70), Color(red: 1.00, green: 0.55, blue: 0.25), Color(red: 1.00, green: 0.86, blue: 0.35)],
        outline: Color(red: 0.35, green: 0.95, blue: 1.00), glow: Color(red: 1.00, green: 0.30, blue: 0.70),
        accent: Color(red: 1.00, green: 0.33, blue: 0.62), neon: Color(red: 0.35, green: 0.95, blue: 1.00),
        play: [Color(red: 1.00, green: 0.27, blue: 0.62), Color(red: 1.00, green: 0.55, blue: 0.22)],
        stop: [Color(red: 0.62, green: 0.05, blue: 0.14), Color(red: 0.85, green: 0.14, blue: 0.20)],
        panel: Color(red: 0.09, green: 0.04, blue: 0.16), artTint: Color(red: 1.0, green: 0.45, blue: 0.75))

    static let oceanDrive = Theme(
        id: "oceanDrive", name: "Ocean Drive",
        skyTop: Color(red: 0.02, green: 0.10, blue: 0.20), skyBottom: Color(red: 0.03, green: 0.42, blue: 0.50),
        sunTop: Color(red: 1.00, green: 0.70, blue: 0.85), sunBottom: Color(red: 1.00, green: 0.30, blue: 0.62),
        grid: Color(red: 0.30, green: 1.00, blue: 0.90), horizonGlow: Color(red: 0.30, green: 0.95, blue: 0.90),
        palm: Color(red: 0.01, green: 0.06, blue: 0.10),
        letters: [Color(red: 0.40, green: 1.00, blue: 0.92), Color(red: 0.35, green: 0.80, blue: 1.00), Color(red: 1.00, green: 0.45, blue: 0.78)],
        outline: Color(red: 1.00, green: 0.40, blue: 0.75), glow: Color(red: 0.25, green: 0.95, blue: 0.90),
        accent: Color(red: 0.20, green: 0.85, blue: 0.80), neon: Color(red: 1.00, green: 0.42, blue: 0.75),
        play: [Color(red: 0.10, green: 0.80, blue: 0.78), Color(red: 1.00, green: 0.38, blue: 0.70)],
        stop: [Color(red: 0.55, green: 0.04, blue: 0.16), Color(red: 0.82, green: 0.12, blue: 0.25)],
        panel: Color(red: 0.02, green: 0.09, blue: 0.13), artTint: Color(red: 0.35, green: 0.95, blue: 0.95))

    static let midnightChrome = Theme(
        id: "midnightChrome", name: "Midnight Chrome",
        skyTop: Color(red: 0.01, green: 0.01, blue: 0.02), skyBottom: Color(red: 0.10, green: 0.06, blue: 0.14),
        sunTop: Color(red: 0.85, green: 0.85, blue: 0.90), sunBottom: Color(red: 0.75, green: 0.20, blue: 0.70),
        grid: Color(red: 0.95, green: 0.25, blue: 0.85), horizonGlow: Color(red: 0.85, green: 0.20, blue: 0.80),
        palm: Color(red: 0.0, green: 0.0, blue: 0.0),
        letters: [Color(white: 0.98), Color(white: 0.62), Color(white: 0.92), Color(white: 0.50)],
        outline: Color(red: 1.00, green: 0.25, blue: 0.85), glow: Color(red: 0.95, green: 0.20, blue: 0.80),
        accent: Color(red: 0.93, green: 0.25, blue: 0.82), neon: Color(red: 0.93, green: 0.25, blue: 0.82),
        play: [Color(white: 0.30), Color(white: 0.12)],
        stop: [Color(red: 0.50, green: 0.03, blue: 0.10), Color(red: 0.75, green: 0.10, blue: 0.18)],
        panel: Color(red: 0.05, green: 0.04, blue: 0.07), artTint: Color(red: 0.85, green: 0.55, blue: 0.95),
        showSun: true, showPalms: false)

    static let all = [neonSunset, oceanDrive, midnightChrome]
    static func named(_ id: String) -> Theme { all.first { $0.id == id } ?? neonSunset }
}

private struct ThemeKey: EnvironmentKey { static let defaultValue = Theme.neonSunset }
extension EnvironmentValues {
    var theme: Theme {
        get { self[ThemeKey.self] }
        set { self[ThemeKey.self] = newValue }
    }
}

/// The scene behind the main screen: night sky, a low striped sun, a moving perspective grid,
/// palm silhouettes with a slow parallax, film grain and scanlines. The game's own picture, if
/// any, sits in the sky tinted with the theme.
struct SceneBackground: View {
    var theme: Theme
    var art: NSImage?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        TimelineView(.animation(minimumInterval: 1.0 / 30, paused: reduceMotion)) { context in
            let t = reduceMotion ? 0 : context.date.timeIntervalSinceReferenceDate
            GeometryReader { proxy in
                let size = proxy.size
                let horizon = size.height * 0.60
                ZStack {
                    LinearGradient(colors: [theme.skyTop, theme.skyBottom], startPoint: .top, endPoint: UnitPoint(x: 0.5, y: 0.6))
                    if let art {
                        Image(nsImage: art).resizable().aspectRatio(contentMode: .fill)
                            .frame(width: size.width, height: size.height)
                            .grayscale(1).colorMultiply(theme.artTint)
                            .opacity(0.2)
                            .blendMode(.screen)
                            .scaleEffect(1.06 + 0.015 * sin(t / 13))
                            .offset(x: 8 * sin(t / 19))
                            .clipped()
                            .mask(LinearGradient(colors: [.white, .white, .clear], startPoint: .top, endPoint: UnitPoint(x: 0.5, y: 0.62)))
                    }
                    Canvas { context, size in
                        drawSun(&context, size: size, horizon: horizon)
                        drawFloor(&context, size: size, horizon: horizon, t: t)
                        if theme.showPalms { drawPalms(&context, size: size, horizon: horizon, t: t) }
                        drawGrain(&context, size: size, t: t)
                    }
                }
            }
        }
        .ignoresSafeArea()
    }

    private func drawSun(_ context: inout GraphicsContext, size: CGSize, horizon: CGFloat) {
        guard theme.showSun else { return }
        let radius = min(size.width, size.height) * 0.24
        let center = CGPoint(x: size.width * 0.55, y: horizon - radius * 0.35)
        let rect = CGRect(x: center.x - radius, y: center.y - radius, width: radius * 2, height: radius * 2)
        // The glow behind it.
        context.drawLayer { layer in
            layer.addFilter(.blur(radius: radius * 0.35))
            layer.fill(Path(ellipseIn: rect.insetBy(dx: -radius * 0.1, dy: -radius * 0.1)), with: .color(theme.sunBottom.opacity(0.55)))
        }
        // The disc, with horizontal stripes cut out of its lower half (thicker towards the horizon).
        var disc = Path(ellipseIn: rect)
        var stripes = Path()
        var y = center.y + radius * 0.05
        var gap: CGFloat = 3
        while y < rect.maxY {
            stripes.addRect(CGRect(x: rect.minX, y: y, width: rect.width, height: gap))
            y += gap + radius * 0.11
            gap *= 1.35
        }
        disc = disc.subtracting(stripes)
        var sky = context
        sky.clip(to: Path(CGRect(x: 0, y: 0, width: size.width, height: horizon)))
        sky.fill(disc, with: .linearGradient(Gradient(colors: [theme.sunTop, theme.sunBottom]),
                                             startPoint: CGPoint(x: center.x, y: rect.minY), endPoint: CGPoint(x: center.x, y: rect.maxY)))
    }

    private func drawFloor(_ context: inout GraphicsContext, size: CGSize, horizon: CGFloat, t: Double) {
        var ctx = context
        ctx.clipToLayer { layer in layer.fill(Path(CGRect(x: 0, y: horizon, width: size.width, height: size.height - horizon)), with: .color(.white)) }
        ctx.fill(Path(CGRect(x: 0, y: horizon, width: size.width, height: size.height - horizon)),
                 with: .linearGradient(Gradient(colors: [theme.skyBottom.opacity(0.9), theme.skyTop]),
                                       startPoint: CGPoint(x: 0, y: horizon), endPoint: CGPoint(x: 0, y: size.height)))
        // The horizon line and its glow.
        context.drawLayer { layer in
            layer.addFilter(.blur(radius: 6))
            layer.fill(Path(CGRect(x: 0, y: horizon - 2, width: size.width, height: 4)), with: .color(theme.horizonGlow.opacity(0.9)))
        }
        let depth = size.height - horizon
        var lines = Path()
        // Horizontal lines rush towards the viewer.
        let phase = (t * 0.35).truncatingRemainder(dividingBy: 1)
        for i in 0..<16 {
            let z = (Double(i) + 1 - phase) / 16
            let y = horizon + depth * CGFloat(pow(z, 2.4))
            lines.move(to: CGPoint(x: 0, y: y))
            lines.addLine(to: CGPoint(x: size.width, y: y))
        }
        // Lines to the vanishing point.
        let vanish = CGPoint(x: size.width * 0.5, y: horizon)
        for i in -14...14 {
            let x = vanish.x + CGFloat(i) * size.width * 0.09
            lines.move(to: vanish)
            lines.addLine(to: CGPoint(x: x + (x - vanish.x) * 2.2, y: size.height))
        }
        ctx.stroke(lines, with: .color(theme.grid.opacity(0.55)), lineWidth: 1.2)
        ctx.drawLayer { layer in
            layer.addFilter(.blur(radius: 3))
            layer.stroke(lines, with: .color(theme.grid.opacity(0.35)), lineWidth: 3)
        }
    }

    private func drawPalms(_ context: inout GraphicsContext, size: CGSize, horizon: CGFloat, t: Double) {
        let sway = CGFloat(sin(t / 3.5)) * 0.04
        let drift = CGFloat(sin(t / 21)) * 8
        let palms: [(x: CGFloat, height: CGFloat, lean: CGFloat)] = [
            (0.05, 0.62, 0.10), (0.15, 0.48, -0.06), (0.88, 0.56, -0.12), (0.97, 0.70, -0.05),
        ]
        for (index, palm) in palms.enumerated() {
            let base = CGPoint(x: size.width * palm.x + drift * (index.isMultiple(of: 2) ? 1 : 0.6), y: size.height + 4)
            let height = size.height * palm.height
            let top = CGPoint(x: base.x + height * (palm.lean + sway * 0.5), y: base.y - height)
            var trunk = Path()
            let control = CGPoint(x: base.x + height * palm.lean * 0.15, y: base.y - height * 0.55)
            trunk.move(to: CGPoint(x: base.x - 9, y: base.y))
            trunk.addQuadCurve(to: CGPoint(x: top.x - 3, y: top.y), control: CGPoint(x: control.x - 7, y: control.y))
            trunk.addLine(to: CGPoint(x: top.x + 3, y: top.y))
            trunk.addQuadCurve(to: CGPoint(x: base.x + 9, y: base.y), control: CGPoint(x: control.x + 7, y: control.y))
            trunk.closeSubpath()
            context.fill(trunk, with: .color(theme.palm))
            // Fronds: curved leaves around the crown.
            let frondLength = height * 0.32
            for k in 0..<9 {
                let angle = Double(k) / 9 * 2 * .pi + Double(index) + Double(sway) * 3
                let droop: CGFloat = 0.55
                let end = CGPoint(x: top.x + CGFloat(cos(angle)) * frondLength,
                                  y: top.y + CGFloat(sin(angle)) * frondLength * 0.45 + frondLength * droop * 0.5)
                let mid = CGPoint(x: (top.x + end.x) / 2 + CGFloat(-sin(angle)) * 10,
                                  y: min(top.y, end.y) - frondLength * 0.22)
                var leaf = Path()
                leaf.move(to: top)
                leaf.addQuadCurve(to: end, control: CGPoint(x: mid.x, y: mid.y - 6))
                leaf.addQuadCurve(to: top, control: CGPoint(x: mid.x, y: mid.y + 10))
                context.fill(leaf, with: .color(theme.palm))
            }
        }
    }

    private func drawGrain(_ context: inout GraphicsContext, size: CGSize, t: Double) {
        // Scanlines.
        var scan = Path()
        var y: CGFloat = 0
        while y < size.height { scan.addRect(CGRect(x: 0, y: y, width: size.width, height: 1)); y += 3 }
        context.fill(scan, with: .color(.black.opacity(0.10)))
        // Grain: a few hundred specks that move each frame.
        var generator = SplitMix(seed: UInt64(t * 24))
        var specks = Path()
        for _ in 0..<500 {
            let x = CGFloat(generator.next() % 10_000) / 10_000 * size.width
            let y = CGFloat(generator.next() % 10_000) / 10_000 * size.height
            specks.addRect(CGRect(x: x, y: y, width: 1.2, height: 1.2))
        }
        context.fill(specks, with: .color(.white.opacity(0.07)))
    }
}

struct SplitMix {
    var state: UInt64
    init(seed: UInt64) { state = seed &+ 0x9E37_79B9_7F4A_7C15 }
    mutating func next() -> UInt64 {
        state &+= 0x9E37_79B9_7F4A_7C15
        var z = state
        z = (z ^ (z >> 30)) &* 0xBF58_476D_1CE4_E5B9
        z = (z ^ (z >> 27)) &* 0x94D0_49BB_1331_11EB
        return z ^ (z >> 31)
    }
}

/// The BAREMETAL wordmark: heavy italic condensed system lettering, a gradient fill, a thin
/// neon outline and a soft glow.
struct Wordmark: View {
    var theme: Theme
    var size: CGFloat = 92

    var body: some View {
        let text = Text("BAREMETAL")
            .font(.system(size: size, weight: .black).width(.condensed).italic())
            .tracking(size * 0.02)
        ZStack {
            text.foregroundStyle(theme.glow).blur(radius: size * 0.18).opacity(0.75)
            // The outline: the same letters a little larger behind the fill.
            ForEach(0..<8) { i in
                let angle = Double(i) / 8 * 2 * .pi
                text.foregroundStyle(theme.outline)
                    .offset(x: CGFloat(cos(angle)) * 1.6, y: CGFloat(sin(angle)) * 1.6)
            }
            text.foregroundStyle(LinearGradient(colors: theme.letters, startPoint: .top, endPoint: .bottom))
            // A highlight line through the letters, as chrome lettering has.
            text.foregroundStyle(.white.opacity(0.35))
                .mask(Rectangle().frame(height: size * 0.06).offset(y: -size * 0.08))
        }
        .shadow(color: theme.outline.opacity(0.6), radius: 6)
        .fixedSize()
        .accessibilityLabel("BareMetal")
    }
}

/// The big pill: gradient fill, bold italic label, a glow that breathes on hover, darker pressed.
struct NeonPillStyle: ButtonStyle {
    var colors: [Color]
    var glow: Color
    var hovering: Bool

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .foregroundStyle(.white)
            .background {
                Capsule().fill(LinearGradient(colors: colors, startPoint: .leading, endPoint: .trailing))
                    .brightness(configuration.isPressed ? -0.12 : 0)
            }
            .overlay(Capsule().strokeBorder(.white.opacity(0.35), lineWidth: 1))
            .background {
                Capsule().fill(glow).blur(radius: hovering ? 22 : 12).opacity(hovering ? 0.75 : 0.45)
                    .phaseAnimator(hovering ? [false, true] : [false]) { view, phase in
                        view.scaleEffect(phase ? 1.08 : 0.98)
                    } animation: { _ in .easeInOut(duration: 1.1) }
            }
            .scaleEffect(configuration.isPressed ? 0.98 : (hovering ? 1.02 : 1))
            .animation(.easeOut(duration: 0.15), value: configuration.isPressed)
            .animation(.easeOut(duration: 0.2), value: hovering)
    }
}

/// A dark glass panel in the theme's colour.
struct GlassPanel: ViewModifier {
    var theme: Theme
    var radius: CGFloat = 14

    func body(content: Content) -> some View {
        content
            .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: radius, style: .continuous))
            .background(theme.panel.opacity(0.55), in: RoundedRectangle(cornerRadius: radius, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: radius, style: .continuous).strokeBorder(theme.neon.opacity(0.22)))
    }
}

extension View {
    func glassPanel(_ theme: Theme, radius: CGFloat = 14) -> some View { modifier(GlassPanel(theme: theme, radius: radius)) }
}
