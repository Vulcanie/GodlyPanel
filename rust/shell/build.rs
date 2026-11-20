fn main() {
    // Only these commands may be called from the panel's page (the page is a remote http://127.0.0.1 origin).
    let commands = &[
        "app_info",
        "open_data_folder",
        "pick_folder",
        "pick_file",
        "open_folder",
        "restart_api",
        "api_state",
    ];
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(commands)),
    )
    .expect("tauri build");
}
