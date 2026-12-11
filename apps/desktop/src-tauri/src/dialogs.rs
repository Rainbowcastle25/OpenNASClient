use tauri::AppHandle;

#[cfg(not(target_os = "android"))]
pub async fn confirm(_app: &AppHandle, title: &str, description: String) -> bool {
    rfd::AsyncMessageDialog::new()
        .set_title(title)
        .set_level(rfd::MessageLevel::Warning)
        .set_description(description)
        .set_buttons(rfd::MessageButtons::YesNo)
        .show()
        .await
        == rfd::MessageDialogResult::Yes
}

#[cfg(target_os = "android")]
pub async fn confirm(app: &AppHandle, title: &str, description: String) -> bool {
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

    let (send, receive) = tokio::sync::oneshot::channel();
    app.dialog()
        .message(description)
        .title(title)
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancel)
        .show(move |confirmed| {
            let _ = send.send(confirmed);
        });
    receive.await.unwrap_or(false)
}
