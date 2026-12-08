// NostromoKit — DescribedInterfacePreviews.swift
//
// The operator's appearance harness (Xcode canvas). Each cell draws today's native rows beside the
// described interface, on a pane background `Color(white: 0.05).opacity(o)` over a backdrop gradient:
// Dark and Light × pane opacity 0.5 and 0.9 × a light and a dark backdrop. One more cell puts the
// basic catalog's `Row` of two `Text`s beside `KeyValueRow` (why `KeyValueRow` exists).

#if DEBUG
#if canImport(A2UISwiftUI)

import A2UICore
import A2UISwiftUI
import BasicCatalog
import BasicCatalogSwiftUI
import SwiftUI

private enum PreviewRows {
    /// A small copy of the 40-row golden fixture.
    static let forty: [[String]] = (0..<40).map { ["k" + String(format: "%02d", $0), "value \($0)"] }

    /// A small copy of the markdown golden fixture: values stay as typed.
    static let markdown: [[String]] = [
        ["bold", "**bold** and _italic_"],
        ["heading", "# not a heading"],
        ["link", "[a link](https://example.com)"],
        ["image", "![img](https://example.com/p.png)"],
        ["list", "- one\n- two"],
        ["html", "<b>raw</b> & <i>html</i>"],
    ]

    static func payload(_ rows: [[String]]) -> DescribedInterfacePayload {
        let rowObjects = rows.map { ["key": $0[0], "value": $0[1]] }
        let data = try! JSONSerialization.data(withJSONObject: ["rows": rowObjects], options: [.sortedKeys])
        let model = String(decoding: data, as: UTF8.self)
        let basic = InterfaceCatalogs.basicID
        let instruments = InterfaceCatalogs.instrumentsID
        return DescribedInterfacePayload(version: 1, messages: [
            #"{"createSurface":{"catalogId":"\#(basic)","surfaceId":"pane-preview"},"version":"1.0"}"#,
            #"{"updateComponents":{"components":[{"children":{"componentId":"row","path":"/rows"},"component":"List","id":"root"},{"@catalogId":"\#(instruments)","component":"KeyValueRow","id":"row","key":{"@path":"key"},"value":{"@path":"value"}}],"surfaceId":"pane-preview"},"version":"1.0"}"#,
            #"{"updateDataModel":{"surfaceId":"pane-preview","value":\#(model)},"version":"1.0"}"#,
        ])
    }
}

/// Today's Mac row, re-created in plain SwiftUI.
private struct NativeRows: View {
    let rows: [[String]]

    var body: some View {
        ScrollView {
            LazyVStack(spacing: 0) {
                ForEach(rows.indices, id: \.self) { i in
                    HStack(alignment: .top, spacing: 8) {
                        Text(verbatim: rows[i][0])
                            .font(.system(size: 11, weight: .medium, design: .monospaced))
                            .foregroundStyle(.secondary)
                            .frame(minWidth: 80, alignment: .trailing)
                        Text(verbatim: rows[i][1])
                            .font(.system(size: 11, weight: .regular, design: .monospaced))
                            .foregroundStyle(.primary)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .padding(.vertical, 2)
                    .padding(.horizontal, 8)
                }
            }
        }
    }
}

private struct DescribedRows: View {
    let rows: [[String]]
    @StateObject private var model = DescribedInterfaceModel()

    var body: some View {
        DescribedInterfaceView(model: model, metrics: .mac, fallback: { Text("fallback").foregroundStyle(.red) })
            .onAppear { model.apply(PreviewRows.payload(rows)) }
    }
}

/// The basic catalog's attempt: a `Row` of two basic `Text`s (markdown is interpreted, the key is
/// not trailing-aligned in a column).
private struct BasicCatalogAttempt: View {
    @StateObject private var holder = Holder()

    @MainActor
    final class Holder: ObservableObject {
        let processor: MessageProcessor
        let surface: SurfaceViewModel?

