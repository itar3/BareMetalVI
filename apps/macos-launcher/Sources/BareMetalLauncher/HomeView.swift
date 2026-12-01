import Charts
import SwiftUI

/// The main screen: the drawn scene, the BAREMETAL wordmark, quick presets, a big Play button,
/// the quick settings panel, and a drawer with the live numbers and the run's results.
struct HomeView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.theme) private var theme
    @State private var drawerOpen = false
    @State private var drawerTab = DrawerTab.live
    @State private var quickOpen = true

    enum DrawerTab: String, CaseIterable, Identifiable {
        case live = "Live", results = "After the run"
        var id: String { rawValue }
    }

    var body: some View {
        let runner = model.runner
        ZStack(alignment: .bottom) {
            SceneBackground(theme: theme, art: model.art.background)
            LinearGradient(stops: [.init(color: .clear, location: 0.45), .init(color: .black.opacity(0.55), location: 1)],
                           startPoint: .top, endPoint: .bottom)
                .allowsHitTesting(false)
            VStack(spacing: 0) {
                topBar
                HStack(alignment: .top, spacing: 0) {
                    VStack(alignment: .leading, spacing: 0) {
                        Spacer(minLength: 0)
                        hero
                    }
                    .padding(.leading, 40).padding(.bottom, drawerOpen ? 16 : 30)
                    Spacer(minLength: 16)
                    if quickOpen {
                        QuickPanel()
                            .frame(width: 330)
                            .padding(.trailing, 18).padding(.bottom, 18)
                            .transition(.move(edge: .trailing).combined(with: .opacity))
                    }
                }
                drawer
            }
        }
        .ignoresSafeArea()
        .environment(\.colorScheme, .dark)
        .animation(.spring(duration: 0.35), value: drawerOpen)
        .animation(.spring(duration: 0.35), value: quickOpen)
        .onChange(of: runner.state) { _, state in
            if case .finished = state { drawerTab = .results; drawerOpen = true }
            if state == .starting { drawerTab = .live }
        }
    }

    private var topBar: some View {
        HStack(spacing: 10) {
            Spacer()
            GlassButton(symbol: "slider.horizontal.3", help: quickOpen ? "Hide quick settings" : "Quick settings", active: quickOpen) { quickOpen.toggle() }
            GlassButton(symbol: "clock.arrow.circlepath", help: "Runs") { model.settingsPage = .runs }
            GlassButton(symbol: "gearshape.fill", help: "Settings") { model.settingsPage = .general }
        }
        .padding(.top, 14).padding(.horizontal, 18)
    }

    private var hero: some View {
        let runner = model.runner
        return VStack(alignment: .leading, spacing: 18) {
            VStack(alignment: .leading, spacing: 6) {
                Wordmark(theme: theme, size: 92)
                Text("VI  ·  NATIVE FOR APPLE SILICON")
                    .font(.system(size: 13, weight: .semibold)).tracking(4)
                    .foregroundStyle(theme.neon)
                    .shadow(color: theme.neon.opacity(0.6), radius: 6)
            }
            PresetRow()
            HStack(alignment: .center, spacing: 16) {
                PlayButton()
                if runner.isActive || runner.state != .idle { liveChips }
            }
            buildLine
        }
    }

    private var buildLine: some View {
        let settings = model.settings
        return VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                if let build = model.selectedBuild {
                    Image(systemName: "hammer")
                    Text("\(build.label) · \(build.commit)").lineLimit(1)
                    Text("·")
                    Text(settings.data.runtime.shortTitle)
                    Text("·")
                    Text(settings.data.console.title)
                    if model.effectiveSwitches["BAREMETAL_MUTE"] == "1" {
                        Image(systemName: "speaker.slash.fill").help("Muted")
                    }
                } else if model.builds.loading {
                    ProgressView().controlSize(.small)
                    Text("Looking for builds…")
                }
            }
            if let problem = model.launchProblem, !model.runner.isActive {
                HStack(spacing: 6) {
                    Label(problem.text, systemImage: "info.circle").foregroundStyle(theme.neon)
                    if let page = problem.page {
                        Button("Open Settings") { model.settingsPage = page }.buttonStyle(.link).tint(theme.accent)
                    }
                }
            }
            if let name = model.art.displayName {
                HStack(spacing: 8) {
                    if let logo = model.art.logo {
                        Image(nsImage: logo).resizable().aspectRatio(contentMode: .fit).frame(width: 22, height: 22)
                            .clipShape(RoundedRectangle(cornerRadius: 5))
                    }
                    Text(name).lineLimit(1)
                }
                .help("Read from your game folder")
            }
        }
        .font(.callout)
        .foregroundStyle(.white.opacity(0.8))
    }

    private var liveChips: some View {
        let runner = model.runner
        return HStack(spacing: 8) {
            Chip(symbol: runner.isActive ? "dot.radiowaves.left.and.right" : "flag.checkered", text: runner.phase)
            Chip(symbol: "speedometer", text: runner.fps.map { String(format: "%.1f fps", $0) } ?? "– fps")
            TimelineView(.periodic(from: .now, by: 1)) { context in
                Chip(symbol: "timer", text: GeneralView.elapsed(from: runner.started,
                                                                 to: runner.isActive ? context.date : (runner.record?.ended ?? context.date)))
            }
        }
    }

    private var drawer: some View {
        let runner = model.runner
        let available = runner.state != .idle
        return VStack(spacing: 0) {
            if available {
                Button {
                    drawerOpen.toggle()
                } label: {
                    HStack(spacing: 8) {
                        Image(systemName: drawerOpen ? "chevron.down" : "chevron.up")
                        Text(drawerOpen ? "Hide details" : "Show live details")
                        Spacer()
                        if let log = runner.logURL {
                            Text(log.deletingLastPathComponent().lastPathComponent).font(.caption.monospaced()).foregroundStyle(.secondary)
                        }
                    }
                    .font(.callout.weight(.medium))
                    .padding(.horizontal, 20).padding(.vertical, 10)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
            if drawerOpen && available {
                Divider()
                VStack(alignment: .leading, spacing: 10) {
                    Picker("View", selection: $drawerTab) {
                        ForEach(DrawerTab.allCases) { Text($0.rawValue).tag($0) }
                    }
                    .pickerStyle(.segmented).labelsHidden().frame(maxWidth: 300)
                    Group {
                        switch drawerTab {
                        case .live: LivePanel()
                        case .results: ResultsPanel()
                        }
                    }
                    .frame(height: 280)
                }
                .padding(.horizontal, 20).padding(.bottom, 16).padding(.top, 10)
                .transition(.move(edge: .bottom).combined(with: .opacity))
            }
        }
        .foregroundStyle(.white)
        .background(available ? AnyShapeStyle(.ultraThinMaterial) : AnyShapeStyle(.clear))
        .background(available ? theme.panel.opacity(0.6) : .clear)
    }
}

/// Presets supported by the current build.
struct PresetRow: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        let settings = model.settings
        HStack(spacing: 8) {
            ForEach(model.availablePresets) { preset in
                PresetChip(symbol: preset.symbol, title: preset.name, selected: settings.data.presetID == preset.id,
                           help: chipHelp(preset)) {
                    settings.apply(preset)
                }
            }
            PresetChip(symbol: "slider.horizontal.below.square.and.square.filled", title: "Custom", selected: model.activePreset == nil,
                       help: "Your own switches: opens the full switch list.") {
                settings.markCustom()
                model.settingsPage = .switches
            }
        }
    }

    private func chipHelp(_ preset: LauncherPreset) -> String {
        var lines = [preset.summary]
        let switches = preset.allSwitches(for: model.settings.data.runtime).sorted { $0.key < $1.key }.map { "\($0.key)=\($0.value)" }
        lines.append(switches.isEmpty ? "Sets no switch." : "Sets: " + switches.joined(separator: " "))
        if let console = preset.console { lines.append("Console: --console \(console.rawValue)") }
        if let warning = preset.warning { lines.append("Note: " + warning) }
        return lines.joined(separator: "\n")
    }
}

