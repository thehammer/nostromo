// Nostromo iOS — ApprovalReaderView.swift
//
// The fallback for ApprovalCardView when the end of the text cannot be observed in its scroll
// view: a full-screen reader that shows the text one page at a time ("Next" until the last page).
// Reaching the last page tells the read-to-end gate, which turns "Review to allow" into Allow once
// on the card behind. This view has no answer of its own: it only shows the text.

import SwiftUI
import NostromoKit

struct ApprovalReaderView: View {
    let model: ApprovalCardModel
    let onLastPage: () -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var page = 0

    private var pages: [[String]] { ApprovalCardPages.pages(of: model.shownLines) }

    var body: some View {
        NavigationStack {
            VStack(alignment: .leading, spacing: 12) {
                ScrollView {
                    VStack(alignment: .leading, spacing: 2) {
                        ForEach(Array(pages[page].enumerated()), id: \.offset) { _, text in
                            Text(text)
                                .font(.system(.footnote, design: .monospaced))
                                .frame(maxWidth: .infinity, alignment: .leading)
                        }
                    }
                    .padding()
                }
                Text("Page \(page + 1) of \(pages.count)")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity)
                if page + 1 < pages.count {
                    Button(ActCopy.nextPage) { page += 1 }
                        .buttonStyle(.borderedProminent)
                        .frame(maxWidth: .infinity)
                        .padding(.bottom)
                }
            }
            .navigationTitle(model.header)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Close") { dismiss() } }
            }
            .onAppear { if pages.count == 1 { onLastPage() } }
            .onChange(of: page) { _, now in if now + 1 == pages.count { onLastPage() } }
        }
    }
}
