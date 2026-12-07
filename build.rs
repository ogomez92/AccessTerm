//! Embeds the application manifest (themed common controls, per-monitor DPI awareness) and
//! puts NVDA's controller client next to the executable, where speech looks for it.
fn main() {
    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        embed_manifest::embed_manifest(embed_manifest::new_manifest("AccessTerm.AccessTerm"))
            .expect("unable to embed manifest");
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=vendor/nvda/nvdaControllerClient.dll");

    // OUT_DIR is target/<profile>/build/<crate>-<hash>/out; the executable lives in
    // target/<profile>.
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    if let Some(profile_dir) = out.ancestors().nth(3) {
        let source = std::path::Path::new("vendor/nvda/nvdaControllerClient.dll");
        if source.exists() {
            let _ = std::fs::copy(source, profile_dir.join("nvdaControllerClient.dll"));
            let _ = std::fs::create_dir_all(profile_dir.join("examples"));
            let _ = std::fs::copy(source, profile_dir.join("examples").join("nvdaControllerClient.dll"));
            let _ = std::fs::create_dir_all(profile_dir.join("deps"));
            let _ = std::fs::copy(source, profile_dir.join("deps").join("nvdaControllerClient.dll"));
        }
    }
}