struct PresetChip: View {
    @Environment(\.theme) private var theme
    var symbol: String
    var title: String
    var selected: Bool
    var help: String
    var action: () -> Void
    @State private var hover = false

    var body: some View {
        Button(action: action) {
            HStack(spacing: 6) {
                Image(systemName: symbol).font(.system(size: 12, weight: .semibold))
                Text(title).font(.system(size: 12.5, weight: .semibold)).lineLimit(1)
            }
            .padding(.horizontal, 11).padding(.vertical, 7)
            .foregroundStyle(selected ? Color.white : Color.white.opacity(0.82))
            .background(Capsule().fill(selected ? AnyShapeStyle(LinearGradient(colors: theme.play.map { $0.opacity(0.85) }, startPoint: .leading, endPoint: .trailing))
                                                : AnyShapeStyle(theme.panel.opacity(hover ? 0.85 : 0.6))))
            .overlay(Capsule().strokeBorder(selected ? theme.neon.opacity(0.9) : .white.opacity(hover ? 0.35 : 0.18), lineWidth: selected ? 1.5 : 1))
            .shadow(color: selected ? theme.glow.opacity(0.7) : .clear, radius: 10)
        }
        .buttonStyle(.plain)
        .onHover { hover = $0 }
        .help(help)
        .animation(.easeOut(duration: 0.15), value: selected)
    }
}

