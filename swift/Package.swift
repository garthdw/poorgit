// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "PoorgitApp",
    platforms: [
        .macOS(.v14),
    ],
    products: [
        .executable(name: "PoorgitApp", targets: ["PoorgitApp"]),
    ],
    targets: [
        .systemLibrary(
            name: "poorgit_ffiFFI",
            path: "Sources/PoorgitFFI"
        ),
        .executableTarget(
            name: "PoorgitApp",
            dependencies: ["poorgit_ffiFFI"],
            path: "Sources/PoorgitApp",
            swiftSettings: [
                .swiftLanguageMode(.v5),
            ],
            linkerSettings: [
                .linkedLibrary("poorgit_ffi"),
            ]
        ),
    ]
)
