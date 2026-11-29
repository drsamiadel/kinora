//! The one-line query field shared by the search popup and the Quran page.

use crate::text_edit::{self, Buffer, KeyResult};
use gpui::*;

/// Apply a key press to a one-line query on the app-wide editing model ([`text_edit`]): typing
/// (incl. Arabic, Space), selection (Shift+arrows, Ctrl+A), Backspace / Delete (Ctrl = word),
/// Ctrl+C / X / V. Navigation keys the owner uses (Up / Down, Enter, Esc…) must be matched
/// before calling this.
pub(crate) fn edit_query(q: &mut Buffer, ks: &Keystroke, cx: &mut App) -> KeyResult {
    match text_edit::apply_key(q, ks, false, true, cx) {
        // Enter / Esc belong to the owner.
        KeyResult::Submit | KeyResult::Cancel => KeyResult::Ignored,
        r => r,
    }
}

/// The look of a search field (the text is edited by the owner's key handler): the shared
/// search box — full width, placeholder hidden as soon as the field is focused.
pub(crate) fn query_field(query: &Buffer, placeholder: &str, focused: bool) -> Div {
    text_edit::search_line(query, placeholder, focused)
}
