fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        println!("cargo:rerun-if-changed=../../packaging/windows/dirstat.rc");
        println!("cargo:rerun-if-changed=../../packaging/windows/dirstat.manifest");
        println!("cargo:rerun-if-changed=../../packaging/windows/dirstat.ico");
        embed_resource::compile("../../packaging/windows/dirstat.rc", embed_resource::NONE)
            .manifest_required()
            .unwrap();
    }
}
