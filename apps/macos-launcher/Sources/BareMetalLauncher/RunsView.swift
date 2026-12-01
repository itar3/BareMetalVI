import SwiftUI

struct RunsView: View {
    @Environment(AppModel.self) private var model
    @State private var selection: RunRecord.ID?
    @State private var summary = ""
    @State private var images: [URL] = []
    @State private var report: String?

    var body: some View {
        let history = model.settings.history
        HSplitView {
            ThemedList(items: history, selection: $selection) { run in
                VStack(alignment: .leading, spacing: 2) {
                    HStack {
                        Text(run.started.shortText).font(.callout.weight(.medium))
                        Spacer()
                        if run.exitCode != nil {
                            Image(systemName: run.endedWell ? "checkmark.circle" : "exclamationmark.octagon")
                                .foregroundStyle(run.endedWell ? Color.green : Color.orange)
                        }
                    }
                    Text("\(run.buildName) · \(run.commit)").font(.caption).lineLimit(1)
                    Text("\(run.runtime.shortTitle) · \(run.preset)\(run.ended.map { " · " + GeneralView.elapsed(from: run.started, to: $0) } ?? "")")
                        .font(.caption).foregroundStyle(.secondary)
                }
                .padding(.vertical, 2)
            }
            .frame(minWidth: 260, idealWidth: 300, maxWidth: 380)
            .overlay {
                if history.isEmpty {
                    ContentUnavailableView("No runs yet", systemImage: "clock",
                                           description: Text("Runs started from Play are listed here with their summary."))
                }
            }
            detail.frame(minWidth: 420, maxWidth: .infinity, maxHeight: .infinity)
        }
        .task(id: selection) { await load() }
        .onAppear { if selection == nil { selection = history.first?.id } }
    }

    private var run: RunRecord? { model.settings.history.first { $0.id == selection } }

    @ViewBuilder
    private var detail: some View {
        if let run {
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    Card {
                        Grid(alignment: .leading, horizontalSpacing: 12, verticalSpacing: 6) {
                            GridRow { Text("Build").foregroundStyle(.secondary); Text("\(run.buildName) at \(run.commit)").textSelection(.enabled) }
                            GridRow { Text("Runtime").foregroundStyle(.secondary); Text(run.runtime.title) }
                            GridRow { Text("Switches").foregroundStyle(.secondary)
                                Text(run.switches.isEmpty ? "none (\(run.preset))" : run.switches.sorted { $0.key < $1.key }.map { "\($0.key)=\($0.value)" }.joined(separator: " "))
                                    .font(.caption.monospaced()).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                            }
                            GridRow { Text("Exit").foregroundStyle(.secondary)
                                Text(run.exitCode.map { run.stopped == true && $0 == 130 ? "130 (stopped from the launcher)" : "\($0)" } ?? "unknown") }
                        }
                        HStack {
                            if let log = run.logPath.map({ URL(fileURLWithPath: $0) }) {
                                Button("Show log", systemImage: "doc.text.magnifyingglass") { Panels.reveal(log) }
                                Button("Copy tester report", systemImage: "doc.on.clipboard") {
                                    Task {
                                        await model.runner.copyTesterReport(log: log, checkout: URL(fileURLWithPath: run.buildPath), switches: run.switches)
                                        report = model.runner.reportMessage
                                    }
                                }
                            }
                            Spacer()
                            Button("Remove from list", systemImage: "minus.circle") {
                                model.settings.history.removeAll { $0.id == run.id }
                                selection = model.settings.history.first?.id
                            }
                        }
                        if let report { Text(report).font(.caption).foregroundStyle(.secondary).textSelection(.enabled) }
                    }
                    if !images.isEmpty { Card(title: "Screenshots") { ScreenshotStrip(urls: images) } }
                    Card(title: "run-summary.sh") {
                        if summary.isEmpty { ProgressView().controlSize(.small) } else {
                            LogView(lines: summary.components(separatedBy: "\n"), minHeight: 260)
                        }
                    }
                }
                .padding(18)
            }
        } else {
            ContentUnavailableView("Choose a run", systemImage: "list.bullet.rectangle")
        }
    }

    private func load() async {
        summary = ""
        report = nil
        guard let run else { images = []; return }
        images = GameRunner.images(in: [run.shotsPath, run.logPath.map { ($0 as NSString).deletingLastPathComponent }].compactMap { $0 })
        guard let log = run.logPath, FileManager.default.fileExists(atPath: log) else {
            summary = "The log is gone."
            return
        }
        summary = await Shell.run("/bin/bash", ["tools/macos/run-summary.sh", log], in: URL(fileURLWithPath: run.buildPath)).output
    }
}
