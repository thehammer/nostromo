// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "NostromoKit",
    platforms: [
        .iOS(.v17),
        .macOS(.v14),
    ],
    products: [
        .library(
            name: "NostromoKit",
            targets: ["NostromoKit"]
        ),
    ],
    dependencies: [
        // Hudson: the display layer Nostromo is moving onto, one piece at a time. Pinned to a
        // merge commit on its `main` (a squash would have orphaned the pin).
        .package(url: "https://github.com/thehammer/hudson", revision: "959a11897f4c0ef829aa06282701079f03ca0767"),
        // A2UI, vendored at a pinned revision: see Shared/A2UI/README.md.
        .package(path: "../A2UI"),
    ],
    targets: [
        // A few lines of Objective-C: Swift cannot catch an NSException (see ObjCExceptionGuard).
        .target(
            name: "NostromoObjCGuard",
            path: "Sources/NostromoObjCGuard"
        ),
        .target(
            name: "NostromoKit",
            dependencies: [
                "NostromoObjCGuard",
                .product(name: "Hudson", package: "hudson"),
                .product(name: "HudsonSwiftUI", package: "hudson"),
                .product(name: "A2UISwiftCore", package: "A2UI"),
                .product(name: "A2UISwiftUI", package: "A2UI"),
                .product(name: "BasicCatalog", package: "A2UI"),
                .product(name: "BasicCatalogSwiftUI", package: "A2UI"),
            ],
            path: "Sources/NostromoKit"
        ),
        .testTarget(
            name: "NostromoKitTests",
            dependencies: ["NostromoKit"],
            path: "Tests/NostromoKitTests",
            // Plan files the tests read by path (`PlanFixtures`), not SwiftPM resources.
            exclude: ["Fixtures"]
        ),
    ]
)
