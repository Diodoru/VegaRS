//! Gives the executable its icon and its version, that Windows and the
//! installer read.

fn main() {
    println!("cargo:rerun-if-changed=icon.ico");
    #[cfg(windows)]
    winresource::WindowsResource::new()
        .set_icon("icon.ico")
        .set("ProductName", "VegaRS")
        .set("FileDescription", "VegaRS")
        .compile()
        .expect("the resources of the executable, made by the rc.exe of the Windows SDK");
}
