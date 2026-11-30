fn main() {
    #[cfg(feature = "desktop")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=installer/snowrc.rc");
        println!("cargo:rerun-if-changed=installer/assets/icon.ico");
        embed_resource::compile_for("installer/snowrc.rc", ["snowrc"], embed_resource::NONE)
            .manifest_required()
            .expect("compile SnowRC executable icon");
    }
}