struct PlayButton: View {
    @Environment(AppModel.self) private var model
    @Environment(\.theme) private var theme
    @State private var hover = false

    var body: some View {
        let runner = model.runner
        let active = runner.isActive
        let stopping = runner.state == .stopping
        let blocked = !active && model.launchProblem != nil
        Button {
            if active { runner.stop() } else { model.launch() }
        } label: {
            HStack(spacing: 12) {
                if stopping {
                    ProgressView().controlSize(.small).tint(.white)
                } else {
                    Image(systemName: active ? "stop.fill" : "play.fill").font(.system(size: 20, weight: .black))
                }
                Text(stopping ? "STOPPING" : (active ? "STOP" : "PLAY"))
                    .font(.system(size: 26, weight: .black).italic().width(.expanded)).tracking(2)
            }
            .frame(width: 250, height: 64)
        }
        .buttonStyle(NeonPillStyle(colors: active ? theme.stop : theme.play, glow: active ? theme.stop[1] : theme.glow,
                                   hovering: hover && !blocked))
        .onHover { hover = $0 }
        .keyboardShortcut(.return, modifiers: [.command])
        .disabled(stopping || blocked)
        .opacity(blocked ? 0.5 : 1)
        .help(active ? "Stops the game cleanly: it drains its GPU work and frees the GPU memory first." : "Launch the game")
    }
}

/// The game-menu settings, one click from the main screen. Each row says what it does; its
/// disclosure lists the exact switches the current choice sets.
struct QuickPanel: View {
    @Environment(AppModel.self) private var model
    @Environment(\.theme) private var theme

