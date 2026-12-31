//! Resolve a local palette before changing the active theme. File themes
//! never enter the registry, even if they share a name with a bundled theme.

use super::{apply_initial_theme, apply_scale, palette_from_theme};
use anyhow::{Context as _, Result, ensure};
use gpui::{App, SharedString};
use gpui_component::{
    ActiveTheme, Theme, ThemeConfig, ThemeRegistry, ThemeSet, try_parse_background, try_parse_color,
};
use muxel_core::control::{ThemeChoice, theme::select};
use muxel_store::local_theme::{self as store, Selection};
use serde_json::{Value, json};
use std::rc::Rc;
use uuid::Uuid;

pub enum Resolved {
    Bundled(String),
    File(Box<ThemeConfig>),
}

fn parse_file(bytes: &[u8], requested: Option<&str>) -> Result<ThemeConfig> {
    let mut set: ThemeSet = serde_json::from_slice(bytes).context("invalid theme JSON")?;
    let names: Vec<_> = set.themes.iter().map(|t| t.name.as_ref()).collect();
    let index = select(&names, requested).map_err(anyhow::Error::msg)?;
    let config = set.themes.swap_remove(index);
    ensure!(!config.name.trim().is_empty(), "theme has no name");
    // apply_config silently substitutes defaults for malformed colours.
    let colors = serde_json::to_value(&config.colors)?;
    let mut any = false;
    for (key, value) in colors.as_object().context("expected theme colors")? {
        if let Some(value) = value.as_str() {
            let valid = if key == "background" || key.ends_with(".background") {
                try_parse_background(value).is_ok()
            } else {
                try_parse_color(value).is_ok()
            };
            ensure!(valid, "invalid color for {key}");
            any = true;
        }
    }
    ensure!(any, "theme has no recognized colors");
    Ok(config)
}

pub fn resolve(choice: &ThemeChoice, bundled: &[SharedString]) -> Result<Resolved> {
    match choice {
        ThemeChoice::Bundled { name } => {
            let names: Vec<_> = bundled.iter().map(|n| n.as_ref()).collect();
            let index = select(&names, Some(name)).map_err(anyhow::Error::msg)?;
            Ok(Resolved::Bundled(names[index].to_owned()))
        }
        ThemeChoice::File { path, name } => {
            let config = store::read_file(path)
                .and_then(|bytes| parse_file(&bytes, name.as_deref()))
                .with_context(|| format!("reading theme {}", path.display()))?;
            Ok(Resolved::File(Box::new(config)))
        }
    }
}

#[derive(Default)]
pub struct LocalTheme {
    /// Even clearing an empty choice or clicking the current Settings
    /// swatch supersedes an earlier command still reading a palette.
    pub generation: u64,
    /// A new watcher event, an accepted command or a Settings pick cancels
    /// any pending load of an older selection.
    pub reload: Option<gpui::Task<()>>,
    selection: Option<Selection>,
    active: Option<Rc<ThemeConfig>>,
    problem: Option<String>,
    // apply_config leaves optional attributes such as fonts and highlighting
    // alone. Restore them when leaving or switching desktop themes.
    previous: Option<Box<Theme>>,
}

impl LocalTheme {
    /// Order desktop hooks by arrival, independent of how long their reads take.
    pub fn begin_change(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    pub fn revision(&self) -> Option<Uuid> {
        self.selection.as_ref().map(|s| s.revision)
    }

    /// A desktop palette is separate from the Settings pick. Otherwise mark
    /// what's on screen, even if sync sent an empty or unknown name.
    pub fn picker_name(&self, saved: &str, cx: &App) -> SharedString {
        if self.active.is_some() {
            super::saved_theme(saved, cx).name.clone()
        } else {
            cx.theme().theme_name().clone()
        }
    }

    pub fn status(&self, cx: &App) -> Value {
        let choice = self.selection.as_ref().map(|s| &s.choice);
        let source = match choice {
            Some(ThemeChoice::File { .. }) if self.active.is_some() => "file",
            Some(ThemeChoice::Bundled { .. }) if self.active.is_some() => "bundled",
            _ => "settings",
        };
        json!({
            "name": cx.theme().theme_name(),
            "source": source,
            "following": choice,
            "warning": self.problem,
            "background": format!("#{:06x}", palette_from_theme(cx).background),
        })
    }

    pub fn failed_load(&mut self, selection: Selection, error: anyhow::Error) {
        log::warn!("could not load desktop theme: {error:#}");
        // Keep a good palette on screen. On startup Settings is already in
        // use, but show which file to fix and retry on the next launch.
        if self.active.is_none() {
            self.selection = Some(selection);
        }
        self.problem = Some(format!("{error:#}"));
    }

    /// Sync can bring a name from a newer version. Leave the current palette
    /// alone if the name is unknown or the desktop already supplies one.
    pub fn apply_synced(&self, saved: &str, cx: &mut App) {
        if self.active.is_none()
            && let Some(config) = ThemeRegistry::global(cx).themes().get(saved).cloned()
        {
            Theme::global_mut(cx).apply_config(&config);
            apply_scale(cx);
        }
    }

    pub fn apply(&self, saved: &str, cx: &mut App) {
        if let Some(config) = &self.active {
            Theme::global_mut(cx).apply_config(config);
            apply_scale(cx);
        } else {
            apply_initial_theme(saved, cx);
        }
        cx.refresh_windows();
    }

    /// GPUI's registry observer re-applies a registered theme by name after
    /// startup. A file can have that same name and completely different colours.
    pub fn keep_active(&self, cx: &mut App) {
        if let Some(config) = &self.active {
            let theme = cx.theme();
            let current = if theme.is_dark() {
                &theme.dark_theme
            } else {
                &theme.light_theme
            };
            if !Rc::ptr_eq(config, current) {
                Theme::global_mut(cx).apply_config(config);
                apply_scale(cx);
                cx.refresh_windows();
            }
        }
    }

    pub fn stop(&mut self, cx: &mut App) {
        self.begin_change();
        self.reset(cx);
    }

    // Finishing a read (including the deferred startup read) is not a
    // new choice. It must not displace a hook that is still loading.
    fn reset(&mut self, cx: &mut App) {
        if let Some(previous) = self.previous.take() {
            *Theme::global_mut(cx) = *previous;
        }
        *self = Self {
            generation: self.generation,
            ..Self::default()
        };
    }

    pub fn install(&mut self, selection: Selection, resolved: Resolved, saved: &str, cx: &mut App) {
        self.reset(cx);
        self.selection = Some(selection);
        self.previous = Some(Box::new(cx.theme().clone()));
        self.active = Some(match resolved {
            Resolved::Bundled(name) => ThemeRegistry::global(cx).themes()[name.as_str()].clone(),
            Resolved::File(config) => Rc::from(config),
        });
        self.apply(saved, cx);
    }
}