        init() {
            let processor = MessageProcessor(catalogs: [BasicCatalogImplementation.makeCatalog(version: .v10)])
            let basic = InterfaceCatalogs.basicID
            let components = PreviewRows.markdown.enumerated().flatMap { i, row in
                [
                    #"{"id":"r\#(i)","component":"Row","children":["k\#(i)","v\#(i)"]}"#,
                    #"{"id":"k\#(i)","component":"Text","text":\#(Self.quote(row[0])),"variant":"caption"}"#,
                    #"{"id":"v\#(i)","component":"Text","text":\#(Self.quote(row[1]))}"#,
                ]
            }
            let ids = PreviewRows.markdown.indices.map { "\"r\($0)\"" }.joined(separator: ",")
            let all = #"{"id":"root","component":"Column","children":[\#(ids)]}"# + "," + components.joined(separator: ",")
            let parser = MessageParser()
            for text in [
                #"{"version":"1.0","createSurface":{"surfaceId":"basic","catalogId":"\#(basic)"}}"#,
                #"{"version":"1.0","updateComponents":{"surfaceId":"basic","components":[\#(all)]}}"#,
            ] {
                if let message = try? parser.parse(jsonString: text) { processor.process(message: message) }
            }
            self.processor = processor
            self.surface = processor.surfaceGroupModel.surfacesMap["basic"]
        }

        private static func quote(_ s: String) -> String {
            let data = try! JSONSerialization.data(withJSONObject: [s], options: [])
            let text = String(decoding: data, as: UTF8.self)
            return String(text.dropFirst().dropLast())
        }
    }

    var body: some View {
        if let surface = holder.surface {
            Surface.makeWithBasicCatalogs(viewModel: surface)
        } else {
            Text("basic catalog attempt did not build").foregroundStyle(.red)
        }
    }
}

private struct PaneCell<Content: View>: View {
    let scheme: ColorScheme
    let opacity: Double
    let lightBackdrop: Bool
    @ViewBuilder let content: () -> Content

    var body: some View {
        ZStack {
            LinearGradient(
                colors: lightBackdrop ? [.white, Color(white: 0.75), .yellow.opacity(0.5)] : [.black, .indigo, Color(white: 0.15)],
                startPoint: .topLeading, endPoint: .bottomTrailing)
            content()
                .background(Color(white: 0.05).opacity(opacity))
                .padding(12)
        }
        .frame(width: 420, height: 300)
        .environment(\.colorScheme, scheme)
    }
}

private struct Matrix: View {
    let rows: [[String]]

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 12) {
                ForEach([ColorScheme.dark, .light], id: \.self) { scheme in
                    ForEach([0.5, 0.9], id: \.self) { opacity in
                        ForEach([false, true], id: \.self) { lightBackdrop in
                            VStack(alignment: .leading, spacing: 2) {
                                Text(verbatim: "\(scheme == .dark ? "Dark" : "Light") · pane opacity \(opacity) · \(lightBackdrop ? "light" : "dark") backdrop · native | described")
                                    .font(.caption)
                                HStack(spacing: 8) {
                                    PaneCell(scheme: scheme, opacity: opacity, lightBackdrop: lightBackdrop) { NativeRows(rows: rows) }
                                    PaneCell(scheme: scheme, opacity: opacity, lightBackdrop: lightBackdrop) { DescribedRows(rows: rows) }
                                }
                            }
                        }
                    }
                }
            }
            .padding()
        }
    }
}

#Preview("40 rows: native | described") { Matrix(rows: PreviewRows.forty) }
#Preview("Markdown values: native | described") { Matrix(rows: PreviewRows.markdown) }

#Preview("Basic-catalog attempt | KeyValueRow") {
    HStack(spacing: 8) {
        PaneCell(scheme: .dark, opacity: 0.9, lightBackdrop: false) { BasicCatalogAttempt() }
        PaneCell(scheme: .dark, opacity: 0.9, lightBackdrop: false) { DescribedRows(rows: PreviewRows.markdown) }
    }
    .padding()
}
#endif

#endif
