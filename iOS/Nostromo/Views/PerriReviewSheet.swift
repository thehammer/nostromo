// Nostromo iOS — PerriReviewSheet.swift
//
// The review Perri drafted, in full, before the operator posts it under their own name: the body, then each
// comment with its place, as plain text, wrapped and never cut. An answer that posts this text stays off until
// its end was on screen for a second, exactly as Allow on the approval card: the end marker inside the text's
// scroll view, or VoiceOver focus on the last line. When the end cannot be observed the text is paged, and the
// last page counts. The rule itself is `PerriAnswerStore`'s (`ReadToEndGate`); this file says what is visible.
//
// The text is `PerriAnswerStore.review`, read from there and kept nowhere else. It is gone when this closes, and
// covered while the app is not in front, so the app switcher's picture has none of it.

import SwiftUI
import NostromoKit

struct PerriReviewSheet: View {
    let ref: DecisionRef
    @ObservedObject var answers: PerriAnswerStore
    @ObservedObject var act: DeviceActStore
    let onClose: () -> Void

    @EnvironmentObject private var store: DaemonStore
    @Environment(\.scenePhase) private var scenePhase
    @State private var confirming: PerriAnswerToConfirm?
    /// The sheet's content on the screen, and the text's part of it.
    @State private var screen = CGRect.null
    @State private var area = CGRect.null

    private var host: String { ref.host ?? "" }
    private var card: PerriDecisionCardModel? {
        store.perriDecisionCards(host: host).first { $0.ref == ref }
    }

    var body: some View {
        let card = card
        NavigationStack {
            // The answers are below the text, never over it.
            VStack(spacing: 0) {
                text
                    .frame(maxWidth: .infinity, minHeight: 120, maxHeight: .infinity)
                    .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { area = $0 }
                if let card {
                    Divider()
                    // At the largest text sizes the answers scroll, so they leave room for the text.
                    ViewThatFits(in: .vertical) {
                        answerPanel(card)
                        ScrollView { answerPanel(card) }
                    }
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { screen = $0 }
            .environment(\.layoutDirection, .leftToRight)
            .navigationTitle(ActCopy.perriReviewTitle)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Close", action: onClose) }
            }
        }
        .overlay { if scenePhase != .active { FocusSnapshotCover() } }
        // Left for the Mac: there is nothing more to do here.
        .onChange(of: card?.input.attempt) { _, attempt in
            if attempt?.answer == .leave, attempt?.phase == .accepted { onClose() }
        }
    }

    private func answerPanel(_ card: PerriDecisionCardModel) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            PerriDecisionStatus(card: card)
            PerriDecisionButtons(card: card, answers: answers, isDefault: true, confirming: $confirming)
        }
        .padding()
    }

    @ViewBuilder
    private var text: some View {
        switch answers.review?.state {
        case .shown(let drawn):
            // Another text is another view: what was seen of the last one says nothing about it.
            // Nothing is being read under the question "against her recommendation?".
            PerriReviewText(drawn: drawn, card: card, answers: answers,
                            visibleArea: confirming == nil ? area.intersection(screen) : .zero)
                .id(drawn.digest)
        case .loading:
            ProgressView(ActCopy.perriReviewLoading)
        case .withheld(let why):
            message(ActCopy.perriReviewWithheld(why, host: host))
        case .unavailable:
            VStack(spacing: 12) {
                message(ActCopy.perriReviewUnavailable(host: host))
                Button("Try again") { answers.retryReview() }.buttonStyle(.bordered)
            }
        case nil:
            EmptyView()
        }
    }

    private func message(_ words: String) -> some View {
        Text(verbatim: words).multilineTextAlignment(.center).foregroundStyle(.secondary).padding()
    }
}

/// The text of a review, scrolled or paged, and what of it is on screen.
private struct PerriReviewText: View {
    let drawn: PerriReviewRendering
    let card: PerriDecisionCardModel?
    let answers: PerriAnswerStore
    /// Empty while something covers it.
    let visibleArea: CGRect

    @Environment(\.scenePhase) private var scenePhase
    @State private var markerFrame = CGRect.null
    @State private var boxFrame = CGRect.null
    /// The end cannot be observed. Once paged it stays paged: the pages are what he is reading.
    @State private var isPaged = false
    @State private var page = 0
    @AccessibilityFocusState private var focusedRow: Int?

    /// A comment's place, or a line of text.
    private struct Row {
        let text: Text
        let spoken: String
        let isPlace: Bool
        let isCode: Bool
    }

    private var rows: [Row] {
        func row(_ line: PerriReviewRendering.Line) -> Row {
            Row(text: ApprovalRunText.text(ApprovalBidi.forcedRuns(line.runs)), spoken: line.spokenText,
                isPlace: false, isCode: line.isCode)
        }
        return drawn.body.map(row) + drawn.comments.flatMap { comment in
            [Row(text: Text(verbatim: ApprovalBidi.forced(comment.header)), spoken: comment.header, isPlace: true,
                 isCode: true)] + comment.lines.map(row)
        }
    }

