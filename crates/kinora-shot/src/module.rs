//! Shell-thread module: the screenshot / colour-picker hotkeys and the "Screenshots" Settings page.

use kinora_shell_core::hotkeys::{self, HotkeyId};
use kinora_shell_core::settings::{self, button, choice, header, hotkey, note, slider, toggle};
use kinora_shell_core::Module;

use crate::{keys, ocr, Mode, DEFAULT_HOTKEY, PAGE};

/// Hotkeys + Settings page.
#[derive(Default)]
pub struct ShotModule {
    binds: Vec<HotkeyId>,
}

fn page() {
    settings::page(
        PAGE,
        "\u{E722}",
        47,
        vec![
            header("Shortcuts"),
            hotkey(keys::HOTKEY, "Take a screenshot", DEFAULT_HOTKEY).hint("Win+Shift+S stays with the Windows Snipping Tool."),
            hotkey(keys::PICKER_HOTKEY, "Pick a colour from the screen", ""),
            header("After capture"),
            choice(keys::AFTER, "After selecting an area", &["Open the editor", "Copy to clipboard", "Save and copy"], 0),
            choice(keys::FORMAT, "File format", &["PNG", "JPG"], 0),
            slider(keys::JPG_QUALITY, "JPG quality", 50.0, 100.0, 1.0, 90.0).unit("%").visible_if(|| settings::get_int(keys::FORMAT, 0) == 1),
            kinora_shell_core::settings::folder(keys::FOLDER, "Save folder", "Your images folder (Settings → General)"),
            toggle(keys::MAGNIFIER, "Show the magnifier and pixel colour while selecting", true),
            header("Text recognition (OCR)"),
            choice(keys::OCR_LANG, "OCR language", &["Automatic (Arabic + English)", "Arabic", "English"], 0),
            note(ocr::ARABIC_HELP).visible_if(|| !ocr::arabic_installed()),
            header("Colour picker"),
            choice(keys::PICKER_FORMAT, "Copy colours as", &["HEX", "RGB", "HSL"], 0),
            button("Clear colour history", crate::color::clear_history),
        ],
    );
}

impl Module for ShotModule {
    fn id(&self) -> &'static str {
        "shot"
    }

    fn start(&mut self) {
        page();
        self.binds.push(hotkeys::bind(keys::HOTKEY, DEFAULT_HOTKEY, || crate::request(Mode::Shot, 0)));
        self.binds.push(hotkeys::bind(keys::PICKER_HOTKEY, "", || crate::request(Mode::Picker, 0)));
    }

    fn on_setting(&mut self, key: &str) {
        // The core re-reads bindings only for keys containing ".hotkey".
        if key == keys::PICKER_HOTKEY {
            hotkeys::reload();
        }
    }

    fn stop(&mut self) {
        for id in self.binds.drain(..) {
            hotkeys::unbind(id);
        }
    }
}
