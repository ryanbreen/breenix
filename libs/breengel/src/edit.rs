//! Text editing with the desktop clipboard.

use libbui::widget::dialog::{Dialog, DialogEvent};
use libbui::widget::text_field::{ClipboardRequest, TextField};
use libbui::{KeyInput, WidgetEvent};

/// A key press for a focused text field, with Command X, C, and V through the desktop
/// clipboard of `window` (the app's `Window::id`). The other keys go to
/// `TextField::key`: typing, Command and Option with the arrows and Backspace, Command A,
/// undo, and redo.
pub fn text_field_key(field: &mut TextField, input: &KeyInput<'_>, window: u64) -> WidgetEvent {
    match field.clipboard_request(input) {
        Some(ClipboardRequest::Copy) => {
            if !field.selected_text().is_empty() {
                let _ = libclipboard::set(window, field.selected_text().as_bytes());
            }
        }
        Some(ClipboardRequest::Cut) => {
            if !field.selected_text().is_empty()
                && libclipboard::set(window, field.selected_text().as_bytes()).is_ok()
            {
                field.cut_selection();
            }
        }
        Some(ClipboardRequest::Paste) => {
            if let Ok(bytes) = libclipboard::get(window) {
                field.paste(&String::from_utf8_lossy(&bytes));
            }
        }
        None => return field.key(input),
    }
    WidgetEvent::None
}

/// A key press for an open dialog, with Command X, C, and V doing the focused field's clipboard
/// work through `window`'s clipboard. The other keys go to `Dialog::key`.
pub fn dialog_key(dialog: &mut Dialog, input: &KeyInput<'_>, window: u64) -> DialogEvent {
    match dialog.focused_field_mut() {
        Some(field) if field.clipboard_request(input).is_some() => {
            text_field_key(field, input, window);
            DialogEvent::None
        }
        _ => dialog.key(input),
    }
}
