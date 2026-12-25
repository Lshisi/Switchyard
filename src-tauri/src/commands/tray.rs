//! System tray popover window & quick-refresh Tauri commands.

use tauri::AppHandle;

use super::refresh_all_quotas_for_tray;

#[tauri::command]
pub fn open_main_window(app: AppHandle) {
    #[cfg(desktop)]
    crate::show_main_window(&app);
}

#[tauri::command]
pub fn hide_tray_popover(app: AppHandle) {
    #[cfg(desktop)]
    crate::hide_tray_popover_window(&app);
}

#[tauri::command]
pub fn resize_tray_popover(app: AppHandle, height: f64) {
    #[cfg(desktop)]
    crate::resize_tray_popover_window(&app, height);
}

#[tauri::command]
pub async fn refresh_tray_quotas_now(app: AppHandle) {
    refresh_all_quotas_for_tray(&app).await;
    crate::refresh_tray_menu(&app);
}
