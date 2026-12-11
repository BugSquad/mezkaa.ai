fn main() {
    // The dev Dock icon is compiled into the binary from icons/, which Cargo
    // does not watch: without this line a new icon needs a forced rebuild.
    println!("cargo:rerun-if-changed=icons");
    tauri_build::build()
}
