import AppKit
import Observation
import SwiftUI

enum SettingsPage: String, CaseIterable, Identifiable {
    case general, builds, switches, storage, runs
    var id: String { rawValue }
    var title: String {
        switch self {
        case .general: "General"
        case .builds: "Builds"
        case .switches: "Switches"
        case .storage: "Saves and cache"
        case .runs: "Runs"
        }
    }
    var symbol: String {
        switch self {
        case .general: "slider.horizontal.3"
        case .builds: "hammer"
        case .switches: "switch.2"
        case .storage: "externaldrive"
        case .runs: "clock.arrow.circlepath"
        }
    }
}

struct LaunchProblem: Equatable {
    var text: String
    var page: SettingsPage?
}

@MainActor @Observable
final class AppModel {
    let settings = SettingsStore()
    let builds = BuildStore()
    let runner = GameRunner()
    let storage = StorageStore()
    /// The open Settings page; nil when the sheet is closed.
    var settingsPage: SettingsPage?
    var switches: [SwitchInfo] = []
    var art = GameArt.empty

    var selectedBuild: BuildInfo? {
        let built = builds.builtBuilds
        return built.first { $0.id == settings.data.selectedBuild } ?? built.first
    }

    func refreshBuilds() async {
        settings.loadPresets()
        await builds.refresh(repository: settings.repository, worktreeRoot: settings.worktreeRoot)
        loadSwitches()
    }

    /// The switch list of the selected build's checkout, else of the repository.
    func loadSwitches() {
        let source = selectedBuild?.path ?? settings.repository
        switches = SwitchCatalog.load(from: source)
    }

    var buildHasMute: Bool { missingSwitches(["BAREMETAL_MUTE"]).isEmpty }

    /// The names the selected build's registry lacks (none when its list could not be read).
    func missingSwitches<S: Sequence>(_ names: S) -> [String] where S.Element == String {
        guard !switches.isEmpty else { return [] }
        let known = Set(switches.map(\.name))
        return names.filter { !known.contains($0) }.sorted()
    }

    var availablePresets: [LauncherPreset] {
        settings.presets.filter { missingSwitches($0.allSwitches(for: settings.data.runtime).keys).isEmpty }
    }

    var activePreset: LauncherPreset? {
        availablePresets.first { $0.id == settings.data.presetID }
    }

    var effectiveSwitches: [String: String] {
        let values = settings.effectiveSwitches
        let missing = Set(missingSwitches(values.keys))
        return values.filter { !missing.contains($0.key) }
    }

    var theme: Theme { Theme.named(LaunchOptions.value("--theme") ?? settings.data.theme) }

    /// Whether the game folder holds game_*master.exe; checked off the main thread, because the
    /// first read of a protected folder (Downloads, Desktop) waits on macOS's permission prompt.
    var gameFolderChecked: (path: String, hasExecutable: Bool)?

    func checkGameFolder() async {
        guard let folder = settings.gameFolder else { gameFolderChecked = nil; art = .empty; return }
        let found = await Task.detached { GeneralView.hasExecutable(folder) }.value
        gameFolderChecked = (folder.path, found)
    }

    var gameFolderReady: Bool? {
        guard let checked = gameFolderChecked, checked.path == settings.data.gameFolder else { return nil }
        return checked.hasExecutable
    }

    func loadArt() async {
        art = await GameArt.load(gameFolder: settings.gameFolder,
                                 fallbackImage: settings.data.backgroundImage.map { URL(fileURLWithPath: $0) })
    }

