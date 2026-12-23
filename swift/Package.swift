// swift-tools-version: 6.0
import Foundation
import PackageDescription

/// Where `cargo build -p poorgit-ffi` puts the library, found at link time and at run time.
let ffiLibraryDir = URL(fileURLWithPath: #filePath)
    .deletingLastPathComponent()
    .appendingPathComponent("../target/debug")
    .standardizedFileURL.path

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
                .unsafeFlags(["-L", ffiLibraryDir, "-Xlinker", "-rpath", "-Xlinker", ffiLibraryDir]),
            ]
        ),
        .testTarget(
            name: "PoorgitAppTests",
            dependencies: ["PoorgitApp"],
            swiftSettings: [
                .swiftLanguageMode(.v5),
            ]
        ),
    ]
)
