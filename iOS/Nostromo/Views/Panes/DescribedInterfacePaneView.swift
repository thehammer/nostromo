// Nostromo iOS — DescribedInterfacePaneView.swift
//
// Draws a `json_snapshot` pane as its A2UI described interface. Owns one `DescribedInterfaceModel` for
// the pane (the call site keys the view by pane id), applies the daemon's payload on appear and on every
// change, and reports each applied version once the view has drawn it. Frames are applied in the order
// the daemon connection delivered them: this view adds no ordering of its own. A render failure, or no
// surface yet, draws the native key/value list (`fallback`), never a blank pane. Nothing here is
// tappable and nothing makes a request: link and image text is shown as typed by the catalog.
//
// No background: the pane's own background shows through.

import SwiftUI
import NostromoKit

struct DescribedInterfacePaneView<Fallback: View>: View {
    let tag: String
    let paneId: String
    let payload: DescribedInterfacePayload
    /// Called once per applied version, after the view is in the hierarchy: (tag, paneId, version, errors).
    let report: (String, String, UInt64, Int) -> Void
    let fallback: () -> Fallback

    @StateObject private var model = DescribedInterfaceModel()

    var body: some View {
        DescribedInterfaceView(
            model: model,
            metrics: .iOS,
            onDrawn: { version, errors in report(tag, paneId, version, errors) },
            fallback: fallback
        )
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .onAppear { model.apply(payload) }
        .onChange(of: payload) { _, newPayload in model.apply(newPayload) }
    }
}
