fn main() {
    #[cfg(feature = "desktop")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=src/bin/snowrc/video_mf.cpp");
        cc::Build::new()
            .cpp(true)
            .flag_if_supported("/std:c++17")
            .file("src/bin/snowrc/video_mf.cpp")
            .compile("snowrc_video");
        for lib in [
            "opengl32",
            "d3d11",
            "gdi32",
            "dxgi",
            "mfplat",
            "mfuuid",
            "ole32",
            "oleaut32",
            "wmcodecdspuuid",
        ] {
            println!("cargo:rustc-link-lib={lib}");
        }
        println!("cargo:rerun-if-changed=installer/snowrc.rc");
        println!("cargo:rerun-if-changed=installer/assets/icon.ico");
        embed_resource::compile_for("installer/snowrc.rc", ["snowrc"], embed_resource::NONE)
            .manifest_required()
            .expect("compile SnowRC executable icon");
    }
}
