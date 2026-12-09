// Nostromo iOS — ScreenshotOfferBanner.swift
//
// The banner at the top of the app after a screenshot: a thumbnail, "Send this screen to a session?",
// a Choose… button and a Dismiss button, both visible (no swipe or long press is needed or offered).
// It only offers: nothing is sent from here. It lies over the content (the screen does not shift) and
// below every sheet (the app root draws it, and registers it as a cover). Posts a VoiceOver announcement when it appears. Also carries the one word about
// a picture that could not be put in the chat's tray. Pure drawing of `ScreenshotOfferStore`.

import SwiftUI
import NostromoKit

struct ScreenshotOfferBanner: View {
    @ObservedObject var offers: ScreenshotOfferStore

    var body: some View {
        if offers.offer.isOffered, let picture = offers.offer.picture {
            offerRow(picture)
        } else if let notice = offers.notice {
            noticeRow(notice)
        }
    }

    private func offerRow(_ picture: PreparedImage) -> some View {
        HStack(spacing: 12) {
            Image(decorative: picture.thumbnail, scale: 1)
                .resizable()
                .scaledToFit()
                .frame(width: 44, height: 44)
                .clipShape(RoundedRectangle(cornerRadius: 6))
                .accessibilityHidden(true)
            Text(ScreenshotOfferCopy.question)
                .font(.subheadline.weight(.semibold))
                .frame(maxWidth: .infinity, alignment: .leading)
            Button(ScreenshotOfferCopy.choose) { offers.choose() }
                .buttonStyle(.borderedProminent)
                .controlSize(.small)
                .frame(minHeight: 44)
            Button {
                offers.dismiss()
            } label: {
                Image(systemName: "xmark")
                    .frame(width: 44, height: 44)
                    .contentShape(Rectangle())
            }
            .accessibilityLabel(ScreenshotOfferCopy.dismiss)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 4)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 12))
        .padding(.horizontal, 8)
        .onAppear { UIAccessibility.post(notification: .announcement, argument: ScreenshotOfferCopy.announcement) }
    }

    private func noticeRow(_ notice: String) -> some View {
        HStack(spacing: 12) {
            Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.orange).accessibilityHidden(true)
            Text(notice)
                .font(.subheadline)
                .frame(maxWidth: .infinity, alignment: .leading)
            Button {
                offers.clearNotice()
            } label: {
                Image(systemName: "xmark")
                    .frame(width: 44, height: 44)
                    .contentShape(Rectangle())
            }
            .accessibilityLabel(ScreenshotOfferCopy.dismiss)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 4)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 12))
        .padding(.horizontal, 8)
    }
}
