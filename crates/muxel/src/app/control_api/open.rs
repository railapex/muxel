//! Add a browser tab that waits until it is visible in the active window.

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
            if crate::browser::launch_linux_browser(request, cx) != LinuxBrowserDispatch::Helper {
                return Err("couldn't start the browser window".into());
            }
            Ok(json!({"agent": null, "uuid": null, "window": "helper", "waiting": false}))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let page = close_opened::Target::Page(url, None);
            let iid = self.open_background_tab(pid, page, caller, None, window, cx)?;
            Ok(json!({
                "agent": ctl::short_id(iid), "uuid": iid,
                "waiting": self.waiting_pages.contains(&iid),
            }))
        }
    }

    /// Undo supplies the original siblings (possibly none). It must leave
    /// a tab reopened in the meantime with its current opener and focus.
    pub(in crate::app) fn open_background_tab(
        &mut self,
        pid: Uuid,
        resource: close_opened::Target,
        caller: Option<Uuid>,
        restore: Option<&[Uuid]>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Uuid, String> {
        use close_opened::Target;
        let mut tab = match resource {
            Target::File(path) => {
                if let Some(id) = self.find_open_editor(pid, &path, cx) {
                    return Ok(id);
                }
                if self.files_host(pid).is_some() || !path.is_file() {
                    return Err(path.display().to_string());
                }
                Instance::editor(pid, Some(path))
            }
            Target::Diff(dir) => {
                let host = self.files_host(pid);
                if let Some((id, _)) = self.editor_views().find(|(id, v)| {
                    v.read(cx).diff_dir() == Some(dir.as_path()) && self.shows_files_of(*id, host)
                }) {
                    return Ok(id);
                }
                if host.is_none() && !dir.is_dir() {
                    return Err(dir.display().to_string());
                }
                Instance::diff(pid, dir)
            }
            Target::Page(url, file) => {
                if !self.embeds_pages() {
                    return Err(url);
                }
                #[cfg(not(target_os = "linux"))]
                if let Some(iid) = self.browser_showing(pid, &url, cx) {
                    if restore.is_none()
                        && let Some(id) = caller.filter(|id| !self.is_closing(*id))
                        && self.record_reopen(iid, ResourceOrigin::Pane(id))
                    {
                        self.persist();
                    }
                    return Ok(iid);
                }
                let title = crate::browser::tab_label(&url);
                let mut page = Instance::browser(pid, url);
                page.title = title;
                page.project_file = file;
                page
            }
        };
        let project = self
            .workspace
            .project_mut(pid)
            .ok_or("the project is no longer open")?;
        let target = restore
            .unwrap_or_default()
            .iter()
            .copied()
            .chain(caller)
            .chain(self.active_instance)
            .find(|id| {
                project
                    .layout
                    .as_ref()
                    .is_some_and(|l| l.tab_group(*id).is_some())
            })
            .or_else(|| project.preferred_instance());
        let iid = tab.id;
        if !ctl::place_new_pane(&mut project.layout, target, iid, None, true) {
            return Err("couldn't add a tab to this project".into());
        }
        let opener = caller
            .filter(|id| !self.is_closing(*id))
            .and_then(|id| self.resource_opener(pid, ResourceOrigin::Pane(id)));
        tab.record_opener(opener, chrono::Utc::now().timestamp_millis());
        let page = tab.kind == InstanceKind::Browser;
        self.record_opened_instance(tab);
        if page {
            self.waiting_pages.insert(iid);
        }
        if !page || target.is_none() {
            self.spawn_project_pane(iid, window, cx);
        }
        if restore.is_none() {
            self.persist();
            cx.notify();
        }
        Ok(iid)
    }
}
