// NostromoKit — PaneList.swift
//
// The `List` of a described interface, restyled: no padding, no gaps between rows, leading aligned,
// vertical only (a horizontal list draws as a vertical one and counts no error). It keeps the basic
// catalog's `List` schema, so validation is the stock one.

#if canImport(A2UISwiftUI)

import A2UICore
import A2UISwiftUI
import BasicCatalog
import BasicCatalogSwiftUI
import SwiftUI

struct PaneList: View {
    let node: Node

    @MainActor
    static let implementation = ComponentImplementation(api: V10BasicCatalogComponents.list) { node in
        PaneList(node: node)
    }

    var body: some View {
        ScrollView(.vertical) {
            LazyVStack(alignment: .leading, spacing: 0) {
                ForEach(node.children(for: "children")) { child in
                    ComponentNodeView(node: child)
                }
            }
        }
        .a2uiAccessibilityElement(for: node, children: .contain)
    }
}

#endif