    var body: some View {
        let settings = model.settings
        let quick = settings.data.quick
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Label("Quick settings", systemImage: "slider.horizontal.3").font(.headline)
                Spacer()
                Text(model.activePreset?.name ?? "Custom")
                    .font(.caption.weight(.semibold)).padding(.horizontal, 8).padding(.vertical, 3)
                    .background(theme.accent.opacity(0.25), in: Capsule())
            }
            .padding(.horizontal, 14).padding(.top, 12).padding(.bottom, 8)
            Divider().opacity(0.5)
            ScrollView {
                VStack(alignment: .leading, spacing: 2) {
                    QuickLine(row: QuickHelp.console, sets: settings.data.console == .automatic ? [] : ["--console \(settings.data.console.rawValue)"]) {
                        Picker("", selection: Binding(get: { settings.data.console }, set: { settings.data.console = $0 })) {
                            ForEach(ConsoleModel.allCases) { Text($0.title).tag($0) }
                        }
                    }
                    QuickLine(row: QuickHelp.runtime, sets: settings.data.runtime == .arm64 ? ["--lifted <lift folder>"] : []) {
                        Picker("", selection: Binding(get: { settings.data.runtime }, set: { settings.data.runtime = $0 })) {
                            ForEach(Runtime.allCases) { runtime in
                                Text(runtime == .rosetta ? "Rosetta" : "ARM64").tag(runtime)
                                    .selectionDisabled(!(model.selectedBuild?.supports(runtime) ?? false) && runtime != settings.data.runtime)
                            }
                        }
                    }
                    let qualitySwitches = QuickHelp.quality.switchNames + ["BAREMETAL_UPSCALER"]
                    QuickLine(row: QuickHelp.quality, sets: pairs(onlyKeys(qualitySwitches, quick))) {
                        Picker("", selection: binding(\.quality)) {
                            ForEach(QuickSettings.Quality.allCases) { level in
                                Text(level.output.map { "\(level.title) (\($0.split(separator: "x").last ?? "")p)" } ?? level.title)
                                    .tag(level)
                                    .selectionDisabled(level == .performance && settings.data.runtime == .rosetta
                                        && !model.missingSwitches(["BAREMETAL_UPSCALER"]).isEmpty)
                            }
                        }
                    }
                    QuickLine(row: QuickHelp.rayTracing, sets: pairs(onlyKeys(QuickHelp.rayTracing, quick))) {
                        Picker("", selection: binding(\.rayTracing)) {
                            Text("Off").tag(false)
                            Text("Experimental").tag(true)
                        }
                    }
                    QuickLine(row: QuickHelp.warmup, sets: pairs(onlyKeys(QuickHelp.warmup, quick))) {
                        Picker("", selection: binding(\.warmup)) {
                            ForEach(QuickSettings.Warmup.allCases) { Text($0.title).tag($0) }
                        }
                    }
                    QuickLine(row: QuickHelp.audio, sets: pairs(onlyKeys(QuickHelp.audio, quick))) {
                        Picker("", selection: binding(\.mute)) {
                            Text("On").tag(false)
                            Text("Muted").tag(true)
                        }
                    }
                    QuickLine(row: QuickHelp.hud, sets: pairs(onlyKeys(QuickHelp.hud, quick))) {
                        Picker("", selection: binding(\.hud)) {
                            Text("Off").tag(false)
                            Text("On").tag(true)
                        }
                    }
                    QuickLine(row: QuickHelp.memory, sets: pairs(onlyKeys(QuickHelp.memory, quick))) {
                        Picker("", selection: binding(\.memory)) {
                            ForEach(QuickSettings.Memory.allCases) { Text($0.title).tag($0) }
                        }
                    }
                    QuickLine(row: QuickHelp.window, sets: ["WindowMode=\(quick.windowMode.rawValue)"]) {
                        Picker("", selection: binding(\.windowMode)) {
                            ForEach(QuickSettings.WindowMode.allCases) { Text($0.title).tag($0) }
                        }
                    }
                }
                .padding(.vertical, 4)
            }
        }
        .foregroundStyle(.white)
        .glassPanel(theme)
    }

    private func binding<T: Equatable>(_ path: WritableKeyPath<QuickSettings, T>) -> Binding<T> {
        Binding(get: { model.settings.data.quick[keyPath: path] },
                set: { value in model.settings.updateQuick { $0[keyPath: path] = value } })
    }

    /// The switches of one row under the current settings.
    private func onlyKeys(_ row: QuickRow, _ quick: QuickSettings) -> [String: String] {
        onlyKeys(row.switchNames, quick)
    }

    private func onlyKeys(_ names: [String], _ quick: QuickSettings) -> [String: String] {
        quick.switches(for: model.settings.data.runtime).filter { names.contains($0.key) }
    }

    private func pairs(_ values: [String: String]) -> [String] {
        values.sorted { $0.key < $1.key }.map { "\($0.key)=\($0.value)" }
    }
}

struct QuickLine<Control: View>: View {
    @Environment(AppModel.self) private var model
    @Environment(\.theme) private var theme
    var row: QuickRow
    var sets: [String]
    @ViewBuilder var control: Control
    @State private var expanded = false

    var body: some View {
        if model.missingSwitches(row.switchNames).isEmpty {
            line
        }
    }

    private var line: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 8) {
                Image(systemName: row.symbol).foregroundStyle(theme.neon).frame(width: 18)
                Text(row.title).font(.callout.weight(.medium))
                Spacer(minLength: 6)
                control.labelsHidden().fixedSize()
            }
            HStack(alignment: .firstTextBaseline, spacing: 4) {
                Text(row.explanation).font(.caption).foregroundStyle(.white.opacity(0.62))
                    .fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: 2)
                Button {
                    expanded.toggle()
                } label: {
                    Image(systemName: expanded ? "chevron.up" : "chevron.down").font(.caption2.weight(.bold))
                }
                .buttonStyle(.plain).foregroundStyle(.secondary)
                .help("Show the switches this sets")
            }
            .padding(.leading, 26)
            if expanded {
                Text(sets.isEmpty ? "Sets nothing: the build's default." : sets.joined(separator: "\n"))
                    .font(.caption.monospaced()).foregroundStyle(theme.neon.opacity(0.9))
                    .textSelection(.enabled)
                    .padding(.leading, 26)
            }
        }
        .padding(.horizontal, 14).padding(.vertical, 7)
    }
}

