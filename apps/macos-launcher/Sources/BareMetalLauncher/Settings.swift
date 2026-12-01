import Foundation
import Observation

enum Runtime: String, Codable, CaseIterable, Identifiable {
    /// The x86_64 host under Rosetta: `cargo build --target x86_64-apple-darwin`.
    case rosetta
    /// The arm64 host on the recompiled title: tools/macos/lift-all.sh, then a native build.
    case arm64

    var id: String { rawValue }
    var title: String { self == .rosetta ? "x86_64 under Rosetta" : "arm64 (recompiled title)" }
    var shortTitle: String { self == .rosetta ? "Rosetta" : "arm64" }
}

enum ConsoleModel: String, Codable, CaseIterable, Identifiable {
    case automatic, seriesS = "series-s", seriesX = "series-x"
    var id: String { rawValue }
    var title: String {
        switch self {
        case .automatic: "Automatic"
        case .seriesS: "Series S"
        case .seriesX: "Series X"
        }
    }
}

/// What the tester chose; saved as JSON in the launcher's folder.
struct SettingsData: Codable {
    var gameFolder: String?
    var repository: String?
    var worktreeRoot: String?
    var selectedBuild: String?
    var runtime: Runtime = .rosetta
    var console: ConsoleModel = .automatic
    var protectGameFolder = true
    var captureWindow = false
    var captureEvery = 15
    var buildJobs = 6
    var dataDirectory: String?
    var cacheDirectory: String?
    /// The chosen preset's id, or "custom" once a setting or switch is changed by hand.
    var presetID = "play"
    var quick = QuickSettings()
    /// Switches beyond the simple settings: the preset's own and those set on the Switches page.
    var switchValues: [String: String] = [:]
    var userPresets: [LauncherPreset] = []
    /// "neonSunset" (the default), "oceanDrive" or "midnightChrome".
    var theme = "neonSunset"
    /// "dark" (the default), "light" or "system".
    var appearance = "dark"
    /// A picture of the tester's choosing for the home screen when the game folder has none.
    var backgroundImage: String?

    init() {}

    // Settings files from older launcher builds lack the newer keys: take the defaults for them.
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let d = SettingsData()
        gameFolder = try c.decodeIfPresent(String.self, forKey: .gameFolder)
        repository = try c.decodeIfPresent(String.self, forKey: .repository)
        worktreeRoot = try c.decodeIfPresent(String.self, forKey: .worktreeRoot)
        selectedBuild = try c.decodeIfPresent(String.self, forKey: .selectedBuild)
        runtime = try c.decodeIfPresent(Runtime.self, forKey: .runtime) ?? d.runtime
        console = try c.decodeIfPresent(ConsoleModel.self, forKey: .console) ?? d.console
        protectGameFolder = try c.decodeIfPresent(Bool.self, forKey: .protectGameFolder) ?? d.protectGameFolder
        captureWindow = try c.decodeIfPresent(Bool.self, forKey: .captureWindow) ?? d.captureWindow
        captureEvery = try c.decodeIfPresent(Int.self, forKey: .captureEvery) ?? d.captureEvery
        buildJobs = try c.decodeIfPresent(Int.self, forKey: .buildJobs) ?? d.buildJobs
        dataDirectory = try c.decodeIfPresent(String.self, forKey: .dataDirectory)
        cacheDirectory = try c.decodeIfPresent(String.self, forKey: .cacheDirectory)
        presetID = try c.decodeIfPresent(String.self, forKey: .presetID) ?? d.presetID
        switchValues = try c.decodeIfPresent([String: String].self, forKey: .switchValues) ?? [:]
        userPresets = (try? c.decodeIfPresent([LauncherPreset].self, forKey: .userPresets)) ?? []
        quick = (try? c.decodeIfPresent(QuickSettings.self, forKey: .quick)) ?? d.quick
        theme = try c.decodeIfPresent(String.self, forKey: .theme) ?? d.theme
        appearance = try c.decodeIfPresent(String.self, forKey: .appearance) ?? d.appearance
        backgroundImage = try c.decodeIfPresent(String.self, forKey: .backgroundImage)
    }
}

/// One finished or running game session, kept for the Runs page.
struct RunRecord: Codable, Identifiable, Hashable {
    var id: UUID = UUID()
    var buildName: String
    var buildPath: String
    var commit: String
    var runtime: Runtime
    var preset: String
    var started: Date
    var ended: Date?
    var exitCode: Int32?
    /// The launcher's Stop ended the run (run-native.sh then exits 130).
    var stopped: Bool?
    var logPath: String?
    var shotsPath: String
    var switches: [String: String]

    var endedWell: Bool { exitCode == 0 || (stopped == true && exitCode == 130) }
}

