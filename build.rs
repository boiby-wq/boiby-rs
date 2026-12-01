// Embeds the icon + version info into the Windows .exe (mirrors export_presets.cfg).
// Note: cfg!(windows) in a build script means the *host*; the *target* must be read from
// the environment so cross-compiling (e.g. Linux -> Windows) also gets the icon.
fn main() {
    println!("cargo:rerun-if-changed=assets/boiby.ico");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/boiby.ico")
            .set("ProductName", "boiby")
            .set("FileDescription", "boiby.exe")
            .set("CompanyName", "Boiby Corporation")
            .set("LegalCopyright", "Boiby Corporation 2024")
            .set("LegalTrademarks", "boiby");
        res.compile().expect("failed to compile Windows resources");
    }
}
