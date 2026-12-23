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
    targets: [
        .systemLibrary(
            name: "poorgit_ffiFFI",
            path: "Sources/PoorgitFFI"
        ),
        .target(
            name: "PoorgitBindings",
            dependencies: ["poorgit_ffiFFI"],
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
        .testTarget(
            name: "PoorgitBindingsTests",
            dependencies: ["PoorgitBindings"]
        ),
    ]
)

// Linux has no SwiftUI. CI builds and tests the bindings there, as it has no Mac.
#if os(macOS)
package.products.append(.executable(name: "PoorgitApp", targets: ["PoorgitApp"]))
package.targets.append(
    .executableTarget(
        name: "PoorgitApp",
        dependencies: ["PoorgitBindings"],
        swiftSettings: [
            .swiftLanguageMode(.v5),
        ]
    )
)
#endif
