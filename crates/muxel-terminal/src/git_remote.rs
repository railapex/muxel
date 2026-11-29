//! The repository a folder's git remote names on a code host muxel knows,
//! read from the repo's config file without running git, so issue numbers
//! in terminal output and the palette can become links.
//!
//! Only the files git's own pointers name are read: `.git` in the folder or
//! the nearest one above it (a folder, or a file whose `gitdir:` line names
//! one), that folder's `commondir` (a linked worktree's pointer to the shared
//! repository), and the `config` there. Anything missing, malformed or on a
//! network share means no repository, and so no link.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// A code host whose issue numbers become links: a remote on one of
/// `remote_hosts` names a repository there, and its issue `{n}` is at
/// `issue_url`. Another host is another row of [`ISSUE_HOSTS`].
#[derive(Debug, PartialEq, Eq)]
pub struct IssueHost {
    /// The host names remote URLs use.
    remote_hosts: &'static [&'static str],
    /// The page of issue `{n}` in repository `{owner}/{repo}`.
    issue_url: &'static str,
}

/// GitHub sends an issue URL for a pull request's number on to the pull
/// request, so one pattern serves both.
const ISSUE_HOSTS: &[IssueHost] = &[IssueHost {
    remote_hosts: &["github.com", "www.github.com", "ssh.github.com"],
    issue_url: "https://github.com/{owner}/{repo}/issues/{n}",
}];

/// A repository on one of the [`ISSUE_HOSTS`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueRepo {
    host: &'static IssueHost,
    pub owner: String,
    pub name: String,
}

/// A single background lookup, shared by terminal links and the palette.
/// A closed channel wakes every waiter, including when no repository was found.
#[derive(Clone)]
pub struct IssueRepoLookup {
    result: Arc<OnceLock<Option<IssueRepo>>>,
    finished: async_channel::Receiver<()>,
}

impl IssueRepoLookup {
    pub fn new(folder: Option<PathBuf>, executor: &gpui::BackgroundExecutor) -> Self {
        let result = Arc::new(OnceLock::new());
        let (done, finished) = async_channel::bounded(1);
        let completed = result.clone();
        executor
            .spawn(async move {
                let _ = completed.set(folder.as_deref().and_then(issue_repo_of));
                drop(done);
            })
            .detach();
        Self { result, finished }
    }

    pub fn is_ready(&self) -> bool {
        self.result.get().is_some()
    }

    pub fn repo(&self) -> Option<&IssueRepo> {
        self.result.get()?.as_ref()
    }

    pub async fn wait(&self) {
        let _ = self.finished.recv().await;
    }
}

impl IssueRepo {
    /// The page for issue `number`.
    pub fn issue_url(&self, number: u32) -> String {
        // Owner and name are checked names, so neither holds a `{`.
        self.host
            .issue_url
            .replace("{owner}", &self.owner)
            .replace("{repo}", &self.name)
            .replace("{n}", &number.to_string())
    }

    /// The repository `owner/name` on this one's host.
    pub fn sibling(&self, full: &str) -> Option<Self> {
        let (owner, name) = split_full_name(full)?;
        Some(Self {
            host: self.host,
            owner,
            name,
        })
    }
}

/// `owner/name`, when both are names a host allows. The rules are GitHub's,
/// the one host so far.
pub(crate) fn split_full_name(full: &str) -> Option<(String, String)> {
    let (owner, name) = full.split_once('/')?;
    (is_owner(owner) && is_repo_name(name)).then(|| (owner.to_string(), name.to_string()))
}

/// The repository for `dir`: the remotes of the git repository that holds
/// it, picked as [`issue_repo_from_config`] picks.
pub fn issue_repo_of(dir: &Path) -> Option<IssueRepo> {
    let config = read_capped(&config_path(dir)?, MAX_CONFIG_BYTES)?;
    issue_repo_from_config(&config)
}

/// Larger than any real config, so an odd file is never read in whole.
const MAX_CONFIG_BYTES: u64 = 1 << 20;
/// A `.git` file or `commondir` holds one path.
const MAX_POINTER_BYTES: u64 = 4096;