    var launchProblem: LaunchProblem? {
        guard let build = selectedBuild else {
            return LaunchProblem(text: builds.loading ? "Looking for builds…" : "No build yet.", page: builds.loading ? nil : .builds)
        }
        guard settings.gameFolder != nil else { return LaunchProblem(text: "Choose your game folder.", page: .general) }
        switch gameFolderReady {
        case nil: return LaunchProblem(text: "Checking the game folder…", page: nil)
        case false?: return LaunchProblem(text: "The game folder has no game_*master.exe.", page: .general)
        default: break
        }
        let runtime = settings.data.runtime
        if !build.supports(runtime) {
            return LaunchProblem(text: runtime == .rosetta ? "This build has no x86_64 binary." :
                                    (build.sourceSupportsArm64 ? "This build has no arm64 binary." : "This checkout has no arm64 path."),
                                 page: .builds)
        }
        if runtime == .arm64 && !build.liftReady {
            return LaunchProblem(text: "The recompiled title is missing: build this checkout for arm64.", page: .builds)
        }
        if runtime == .rosetta && settings.data.quick.quality == .performance
            && effectiveSwitches["BAREMETAL_OUTPUT"] == QuickSettings.Quality.performance.output
            && !missingSwitches(["BAREMETAL_UPSCALER"]).isEmpty {
            return LaunchProblem(text: "Performance needs a build that can select the built-in upscaler at 720p.", page: .builds)
        }
        return nil
    }

    func launch() {
        guard launchProblem == nil, let build = selectedBuild, let folder = settings.gameFolder else { return }
        let data = settings.data
        // The window mode lives in the runtime's own settings, which run-native.sh reads.
        let runtimeSettings = Shell.runtimeSettingsDirectory
        try? FileManager.default.createDirectory(at: runtimeSettings, withIntermediateDirectories: true)
        try? data.quick.windowMode.rawValue.write(to: runtimeSettings.appendingPathComponent("WindowMode"), atomically: true, encoding: .utf8)
        runner.launch(.init(
            build: build, runtime: data.runtime, gameFolder: folder, console: data.console,
            switches: effectiveSwitches, presetName: activePreset?.name ?? "Custom",
            protectGameFolder: data.protectGameFolder,
            captureEvery: data.captureWindow ? data.captureEvery : nil,
            dataDirectory: data.dataDirectory.map { URL(fileURLWithPath: $0) },
            cacheDirectory: data.cacheDirectory.map { URL(fileURLWithPath: $0) }), store: settings)
    }

    /// Test hook: `--autoplay <seconds>` presses Play once the launcher is ready and Stop after
    /// that many seconds, through the same calls as the buttons.
    func autoplay() async {
        guard let seconds = LaunchOptions.value("--autoplay").flatMap(Double.init) else { return }
        for _ in 0..<60 where launchProblem != nil { try? await Task.sleep(for: .seconds(1)) }
        launch()
        try? await Task.sleep(for: .seconds(seconds))
        runner.stop()
    }

    func applyAppearance() {
        let choice = LaunchOptions.value("--appearance") ?? settings.data.appearance
        switch choice {
        case "light": NSApp.appearance = NSAppearance(named: .aqua)
        case "system": NSApp.appearance = nil
        default: NSApp.appearance = NSAppearance(named: .darkAqua)
        }
    }
}

@main
struct LauncherApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    @State private var model = AppModel()

    var body: some Scene {
        Window("BareMetalVI Launcher", id: "main") {
            RootView()
                .environment(model)
                .frame(minWidth: 1100, minHeight: 700)
                .task {
                    model.applyAppearance()
                    if let page = LaunchOptions.page { model.settingsPage = page }
                    await model.refreshBuilds()
                    await model.autoplay()
                }
        }
        .windowStyle(.hiddenTitleBar)
        .defaultSize(width: 1280, height: 800)
        .commands {
            CommandGroup(replacing: .newItem) {}
            CommandGroup(replacing: .appSettings) {
                Button("Settings…") { model.settingsPage = .general }.keyboardShortcut(",")
            }
        }
    }
}

