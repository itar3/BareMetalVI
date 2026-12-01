import SwiftUI

struct SwitchesView: View {
    @Environment(AppModel.self) private var model
    @State private var query = ""
    @State private var status = "all"
    @State private var onlySet = false
    @State private var showDeprecated = false
    @State private var naming = false
    @State private var newName = ""

    private static let statuses = ["all", "stable", "experimental", "kill switch", "diagnostic"]

    var body: some View {
        let settings = model.settings
        VStack(spacing: 0) {
            presetBar
            Divider()
            filterBar
            Divider()
            list
        }
        .sheet(isPresented: $naming) {
            VStack(alignment: .leading, spacing: 12) {
                Text("Save these switches as a preset").font(.headline)
                TextField("Name", text: $newName).textFieldStyle(.roundedBorder).frame(width: 300)
                HStack {
                    Spacer()
                    Button("Cancel", role: .cancel) { naming = false }
                    Button("Save") {
                        settings.saveCurrentAsPreset(named: newName.trimmingCharacters(in: .whitespaces))
                        naming = false
                    }
                    .buttonStyle(.borderedProminent)
                    .disabled(newName.trimmingCharacters(in: .whitespaces).isEmpty)
                }
            }
            .padding(20)
        }
    }

    private var presetBar: some View {
        let settings = model.settings
        return VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 10) {
                PresetPicker().frame(maxWidth: 280)
                Spacer()
                Button("Save as preset…", systemImage: "square.and.arrow.down") { newName = ""; naming = true }
                if let preset = settings.activePreset, !preset.builtIn {
                    Button("Delete preset", systemImage: "trash", role: .destructive) { settings.deletePreset(preset) }
                }
                Button("Clear extra switches", systemImage: "eraser") {
                    settings.data.switchValues = [:]
                    settings.markCustom()
                }
                .disabled(settings.data.switchValues.isEmpty)
            }
            Text(model.activePreset?.summary ?? "Custom: your own settings and switches.")
                .font(.caption).foregroundStyle(.secondary)
            let all = model.effectiveSwitches
            if !all.isEmpty {
                Text(all.sorted { $0.key < $1.key }.map { "\($0.key)=\($0.value)" }.joined(separator: "  "))
                    .font(.caption.monospaced()).foregroundStyle(.secondary).lineLimit(3).textSelection(.enabled)
            }
            Text("Quick settings (main screen) set some switches themselves; a value set here wins.")
                .font(.caption2).foregroundStyle(.tertiary)
        }
        .padding(14)
    }

    private var filterBar: some View {
        HStack(spacing: 12) {
            TextField("Search names and descriptions", text: $query).textFieldStyle(.roundedBorder).frame(maxWidth: 340)
            Picker("Status", selection: $status) {
                ForEach(Self.statuses, id: \.self) { Text($0.capitalized).tag($0) }
            }
            .frame(maxWidth: 200)
            Toggle("Only set", isOn: $onlySet)
            Toggle("Deprecated", isOn: $showDeprecated)
                .help("Switches read only by the retired Windows host")
            Spacer()
            Text("\(filtered.count) of \(model.switches.count)").font(.caption).foregroundStyle(.secondary).monospacedDigit()
        }
        .padding(.horizontal, 14).padding(.vertical, 8)
    }

    private var filtered: [SwitchInfo] {
        let values = model.settings.data.switchValues
        return model.switches.filter { info in
            info.matches(query)
                && (status == "all" || info.status == status)
                && (showDeprecated || info.status != "deprecated" || values[info.name] != nil)
                && (!onlySet || values[info.name] != nil)
        }
    }

    @ViewBuilder
    private var list: some View {
        if model.switches.isEmpty {
            ContentUnavailableView("No switch list", systemImage: "switch.2",
                                   description: Text("docs/switches.md was not found in the selected build's checkout."))
        } else {
            let groups = Dictionary(grouping: filtered, by: \.section)
            let order = model.switches.map(\.section).reduce(into: [String]()) { if !$0.contains($1) { $0.append($1) } }
            List {
                ForEach(order.filter { groups[$0] != nil }, id: \.self) { section in
                    Section(section) {
                        ForEach(groups[section] ?? []) { info in SwitchRow(info: info) }
                    }
                }
            }
            .listStyle(.inset)
            .scrollContentBackground(.hidden)
        }
    }
}

struct SwitchRow: View {
    @Environment(AppModel.self) private var model
    var info: SwitchInfo

    var body: some View {
        let value = model.settings.data.switchValues[info.name]
        HStack(alignment: .top, spacing: 12) {
            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 6) {
                    Text(info.shortName).font(.callout.monospaced().weight(value != nil ? .semibold : .regular))
                        .textSelection(.enabled)
                    Tag(text: info.status, prominent: info.status == "stable")
                    Tag(text: info.kind)
                }
                Text(info.purpose).font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                Text("Default: \(info.defaultValue) · on when: \(info.rule)").font(.caption2).foregroundStyle(.tertiary)
            }
            Spacer(minLength: 12)
            control(value: value).frame(width: 220, alignment: .trailing)
        }
        .padding(.vertical, 3)
    }

    @ViewBuilder
    private func control(value: String?) -> some View {
        let settings = model.settings
        if info.isBool && (value == nil || value == "1" || value == "0") {
            Picker(info.shortName, selection: Binding(
                get: { value ?? "" },
                set: { settings.setSwitch(info.name, $0.isEmpty ? nil : $0) })) {
                Text("Default (\(info.defaultIsOn ? "on" : "off"))").tag("")
                Text("On").tag("1")
                if info.zeroTurnsOff { Text("Off").tag("0") }
            }
            .labelsHidden()
            .frame(width: 160)
        } else {
            HStack(spacing: 4) {
                TextField(info.defaultValue, text: Binding(
                    get: { value ?? "" },
                    set: { settings.setSwitch(info.name, $0.isEmpty ? nil : $0) }))
                .textFieldStyle(.roundedBorder)
                .font(.caption.monospaced())
                if value != nil {
                    Button("Reset", systemImage: "xmark.circle.fill") { settings.setSwitch(info.name, nil) }
                        .labelStyle(.iconOnly).buttonStyle(.borderless).foregroundStyle(.secondary)
                }
            }
        }
    }
}

struct Tag: View {
    var text: String
    var prominent = false

    var body: some View {
        Text(text)
            .font(.caption2.weight(.medium))
            .padding(.horizontal, 5).padding(.vertical, 1)
            .foregroundStyle(prominent ? Color.accentColor : Color.secondary)
            .background((prominent ? Color.accentColor : Color.secondary).opacity(0.12), in: Capsule())
    }
}
