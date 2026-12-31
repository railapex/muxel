//! Open a page in the project's window, with the same placement as a background link.

use super::*;

/// Require an absolute web address even for a request written directly to the socket.
fn web_address(url: &str) -> CtlResult<String> {
    const INVALID: &str = "open accepts only http and https web addresses";
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(INVALID.into());
    };
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        || rest.starts_with('/')
        || url.contains('\\')
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(INVALID.into());
    }
    let parsed = gpui::http_client::Url::parse(url).map_err(|_| INVALID)?;
    // URL normalization discards an empty userinfo field. Check the original
    // authority, leaving @ in a path, query or fragment alone.
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if !parsed.has_host() || authority.contains('@') {
        return Err(INVALID.into());
    }
    Ok(parsed.to_string())
}

impl MuxelApp {
    pub(super) fn control_open_page(
        &mut self,
        pid: Uuid,
        url: String,
        caller: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> CtlResult<Value> {
        if !self.settings.control_enabled {
            return Err(ctl::creation_refusal(ErrorCode::ControlDisabled));
        }
        if !self.settings.browser_enabled {
            return Err("the built-in browser is off".into());
        }
        if self.pending_inputs.departing()
            || self.confirm_quit
            || self.show_quit_confirm
            || self.restart_preparing
        {
            return Err(ctl::Error::new(
                ErrorCode::Departing,
                "muxel is quitting or restarting",
            ));
        }
        if self.workspace_busy.is_some()
            || self
                .confirm
                .as_ref()
                .is_some_and(|question| match question.action {
                    ConfirmAction::DeleteProject(id) => id == pid,
                    ConfirmAction::DeleteWorkspace(id) => Some(id) == self.current_workspace,
                    _ => false,
                })
        {
            return Err("the project or workspace is closing".into());
        }
        if self.workspace.project(pid).is_none()
            || self
                .project_window(pid)
                .is_none_or(|owner| owner.window_id() != window.window_handle().window_id())
        {
            return Err("the project's window changed, retry the command".into());
        }

        let url = web_address(&url)?;
        #[cfg(target_os = "linux")]
        {
            use crate::browser::{LinuxBrowserDispatch, LinuxBrowserRequest};
            let _ = caller;
            let request = LinuxBrowserRequest::BackgroundLink(&url);
            let window = match self.dispatch_linux_browser(request, cx) {
                LinuxBrowserDispatch::Helper => "helper",
                LinuxBrowserDispatch::SystemBrowser => "system",
                LinuxBrowserDispatch::Refused => {
                    return Err("couldn't start the browser window".into());
                }
            };
            Ok(json!({"agent": null, "uuid": null, "window": window}))
        }
        #[cfg(not(target_os = "linux"))]
        {
            // A repeated request must leave form entries and navigation alone.
            let report = |iid| json!({"agent": ctl::short_id(iid), "uuid": iid});
            if let Some(iid) = self.browser_showing(pid, &url, cx) {
                return Ok(report(iid));
            }
            let opener = caller.filter(|id| {
                !self.is_closing(*id)
                    && self
                        .workspace
                        .instance(*id)
                        .is_some_and(|inst| inst.project_id == pid)
            });
            let origin = match opener {
                Some(id) => ResourceOrigin::Pane(id),
                None => ResourceOrigin::Chrome {
                    near: self.project_pane(Some(pid)),
                },
            };
            // Hiding a native page focuses its parent, which may be a different
            // window. Keep that page in front before visibility is synchronized.
            let shown = self.visible_browser_ids();
            let mut page = None;
            let focus = OpenFocus::Background;
            self.open_with_focus(focus, window, cx, |app, window, cx| {
                let Some(iid) = app.create_browser_in_project(pid, url, origin, None, window, cx)
                else {
                    return;
                };
                let keep = app
                    .workspace
                    .project(pid)
                    .and_then(|p| p.layout.as_ref()?.tab_group(iid))
                    .and_then(|tabs| tabs.iter().find(|id| shown.contains(*id)).copied());
                if let Some(keep) = keep {
                    app.workspace.show_tab(keep);
                } else {
                    app.focus_resource(iid, focus, window, cx);
                }
                page = Some(iid);
            });
            let iid = page.ok_or("couldn't open the page in this project")?;
            self.persist();
            Ok(report(iid))
        }
    }
}
