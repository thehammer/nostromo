// Nostromo iOS — WindowProbe.swift
//
// Finds the UIWindow a SwiftUI view is in (so "This screen" captures the right window on an iPad with
// several). A UIKit view only to read `window`: it is empty, takes no touches and never becomes first
// responder, so it is not a pane to resign anything for (see the platform-view allowlist in
// `tests/ios_policy/test_ios_view_policy.py`).

import SwiftUI
import UIKit

/// The window the composer is in, found through a probe view (so it is right on iPad with several windows).
final class WindowBox {
    weak var window: UIWindow?
}

struct WindowProbe: UIViewRepresentable {
    let box: WindowBox

    func makeUIView(context: Context) -> ProbeView {
        let view = ProbeView()
        view.isUserInteractionEnabled = false
        view.box = box
        return view
    }

    func updateUIView(_ view: ProbeView, context: Context) { view.box = box }

    final class ProbeView: UIView {
        var box: WindowBox?
        override func didMoveToWindow() {
            super.didMoveToWindow()
            box?.window = window
        }
    }
}
