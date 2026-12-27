//! What has the keyboard once the palette or Find in project closes, and once a
//! pane has started.

use super::diff_refresh_tests::{Main, with_app};
use super::{Instance, MuxelApp, OpenFocus, PaletteCommand, ResourceOrigin, SearchItem};
use gpui::{Context, FocusHandle, Focusable as _, Modifiers, TestAppContext, Window, point, px};
use muxel_core::{PaneNode, SplitDirection, Workspace, split};
use std::time::{Duration, Instant};
use uuid::Uuid;

const PALETTES: [fn(&mut MuxelApp, &mut Window, &mut Context<MuxelApp>); 2] =
    [MuxelApp::open_search_palette, MuxelApp::open_find_panel];

fn focused(cx: &mut TestAppContext, main: &Main) -> Option<FocusHandle> {
    cx.run_until_parked();
    main.update(cx, |_, window, cx| window.focused(cx))
}

/// Open the project's file in a pane. Gives the pane and its keyboard.
fn open_file(cx: &mut TestAppContext, main: &Main, pid: Uuid) -> (Uuid, FocusHandle) {
    let iid = main.update(cx, |app, window, cx| {
        let file = app
            .workspace
            .project(pid)
            .unwrap()
            .root_path
            .join("notes.txt");
        let near = ResourceOrigin::Chrome { near: None };
        app.open_editor_at(pid, Some(file), near, OpenFocus::Focus, window, cx)
            .unwrap()
    });
    let keyboard = focused(cx, main).unwrap();
    let in_pane = main.update(cx, |app, window, cx| app.pane_with_keyboard(window, cx));
    assert_eq!(in_pane, Some(iid));
    (iid, keyboard)
}

#[test]
fn a_closed_palette_gives_the_keyboard_back() {
    with_app(|cx, main, fx| {
        let (iid, pane) = open_file(cx, main, fx.pid);
        let find = if cfg!(target_os = "macos") {
            "cmd-f"
        } else {
            "ctrl-f"
        };
        cx.simulate_keystrokes(main.window.into(), find);
        let bar = focused(cx, main).unwrap();
        assert_ne!(bar, pane);
        let root = main.update(cx, |app, _, _| app.focus_handle.clone());
        for open in PALETTES {
            for (before, after) in [(&pane, &pane), (&bar, &bar), (&root, &pane)] {
                for click in [false, true] {
                    main.update(cx, |_, window, cx| window.focus(before, cx));
                    cx.run_until_parked();
                    main.update(cx, open);
                    assert_ne!(focused(cx, main).as_ref(), Some(before));
                    if click {
                        let beside = point(px(5.0), px(300.0));
                        let mut cx = gpui::VisualTestContext::from_window(main.window.into(), cx);
                        cx.simulate_click(beside, Modifiers::default());
                    } else {
                        cx.simulate_keystrokes(main.window.into(), "escape");
                    }
                    main.update(cx, |app, _, _| {
                        assert!(!app.show_search_palette && !app.show_find_panel);
                        assert_eq!(app.active_instance, Some(iid));
                    });
                    assert_eq!(focused(cx, main).as_ref(), Some(after), "click: {click}");
                }
            }
        }
    });
}

#[test]
fn what_is_picked_finds_the_keyboard_back_in_the_pane() {
    with_app(|cx, main, fx| {
        let (first, pane) = open_file(cx, main, fx.pid);
        let other = fx.a.path().join("other.txt");
        std::fs::write(&other, "other\n").unwrap();
        let mut pick = |item| {
            main.update(cx, |app, window, cx| app.open_search_palette(window, cx));
            cx.run_until_parked();
            main.update(cx, |app, window, cx| {
                app.activate_search_item(item, window, cx)
            });
            let now = focused(cx, main);
            let in_pane = main.update(cx, |app, window, cx| {
                let in_pane = app.pane_with_keyboard(window, cx);
                assert_eq!(app.active_instance, in_pane);
                in_pane
            });
            (now, in_pane)
        };
        let command = SearchItem::RunCommand(PaletteCommand::ToggleSidebar);
        assert_eq!(pick(command), (Some(pane), Some(first)));
        // This one takes it on.
        let (_, opened) = pick(SearchItem::OpenFile(other));
        assert!(opened.is_some_and(|iid| iid != first));
    });
}

/// The later one covers the first, and closes back to it.
#[test]
fn find_over_the_palette_closes_back_to_it() {
    with_app(|cx, main, fx| {
        let (_, pane) = open_file(cx, main, fx.pid);
        for open in PALETTES {
            main.update(cx, open);
            cx.run_until_parked();
        }
        cx.simulate_keystrokes(main.window.into(), "escape");
        let field = main.update(cx, |app, _, cx| {
            assert!(app.show_search_palette && !app.show_find_panel);
            app.search_input.read(cx).focus_handle(cx)
        });
        assert_eq!(focused(cx, main), Some(field));
        cx.simulate_keystrokes(main.window.into(), "escape");
        main.update(cx, |app, _, _| assert!(!app.show_search_palette));
        assert_eq!(focused(cx, main), Some(pane));
    });
}

/// A first start: the list of workspaces, with one in it, which is empty.
fn show_workspaces(cx: &mut TestAppContext, main: &Main) {
    cx.update(|cx| super::install_keybindings(&muxel_core::Settings::default(), cx));
    main.update(cx, |app, _, cx| {
        app.workspace = Workspace::default();
        app.current_workspace = None;
        app.show_workspace_selector = true;
        cx.notify();
    });
    cx.run_until_parked();
}

