//! Windows: embed the app icon and version info in the executables, so
//! Explorer, the taskbar and the Start menu show InputLink's icon.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../packaging/icons/inputlink.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("../../packaging/icons/inputlink.ico")
        .set("ProductName", "InputLink")
        .set("FileDescription", "InputLink")
        .set("CompanyName", "InputLink")
        .set("LegalCopyright", "MIT OR Apache-2.0");
    // Cross-checks from Linux (clippy --target) have no resource compiler:
    // the icon is cosmetic, so warn instead of failing the build.
    if let Err(e) = res.compile() {
        println!("cargo:warning=sin ícono en el .exe: {e}");
    }
}
