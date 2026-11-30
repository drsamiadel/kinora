// The two COM exports (DllGetClassObject, DllCanUnloadNow) are looked up by name only; the
// MSVC linker asks for them to be PRIVATE (LNK4104, import-library hygiene). Nothing links
// against this DLL, so the warning is silenced.
fn main() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-cdylib-link-arg=/IGNORE:4104");
    }
}
