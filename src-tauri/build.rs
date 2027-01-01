fn main() {
    // Stable Cargo profiles cannot generate path remaps from the current user's home directory.
    if std::env::var("PROFILE").as_deref() == Ok("release")
        && !std::env::var("CARGO_ENCODED_RUSTFLAGS")
            .unwrap_or_default()
            .contains("--remap-path-prefix=")
    {
        println!("cargo:warning=Local paths may be embedded. Use npm run build before distributing DiskPaw.");
    }
    tauri_build::build()
}
