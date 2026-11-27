fn main() {
    #[cfg(windows)]
    {
        if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
            return;
        }
        let pkg_version = env!("CARGO_PKG_VERSION");
        let mut resource = winresource::WindowsResource::new();
        resource.set("ProductName", "ZaloRust");
        resource.set("FileDescription", "Zalo Desktop Client (Rust)");
        resource.set("OriginalFilename", "ZaloRust.exe");
        resource.set("InternalName", "ZaloRust");
        resource.set("CompanyName", "PhamTriHien");
        resource.set("LegalCopyright", "Copyright (c) 2026 PhamTriHien");
        resource.set("FileVersion", pkg_version);
        resource.set("ProductVersion", pkg_version);
        resource.set_icon("assets/zalo_rust.ico");
        resource.set_manifest_file("windows.manifest");
        resource
            .compile()
            .expect("Windows resources could not be compiled");
    }
}
