// Nostromo iOS — TeriView.swift
//
// Tasks tab: it only carries the Q2 line in v1 (see `NotSharedView`, in FredView.swift).

import SwiftUI
import NostromoKit

struct TeriView: View {
    var body: some View { NotSharedView().reportsScreen(.primaryTab(.teri)) }
}