fn click_the_workspace(cx: &mut TestAppContext, main: &Main) {
    let mut window = gpui::VisualTestContext::from_window(main.window.into(), cx);
    let list = window.debug_bounds("workspaces-list").unwrap();
    let first = point(list.center().x, list.top() + px(15.0));
    window.simulate_click(first, Modifiers::default());
}

/// Press the palette's shortcut in the empty workspace. Whether you type in the palette then.
fn palette_opens(cx: &mut TestAppContext, main: &Main) -> bool {
    main.update(cx, |app, _, _| {
        assert!(!app.show_workspace_selector, "no workspace was opened");
        assert!(app.workspace.projects.is_empty());
    });
    cx.simulate_keystrokes(main.window.into(), "ctrl-shift-p");
    let now = focused(cx, main);
    main.update(cx, |app, _, cx| {
        app.show_search_palette && now == Some(app.search_input.read(cx).focus_handle(cx))
    })
}

#[test]
fn shortcuts_work_in_an_empty_workspace_you_have_just_clicked() {
    with_app(|cx, main, _| {
        show_workspaces(cx, main);
        click_the_workspace(cx, main);
        assert!(palette_opens(cx, main));
    });
}

/// The field for the name has the keyboard until it goes with the list.
#[test]
fn shortcuts_work_in_a_new_workspace_you_have_just_named() {
    with_app(|cx, main, _| {
        show_workspaces(cx, main);
        main.update(cx, |app, window, cx| {
            let field = app.workspace_name_input.read(cx).focus_handle(cx);
            window.focus(&field, cx);
        });
        cx.simulate_input(main.window.into(), "work");
        cx.simulate_keystrokes(main.window.into(), "enter");
        assert!(palette_opens(cx, main));
    });
}

/// Click an empty workspace that something is open over, whose buttons don't take the
/// keyboard. Tab and Enter press nothing behind it, and the shortcuts work once it has gone.
fn shortcuts_wait_for(
    open: fn(&mut MuxelApp, &mut Window, &mut Context<MuxelApp>),
    close: fn(&mut MuxelApp),
) {
    with_app(|cx, main, _| {
        show_workspaces(cx, main);
        main.update(cx, open);
        click_the_workspace(cx, main);
        for keys in ["tab", "enter", "ctrl-shift-p"] {
            cx.simulate_keystrokes(main.window.into(), keys);
            assert_eq!(focused(cx, main), None, "after {keys}");
        }
        main.update(cx, |app, _, cx| {
            assert!(!app.show_search_palette);
            close(app);
            cx.notify();
        });
        cx.run_until_parked();
        assert!(palette_opens(cx, main));
    });
}

#[test]
fn shortcuts_in_an_empty_workspace_wait_for_a_dialog_over_it() {
    shortcuts_wait_for(
        |app, _, _| app.show_update_modal = true,
        |app| app.show_update_modal = false,
    );
}

/// On a first start without tmux.
#[cfg(target_os = "linux")]
#[test]
fn shortcuts_in_an_empty_workspace_wait_for_the_offer_to_install_tmux() {
    shortcuts_wait_for(
        |app, window, cx| {
            app.tmux_install = MuxelApp::new_tmux_install(window, cx);
            assert!(app.tmux_install_shown());
        },
        |app| app.tmux_install = None,
    );
}

/// Any pane of a project that is being restored can be clicked meanwhile.
#[test]
fn a_restored_pane_that_was_clicked_has_the_keyboard_once_it_started() {
    for clicked in [0, 1] {
        with_app(|cx, main, fx| {
            let panes = main.update(cx, |app, window, cx| {
                app.use_tmux = false;
                let panes = [(); 2].map(|()| {
                    let mut waits = Instance::shell(fx.pid);
                    let (program, args): (_, &[&str]) = if cfg!(windows) {
                        ("cmd.exe", &["/d", "/q", "/c", "more"])
                    } else {
                        ("/bin/cat", &[])
                    };
                    waits.program = Some(program.into());
                    waits.args = args.iter().map(|arg| arg.to_string()).collect();
                    let iid = waits.id;
                    app.workspace.add_instance(waits);
                    iid
                });
                let layout = &mut app.workspace.project_mut(fx.pid).unwrap().layout;
                *layout = Some(PaneNode::leaf(panes[0]));
                assert!(split(
                    layout,
                    panes[0],
                    SplitDirection::Horizontal,
                    panes[1]
                ));
                app.focus_instance(panes[0], window, cx);
                app.ensure_project_terminals_deferred(fx.pid, window, cx);
                app.focus_instance_from_pointer(panes[clicked], window, cx);
                assert!(app.terminals.is_empty(), "too late to tell");
                panes
            });
            let deadline = Instant::now() + Duration::from_secs(30);
            while main.update(cx, |app, _, _| app.terminals.len()) < 2 {
                assert!(Instant::now() < deadline, "the panes didn't start");
                cx.executor().advance_clock(Duration::from_millis(50));
                cx.run_until_parked();
                std::thread::sleep(Duration::from_millis(5));
            }
            cx.run_until_parked();
            main.update(cx, |app, window, cx| {
                assert_eq!(app.active_instance, Some(panes[clicked]));
                let has_it = app.pane_with_keyboard(window, cx);
                assert_eq!(has_it, Some(panes[clicked]), "clicked {clicked}");
                for view in app.terminals.values() {
                    view.read(cx).session().kill();
                }
            });
        });
    }
}
