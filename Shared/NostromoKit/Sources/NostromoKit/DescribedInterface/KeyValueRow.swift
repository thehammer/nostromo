// NostromoKit — KeyValueRow.swift
//
// `KeyValueRow` of the instruments catalog: a key and a value as plain text, drawn verbatim (no
// markdown, links or images), the way a pane has always drawn a JSON snapshot.

#if canImport(A2UISwiftUI)

import A2UICore
import A2UIJSON
import A2UISwiftUI
import JSONSchema
import SwiftUI

/// Size, padding and the key column's minimum width, per platform. The host sets it in the environment.
public struct KeyValueRowMetrics: Equatable, Sendable {
    public var fontSize: CGFloat
    public var verticalPadding: CGFloat
    public var horizontalPadding: CGFloat
    public var keyMinWidth: CGFloat
    /// Whether the text follows the person's text size setting (iOS).
    public var scalesWithTextSize: Bool

    public init(fontSize: CGFloat, verticalPadding: CGFloat, horizontalPadding: CGFloat,
                keyMinWidth: CGFloat = 80, scalesWithTextSize: Bool) {
        self.fontSize = fontSize
        self.verticalPadding = verticalPadding
        self.horizontalPadding = horizontalPadding
        self.keyMinWidth = keyMinWidth
        self.scalesWithTextSize = scalesWithTextSize
    }

    public static let mac = KeyValueRowMetrics(
        fontSize: 11, verticalPadding: 2, horizontalPadding: 8, scalesWithTextSize: false)
    public static let iOS = KeyValueRowMetrics(
        fontSize: 12, verticalPadding: 4, horizontalPadding: 12, scalesWithTextSize: true)

    /// The platform this code was compiled for.
    public static var platformDefault: KeyValueRowMetrics {
        #if os(macOS)
        .mac
        #else
        .iOS
        #endif
    }
}

private struct KeyValueRowMetricsKey: EnvironmentKey {
    static let defaultValue = KeyValueRowMetrics.platformDefault
}

extension EnvironmentValues {
    public var keyValueRowMetrics: KeyValueRowMetrics {
        get { self[KeyValueRowMetricsKey.self] }
        set { self[KeyValueRowMetricsKey.self] = newValue }
    }
}

/// Counts `KeyValueRow` body evaluations by node id. Off unless a test turns it on.
enum KeyValueRowProbe {
    nonisolated(unsafe) static var enabled = false
    nonisolated(unsafe) static var counts: [String: Int] = [:]
    /// Prints why each row's body ran (`Self._printChanges()`), for the redraw evidence.
    nonisolated(unsafe) static var printChanges = false

    static func record(_ id: String) {
        guard enabled else { return }
        counts[id, default: 0] += 1
    }
}

struct KeyValueRow: View {
    static let catalogID = "https://github.com/thehammer/hudson/catalogs/instruments/v1/catalog.json"

    let node: Node

    @Environment(\.keyValueRowMetrics) private var metrics
    @ScaledMetric(relativeTo: .caption) private var textScale: CGFloat = 1

    @MainActor
    static let implementation = ComponentImplementation(api: AnyComponentAPI(name: "KeyValueRow", schema: schema)) { node in
        KeyValueRow(node: node)
    }

    private static let schema: Schema = {
        let common = "https://a2ui.org/specification/v1_0/common_types.json#/$defs/"
        let json = """
        {"properties":{"@accessibility":{"$ref":"\(common)AccessibilityAttributes"},"@catalogId":{"type":"string"},
        "component":{"const":"KeyValueRow"},"id":{"$ref":"\(common)ComponentId"},"weight":{"type":"number"},
        "key":{"$ref":"\(common)DynamicString"},"value":{"$ref":"\(common)DynamicString"}},
        "required":["component","key","value"],"type":"object","unevaluatedProperties":false}
        """
        return try! Schema(instance: json, remoteSchemas: A2UICommonSchema.allSchemas)
    }()

    var body: some View {
        let _ = KeyValueRowProbe.record(node.id)
        #if DEBUG
        let _ = KeyValueRowProbe.printChanges ? Self._printChanges() : ()
        #endif
        let size = metrics.scalesWithTextSize ? metrics.fontSize * textScale : metrics.fontSize
        HStack(alignment: .top, spacing: 8) {
            Text(verbatim: node.string(for: "key") ?? "")
                .font(.system(size: size, weight: .medium, design: .monospaced))
                .foregroundStyle(.secondary)
                .frame(minWidth: metrics.keyMinWidth, alignment: .trailing)
            Text(verbatim: node.string(for: "value") ?? "")
                .font(.system(size: size, weight: .regular, design: .monospaced))
                .foregroundStyle(.primary)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .padding(.vertical, metrics.verticalPadding)
        .padding(.horizontal, metrics.horizontalPadding)
        .accessibilityElement(children: .combine)
    }
}

#endif
