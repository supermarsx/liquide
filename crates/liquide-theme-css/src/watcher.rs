//! File watcher for hot-reloading themes

use crate::error::Result;
use crate::stylesheet::StyleSheet;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher as NotifyWatcher};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};
use tracing::{debug, error, info};

/// Debounce window for hot-reloads. Most editors emit a burst of
/// modify/create/rename events when saving a single file (particularly
/// atomic-write editors like vim and VS Code). Coalesce them into one
/// stylesheet reload.
const RELOAD_DEBOUNCE: Duration = Duration::from_millis(100);

/// Callback type for theme updates
pub type ThemeUpdateCallback = Arc<dyn Fn(StyleSheet) + Send + Sync>;

/// Theme file watcher for hot-reloading
pub struct ThemeWatcher {
    watcher: Option<RecommendedWatcher>,
    paths: Arc<RwLock<Vec<PathBuf>>>,
    callback: Option<ThemeUpdateCallback>,
}

impl ThemeWatcher {
    /// Create a new theme watcher
    pub fn new() -> Self {
        Self {
            watcher: None,
            paths: Arc::new(RwLock::new(Vec::new())),
            callback: None,
        }
    }

    /// Watch a theme file or directory
    pub fn watch<P: AsRef<Path>>(&mut self, path: P) -> Result<()> {
        let path = path.as_ref().to_path_buf();

        let mut paths = self.paths.write().unwrap_or_else(|e| e.into_inner());
        if paths.contains(&path) {
            return Ok(());
        }

        // Publish the root only after native registration succeeds. The
        // handler sees the same list, including roots added after start().
        if let Some(ref mut watcher) = self.watcher {
            watcher.watch(&path, RecursiveMode::Recursive)?;
            info!("Now watching: {}", path.display());
        }

        paths.push(path);
        Ok(())
    }

    /// Set callback for theme updates
    pub fn on_update<F>(&mut self, callback: F)
    where
        F: Fn(StyleSheet) + Send + Sync + 'static,
    {
        self.callback = Some(Arc::new(callback));
    }

    /// Start the background watcher; starting twice is a no-op.
    pub fn start(&mut self) -> Result<()> {
        if self.watcher.is_some() {
            return Ok(());
        }
        let callback = match self.callback.clone() {
            Some(cb) => cb,
            None => {
                error!("No callback set for theme updates");
                return Ok(());
            }
        };

        let (tx, rx) = channel();
        let paths = Arc::clone(&self.paths);

        // Create watcher
        let mut watcher =
            notify::recommended_watcher(move |res: std::result::Result<Event, notify::Error>| {
                match res {
                    Ok(event) => {
                        if let Err(e) = tx.send(event) {
                            error!("Failed to send event: {}", e);
                        }
                    }
                    Err(e) => error!("Watch error: {:?}", e),
                }
            })?;

        // Watch all paths
        for path in self.paths.read().unwrap_or_else(|e| e.into_inner()).iter() {
            watcher.watch(path, RecursiveMode::Recursive)?;
            info!("Watching theme file: {}", path.display());
        }

        self.watcher = Some(watcher);

        // Spawn event handler
        thread::spawn(move || {
            Self::handle_events(rx, callback, paths);
        });

        Ok(())
    }

