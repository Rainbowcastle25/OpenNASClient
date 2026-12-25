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

const LATER: &str = "Decide later";

/// Asks a question the user can leave open. Returns nothing if they do, or if they
/// dismiss it with Back, Escape or a tap outside.
#[cfg(not(target_os = "android"))]
pub async fn decide(
    _app: &AppHandle,
    title: &str,
    description: String,
    yes: &str,
    no: &str,
) -> Option<bool> {
    use rfd::MessageDialogResult::{Custom, No, Yes};

    let buttons = rfd::MessageButtons::YesNoCancelCustom(yes.into(), no.into(), LATER.into());
    let result = rfd::AsyncMessageDialog::new()
        .set_title(title)
        .set_level(rfd::MessageLevel::Warning)
        .set_description(description)
        .set_buttons(buttons)
        .show()
        .await;
    match result {
        // Windows shows its own Yes, No and Cancel.
        Yes => Some(true),
        No => Some(false),
        Custom(label) => answer(&label, yes, no),
        _ => None,
    }
}

#[cfg(target_os = "android")]
pub async fn decide(
    app: &AppHandle,
    title: &str,
    description: String,
    yes: &str,
    no: &str,
) -> Option<bool> {
    use tauri_plugin_dialog::{
        DialogExt, MessageDialogButtons, MessageDialogKind, MessageDialogResult,
    };

    let (send, receive) = tokio::sync::oneshot::channel();
    // The plugin reports a dismissal as the third button. With only two, it would
    // look like a no.
    app.dialog()
        .message(description)
        .title(title)
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::YesNoCancelCustom(
            yes.into(),
            no.into(),
            LATER.into(),
        ))
        .show_with_result(move |result| {
            let _ = send.send(result);
        });
    match receive.await {
        Ok(MessageDialogResult::Custom(label)) => answer(&label, yes, no),
        _ => None,
    }
}

fn answer(label: &str, yes: &str, no: &str) -> Option<bool> {
    match label {
        label if label == yes => Some(true),
        label if label == no => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_two_labelled_answers_count() {
        let answer = |label| answer(label, "Upload here", "Keep on device");
        assert_eq!(answer("Upload here"), Some(true));
        assert_eq!(answer("Keep on device"), Some(false));
        for dismissed in [LATER, "Cancel", ""] {
            assert_eq!(answer(dismissed), None);
        }
    }
}
