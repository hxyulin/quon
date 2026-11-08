fn main() {
    let path = std::env::var("GENERATED").expect("tracked generator output");
    let message = std::fs::read_to_string(path).expect("read generator output");
    // Deliberately track only the path through Cargo: Quon's explicit file input
    // must invalidate this build when the contents change at the same path.
    println!("cargo::rerun-if-env-changed=GENERATED");
    println!("cargo::rustc-env=BUILD_MESSAGE={}", message.trim());
}
