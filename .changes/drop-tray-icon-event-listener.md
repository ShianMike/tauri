---
"tauri": patch:bug
---

Drop `TrayIconBuilder::on_tray_icon_event` and `TrayIcon::on_tray_icon_event` listeners when the owning `TrayIcon` is dropped, and avoid holding the tray event-listener mutex across handler invocation.
