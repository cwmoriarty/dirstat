fn main() {
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=../../packaging/windows/dirstat.rc");
        println!("cargo:rerun-if-changed=../../packaging/windows/dirstat.manifest");
        let _ = embed_resource::compile("../../packaging/windows/dirstat.rc", embed_resource::NONE);
    }
}
