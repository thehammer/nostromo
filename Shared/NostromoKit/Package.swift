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
        .package(url: "https://github.com/thehammer/hudson", revision: "a9c1379df5e92b95f406a8ee3ee11b34879761f1"),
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