/// Test hooks: `--page <name>` opens a Settings page, `--theme <id>` and `--appearance
/// light|dark|system` force the look (for screenshots), `--autoplay <seconds>` runs once.
enum LaunchOptions {
    static func value(_ flag: String) -> String? {
        let arguments = CommandLine.arguments
        guard let index = arguments.firstIndex(of: flag), index + 1 < arguments.count else { return nil }
        return arguments[index + 1]
    }
    static var page: SettingsPage? { value("--page").flatMap(SettingsPage.init(rawValue:)) }
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationDidFinishLaunching(_ notification: Notification) {
        // A bare SwiftPM executable starts as a background process: make it a regular app.
        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
}

struct RootView: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        @Bindable var model = model
        HomeView()
            .environment(\.theme, model.theme)
            .tint(model.theme.accent)
            .sheet(item: $model.settingsPage) { _ in
                SettingsSheet().environment(model)
                    .environment(\.theme, model.theme)
                    .tint(model.theme.accent)
                    .accentColor(model.theme.accent)
            }
            .task(id: model.settings.data.gameFolder) {
                await model.checkGameFolder()
                await model.loadArt()
            }
            .onChange(of: model.settings.data.backgroundImage) { Task { await model.loadArt() } }
            .onChange(of: model.settings.data.appearance) { model.applyAppearance() }
            .onChange(of: model.settings.data.selectedBuild) { model.loadSwitches() }
    }
}

/// Settings: every tester and developer control, one page at a time.
struct SettingsSheet: View {
    @Environment(AppModel.self) private var model
    @Environment(\.theme) private var theme

    var body: some View {
        let page = model.settingsPage ?? .general
        HStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 2) {
                Text("Settings").font(.title3.weight(.semibold)).padding(.horizontal, 12).padding(.top, 16).padding(.bottom, 10)
                ForEach(SettingsPage.allCases) { item in
                    Button {
                        model.settingsPage = item
                    } label: {
                        Label(item.title, systemImage: item.symbol)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(.horizontal, 10).padding(.vertical, 6)
                            .background(item == page ? theme.accent.opacity(0.28) : .clear, in: RoundedRectangle(cornerRadius: 6))
                            .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(item == page ? theme.neon.opacity(0.5) : .clear))
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                }
                Spacer()
                RunBadge().padding(.bottom, 10)
            }
            .padding(.horizontal, 8)
            .frame(width: 200)
            .background(theme.panel.opacity(0.35))
            Divider()
            VStack(spacing: 0) {
                HStack {
                    Text(page.title).font(.title2.weight(.semibold))
                    Spacer()
                    Button("Done") { model.settingsPage = nil }
                        .keyboardShortcut(.cancelAction)
                        .buttonStyle(.borderedProminent)
                }
                .padding(.horizontal, 18).padding(.vertical, 12)
                Divider()
                Group {
                    switch page {
                    case .general: GeneralView()
                    case .builds: BuildsView()
                    case .switches: SwitchesView()
                    case .storage: StorageView()
                    case .runs: RunsView()
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .frame(minWidth: 960, idealWidth: 1060, minHeight: 620, idealHeight: 700)
        .background(LinearGradient(colors: [theme.panel.opacity(0.9), theme.skyTop.opacity(0.6)], startPoint: .top, endPoint: .bottom))
    }
}

/// The Settings sidebar's footer: what is running now.
struct RunBadge: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        let runner = model.runner
        if runner.isActive {
            HStack(spacing: 8) {
                Image(systemName: runner.state == .stopping ? "stop.circle" : "dot.radiowaves.left.and.right")
                    .foregroundStyle(runner.state == .stopping ? .orange : .green)
                VStack(alignment: .leading, spacing: 1) {
                    Text(runner.phase).font(.caption.weight(.semibold)).lineLimit(1)
                    Text(runner.fps.map { String(format: "%.1f fps", $0) } ?? "waiting for frames")
                        .font(.caption2).foregroundStyle(.secondary)
                }
                Spacer(minLength: 0)
            }
            .padding(8)
            .background(.quaternary.opacity(0.6), in: RoundedRectangle(cornerRadius: 8))
        } else if let job = model.builds.job {
            HStack(spacing: 8) {
                ProgressView().controlSize(.small)
                Text(job).font(.caption).lineLimit(2)
                Spacer(minLength: 0)
            }
            .padding(8)
            .background(.quaternary.opacity(0.6), in: RoundedRectangle(cornerRadius: 8))
        }
    }
}

