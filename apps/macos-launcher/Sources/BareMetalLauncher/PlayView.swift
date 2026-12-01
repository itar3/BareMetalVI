import AppKit
import SwiftUI

/// Settings → General: the game folder, the build and runtime, the run options and the look.
struct GeneralView: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        @Bindable var settings = model.settings
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                Card(title: "Game") {
                    PathRow(title: "Game folder", symbol: "shippingbox", path: settings.data.gameFolder,
                            placeholder: "Choose the folder of your own copy of the game",
                            choose: {
                                if let url = Panels.chooseFolder(message: "Choose the game folder (the one with game_*master.exe). The launcher only reads it.") {
                                    settings.data.gameFolder = url.path
                                }
                            },
                            reveal: settings.gameFolder.map { url in { Panels.reveal(url) } })
                    if model.gameFolderReady == false {
                        Label("No game_*master.exe in this folder.", systemImage: "exclamationmark.triangle")
                            .font(.caption).foregroundStyle(.orange)
                    }
                }

                Card(title: "Build and options") {
                    Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 10) {
                        GridRow {
                            Text("Build").gridColumnAlignment(.trailing)
                            buildPicker
                        }
                        GridRow {
                            Text("Runtime")
                            Picker("Runtime", selection: $settings.data.runtime) {
                                ForEach(Runtime.allCases) { runtime in
                                    Text(runtime.title).tag(runtime)
                                }
                            }
                            .labelsHidden().pickerStyle(.segmented).frame(maxWidth: 420)
                        }
                        GridRow {
                            Text("Console")
                            Picker("Console", selection: $settings.data.console) {
                                ForEach(ConsoleModel.allCases) { Text($0.title).tag($0) }
                            }
                            .labelsHidden().frame(maxWidth: 200)
                        }
                        GridRow {
                            Text("Switches")
                            HStack {
                                PresetPicker().frame(maxWidth: 220)
                                let count = model.effectiveSwitches.count
                                Text("\(count) switches set")
                                    .font(.caption).foregroundStyle(.secondary)
                                Button("Edit…") { model.settingsPage = .switches }
                            }
                        }
                        GridRow {
                            Text("")
                            VStack(alignment: .leading, spacing: 6) {
                                if model.buildHasMute {
                                    Toggle("Mute audio", isOn: Binding(get: { settings.data.quick.mute },
                                                                       set: { value in settings.updateQuick { $0.mute = value } }))
                                        .help("Sets BAREMETAL_MUTE=1: the title's sound is mixed and dropped.")
                                }
                                Toggle("Keep the game folder read-only during the run", isOn: $settings.data.protectGameFolder)
                                    .help("Runs the script under sandbox-exec with writes to the game folder denied.")
                                HStack {
                                    Toggle("Screenshot the game window every", isOn: $settings.data.captureWindow)
                                    Stepper(value: $settings.data.captureEvery, in: 5...120, step: 5) {
                                        Text("\(settings.data.captureEvery) s").monospacedDigit()
                                    }
                                    .disabled(!settings.data.captureWindow)
                                }
                                .help("Uses screencapture; macOS asks for Screen Recording permission the first time.")
                            }
                        }
                    }
                    HStack {
                        Button("Game window settings…", systemImage: "macwindow") {
                            guard let build = model.selectedBuild else { return }
                            Task { await Shell.run("/bin/bash", ["tools/macos/run-native.sh", "--settings"], in: build.path) }
                        }
                        .help("The runtime's own panel (tools/macos/run-native.sh --settings): HUD size, app name, icon, window mode.")
                        .disabled(model.selectedBuild == nil)
                        Spacer()
                    }
                }

                Card(title: "Look") {
                    HStack {
                        Text("Theme")
                        Picker("Theme", selection: $settings.data.theme) {
                            ForEach(Theme.all) { Text($0.name).tag($0.id) }
                        }
                        .labelsHidden().pickerStyle(.segmented).frame(maxWidth: 420)
                    }
                    PathRow(title: "Background picture", symbol: "photo",
                            path: settings.data.backgroundImage,
                            placeholder: "The game folder's own picture, tinted behind the scene, if it has one",
                            choose: {
                                let panel = NSOpenPanel()
                                panel.allowedContentTypes = [.image]
                                panel.message = "Choose a picture for behind the scene when the game folder has none."
                                if panel.runModal() == .OK, let url = panel.url { settings.data.backgroundImage = url.path }
                            })
                    if settings.data.backgroundImage != nil {
                        Button("Use no picture of my own") { settings.data.backgroundImage = nil }
                    }
                }
            }
            .padding(18)
        }
    }

    private var buildPicker: some View {
        @Bindable var settings = model.settings
        let built = model.builds.builtBuilds
        return HStack {
            if built.isEmpty {
                Text(model.builds.loading ? "Looking for builds…" : "No build yet.").foregroundStyle(.secondary)
                Button("Build one…") { model.settingsPage = .builds }
            } else {
                Picker("Build", selection: Binding(
                    get: { model.selectedBuild?.id ?? "" },
                    set: { settings.data.selectedBuild = $0 })) {
                    ForEach(built) { build in
                        Text("\(build.label) · \(build.commit)").tag(build.id)
                    }
                }
                .labelsHidden().frame(maxWidth: 420)
                if let build = model.selectedBuild {
                    RuntimeBadges(build: build)
                }
            }
        }
    }

    nonisolated static func hasExecutable(_ folder: URL) -> Bool {
        let items = (try? FileManager.default.contentsOfDirectory(atPath: folder.path)) ?? []
        return items.contains { $0.lowercased().hasPrefix("game_") && $0.lowercased().hasSuffix("master.exe") }
    }

    static func elapsed(from start: Date?, to end: Date) -> String {
        guard let start else { return "–" }
        let seconds = max(0, Int(end.timeIntervalSince(start)))
        return String(format: "%d:%02d", seconds / 60, seconds % 60)
    }
}

