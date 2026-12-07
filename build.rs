fn main() {
    println!("cargo:rerun-if-changed=native/macos_bridge.m");
    println!("cargo:rerun-if-changed=native/macos_bridge.h");
    println!("cargo:rerun-if-changed=shaders/split.metal");
    println!("cargo:rerun-if-changed=assets/gliff.icns");

    #[cfg(target_os = "macos")]
    {
        cc::Build::new()
            .file("native/macos_bridge.m")
            .include("native")
            .flag("-fobjc-arc")
            .flag("-mmacosx-version-min=12.3")
            .flag("-Wall")
            .flag("-Wextra")
            .flag("-Wno-unused-parameter")
            .compile("gliff_osx_bridge");

        for fw in [
            "ScreenCaptureKit",
            "VideoToolbox",
            "CoreMedia",
            "CoreVideo",
            "IOSurface",
            "Metal",
            "CoreGraphics",
            "ApplicationServices",
            "AppKit",
            "Foundation",
            "CoreFoundation",
        ] {
            println!("cargo:rustc-link-lib=framework={fw}");
        }
    }
}