    var body: some View {
        Group {
            if isPaged { pagedText } else { scrolledText }
        }
        .onChange(of: visibleArea) { _, _ in endMoved() }
        .onChange(of: answers.reviewMode, initial: true) { _, mode in
            if mode == .paged { isPaged = true }
        }
        .onChange(of: isPaged) { _, _ in endMoved() }
        .onChange(of: page) { _, _ in endMoved() }
        .onChange(of: focusedRow) { _, _ in endMoved() }
        // A second that was not up is not counted while the app is away.
        .onChange(of: scenePhase) { _, phase in
            if phase == .active { endMoved() } else { answers.reviewInterrupted() }
        }
        .onDisappear { answers.reviewInterrupted() }
    }

    /// Says whether the end of the text is on screen now.
    private func endMoved() {
        // The layout is reported whatever the app is doing: it is what says the end can be observed.
        let isLaidOut = !boxFrame.isNull && !markerFrame.isNull
        if isLaidOut { answers.reviewGeometryReported() }
        guard scenePhase == .active else { return }
        let isEndInside = ApprovalEndVisibility.endIsVisible(marker: markerFrame, textBox: boxFrame,
                                                             visibleArea: visibleArea)
        if isPaged {
            // With no layout reported even here, turning to the last page is all there is to go by.
            let isEndShown = isEndInside || (!isLaidOut && !visibleArea.isEmpty)
            if page == pages.count - 1, isEndShown {
                answers.reviewLastPageShown()
            } else {
                answers.reviewEndMoved(visible: false)
            }
            return
        }
        // Nothing was laid out yet: there is nothing to say about the end.
        guard isLaidOut else { return }
        // VoiceOver reads the last line without scrolling to the marker below it.
        let isEndRead = !visibleArea.isEmpty && focusedRow != nil && focusedRow == lastSpokenRow
        answers.reviewEndMoved(visible: isEndInside || isEndRead)
    }

    /// VoiceOver never stops on a blank line.
    private var lastSpokenRow: Int? { rows.lastIndex { $0.spoken.contains { !$0.isWhitespace } } }

    // MARK: Scrolled

    private var scrolledText: some View {
        ScrollView(.vertical) {
            // Not lazy: the end has to be laid out to be seen.
            VStack(alignment: .leading, spacing: 2) {
                if let card { PerriDecisionHeader(card: card).padding(.bottom, 8) }
                ForEach(Array(rows.enumerated()), id: \.offset) { index, row in
                    row.text
                        .font(Self.font(row))
                        .padding(.top, row.isPlace ? 12 : 0)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .fixedSize(horizontal: false, vertical: true)
                        .accessibilityLabel(row.spoken)
                        .accessibilityFocused($focusedRow, equals: index)
                }
                endMarker
            }
            .padding()
        }
        .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { frame in
            boxFrame = frame
            endMoved()
        }
    }

    /// A view of no height after the last line.
    private var endMarker: some View {
        Color.clear
            .frame(height: 0)
            .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { frame in
                markerFrame = frame
                endMoved()
            }
    }

    private static func font(_ row: Row) -> Font {
        if row.isPlace { return .system(.footnote, design: .monospaced).weight(.semibold) }
        return row.isCode ? .system(.footnote, design: .monospaced) : .body
    }

    // MARK: Paged

    private var pages: [[ApprovalCardPages.Row]] { ApprovalCardPages.pages(of: drawn.shownLines) }

    private var pagedText: some View {
        let pages = pages
        return VStack(spacing: 12) {
            ScrollView(.vertical) {
                VStack(alignment: .leading, spacing: 2) {
                    ForEach(Array(pages[page].enumerated()), id: \.offset) { _, row in
                        HStack(alignment: .firstTextBaseline, spacing: 6) {
                            Text(verbatim: ApprovalBidi.forced(row.text))
                                .font(.system(.footnote, design: .monospaced))
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .fixedSize(horizontal: false, vertical: true)
                            if row.continuesOnNextPage {
                                Text(verbatim: ApprovalCardPages.continuationMark)
                                    .font(.footnote)
                                    .foregroundStyle(.orange)
                                    .accessibilityLabel("continues on the next page")
                            }
                        }
                    }
                    if page == pages.count - 1 { endMarker }
                }
                .padding()
            }
            .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { frame in
                boxFrame = frame
                endMoved()
            }
            // Each page starts at its top.
            .id(page)
            Text(verbatim: "Page \(page + 1) of \(pages.count)").font(.caption).foregroundStyle(.secondary)
            HStack(spacing: 12) {
                Button("Previous") { page -= 1 }.buttonStyle(.bordered).disabled(page == 0)
                Button(ActCopy.nextPage) { page += 1 }.buttonStyle(.bordered).disabled(page + 1 == pages.count)
            }
            .padding(.bottom)
        }
    }
}
