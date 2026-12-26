fn main() {
    // Keep cargo test working without elevated manifest (per Windows native rules).
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    // エクスプローラー・タスクバー用の exe アイコン
    #[cfg(windows)]
    winresource::WindowsResource::new()
        .set_icon("assets/icon.ico")
        .compile()
        .expect("アイコンの埋め込みに失敗しました");
}
