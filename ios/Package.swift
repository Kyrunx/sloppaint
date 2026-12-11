// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "SlopPaintApp",
    platforms: [
        .iOS(.v16),
    ],
    products: [
        .library(
            name: "SlopPaintApp",
            targets: ["SlopPaintApp"]
        ),
    ],
    targets: [
        .binaryTarget(
            name: "AppShellFFI",
            path: "Frameworks/AppShellFFI.xcframework"
        ),
        .target(
            name: "SlopPaintApp",
            dependencies: ["AppShellFFI"],
            path: "Sources/SlopPaintApp",
            linkerSettings: [
                .linkedFramework("UIKit"),
                .linkedFramework("Metal"),
                .linkedFramework("QuartzCore"),
                .linkedFramework("CoreGraphics"),
                .linkedFramework("Foundation"),
                .linkedFramework("CoreMotion"),
                .linkedFramework("CoreHaptics"),
                .linkedFramework("CoreVideo"),
                .linkedFramework("Security"),
                .linkedFramework("SystemConfiguration"),
            ]
        ),
    ]
)
