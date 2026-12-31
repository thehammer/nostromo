// Nostromo iOS — PerriAutoModeSheet.swift
//
// Perri's auto mode in the Perri tab: one Mac's line (its state, Turn off, and Turn on… or Keep it on where the
// Mac takes that from a device), and the sheet with the rules a person reads before turning it on. Every word
// and every rule for a control come from `PerriAutoLineModel` and `PerriAutoSheetModel` (Kit); this file only
// draws them.
//
// Turn off is one tap: no confirmation and no Face ID. Turning it on starts from one place, the sheet's button
// (`tests/ios_policy`); the store then asks for Face ID every time.
//
// The sheet is presented by `PerriView` from a named `@State` (`autoSheet`), which is registered with `.appCover`.

import SwiftUI
import NostromoKit

/// One Mac's auto mode, as a row under its header.
struct PerriAutoLineView: View {
    let host: String

    @EnvironmentObject private var store: DaemonStore
    /// Observed here because `DaemonStore` does not republish them: the line changes with this phone's own
    /// tap, and with what this device may do.
    @ObservedObject var auto: PerriAutoStore
    @ObservedObject var act: DeviceActStore
    let onAsk: (PerriAutoSheetModel) -> Void

    var body: some View {
        if let line = store.perriAutoLine(host: host) {
            VStack(alignment: .leading, spacing: 8) {
                VStack(alignment: .leading, spacing: 4) {
                    ForEach(Array(line.lines.enumerated()), id: \.offset) { _, line in
                        Text(line.text)
                            .font(font(line.kind))
                            .foregroundStyle(style(line.kind))
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                .accessibilityElement(children: .ignore)
                .accessibilityLabel(line.accessibilityLabel)

                if !line.controls.isEmpty {
                    HStack(spacing: 12) {
                        ForEach(Array(line.controls.enumerated()), id: \.offset) { _, control in
                            controlView(control)
                        }
                    }
                }
            }
            .padding(.vertical, 4)
        }
    }

    @ViewBuilder
    private func controlView(_ control: PerriAutoLineModel.Control) -> some View {
        switch control {
        case .turnOff(let isEnabled):
            Button(ActCopy.perriAutoTurnOff) { auto.turnOff(host: host) }
                .buttonStyle(.bordered)
                .disabled(!isEnabled)
                .accessibilityLabel(ActCopy.perriAutoTurnOffSpoken(host: host))
        case .turnOn(let isEnabled):
            Button(ActCopy.perriAutoTurnOn) { ask(.arm) }
                .buttonStyle(.bordered)
                .disabled(!isEnabled)
                .accessibilityLabel(ActCopy.perriAutoTurnOnSpoken(host: host))
        case .keepOn(let isEnabled):
            Button(ActCopy.perriAutoKeepOn) { ask(.reconfirm) }
                .buttonStyle(.bordered)
                .disabled(!isEnabled)
                .accessibilityLabel(ActCopy.perriAutoKeepOnSpoken(host: host))
        }
    }

    /// Shows the rules. Nothing is sent by this tap.
    private func ask(_ op: PerriAutoOp) {
        if let sheet = store.perriAutoSheet(host: host, op: op) { onAsk(sheet) }
    }

    private func font(_ kind: PerriAutoLineModel.Line.Kind) -> Font {
        switch kind {
        case .on, .state:                             return .subheadline.weight(.semibold)
        case .detail, .blocked, .notDone, .lastKnown: return .subheadline
        }
    }

    private func style(_ kind: PerriAutoLineModel.Line.Kind) -> Color {
        switch kind {
        case .on:                           return .accentColor
        case .state:                        return .primary
        case .notDone:                      return .red
        case .detail, .blocked, .lastKnown: return .secondary
        }
    }
}

/// The rules, and the one button that agrees to them.
struct PerriAutoModeSheet: View {
    let sheet: PerriAutoSheetModel
    let auto: PerriAutoStore
    let onClose: () -> Void

    var body: some View {
        NavigationStack {
            List {
                Section {
                    Text(sheet.title)
                        .font(.headline)
                        .fixedSize(horizontal: false, vertical: true)
                        .accessibilityAddTraits(.isHeader)
                }
                if !sheet.lines.isEmpty {
                    Section {
                        ForEach(sheet.lines, id: \.self) { rule in
                            Text(rule).font(.subheadline).fixedSize(horizontal: false, vertical: true)
                        }
                    } footer: {
                        Text(sheet.footnote)
                    }
                }
                Section {
                    Button(sheet.confirmTitle) {
                        auto.confirm(sheet)
                        onClose()
                    }
                    .buttonStyle(.borderedProminent)
                    .disabled(!sheet.canConfirm)
                    .frame(maxWidth: .infinity)
                } footer: {
                    if let blocked = sheet.blockedLine { Text(blocked) }
                }
            }
            .navigationTitle(sheet.host)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { onClose() } }
            }
        }
    }
}

/// The haptics of auto mode, applied once, in the app's root: a Mac can stop by itself while any tab is up.
struct PerriAutoHaptics: ViewModifier {
    @ObservedObject var auto: PerriAutoStore

    func body(content: Content) -> some View {
        content.sensoryFeedback(trigger: auto.felt) { _, felt in
            felt.map { Self.feedback($0.event) }
        }
    }

    private static func feedback(_ event: PerriFeedback.AutoEvent) -> SensoryFeedback {
        switch event {
        case .turnedOn:    return .success
        case .turnedOff:   return .impact(weight: .light)
        case .notTurnedOn: return .error
        case .stopped:     return .warning
        }
    }
}
