fn main() {
    println!("cargo:rustc-link-lib=mpv");
    println!("cargo:rerun-if-changed=build.rs");
}
