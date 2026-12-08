// NostromoKit — DescribedInterfaceView.swift
//
// Draws a pane's described interface with the A2UI SwiftUI renderer. No background of its own: the
// pane's background (or the host's wash) shows through. When there is nothing to draw, or the current
// version counted errors, it draws the fallback, never a blank pane.

#if canImport(A2UISwiftUI)

import A2UISwiftUI
import SwiftUI

public struct DescribedInterfaceView<Fallback: View>: View {
    @ObservedObject private var model: DescribedInterfaceModel
    private let metrics: KeyValueRowMetrics
    private let onDrawn: ((UInt64, Int) -> Void)?
    private let fallback: () -> Fallback

    public init(
        model: DescribedInterfaceModel,
        metrics: KeyValueRowMetrics = .platformDefault,
        onDrawn: ((UInt64, Int) -> Void)? = nil,
        @ViewBuilder fallback: @escaping () -> Fallback
    ) {
        self.model = model
        self.metrics = metrics
        self.onDrawn = onDrawn
        self.fallback = fallback
    }

    /// The fallback is drawn when there is no surface yet or the current version counted errors.
    static func drawsFallback(_ model: DescribedInterfaceModel) -> Bool {
        model.viewModel == nil || model.failed
    }

    public var body: some View {
        Group {
            if !Self.drawsFallback(model), let viewModel = model.viewModel {
                Surface(viewModel: viewModel, catalogs: InterfaceCatalogs.all)
                    .environment(\.keyValueRowMetrics, metrics)
            } else {
                fallback()
            }
        }
        // "Drawn" means in a hierarchy with a version applied; once per version.
        .task(id: model.appliedVersion) {
            if let version = model.appliedVersion {
                onDrawn?(version, model.errorCount)
            }
        }
    }
}

#endif
