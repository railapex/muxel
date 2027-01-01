//! A pane needn't belong to the worktree it will resume in.
use super::{MuxelApp, NotifKind, home_dir, is_claude_program};
use crate::i18n::{t, tf};
use gpui::{App, Context};
use muxel_core::{ClaudeSessionRequest, InstanceKind};
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

#[derive(Clone, PartialEq, Eq, Hash)]
struct Resume {
    pane: Uuid,
    claude_pane: bool,
    claude: Option<String>,
    path: Option<PathBuf>,
    dir: PathBuf,
}

/// Resolve symlinks and the spelling on disk, including Windows short names.
/// An inaccessible folder is not proof that it is safe to remove.
fn inside(dir: &Path, folder: &Path, canon_folder: Option<&Path>) -> std::io::Result<bool> {
    if !dir.components().any(|c| c == Component::ParentDir) && dir.starts_with(folder) {
        return Ok(true);
    }
    let Some(canon_folder) = canon_folder else {
        return Ok(false);
    };
    if !dir.try_exists()? {
        return Ok(false);
    }
    Ok(dir.canonicalize()?.starts_with(canon_folder))
}

fn resumes_inside(
    home: Option<&Path>,
    data_dir: Option<&Path>,
    panes: &[Resume],
    folder: &Path,
) -> std::io::Result<Option<Uuid>> {
    let canon_folder = if folder.try_exists()? {
        Some(folder.canonicalize()?)
    } else {
        None
    };
    let mut checked = HashSet::new();
    let mut claude_panes = HashSet::new();
    let mut owners = Vec::new();
    let mut requests = Vec::new();
    for pane in panes {
        if checked.insert(&pane.dir) && inside(&pane.dir, folder, canon_folder.as_deref())? {
            return Ok(Some(pane.pane));
        }
        if pane.claude_pane {
            claude_panes.insert(pane.pane);
        }
        let Some(id) = &pane.claude else { continue };
        owners.push(pane.pane);
        requests.push(ClaudeSessionRequest {
            id: id.clone(),
            path: pane.path.clone(),
            cwd: Some(pane.dir.clone()),
        });
    }
    // Check unconsumed Claude SessionStart hook receipts too: a sleeping pane
    // can have switched conversations or folders before session discovery ran.
    if !claude_panes.is_empty()
        && let (Some(data_dir), Some(home)) = (data_dir, home)
    {
        let snapshots =
            crate::session_binding::claude_bindings_for_batch(data_dir, &claude_panes, home)?;
        for (pane_id, snapshot) in snapshots {
            let binding = snapshot.binding.map_err(std::io::Error::other)?;
            if let Some(binding) = binding {
                if inside(&binding.cwd, folder, canon_folder.as_deref())? {
                    return Ok(Some(pane_id));
                }
                owners.push(pane_id);
                requests.push(ClaudeSessionRequest {
                    id: binding.id,
                    path: Some(binding.path),
                    cwd: Some(binding.cwd),
                });
            }
        }
    }
    if requests.is_empty() {
        return Ok(None);
    }
    let home = home.ok_or_else(|| std::io::Error::other("No home folder"))?;
    let mut kept = Ok(None);
    muxel_core::discover_claude_sessions(home, &requests, |index, found| {
        if matches!(kept, Ok(None)) {
            kept = found.and_then(|found| {
                let Some(session) = found else {
                    return Ok(None);
                };
                // Discovery drops unreadable and missing directories. Distinguish
                // an unreadable transcript from one with no change of folder.
                let dir = match session.cwd {
                    Some(dir) => Some(dir),
                    None => muxel_core::claude_session_cwd(&session.path)?,
                };
                let used = dir
                    .map(|dir| inside(&dir, folder, canon_folder.as_deref()))
                    .transpose()?
                    .unwrap_or(false);
                Ok(used.then_some(owners[index]))
            });
        }
    });
    kept
}

impl MuxelApp {
    fn worktree_users(&self, folder: &Path, cx: &App) -> Result<Vec<Resume>, Uuid> {
        let mut users = Vec::new();
        for pane in &self.workspace.instances {
            if pane.kind != InstanceKind::Terminal {
                continue;
            }
            let Some(project) = self
                .workspace
                .project(pane.project_id)
                .filter(|p| !p.is_remote())
            else {
                continue;
            };
            let view = self.terminal_view(pane.id);
            let dir = view
                .and_then(|v| v.read(cx).session().cwd())
                .or_else(|| pane.working_directory())
                .unwrap_or(&project.root_path);
            if !dir.components().any(|c| c == Component::ParentDir) && dir.starts_with(folder) {
                return Err(pane.id);
            }
            let claude_pane = !pane.literal_argv && is_claude_program(pane.program.as_deref());
            // A live session's cwd is its launch folder. Only the transcript
            // knows where /cd took the conversation after that.
            users.push(Resume {
                pane: pane.id,
                claude_pane,
                claude: pane
                    .session_id
                    .clone()
                    .filter(|_| claude_pane && pane.session_started),
                path: pane.session_path.clone(),
                dir: dir.to_path_buf(),
            });
        }
        Ok(users)
    }

    pub(super) fn keep_for_user(
        &mut self,
        wid: Option<Uuid>,
        pane: Option<Uuid>,
        cx: &mut Context<Self>,
    ) {
        let why = match pane.and_then(|id| self.workspace.instance(id)) {
            Some(pane) => tf(
                "{pane} uses this worktree.",
                &[("pane", pane.display_name())],
            ),
            None => t("muxel couldn't rule out a pane resuming in this worktree. Try again later.")
                .to_string(),
        };
        self.add_event(NotifKind::Error, t("Worktree kept"), why);
        if let Some(wid) = wid {
            self.keep_worktree(wid, cx);
        }
        cx.notify();
    }

    /// Check other local terminals before changing a worktree. A terminal can
    /// move or open while we resolve paths and transcripts off the UI thread.
    pub(super) async fn check_worktree_users(
        this: &gpui::WeakEntity<Self>,
        folder: &Path,
        cx: &mut gpui::AsyncApp,
    ) -> Result<(), Option<Uuid>> {
        let mut checked = HashSet::<Resume>::new();
        for scan in 0..=3 {
            let current = this
                .update(cx, |app, cx| app.worktree_users(folder, cx))
                .map_err(|_| None)?
                .map_err(Some)?;
            let unseen: Vec<_> = current
                .into_iter()
                .filter(|pane| !checked.contains(pane))
                .collect();
            if unseen.is_empty() {
                return Ok(());
            }
            if scan == 3 {
                break;
            }
            let folder = folder.to_owned();
            let home = home_dir();
            let data = muxel_store::data_dir();
            let (scanned, result) = cx
                .background_executor()
                .spawn(async move {
                    let result = resumes_inside(home.as_deref(), data.as_deref(), &unseen, &folder);
                    (unseen, result)
                })
                .await;
            if let Some(pane) = result.map_err(|_| None)? {
                return Err(Some(pane));
            }
            checked.extend(scanned);
        }
        Err(None)
    }
}
