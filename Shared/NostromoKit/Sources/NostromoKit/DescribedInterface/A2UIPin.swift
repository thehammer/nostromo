// NostromoKit — A2UIPin.swift
//
// The A2UI revision vendored in `Shared/A2UI` (see its README), and the one place that proves the
// vendored products are linked into the apps: `makeBasicProcessor` builds a `MessageProcessor` over
// the v1.0 basic catalog. `tests/vendor_policy` checks `tag` and `revision` against
// `scripts/vendor-a2ui.sh`.

#if canImport(A2UISwiftUI)

import A2UICore
import A2UISwiftUI
import BasicCatalog
import BasicCatalogSwiftUI

public enum A2UIPin {
    public static let tag = "v0.12.0+swift"
    public static let revision = "0c08d86cc0437474d860533096a1fe127f133e71"
    public static let protocolVersion = "1.0"

    /// A processor over the basic v1.0 catalog. The processor holds `actionHandler` weakly: keep it alive.
    @MainActor
    static func makeBasicProcessor(actionHandler: any ActionHandling) -> MessageProcessor {
        MessageProcessor(
            catalogs: [BasicCatalogImplementation.makeCatalog(version: .v10)],
            actionHandler: actionHandler
        )
    }
}

#endif
