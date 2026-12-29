//! Tauri v2 desktop shell for 0VR1D3.

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .run(tauri::generate_context!())
        .expect("error while running 0VR1D3");
}
