//! Shortcuts with Shift and a key that then types another character. gpui
//! reports the character and no Shift, on every platform: Ctrl+Shift+/ on a US
//! keyboard arrives as `ctrl-?`.

use super::default_preset_tests::with_app;
use super::{install_keybindings, rebind_keys};
use gpui::{App, KeyContext, Keystroke};
use muxel_core::{KeyBindingCfg, Settings};

/// The action muxel runs when gpui reports `typed` in `context`.
fn runs(typed: &str, context: &str, cx: &App) -> Option<String> {
    let typed = [Keystroke::parse(typed).unwrap()];
    let context = [KeyContext::parse(context).unwrap()];
    let keymap = cx.key_bindings();
    let (bindings, _) = keymap.borrow().bindings_for_input(&typed, &context);
    let action = bindings.first()?.action().name();
    Some(action.trim_start_matches("muxel::").to_string())
}

fn bound(action: &str, keystroke: &str) -> Settings {
    let mut settings = Settings::default();
    settings.keybindings.push(KeyBindingCfg {
        action: action.into(),
        keystroke: keystroke.into(),
    });
    settings
}

#[test]
fn defaults_with_shift_and_a_symbol_run_on_what_is_typed() {
    with_app(&Settings::default(), |_, _, cx| {
        install_keybindings(&Settings::default(), cx);
        for context in ["Workspace", "Terminal"] {
            // Each default, and what a US keyboard types for it.
            for (keys, typed, action) in [
                ("Ctrl+Shift+]", "ctrl-}", "FocusNext"),
                ("Ctrl+Shift+[", "ctrl-{", "FocusPrev"),
                ("Ctrl+Shift+,", "ctrl-<", "ToggleSettings"),
                ("Ctrl+Shift+/", "ctrl-?", "ShowKeys"),
            ] {
                let ran = runs(typed, context, cx);
                assert_eq!(ran.as_deref(), Some(action), "{keys} in {context}");
            }
        }
    });
}

/// The default's keys were free to record while the default did nothing.
#[test]
fn a_shortcut_recorded_on_a_defaults_keys_keeps_them() {
    with_app(&Settings::default(), |_, _, cx| {
        for own in ["ctrl-?", "ctrl-shift-/"] {
            // One action before ShowKeys in the table, and one after.
            for action in ["NewPane", "ToggleBroadcast"] {
                install_keybindings(&bound(action, own), cx);
                assert_eq!(runs("ctrl-?", "Terminal", cx).as_deref(), Some(action));
            }
        }
    });
}

#[test]
fn a_moved_shortcut_leaves_its_old_keys() {
    with_app(&Settings::default(), |_, _, cx| {
        install_keybindings(&Settings::default(), cx);
        rebind_keys(&Settings::default(), &bound("ShowKeys", "f1"), cx);
        assert_eq!(runs("f1", "Terminal", cx).as_deref(), Some("ShowKeys"));
        assert_eq!(runs("ctrl-?", "Terminal", cx), None);
    });
}

#[test]
fn passthrough_leaves_the_keys_to_the_terminal_by_either_name() {
    with_app(&Settings::default(), |_, _, cx| {
        for listed in ["ctrl-shift-/", "ctrl-?"] {
            cx.clear_key_bindings();
            let settings = Settings {
                terminal_passthrough_keys: vec![listed.into()],
                ..Settings::default()
            };
            install_keybindings(&settings, cx);
            assert_eq!(runs("ctrl-?", "Terminal", cx), None, "{listed}");
            assert_eq!(runs("ctrl-?", "Workspace", cx).as_deref(), Some("ShowKeys"));
        }
    });
}
