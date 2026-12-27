fn main() {
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=assets/steamy-injector.ico");
        println!("cargo:rerun-if-changed=THIRD_PARTY_NOTICES.md");
        println!("cargo:rerun-if-changed=LICENSE");
        winres::WindowsResource::new()
            .set_icon("assets/steamy-injector.ico")
            .append_rc_content(r#"THIRD_PARTY_NOTICES RCDATA "THIRD_PARTY_NOTICES.md""#)
            .append_rc_content(r#"PROJECT_LICENSE RCDATA "LICENSE""#)
            .set("FileDescription", "Steamy Injector")
            .set("ProductName", "Steamy Injector")
            .set("OriginalFilename", "steamy-injector.exe")
            .compile()
            .expect("Failed to embed Windows resources");
    }
}
