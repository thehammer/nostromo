// Nostromo iOS — ScreenCapture.swift
//
// "This screen": the app's own window, drawn as the operator sees it, into memory. Nothing here
// touches the photo library, the pasteboard or the disk; the image goes straight to the Kit's
// picture pipeline. The keyboard lives in its own window and is not drawn. Taken by the caller
// only after the attach popover has finished dismissing, so the popover is never in the picture.

import UIKit

enum ScreenCapture {
    /// The window as it is now, at its display's scale. Nil for a window with no size. The WHOLE
    /// window: on iPad that includes the sidebar and any other pane beside the chat.
    @MainActor
    static func capture(window: UIWindow) -> CGImage? {
        let bounds = window.bounds
        guard bounds.width > 0, bounds.height > 0 else { return nil }
        let format = UIGraphicsImageRendererFormat()
        let scale = window.traitCollection.displayScale
        if scale > 0 { format.scale = scale }
        format.opaque = true
        let renderer = UIGraphicsImageRenderer(bounds: bounds, format: format)
        let image = renderer.image { _ in
            window.drawHierarchy(in: bounds, afterScreenUpdates: true)
        }
        return image.cgImage
    }
}
