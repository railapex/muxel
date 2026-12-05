use super::{
    MainView, MainWindow, MuxelApp, PaletteCommand, PaneNode, SearchItem, TestAppContext, Uuid,
    choose_arrange, click_arrange_undo, group, live_terminal, pane, project, saved_arrange_layout,
    secondary_window, with_app_in_root,
};
use crate::app::control_api::SUBMIT_DELAY_MS;
use crate::workflow_engine::{Host as _, StepSpawn, Ticket};
use gpui::{AnyWindowHandle, VisualTestContext};
use muxel_core::{AgentPreset, Instance, add_tab, workflow::run::StepKind};
use std::time::Duration;

fn install_palette_binding(cx: &mut TestAppContext) {
    cx.update(|cx| crate::app::install_keybindings(&muxel_core::Settings::default(), cx));
}

fn open_palette_with_shortcut(
    cx: &mut TestAppContext,
    main: &impl MainWindow,
    window: AnyWindowHandle,
) {
    if window.window_id() == main.handle().window_id() {
        main.update_app(cx, |app, window, cx| window.focus(&app.focus_handle, cx));
    }
    cx.run_until_parked();
    cx.simulate_keystrokes(window, "ctrl-shift-p");
    cx.run_until_parked();
    main.read_app(cx, |app, _| {
        assert!(
            app.show_search_palette,
            "the search shortcut should open the palette"
        );
    });
}

fn offers_arrange(app: &MuxelApp) -> bool {
    app.search_results
        .iter()
        .any(|item| matches!(item, SearchItem::RunCommand(PaletteCommand::ArrangeProject)))
}

#[test]
fn an_empty_project_does_not_offer_arrange_or_show_a_notice() {
    with_app_in_root(|cx, main| {
        let pid = project(cx, main.clone(), "empty");
        main.update_app(cx, |app, window, cx| {
            app.open_search_palette(window, cx);
            assert!(!offers_arrange(app));
            app.arrange_project(pid, window, cx);
            assert!(!app.arrange_notices.contains_key(&pid));
        });
    });
}

#[test]
fn docked_settings_hide_arrange_and_its_undo_but_floating_settings_do_not() {
    with_app_in_root(|cx, main| {
        install_palette_binding(cx);
        let pid = project(cx, main.clone(), "project");
        let before = main.update_app(cx, |app, _, _| {
            let first = pane(app, pid, None);
            pane(app, pid, Some(first));
            saved_arrange_layout(app, pid)
        });
        open_palette_with_shortcut(cx, &main, main.handle());
        main.update_app(cx, choose_arrange);
        cx.run_until_parked();
        let arranged = main.read_app(cx, |app, _| saved_arrange_layout(app, pid));
        assert_ne!(before, arranged);

        main.update_app(cx, |app, window, cx| {
            app.settings.settings_floating = false;
            app.toggle_settings(window, cx);
        });
        open_palette_with_shortcut(cx, &main, main.handle());
        main.read_app(cx, |app, _| {
            assert!(app.show_settings);
            assert!(!offers_arrange(app), "docked Settings cover the project");
            assert!(app.arrange_notices[&pid].undo.is_some());
        });
        assert!(
            VisualTestContext::from_window(main.handle(), cx)
                .debug_bounds("undo-arrange")
                .is_none(),
            "Undo should be hidden while the project's panes are covered"
        );

        main.update_app(cx, |app, _, cx| {
            app.close_search_palette(cx);
            app.settings.settings_floating = true;
            app.float_settings(cx);
        });
        open_palette_with_shortcut(cx, &main, main.handle());
        main.read_app(cx, |app, _| {
            assert!(app.settings_window.is_some(), "Settings should float");
            assert!(offers_arrange(app), "the project is visible again");
        });
        main.update_app(cx, |app, _, cx| app.close_search_palette(cx));
        cx.run_until_parked();
        click_arrange_undo(cx, main.clone());
        main.read_app(cx, |app, _| {
            assert_eq!(saved_arrange_layout(app, pid), before)
        });
    });
}

#[test]
fn a_palette_result_cannot_arrange_after_docked_settings_cover_the_project() {
    with_app_in_root(|cx, main| {
        install_palette_binding(cx);
        let pid = project(cx, main.clone(), "project");
        let before = main.update_app(cx, |app, _, _| {
            let first = pane(app, pid, None);
            pane(app, pid, Some(first));
            saved_arrange_layout(app, pid)
        });
        open_palette_with_shortcut(cx, &main, main.handle());
        assert!(main.read_app(cx, |app, _| offers_arrange(app)));
        main.update_app(cx, |app, window, cx| {
            app.settings.settings_floating = false;
            app.toggle_settings(window, cx);
            // Confirm the already-populated result before the next palette refresh.
            choose_arrange(app, window, cx);
        });
        main.read_app(cx, |app, _| {
            assert_eq!(saved_arrange_layout(app, pid), before);
            assert!(!app.arrange_notices.contains_key(&pid));
        });
    });
}