struct GlassButton: View {
    @Environment(\.theme) private var theme
    var symbol: String
    var help: String
    var active = false
    var action: () -> Void

    var body: some View {
        Button(action: action) {
            Image(systemName: symbol).font(.system(size: 15, weight: .semibold)).foregroundStyle(.white)
                .frame(width: 36, height: 36)
                .background(.ultraThinMaterial, in: Circle())
                .background(theme.panel.opacity(0.5), in: Circle())
                .overlay(Circle().strokeBorder(active ? theme.neon.opacity(0.8) : .white.opacity(0.18)))
        }
        .buttonStyle(.plain)
        .help(help)
    }
}

struct Chip: View {
    @Environment(\.theme) private var theme
    var symbol: String
    var text: String

    var body: some View {
        Label(text, systemImage: symbol)
            .font(.callout.weight(.medium).monospacedDigit())
            .lineLimit(1)
            .padding(.horizontal, 12).padding(.vertical, 7)
            .glassPanel(theme, radius: 18)
            .foregroundStyle(.white)
    }
}

struct LivePanel: View {
    @Environment(AppModel.self) private var model
    @Environment(\.theme) private var theme

    var body: some View {
        let runner = model.runner
        HStack(alignment: .top, spacing: 14) {
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 22) {
                    Metric(title: "Frames per second", value: runner.fps.map { String(format: "%.1f", $0) } ?? "–")
                    Metric(title: "Frame", value: runner.frame > 0 ? "\(runner.frame)" : "–")
                }
                if runner.fpsSamples.count > 1 {
                    Chart(runner.fpsSamples) { sample in
                        AreaMark(x: .value("Seconds", sample.seconds), y: .value("fps", sample.fps))
                            .foregroundStyle(.linearGradient(colors: [theme.accent.opacity(0.4), .clear], startPoint: .top, endPoint: .bottom))
                            .interpolationMethod(.monotone)
                        LineMark(x: .value("Seconds", sample.seconds), y: .value("fps", sample.fps))
                            .foregroundStyle(theme.accent)
                            .interpolationMethod(.monotone)
                    }
                    .chartXAxisLabel("seconds")
                } else {
                    Text("The fps graph starts after the first 128 frames.").font(.caption).foregroundStyle(.secondary)
                    Spacer()
                }
            }
            .frame(width: 300)
            LogView(lines: runner.logTail.isEmpty ? runner.output : runner.logTail, minHeight: 120)
        }
    }
}

struct ResultsPanel: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        let runner = model.runner
        HStack(alignment: .top, spacing: 14) {
            VStack(alignment: .leading, spacing: 10) {
                if case .finished(let code) = runner.state {
                    let good = runner.endedWell(code)
                    Label(good ? (code == 0 ? "The game ended normally." : "Stopped cleanly: the GPU's work was drained.") : "Exit code \(code).",
                          systemImage: good ? "checkmark.circle" : "exclamationmark.octagon")
                        .foregroundStyle(good ? Color.green : Color.orange)
                } else {
                    Label("Running: the summary comes when the game stops.", systemImage: "hourglass")
                }
                if let log = runner.logURL, let record = runner.record {
                    Button("Copy tester report", systemImage: "doc.on.clipboard") {
                        Task { await runner.copyTesterReport(log: log, checkout: URL(fileURLWithPath: record.buildPath), switches: record.switches) }
                    }
                    Button("Show log", systemImage: "doc.text.magnifyingglass") { Panels.reveal(log) }
                }
                if let message = runner.reportMessage {
                    Text(message).font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true)
                }
                if !runner.screenshots.isEmpty { ScreenshotStrip(urls: runner.screenshots) }
                Spacer(minLength: 0)
            }
            .frame(width: 300, alignment: .leading)
            if runner.summary.isEmpty {
                VStack { ProgressView().controlSize(.small); Text("run-summary.sh…").font(.caption) }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                LogView(lines: runner.summary.components(separatedBy: "\n"), minHeight: 120)
            }
        }
    }
}