// MARK: - Shared pieces

struct PathRow: View {
    var title: String
    var symbol: String
    var path: String?
    var placeholder: String
    var choose: () -> Void
    var reveal: (() -> Void)? = nil

    var body: some View {
        HStack(alignment: .center, spacing: 10) {
            Image(systemName: symbol).foregroundStyle(.secondary).frame(width: 18)
            VStack(alignment: .leading, spacing: 2) {
                Text(title).font(.callout.weight(.medium))
                Text(path ?? placeholder)
                    .font(.caption.monospaced())
                    .foregroundStyle(path == nil ? .tertiary : .secondary)
                    .lineLimit(1).truncationMode(.middle)
                    .help(path ?? placeholder)
            }
            Spacer(minLength: 8)
            if let reveal { Button("Show", systemImage: "folder", action: reveal).labelStyle(.iconOnly).help("Show in Finder") }
            Button("Choose…", action: choose)
        }
    }
}

enum Panels {
    @MainActor static func chooseFolder(message: String, start: URL? = nil) -> URL? {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = false
        panel.canCreateDirectories = true
        panel.message = message
        panel.directoryURL = start
        return panel.runModal() == .OK ? panel.url : nil
    }

    @MainActor static func reveal(_ url: URL) {
        NSWorkspace.shared.activateFileViewerSelecting([url])
    }
}

struct LogView: View {
    var lines: [String]
    var minHeight: CGFloat = 160

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView([.vertical, .horizontal]) {
                LazyVStack(alignment: .leading, spacing: 0) {
                    ForEach(Array(lines.suffix(800).enumerated()), id: \.offset) { index, line in
                        Text(line.isEmpty ? " " : line)
                            .font(.system(size: 11, design: .monospaced))
                            .textSelection(.enabled)
                            .fixedSize(horizontal: true, vertical: false)
                            .id(index)
                    }
                }
                .padding(8)
            }
            .frame(minHeight: minHeight)
            .background(Color(nsColor: .textBackgroundColor), in: RoundedRectangle(cornerRadius: 6))
            .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(.separator))
            .onChange(of: lines.count) {
                proxy.scrollTo(min(lines.count, 800) - 1, anchor: .bottom)
            }
        }
    }
}

struct Card<Content: View>: View {
    @Environment(\.theme) private var theme
    var title: String?
    @ViewBuilder var content: Content

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if let title { Text(title).font(.headline) }
            content
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(theme.panel.opacity(0.75), in: RoundedRectangle(cornerRadius: 10))
        .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(theme.neon.opacity(0.15)))
    }
}

extension Date {
    var shortText: String { formatted(date: .abbreviated, time: .shortened) }
}

/// A list whose selected row takes the theme's colour instead of the system blue.
struct ThemedList<Item: Identifiable, Row: View>: View where Item.ID: Hashable {
    @Environment(\.theme) private var theme
    var items: [Item]
    @Binding var selection: Item.ID?
    @ViewBuilder var row: (Item) -> Row

    var body: some View {
        ScrollView {
            LazyVStack(spacing: 2) {
                ForEach(items) { item in
                    let selected = item.id == selection
                    row(item)
                        .padding(.horizontal, 10).padding(.vertical, 5)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(selected ? theme.accent.opacity(0.28) : .clear, in: RoundedRectangle(cornerRadius: 6))
                        .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(selected ? theme.neon.opacity(0.55) : .clear))
                        .contentShape(Rectangle())
                        .onTapGesture { selection = item.id }
                }
            }
            .padding(6)
        }
    }
}