/// The config file of the git repository holding `dir`.
fn config_path(dir: &Path) -> Option<PathBuf> {
    if is_network_path(dir) {
        return None;
    }
    let (folder, dot_git) = dir
        .ancestors()
        .map(|folder| (folder, folder.join(".git")))
        .find(|(_, dot_git)| std::fs::symlink_metadata(dot_git).is_ok())?;
    let meta = std::fs::metadata(&dot_git).ok()?;
    let git_dir = if meta.is_dir() {
        dot_git
    } else if meta.is_file() {
        let text = read_capped(&dot_git, MAX_POINTER_BYTES)?;
        let target = text.lines().next()?.strip_prefix("gitdir:")?;
        pointed(folder, target)?
    } else {
        return None;
    };
    // A linked worktree's git folder points at the shared one; a checkout's
    // own has no pointer. One that is there but can't be read is malformed.
    let commondir = git_dir.join("commondir");
    let common = if std::fs::symlink_metadata(&commondir).is_ok() {
        let text = read_capped(&commondir, MAX_POINTER_BYTES)?;
        pointed(&git_dir, text.lines().next()?)?
    } else {
        git_dir
    };
    Some(common.join("config"))
}

/// The folder a git pointer file names, relative to `base` when it isn't
/// absolute. Never a network path: opening one makes Windows authenticate to
/// the named host.
fn pointed(base: &Path, target: &str) -> Option<PathBuf> {
    let target = target.trim();
    if target.is_empty() {
        return None;
    }
    let path = base.join(target);
    (!is_network_path(&path)).then_some(path)
}

fn is_network_path(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        match path.components().next() {
            Some(Component::Prefix(prefix)) => {
                !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
            }
            _ => false,
        }
    }
    #[cfg(not(windows))]
    {
        path.as_os_str().as_encoded_bytes().starts_with(b"//")
    }
}

/// A file's text, if it reads as UTF-8 within `cap` bytes.
fn read_capped(path: &Path, cap: u64) -> Option<String> {
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(cap + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() as u64 <= cap).then_some(text)
}

/// The repository a git config's remotes name, picked as `gh` picks its
/// default: the remote `gh repo set-default` marked (`gh-resolved`), else
/// `upstream`, `github`, `origin`, in that order, else the first remote.
/// Remotes on a host that isn't one of the [`ISSUE_HOSTS`] don't count.
pub fn issue_repo_from_config(config: &str) -> Option<IssueRepo> {
    let remotes: Vec<(Remote, IssueRepo)> = remotes(config)
        .into_iter()
        .filter_map(|remote| {
            let repo = issue_repo_from_url(remote.url.as_deref()?)?;
            Some((remote, repo))
        })
        .collect();
    // `base` marks the remote's own repository; any other value names one
    // on the remote's host.
    for (remote, repo) in &remotes {
        let named = match remote.resolved.as_deref() {
            Some("base") => Some(repo.clone()),
            Some(full) => repo.sibling(full),
            None => None,
        };
        if named.is_some() {
            return named;
        }
    }
    ["upstream", "github", "origin"]
        .iter()
        .find_map(|name| remotes.iter().find(|(remote, _)| remote.name == *name))
        .or(remotes.first())
        .map(|(_, repo)| repo.clone())
}

struct Remote {
    name: String,
    url: Option<String>,
    resolved: Option<String>,
}

/// Each `[remote "name"]` section's first `url` and its `gh-resolved`.
/// Sections of one name merge, as git merges them.
fn remotes(config: &str) -> Vec<Remote> {
    let mut remotes: Vec<Remote> = Vec::new();
    let mut current: Option<usize> = None;
    for line in config.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            current = remote_section(line).map(|name| {
                remotes
                    .iter()
                    .position(|remote| remote.name == name)
                    .unwrap_or_else(|| {
                        remotes.push(Remote {
                            name,
                            url: None,
                            resolved: None,
                        });
                        remotes.len() - 1
                    })
            });
            continue;
        }
        let (Some(index), Some((key, value))) = (current, line.split_once('=')) else {
            continue;
        };
        let remote = &mut remotes[index];
        let value = config_value(value);
        let key = key.trim();
        if key.eq_ignore_ascii_case("url") {
            remote.url.get_or_insert(value);
        } else if key.eq_ignore_ascii_case("gh-resolved") {
            remote.resolved = Some(value);
        }
    }
    remotes
}

