fn main() {
    println!("cargo:rerun-if-changed=src/vectors.S");
    println!("cargo:rerun-if-changed=build.rs");
}
