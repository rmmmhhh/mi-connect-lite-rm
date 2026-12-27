// swift-tools-version: 6.0

import Foundation
import PackageDescription

let packageDir = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
let repoRoot = packageDir.deletingLastPathComponent().deletingLastPathComponent()
let rustLibDir: String = {
    if let override = ProcessInfo.processInfo.environment["MC_FFI_LIB_DIR"],
       !override.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    {
        return override
    }
    #if arch(x86_64)
    let hostTripleDir = repoRoot.appendingPathComponent("target/x86_64-apple-darwin/release").path
    #else
    let hostTripleDir = repoRoot.appendingPathComponent("target/aarch64-apple-darwin/release").path
    #endif
    let rustReleaseDir = repoRoot.appendingPathComponent("target/release").path
    let rustDebugDir = repoRoot.appendingPathComponent("target/debug").path
    for candidate in [hostTripleDir, rustReleaseDir, rustDebugDir] {
        if FileManager.default.fileExists(atPath: candidate + "/libmc_ffi.dylib")
            || FileManager.default.fileExists(atPath: candidate + "/libmc_ffi.a")
        {
            return candidate
        }
    }
    return rustReleaseDir
}()

let package = Package(
    name: "MiConnectLite",
    platforms: [
        .macOS(.v14),
    ],
    products: [
        .library(name: "MiConnectCore", targets: ["MiConnectCore"]),
        .library(name: "MiConnectMirrorKit", targets: ["MiConnectMirrorKit"]),
        .executable(name: "MiConnectLite", targets: ["MiConnectLite"]),
        .executable(name: "MiConnectMirror", targets: ["MiConnectMirror"]),
    ],
    targets: [
        .target(
            name: "CMiConnectFFI",
            path: "Sources/CMiConnectFFI",
            publicHeadersPath: "include"
        ),
        .target(
            name: "MiConnectCore",
            dependencies: ["CMiConnectFFI"],
            path: "Sources/MiConnectCore",
            linkerSettings: [
                .unsafeFlags([
                    "-L\(rustLibDir)",
                    "-lmc_ffi",
                    "-Xlinker", "-rpath", "-Xlinker", "@executable_path/../Frameworks",
                    "-Xlinker", "-rpath", "-Xlinker", rustLibDir,
                    "-Xlinker", "-dead_strip",
                ]),
                .linkedLibrary("resolv"),
                .linkedFramework("Security"),
                .linkedFramework("CoreFoundation"),
                .linkedFramework("SystemConfiguration"),
                .linkedFramework("AppKit"),
                .linkedFramework("CoreImage"),
                .linkedFramework("CoreBluetooth"),
                .linkedFramework("LocalAuthentication"),
                .linkedFramework("UserNotifications"),
            ]
        ),
        .target(
            name: "MiConnectMirrorKit",
            dependencies: ["MiConnectCore"],
            path: "Sources/MiConnectMirrorKit",
            linkerSettings: [
                .linkedFramework("AppKit"),
                .linkedFramework("AVFoundation"),
                .linkedFramework("CoreImage"),
                .linkedFramework("CoreMedia"),
                .linkedFramework("CoreMediaIO"),
                .linkedFramework("CoreVideo"),
                .linkedFramework("VideoToolbox"),
            ]
        ),
        .executableTarget(
            name: "MiConnectLite",
            dependencies: ["MiConnectCore"],
            path: "Sources/MiConnectLite"
        ),
        .executableTarget(
            name: "MiConnectMirror",
            dependencies: ["MiConnectCore", "MiConnectMirrorKit"],
            path: "Sources/MiConnectMirror"
        ),
        .testTarget(
            name: "MiConnectLiteTests",
            dependencies: ["MiConnectCore", "MiConnectMirrorKit"],
            path: "Tests/MiConnectLiteTests"
        ),
    ]
)
