//! The default shortcuts that are typed with Shift and a symbol, and what a
//! shortcut's keys do once another one is recorded on them or it moves away. gpui
//! reports the character and no Shift, on every platform: Ctrl+Shift+/ on a US
//! keyboard arrives as `ctrl-?`.

use super::default_preset_tests::with_app;
use super::{install_keybindings, rebind_keys};
use gpui::{App, KeyBinding, KeyContext, Keystroke};
use muxel_core::{KeyBindingCfg, Settings};

/// The action that runs when gpui reports `typed` in `context`.
fn runs(typed: &str, context: &str, cx: &App) -> Option<String> {
    let typed = [Keystroke::parse(typed).unwrap()];
    let context = [KeyContext::parse(context).unwrap()];
    let keymap = cx.key_bindings();
    let (bindings, _) = keymap.borrow().bindings_for_input(&typed, &context);
    let action = bindings.first()?.action().name();
    Some(action.trim_start_matches("muxel::").to_string())
}

/// Settings with `recorded`, each an action and its keys.
fn with_keys(recorded: &[(&str, &str)]) -> Settings {
    let recorded = recorded.iter().map(|(action, keystroke)| KeyBindingCfg {
        action: action.to_string(),
        keystroke: keystroke.to_string(),
    });
    Settings {
        keybindings: recorded.collect(),
        ..Settings::default()
    }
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

/// The keys were free to record while their default did nothing. Someone may also
/// have recorded the default itself, to get it working.
#[test]
fn a_recorded_shortcut_beats_a_default_on_the_same_keys() {
    with_app(&Settings::default(), |_, _, cx| {
        // One action before ShowKeys in the table, and one after.
        for action in ["NewPane", "ToggleBroadcast"] {
            let own = (action, "ctrl-?");
            for settings in [with_keys(&[own]), with_keys(&[("ShowKeys", "ctrl-?"), own])] {
                cx.clear_key_bindings();
                install_keybindings(&settings, cx);
                assert_eq!(runs("ctrl-?", "Terminal", cx).as_deref(), Some(action));
            }
        }
    });
}

#[test]
fn a_moved_shortcut_gives_its_keys_back() {
    with_app(&Settings::default(), |_, _, cx| {
        cx.clear_key_bindings();
        // The text field's own, bound before muxel's.
        let undo = gpui_component::input::Undo;
        cx.bind_keys([KeyBinding::new("ctrl-z", undo, Some("Input"))]);
        let undo = runs("ctrl-z", "Input", cx);
        assert!(undo.is_some());

        let taken = with_keys(&[("UndoClose", "ctrl-z")]);
        install_keybindings(&taken, cx);
        rebind_keys(&taken, &with_keys(&[("UndoClose", "f1")]), cx);
        assert_eq!(runs("ctrl-z", "Input", cx), undo);
        assert_eq!(runs("ctrl-z", "Workspace", cx), None);
        assert_eq!(runs("f1", "Input", cx).as_deref(), Some("UndoClose"));

        // And it can come back.
        rebind_keys(&with_keys(&[("UndoClose", "f1")]), &taken, cx);
        assert_eq!(
            runs("ctrl-z", "Workspace", cx).as_deref(),
            Some("UndoClose")
        );
    });
}

#[test]
fn passthrough_leaves_a_symbol_to_the_terminal() {
    with_app(&Settings::default(), |_, _, cx| {
        cx.clear_key_bindings();
        let settings = Settings {
            terminal_passthrough_keys: vec!["ctrl-?".into()],
            ..Settings::default()
        };
        install_keybindings(&settings, cx);
        assert_eq!(runs("ctrl-?", "Terminal", cx), None);
        assert_eq!(runs("ctrl-?", "Workspace", cx).as_deref(), Some("ShowKeys"));
    });
}