@MainActor @Observable
final class SettingsStore {
    var data: SettingsData { didSet { save() } }
    var history: [RunRecord] { didSet { saveHistory() } }

    private let file = Shell.supportDirectory.appendingPathComponent("settings.json")
    private let historyFile = Shell.supportDirectory.appendingPathComponent("runs.json")

    init() {
        var loaded = (try? Data(contentsOf: file)).flatMap { try? JSONDecoder().decode(SettingsData.self, from: $0) } ?? SettingsData()
        if loaded.gameFolder == nil,
           let saved = try? String(contentsOf: Shell.runtimeSettingsDirectory.appendingPathComponent("GamePath"), encoding: .utf8) {
            // run-native.sh remembers the last game path (a folder or the .exe); start from it.
            // No file access here: a folder in Downloads would block the launch on macOS's prompt.
            let path = saved.trimmingCharacters(in: .whitespacesAndNewlines)
            if path.hasPrefix("/") {
                loaded.gameFolder = path.lowercased().hasSuffix(".exe") ? (path as NSString).deletingLastPathComponent : path
            }
        }
        data = loaded
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .iso8601
        history = (try? Data(contentsOf: historyFile)).flatMap { try? decoder.decode([RunRecord].self, from: $0) } ?? []
    }

    var repository: URL {
        data.repository.map { URL(fileURLWithPath: $0) } ?? Shell.builtFromRepository
    }
    var worktreeRoot: URL {
        data.worktreeRoot.map { URL(fileURLWithPath: $0) } ?? Shell.supportDirectory.appendingPathComponent("worktrees")
    }
    var gameFolder: URL? { data.gameFolder.map { URL(fileURLWithPath: $0) } }
    var cacheDirectory: URL { data.cacheDirectory.map { URL(fileURLWithPath: $0) } ?? Shell.defaultCacheDirectory }
    var dataDirectory: URL { data.dataDirectory.map { URL(fileURLWithPath: $0) } ?? Shell.defaultDataDirectory }

    var shippedPresets: [LauncherPreset] = []

    func loadPresets() {
        shippedPresets = LauncherPreset.shipped(repository: repository)
        // A saved built-in selection follows the shipped definition after an update.
        if let preset = activePreset, preset.builtIn,
           data.quick != preset.quick || data.switchValues != preset.switches {
            var updated = data
            updated.quick = preset.quick
            updated.switchValues = preset.switches
            data = updated
        }
    }

    var presets: [LauncherPreset] { shippedPresets + data.userPresets }
    var activePreset: LauncherPreset? { presets.first { $0.id == data.presetID } }

    /// What the run gets: the simple settings' switches, then the further ones on top.
    var effectiveSwitches: [String: String] {
        data.quick.switches(for: data.runtime).merging(data.switchValues) { _, own in own }
    }

    func apply(_ preset: LauncherPreset) {
        data.presetID = preset.id
        data.quick = preset.quick
        data.switchValues = preset.switches
        if let console = preset.console { data.console = console }
        data.captureWindow = preset.captureEvery != nil
        if let every = preset.captureEvery { data.captureEvery = every }
    }

    /// A setting or switch changed by hand: the run is no longer a preset's.
    func markCustom() {
        if data.presetID != "custom" { data.presetID = "custom" }
    }

    func updateQuick(_ change: (inout QuickSettings) -> Void) {
        var quick = data.quick
        change(&quick)
        guard quick != data.quick else { return }
        data.quick = quick
        markCustom()
    }

    func saveCurrentAsPreset(named name: String) {
        var preset = LauncherPreset(id: UUID().uuidString, name: name, symbol: "star.fill",
                                    summary: "Saved \(Date().formatted(date: .abbreviated, time: .shortened)).",
                                    quick: data.quick, switches: data.switchValues)
        preset.captureEvery = data.captureWindow ? data.captureEvery : nil
        data.userPresets.append(preset)
        data.presetID = preset.id
    }

    func deletePreset(_ preset: LauncherPreset) {
        guard !preset.builtIn else { return }
        data.userPresets.removeAll { $0.id == preset.id }
        if data.presetID == preset.id { data.presetID = "custom" }
    }

    func setSwitch(_ name: String, _ value: String?) {
        if let value { data.switchValues[name] = value } else { data.switchValues.removeValue(forKey: name) }
        markCustom()
    }

    private func save() {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        try? encoder.encode(data).write(to: file, options: .atomic)
    }

    private func saveHistory() {
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .iso8601
        encoder.outputFormatting = [.prettyPrinted]
        try? encoder.encode(Array(history.prefix(200))).write(to: historyFile, options: .atomic)
    }
}
