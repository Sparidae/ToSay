fn main() {
    println!("cargo:rerun-if-changed=icons/icon.ico");
    println!("cargo:rerun-if-changed=icons/tray-dark.ico");
    println!("cargo:rerun-if-changed=icons/tray-light.ico");

    #[cfg(target_os = "windows")]
    {
        let manifest_dir = std::path::PathBuf::from(
            std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"),
        );
        let tray_dark = manifest_dir
            .join("icons")
            .join("tray-dark.ico")
            .to_string_lossy()
            .replace('\\', "\\\\");
        let tray_light = manifest_dir
            .join("icons")
            .join("tray-light.ico")
            .to_string_lossy()
            .replace('\\', "\\\\");

        // Embed theme-aware pixel-snapped tray icons alongside default app icon (32512):
        // 32513 = crisp pure-white icon for dark Windows taskbar
        // 32514 = crisp dark-ink icon for light Windows taskbar
        let extra_rc = format!("32513 ICON \"{tray_dark}\"\n32514 ICON \"{tray_light}\"\n");
        let windows = tauri_build::WindowsAttributes::new().append_rc_content(extra_rc);
        tauri_build::try_build(tauri_build::Attributes::new().windows_attributes(windows))
            .expect("failed to run tauri-build");
    }

    #[cfg(not(target_os = "windows"))]
    {
        tauri_build::build();
    }
}