#[test]
fn workflows_cover_only_the_main_project_for_the_palette() {
    with_app_in_root(|cx, main| {
        install_palette_binding(cx);
        let main_pid = project(cx, main.clone(), "main");
        let secondary_pid = project(cx, main.clone(), "second");
        let secondary = secondary_window(cx, main.clone(), secondary_pid);
        let (left, right, before) = main.update_app(cx, |app, window, cx| {
            let first = pane(app, main_pid, None);
            pane(app, main_pid, Some(first));
            let left = pane(app, secondary_pid, None);
            let right = pane(app, secondary_pid, Some(left));
            app.set_main_view(MainView::Workflows, window, cx);
            (left, right, saved_arrange_layout(app, main_pid))
        });
        open_palette_with_shortcut(cx, &main, main.handle());
        main.update_app(cx, |app, window, cx| {
            assert!(!offers_arrange(app), "Workflows covers the main project");
            app.close_search_palette(cx);
            app.settings.settings_floating = false;
            app.toggle_settings(window, cx);
        });
        secondary
            .update(cx, |view, window, cx| window.focus(&view.focus_handle, cx))
            .unwrap();
        open_palette_with_shortcut(cx, &main, secondary.into());
        main.update_app(cx, choose_arrange);
        cx.run_until_parked();
        main.read_app(cx, |app, _| {
            assert_eq!(group(app, secondary_pid, left), [left, right]);
            assert!(app.arrange_notices[&secondary_pid].undo.is_some());
            assert_eq!(saved_arrange_layout(app, main_pid), before);
        });
    });
}

#[test]
fn arrange_moves_workflow_steps_with_sessions_and_keeps_a_pending_auto_continue() {
    with_app_in_root(|cx, main| {
        install_palette_binding(cx);
        let pid = project(cx, main.clone(), "project");
        let (session, terminal, page, step) = main.update_app(cx, |app, window, cx| {
            let (session, terminal) = live_terminal(app, pid, window, cx);
            app.workspace
                .instance_mut(session)
                .unwrap()
                .auto_continue_message = Some("rem arrange fixture".into());
            let editor = Instance::editor(pid, None);
            let page = editor.id;
            app.workspace.add_instance(editor);
            let project = app.workspace.project_mut(pid).unwrap();
            project.layout = Some(PaneNode::leaf(session));
            assert!(add_tab(&mut project.layout, session, page));
            let spawn = StepSpawn {
                ticket: Ticket {
                    workflow: Uuid::new_v4(),
                    run: Uuid::new_v4(),
                },
                kind: StepKind::Author,
                project: pid,
                // This local fixture reads stdin and exits on EOF. No provider
                // or workflow command step is configured.
                preset: AgentPreset {
                    program: Some("cmd.exe".into()),
                    args: super::WAIT.map(String::from).into(),
                    ..AgentPreset::shell()
                },
                pane_name: "Workflow step".into(),
                prompt: String::new(),
                auto_mode_presses: 0,
                dir: project.root_path.clone(),
                worktree: None,
                beside: None,
            };
            let step = app
                .with_workflow_engine(window, cx, |_, host, _| host.spawn_step(spawn))
                .expect("the fixture has a workflow engine")
                .expect("the workflow opens a step pane");
            assert!(app.workspace.instance(step).unwrap().is_runner);
            (session, terminal.read(cx).session().clone(), page, step)
        });
        open_palette_with_shortcut(cx, &main, main.handle());
        let typed = main.update_app(cx, |app, window, cx| {
            let before = terminal.input_rev();
            app.send_continue(session, cx);
            let typed = terminal.input_rev();
            assert_ne!(typed, before, "auto-continue should type its message");
            assert!(!terminal.has_submitted_turn());
            choose_arrange(app, window, cx);
            typed
        });
        cx.run_until_parked();
        main.read_app(cx, |app, _| {
            assert_eq!(group(app, pid, session), [session, step]);
            assert_eq!(group(app, pid, page), [page]);
        });
        assert_eq!(
            terminal.input_rev(),
            typed,
            "Arrange should not press Enter"
        );
        cx.executor()
            .advance_clock(Duration::from_millis(SUBMIT_DELAY_MS));
        cx.run_until_parked();
        assert_eq!(terminal.input_rev(), typed + 1);
        assert!(terminal.has_submitted_turn());
    });
}
