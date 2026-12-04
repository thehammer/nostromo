// swift-tools-version: 6.1
// Vendored; never edit files under a2ui/ or swift-json-schema/. Regenerate with
// scripts/vendor-a2ui.sh. See README.md for provenance, pins and the pin-bump procedure.
import PackageDescription

let package = Package(
    name: "A2UI",
    platforms: [
        .iOS(.v17),
        .macOS(.v14),
    ],
    products: [
        .library(name: "A2UISwiftCore", targets: ["A2UIJSON", "A2UICore"]),
        .library(name: "A2UISwiftUI", targets: ["A2UISwiftUI"]),
        .library(name: "BasicCatalog", targets: ["BasicCatalog"]),
        .library(name: "BasicCatalogSwiftUI", targets: ["BasicCatalogSwiftUI"]),
    ],
    dependencies: [
        // OrderedCollections, used by the vendored swift-json-schema and A2UI targets. Pinned
        // exactly: 1.3+ needs tools 6.2+ and enables experimental compiler features.
        .package(url: "https://github.com/apple/swift-collections", exact: "1.2.1"),
    ],
    targets: [
        .target(
            name: "OrderedJSON",
            dependencies: [.product(name: "OrderedCollections", package: "swift-collections")],
            path: "swift-json-schema/Sources/OrderedJSON"
        ),
        .target(
            name: "JSONSchema",
            dependencies: [
                "OrderedJSON",
                .product(name: "OrderedCollections", package: "swift-collections"),
            ],
            path: "swift-json-schema/Sources/JSONSchema",
            resources: [.process("Resources")]
        ),
        .target(
            name: "A2UIJSON",
            dependencies: ["JSONSchema", "OrderedJSON"],
            path: "a2ui/swift/core/Sources/A2UIJSON"
        ),
        .target(
            name: "A2UICore",
            dependencies: [
                "A2UIJSON", "JSONSchema", "OrderedJSON",
                .product(name: "OrderedCollections", package: "swift-collections"),
            ],
            path: "a2ui/swift/core/Sources/A2UICore"
        ),
        .target(
            name: "BasicCatalog",
            dependencies: [
                "A2UICore", "JSONSchema", "OrderedJSON",
                .product(name: "OrderedCollections", package: "swift-collections"),
            ],
            path: "a2ui/swift/core/Sources/BasicCatalog",
            resources: [.process("Resources")]
        ),
        .target(
            name: "A2UISwiftUI",
            dependencies: ["A2UICore"],
            path: "a2ui/swift/swiftui/Sources/A2UISwiftUI"
        ),
        .target(
            name: "BasicCatalogSwiftUI",
            dependencies: ["A2UICore", "A2UISwiftUI", "BasicCatalog", "OrderedJSON"],
            path: "a2ui/swift/swiftui/Sources/BasicCatalog",
            linkerSettings: [.linkedFramework("AVKit")]
        ),
    ]
)