struct PresetPicker: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        Picker("Preset", selection: Binding(
            get: { model.activePreset?.id ?? "custom" },
            set: { id in
                if let preset = model.availablePresets.first(where: { $0.id == id }) { model.settings.apply(preset) }
            })) {
            ForEach(model.availablePresets) { Text($0.name).tag($0.id) }
            if model.activePreset == nil { Text("Custom").tag("custom") }
        }
        .labelsHidden()
    }
}

struct Metric: View {
    var title: String
    var value: String

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(title).font(.caption).foregroundStyle(.secondary)
            Text(value).font(.title2.weight(.semibold).monospacedDigit()).lineLimit(1)
        }
    }
}

struct RuntimeBadges: View {
    var build: BuildInfo

    var body: some View {
        HStack(spacing: 4) {
            ForEach(Runtime.allCases) { runtime in
                let ready = build.supports(runtime)
                Text(runtime.shortTitle)
                    .font(.caption2.weight(.semibold))
                    .padding(.horizontal, 6).padding(.vertical, 2)
                    .foregroundStyle(ready ? Color.primary : Color.secondary)
                    .background(ready ? Color.accentColor.opacity(0.18) : Color.secondary.opacity(0.08), in: Capsule())
                    .help(ready ? "Built for \(runtime.title)" : "Not built for \(runtime.title)")
            }
        }
    }
}

struct ScreenshotStrip: View {
    var urls: [URL]

    var body: some View {
        ScrollView(.horizontal) {
            HStack(spacing: 10) {
                ForEach(urls, id: \.self) { url in
                    VStack(spacing: 4) {
                        if let image = NSImage(contentsOf: url) {
                            Image(nsImage: image).resizable().aspectRatio(contentMode: .fit).frame(height: 110)
                                .clipShape(RoundedRectangle(cornerRadius: 6))
                        } else {
                            Image(systemName: "photo").frame(width: 160, height: 110)
                        }
                        Text(url.lastPathComponent).font(.caption2).lineLimit(1).frame(maxWidth: 180)
                    }
                    .onTapGesture(count: 2) { NSWorkspace.shared.open(url) }
                    .help("Double-click to open")
                }
            }
        }
    }
}
