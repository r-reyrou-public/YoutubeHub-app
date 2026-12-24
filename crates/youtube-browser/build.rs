fn main() {
    // Keep cargo test working without elevated manifest (per Windows native rules).
    println!("cargo:rerun-if-changed=build.rs");
}
