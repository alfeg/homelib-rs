fn main() {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    // Does nothing when the target is not Windows.
    embed_resource::compile("assets/app.rc", embed_resource::NONE).manifest_optional().unwrap();
}