    fn handle_events(
        rx: Receiver<Event>,
        callback: ThemeUpdateCallback,
        paths: Arc<RwLock<Vec<PathBuf>>>,
    ) {
        let matches_current_roots = |event: &Event| {
            event_paths_match(event, &paths.read().unwrap_or_else(|e| e.into_inner()))
        };
        loop {
            // Block for the first event in a burst...
            let ev = match rx.recv() {
                Ok(e) => e,
                Err(_) => return, // sender hung up
            };
            debug!("File system event: {:?}", ev);
            let mut pending = matches_current_roots(&ev);

            // ...then drain everything arriving within the debounce window
            // so atomic-save bursts (vim, VS Code) produce one reload.
            let deadline = Instant::now() + RELOAD_DEBOUNCE;
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                match rx.recv_timeout(remaining) {
                    Ok(e) => {
                        debug!("Coalesced event: {:?}", e);
                        pending |= matches_current_roots(&e);
                    }
                    Err(_) => break, // timeout or disconnect
                }
            }

            if !pending {
                continue;
            }

            let roots = paths.read().unwrap_or_else(|e| e.into_inner()).clone();
            match Self::load_themes(&roots) {
                Ok(stylesheet) => {
                    info!("Theme reloaded successfully");
                    callback(stylesheet);
                }
                Err(e) => {
                    error!("Failed to reload theme: {}", e);
                }
            }
        }
    }

    fn load_themes(paths: &[PathBuf]) -> Result<StyleSheet> {
        StyleSheet::load_paths_with_imports(paths)
    }
}

/// Does any path in an `Event` fall under one of the watched roots?
fn event_paths_match(event: &Event, watched: &[PathBuf]) -> bool {
    for p in &event.paths {
        if watched.iter().any(|w| p.starts_with(w)) {
            return true;
        }
    }
    false
}

impl Drop for ThemeWatcher {
    /// Explicitly unwatch every registered path on drop so the underlying
    /// `notify` thread stops firing events against a callback whose owning
    /// code has already gone away.
    fn drop(&mut self) {
        if let Some(ref mut watcher) = self.watcher {
            for path in self.paths.read().unwrap_or_else(|e| e.into_inner()).iter() {
                if let Err(e) = watcher.unwatch(path) {
                    debug!("unwatch on drop failed for {}: {e}", path.display());
                }
            }
        }
    }
}

impl Default for ThemeWatcher {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::NamedTempFile;
    use tempfile::tempdir;

    #[test]
    fn test_watcher_creation() {
        let watcher = ThemeWatcher::new();
        assert!(watcher.paths.read().unwrap().is_empty());
    }

    #[test]
    fn test_watch_file() {
        let temp_file = NamedTempFile::new().unwrap();
        let mut watcher = ThemeWatcher::new();

        watcher.watch(temp_file.path()).unwrap();
        assert_eq!(watcher.paths.read().unwrap().len(), 1);
    }

    #[test]
    fn hot_reload_watches_a_root_added_after_start() {
        let original = tempdir().unwrap();
        let added = tempdir().unwrap();
        let added_css = added.path().join("late.css");
        fs::write(original.path().join("base.css"), "label { color: red; }").unwrap();
        fs::write(&added_css, "button { color: red; }").unwrap();

        let mut watcher = ThemeWatcher::new();
        let (tx, rx) = channel();
        watcher.on_update(move |sheet| {
            let _ = tx.send(sheet);
        });
        watcher.watch(original.path()).unwrap();
        watcher.start().unwrap();
        watcher.watch(added.path()).unwrap();

        fs::write(&added_css, "button { color: #0000ff; }").unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let sheet = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("editing the newly watched root must reload the theme");
            let styles = sheet.compute_styles("button", &[], None, &[]);
            if styles
                .get("color")
                .and_then(|value| value.as_color())
                .is_some_and(|color| color.b == 255)
            {
                assert_eq!(sheet.rule_count(), 2);
                break;
            }
        }
    }

    #[test]
    fn test_load_themes_recurses_nested_directories_in_sorted_order() {
        let dir = tempdir().unwrap();
        let nested = dir.path().join("nested");
        std::fs::create_dir_all(&nested).unwrap();

        fs::write(dir.path().join("a.css"), "button { color: #ff0000; }").unwrap();
        fs::write(nested.join("b.css"), "button { color: #0000ff; }").unwrap();

        let sheet = ThemeWatcher::load_themes(&[dir.path().to_path_buf()]).unwrap();
        let styles = sheet.compute_styles("button", &[], None, &[]);
        let color = styles.get("color").unwrap().as_color().unwrap();

        assert_eq!(sheet.rule_count(), 2);
        assert_eq!(color.b, 255);
    }
}
