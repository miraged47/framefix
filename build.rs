// Yalnızca çapraz derleme (Linux → macOS) için: ek bağlayıcı argümanları.
// Normal derlemede hiçbir etkisi yoktur.
fn main() {
    println!("cargo:rerun-if-env-changed=FRAMEFIX_EXTRA_LINK_ARGS");
    if let Ok(v) = std::env::var("FRAMEFIX_EXTRA_LINK_ARGS") {
        for a in v.split_whitespace() {
            println!("cargo:rustc-link-arg-bins={a}");
        }
    }
}