/// The name in a `[remote "name"]` header.
fn remote_section(header: &str) -> Option<String> {
    let (inner, _) = header.strip_prefix('[')?.split_once(']')?;
    let (section, name) = inner.trim().split_once(char::is_whitespace)?;
    if !section.eq_ignore_ascii_case("remote") {
        return None;
    }
    let name = name.trim().strip_prefix('"')?.strip_suffix('"')?;
    (!name.is_empty()).then(|| name.to_string())
}

/// A config value without its surrounding quotes or trailing comment.
fn config_value(raw: &str) -> String {
    let raw = raw.trim();
    if let Some(quoted) = raw.strip_prefix('"') {
        return quoted.split('"').next().unwrap_or_default().to_string();
    }
    raw.split(['#', ';'])
        .next()
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// The repository a remote URL names, when it is on one of the
/// [`ISSUE_HOSTS`]: the `https://`, `ssh://` and `git://` forms, and
/// `git@host:owner/repo`.
pub fn issue_repo_from_url(url: &str) -> Option<IssueRepo> {
    let url = url.trim();
    let (authority, path) = match url.split_once("://") {
        Some((scheme, rest)) => {
            let known = ["https", "http", "ssh", "git", "git+ssh", "ssh+git"];
            if !known.iter().any(|s| scheme.eq_ignore_ascii_case(s)) {
                return None;
            }
            let (authority, path) = rest.split_once('/')?;
            // User info (a token, say) comes before the host, a port after.
            let host = authority.rsplit('@').next()?;
            (host.split(':').next()?, path)
        }
        None => {
            // `[user@]host:path`. A local path with a drive (`D:/x`) names a
            // host of one letter, which no row lists.
            let (authority, path) = url.split_once(':')?;
            if authority.contains('/') {
                return None;
            }
            (authority, path)
        }
    };
    let host = authority.rsplit('@').next()?;
    let host = ISSUE_HOSTS.iter().find(|row| {
        row.remote_hosts
            .iter()
            .any(|name| host.eq_ignore_ascii_case(name))
    })?;
    let path = path.trim_matches('/');
    let (owner, name) = split_full_name(path.strip_suffix(".git").unwrap_or(path))?;
    Some(IssueRepo { host, owner, name })
}

/// A GitHub user or organization name: letters, digits and single hyphens,
/// not at either end.
fn is_owner(owner: &str) -> bool {
    (1..=39).contains(&owner.len())
        && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !owner.starts_with('-')
        && !owner.ends_with('-')
}

/// A GitHub repository name: letters, digits, `.`, `_` and `-`.
fn is_repo_name(name: &str) -> bool {
    (1..=100).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && name != "."
        && name != ".."
}

#[cfg(test)]
mod tests {
    use super::{
        ISSUE_HOSTS, IssueRepo, issue_repo_from_config, issue_repo_from_url, issue_repo_of,
    };
    use std::path::{Path, PathBuf};

    /// `owner/name` on GitHub.
    fn repo(owner: &str, name: &str) -> Option<IssueRepo> {
        Some(IssueRepo {
            host: &ISSUE_HOSTS[0],
            owner: owner.into(),
            name: name.into(),
        })
    }

    #[test]
    fn a_github_repo_has_its_issue_pages_on_github() {
        let widgets = repo("acme", "widgets").unwrap();
        assert_eq!(
            widgets.issue_url(12),
            "https://github.com/acme/widgets/issues/12"
        );
        assert_eq!(
            widgets.sibling("other/thing.js").unwrap().issue_url(3),
            "https://github.com/other/thing.js/issues/3"
        );
        assert_eq!(widgets.sibling("other"), None);
        assert_eq!(widgets.sibling("other/{n}"), None);
    }

    #[test]
    fn every_github_remote_form_names_its_repo() {
        for url in [
            "https://github.com/acme/widgets.git",
            "https://github.com/acme/widgets",
            "https://github.com/acme/widgets/",
            "https://someone@github.com/acme/widgets.git",
            "https://someone:not-a-token@github.com/acme/widgets.git",
            "http://github.com/acme/widgets",
            "git@github.com:acme/widgets.git",
            "git@github.com:acme/widgets",
            "ssh://git@github.com/acme/widgets.git",
            "ssh://git@ssh.github.com:443/acme/widgets.git",
            "git://github.com/acme/widgets.git",
            "  https://GitHub.com/acme/widgets.git  ",
        ] {
            assert_eq!(issue_repo_from_url(url), repo("acme", "widgets"), "{url}");
        }
        assert_eq!(
            issue_repo_from_url("https://github.com/acme/widgets.js.git"),
            repo("acme", "widgets.js")
        );
    }

    #[test]
    fn a_remote_off_github_is_no_repo() {
        for url in [
            "https://gitlab.com/acme/widgets.git",
            "git@gitlab.example:acme/widgets.git",
            "git@github-work:acme/widgets.git",
            "https://github.com.example.net/acme/widgets",
            "https://github.com/acme",
            "https://github.com/acme/widgets/tree/main",
            "https://github.com/-acme/widgets",
            "https://github.com/acme/wid gets",
            "https://github.com/acme/..",
            "ftp://github.com/acme/widgets",
            "D:/repos/widgets",
            "../widgets.git",
            "",
        ] {
            assert_eq!(issue_repo_from_url(url), None, "{url}");
        }
    }

    #[test]
    fn the_repo_is_picked_as_gh_picks_its_default() {
        let two = r#"
[remote "origin"]
	url = https://github.com/acme/widgets.git
	fetch = +refs/heads/*:refs/remotes/origin/*
[remote "fork"]
	url = https://github.com/someone/widgets.git
"#;
        assert_eq!(issue_repo_from_config(two), repo("acme", "widgets"));

        // `gh repo set-default someone/widgets` marks the fork.
        let set = format!("{two}\tgh-resolved = base\n");
        assert_eq!(issue_repo_from_config(&set), repo("someone", "widgets"));

        let named = format!("{two}\tgh-resolved = other/thing\n");
        assert_eq!(issue_repo_from_config(&named), repo("other", "thing"));

        let upstream = r#"
[remote "origin"]
	url = git@github.com:someone/widgets.git
[remote "upstream"]
	url = git@github.com:acme/widgets.git
"#;
        assert_eq!(issue_repo_from_config(upstream), repo("acme", "widgets"));

        let unnamed = r#"
[remote "mine"]
	url = https://github.com/someone/widgets
[remote "theirs"]
	url = https://github.com/acme/widgets
"#;
        assert_eq!(issue_repo_from_config(unnamed), repo("someone", "widgets"));

        // An `origin` off GitHub doesn't count; the GitHub remote does.
        let mixed = r#"
[remote "origin"]
	url = https://gitlab.com/acme/widgets.git
[remote "mirror"]
	url = https://github.com/acme/widgets.git
"#;
        assert_eq!(issue_repo_from_config(mixed), repo("acme", "widgets"));
    }

    #[test]
    fn config_syntax_git_accepts_still_reads() {
        let config = r#"
# a comment
[core]
	bare = false
[Remote "origin"] ; trailing comment
	URL = "https://github.com/acme/widgets.git"
	url = https://github.com/acme/second.git
[remote "origin"]
	pushurl = https://github.com/acme/push.git
"#;
        assert_eq!(issue_repo_from_config(config), repo("acme", "widgets"));
        let commented = "[remote \"origin\"]\n url = https://github.com/acme/widgets.git # old\n";
        assert_eq!(issue_repo_from_config(commented), repo("acme", "widgets"));
    }

    #[test]
    fn a_malformed_config_is_no_repo() {
        for config in [
            "",
            "[remote \"origin\"\n url = https://github.com/acme/widgets",
            "[remote origin]\n url = https://github.com/acme/widgets",
            "[remote \"\"]\n url = https://github.com/acme/widgets",
            "url = https://github.com/acme/widgets",
            "[remote \"origin\"]\n url",
            "[remote \"origin\"]\n url = \"",
            "[[[[\n]]]]\n=\n==\n\"\"\"",
            "[remote \"origin\"]\n gh-resolved = base\n",
            "\u{feff}\u{0}[remote \"\u{0}\"]\n url = \u{0}",
        ] {
            assert_eq!(issue_repo_from_config(config), None, "{config:?}");
        }
    }

    /// A folder under the test's own temp root, removed when dropped.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let root =
                std::env::temp_dir().join(format!("muxel-git-remote-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn write(&self, relative: &str, text: &str) -> PathBuf {
            let path = self.0.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const ACME: &str = "[remote \"origin\"]\n\turl = https://github.com/acme/widgets.git\n";

    #[test]
    fn a_folder_below_a_checkout_reads_its_config() {
        let scratch = Scratch::new();
        scratch.write("main/.git/config", ACME);
        let nested = scratch.0.join("main/src/deep");
        std::fs::create_dir_all(&nested).unwrap();
        assert_eq!(issue_repo_of(&nested), repo("acme", "widgets"));
    }

    #[test]
    fn a_linked_worktree_reads_the_shared_config() {
        let scratch = Scratch::new();
        scratch.write("main/.git/config", ACME);
        scratch.write("main/.git/worktrees/side/commondir", "../..\n");
        let gitdir = scratch.0.join("main/.git/worktrees/side");
        scratch.write("side/.git", &format!("gitdir: {}\n", gitdir.display()));
        assert_eq!(
            issue_repo_of(&scratch.0.join("side")),
            repo("acme", "widgets")
        );

        // A relative `gitdir:` resolves against the folder holding `.git`.
        scratch.write("near/.git", "gitdir: ../main/.git/worktrees/side\n");
        assert_eq!(
            issue_repo_of(&scratch.0.join("near")),
            repo("acme", "widgets")
        );
    }

    /// `link_at` makes an issue link only from a repository this returns.
    #[test]
    fn no_github_remote_no_link() {
        let scratch = Scratch::new();
        scratch.write(
            "elsewhere/.git/config",
            "[remote \"origin\"]\n\turl = https://gitlab.com/acme/widgets.git\n",
        );
        assert_eq!(issue_repo_of(&scratch.0.join("elsewhere")), None);
        scratch.write("none/.git/config", "[core]\n\tbare = false\n");
        assert_eq!(issue_repo_of(&scratch.0.join("none")), None);
    }

    #[test]
    fn a_folder_outside_any_repo_or_with_broken_pointers_is_no_repo() {
        let scratch = Scratch::new();
        let loose = scratch.0.join("loose");
        std::fs::create_dir_all(&loose).unwrap();
        // The temp folder itself is in no repository.
        assert_eq!(issue_repo_of(&loose), None);

        for (name, dot_git) in [
            ("empty", ""),
            ("no-prefix", "../main/.git\n"),
            ("blank", "gitdir:   \n"),
            ("missing", "gitdir: ../nowhere/.git\n"),
        ] {
            scratch.write(&format!("{name}/.git"), dot_git);
            assert_eq!(issue_repo_of(&scratch.0.join(name)), None, "{name}");
        }

        // A commondir that names nothing has no config to read.
        scratch.write("lost/.git/commondir", "../../gone\n");
        scratch.write("lost/.git/config", ACME);
        assert_eq!(issue_repo_of(&scratch.0.join("lost")), None);
    }

    #[test]
    fn a_pointer_to_a_network_share_is_never_followed() {
        let scratch = Scratch::new();
        scratch.write("share/.git", "gitdir: //attacker.example/share/.git\n");
        assert_eq!(issue_repo_of(&scratch.0.join("share")), None);
        scratch.write("common/.git/commondir", r"\\attacker.example\share");
        scratch.write("common/.git/config", ACME);
        assert_eq!(issue_repo_of(&scratch.0.join("common")), None);
        assert_eq!(issue_repo_of(Path::new("//attacker.example/share/x")), None);
    }

    #[test]
    #[cfg(windows)]
    fn a_verbatim_drive_path_is_local() {
        let scratch = Scratch::new();
        scratch.write("main/.git/config", ACME);
        let verbatim = std::fs::canonicalize(scratch.0.join("main")).unwrap();
        assert!(verbatim.to_string_lossy().starts_with(r"\\?\"));
        assert_eq!(issue_repo_of(&verbatim), repo("acme", "widgets"));
    }
}
